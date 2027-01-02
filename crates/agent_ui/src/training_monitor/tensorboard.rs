use super::metrics::{Metric, Series};
use crc::{CRC_32_ISCSI, Crc};
use prost::{
    Message,
    encoding::{DecodeContext, WireType, decode_key, decode_varint, skip_field},
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};

const READ_LIMIT: u64 = 1024 * 1024;
const EVENT_LIMIT: u64 = 256 * 1024;

fn checksum(bytes: &[u8]) -> u32 {
    const CRC: Crc<u32> = Crc::<u32>::new(&CRC_32_ISCSI);
    CRC.checksum(bytes)
        .rotate_right(15)
        .wrapping_add(0xa282_ead8)
}

pub(super) fn read(file: &mut File, offset: u64, series: &mut Series) -> io::Result<u64> {
    let size = file.metadata()?.len();
    let budget = size.saturating_sub(offset).min(READ_LIMIT);
    if budget < 16 {
        return Ok(offset);
    }
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::with_capacity(budget as usize);
    file.take(budget).read_to_end(&mut bytes)?;
    let mut tags = BTreeMap::new();
    let mut cursor = 0;
    let mut recovery = 0;
    while let Some(record) = bytes.get(cursor..) {
        let Some((length, rest)) = record.split_first_chunk::<8>() else {
            break;
        };
        let Some((header_crc, payload)) = rest.split_first_chunk::<4>() else {
            break;
        };
        let length_bytes = u64::from_le_bytes(*length);
        if length_bytes > u32::MAX as u64 || checksum(length) != u32::from_le_bytes(*header_crc) {
            // A damaged length is untrusted. Bound the work spent searching
            // for the next record header in a file that isn't a TFRecord.
            cursor += 1;
            recovery += 1;
            if recovery >= 16 * 1024 {
                break;
            }
            continue;
        }
        let record_size = length_bytes + 16;
        let start = offset + cursor as u64;
        if record_size > size - start {
            // A writer may have flushed only the header or part of the data.
            break;
        }
        if length_bytes > EVENT_LIMIT {
            // Skip large non-scalar records such as images without allocating
            // their declared size or trying to decode their contents.
            if record_size > record.len() as u64 {
                return Ok(start + record_size);
            }
        } else {
            let Some((body, tail)) = payload.split_at_checked(length_bytes as usize) else {
                break;
            };
            let Some((crc, _)) = tail.split_first_chunk::<4>() else {
                break;
            };
            if checksum(body) == u32::from_le_bytes(*crc)
                && let Some((step, summary)) = event(body)
            {
                add_summary(summary, step, series, &mut tags);
            }
        }
        cursor += record_size as usize;
    }
    Ok(offset + cursor as u64)
}

// A Summary may contain thousands of unrelated tags, histograms and images.
// Borrow length-delimited fields and decode tensors only for requested tags.
enum Field<'a> {
    Integer(u64),
    Float(f32),
    Bytes(&'a [u8]),
    Other,
}

fn field<'a>(data: &mut &'a [u8]) -> Option<(u32, Field<'a>)> {
    let (tag, wire) = decode_key(data).ok()?;
    let value = match wire {
        WireType::Varint => Field::Integer(decode_varint(data).ok()?),
        WireType::ThirtyTwoBit => {
            let (bytes, rest) = data.split_first_chunk::<4>()?;
            *data = rest;
            Field::Float(f32::from_le_bytes(*bytes))
        }
        WireType::LengthDelimited => {
            let length = usize::try_from(decode_varint(data).ok()?).ok()?;
            let (bytes, rest) = data.split_at_checked(length)?;
            *data = rest;
            Field::Bytes(bytes)
        }
        _ => {
            skip_field(wire, tag, data, DecodeContext::default()).ok()?;
            Field::Other
        }
    };
    Some((tag, value))
}

fn event(mut data: &[u8]) -> Option<(u64, &[u8])> {
    let mut step = 0;
    let mut summary = None;
    while !data.is_empty() {
        match field(&mut data)? {
            (2, Field::Integer(value)) if value <= i64::MAX as u64 => step = value,
            (5, Field::Bytes(value)) => summary = Some(value),
            (2 | 5, _) => return None,
            _ => {}
        }
    }
    Some((step, summary?))
}

fn add_summary<'a>(
    mut data: &'a [u8],
    step: u64,
    series: &mut Series,
    tags: &mut BTreeMap<&'a str, Option<Metric>>,
) {
    while !data.is_empty() {
        let Some(item) = field(&mut data) else { break };
        if let (1, Field::Bytes(value)) = item
            && let Some((metric, value)) = scalar(value, tags)
            && value.is_finite()
        {
            series.add(metric, step, value);
        }
    }
}

fn scalar<'a>(
    mut data: &'a [u8],
    tags: &mut BTreeMap<&'a str, Option<Metric>>,
) -> Option<(Metric, f64)> {
    let mut name = None;
    let mut scalar = None;
    while !data.is_empty() {
        match field(&mut data)? {
            (1, Field::Bytes(tag)) if tag.len() <= 256 => {
                name = Some(std::str::from_utf8(tag).ok()?)
            }
            (2, value @ Field::Float(_)) | (8, value @ Field::Bytes(_)) => scalar = Some(value),
            (1 | 2 | 8, _) => return None,
            _ => {}
        }
    }
    let tag = name?;
    let metric = if let Some(known) = tags.get(tag) {
        *known
    } else {
        let metric = Metric::from_tag(tag);
        if tags.len() < 128 {
            tags.insert(tag, metric);
        }
        metric
    }?;
    let value = match scalar? {
        Field::Float(value) => f64::from(value),
        Field::Bytes(data) if data.len() <= 128 => Tensor::decode(data).ok()?.value()?,
        _ => return None,
    };
    Some((metric, value))
}

#[derive(Message)]
struct Tensor {
    #[prost(int32, tag = "1")]
    dtype: i32,
    #[prost(bytes, tag = "2")]
    shape: Vec<u8>,
    #[prost(bytes, tag = "4")]
    content: Vec<u8>,
    #[prost(float, repeated, tag = "5")]
    floats: Vec<f32>,
    #[prost(double, repeated, tag = "6")]
    doubles: Vec<f64>,
    #[prost(int32, repeated, tag = "7")]
    ints: Vec<i32>,
    #[prost(int64, repeated, tag = "10")]
    longs: Vec<i64>,
}

impl Tensor {
    fn value(&self) -> Option<f64> {
        // Rank-zero TensorShapeProto is empty. Reject vectors even if the
        // producer encodes one repeated value for all of their elements.
        let values = self.floats.len() + self.doubles.len() + self.ints.len() + self.longs.len();
        if !self.shape.is_empty() || values + usize::from(!self.content.is_empty()) != 1 {
            return None;
        }
        Some(match (self.dtype, self.content.as_slice()) {
            (1, []) => f64::from(*self.floats.first()?),
            (2, []) => *self.doubles.first()?,
            (3, []) => f64::from(*self.ints.first()?),
            (9, []) => *self.longs.first()? as f64,
            (1, bytes) => f64::from(f32::from_le_bytes(bytes.try_into().ok()?)),
            (2, bytes) => f64::from_le_bytes(bytes.try_into().ok()?),
            (3, bytes) => f64::from(i32::from_le_bytes(bytes.try_into().ok()?)),
            (9, bytes) => i64::from_le_bytes(bytes.try_into().ok()?) as f64,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use prost::encoding::encode_varint;
    use std::io::Write;

    // Independent TFRecord fixture: step 42, train/wm_loss = -1.5.
    const EXAMPLE: &[u8] = b"\x1a\0\0\0\0\0\0\0\x12\x9b\xd8\x2d\x10\x2a\x2a\x16\n\x14\n\rtrain/wm_loss\x15\0\0\xc0\xbfd\x17\xe0\x1f";

    fn record(body: &[u8]) -> Vec<u8> {
        let length = (body.len() as u64).to_le_bytes();
        let mut output = length.to_vec();
        output.extend(checksum(&length).to_le_bytes());
        output.extend(body);
        output.extend(checksum(body).to_le_bytes());
        output
    }

    fn bytes(key: u8, payload: &[u8]) -> Vec<u8> {
        let mut data = vec![key];
        encode_varint(payload.len() as u64, &mut data);
        data.extend(payload);
        data
    }

    fn tensor_value(tag: &str, tensor: Tensor) -> Vec<u8> {
        let mut value = bytes(0x0a, tag.as_bytes());
        value.extend(bytes(0x42, &tensor.encode_to_vec()));
        bytes(0x0a, &value)
    }

    #[test]
    fn partial_header_payload_and_crc_are_retried_after_append() -> io::Result<()> {
        for split in 0..EXAMPLE.len() {
            let mut file = tempfile::tempfile()?;
            let mut series = Series::default();
            let (first, last) = EXAMPLE.split_at(split);
            file.write_all(first)?;
            assert_eq!(read(&mut file, 0, &mut series)?, 0);
            assert!(series.is_empty());
            file.seek(SeekFrom::End(0))?;
            file.write_all(last)?;
            let next = read(&mut file, 0, &mut series)?;
            assert_eq!(next, EXAMPLE.len() as u64);
            assert_eq!(series.points(Metric::WorldModelLoss), &[(42, -1.5)]);
            let mut empty = Series::default();
            assert_eq!(read(&mut file, next, &mut empty)?, next);
            assert!(empty.is_empty());
        }
        Ok(())
    }

    #[test]
    fn damaged_frames_do_not_create_points_or_block_later_records() -> io::Result<()> {
        let mut file = tempfile::tempfile()?;
        let mut damaged = EXAMPLE.to_vec();
        damaged[8] ^= 1;
        file.write_all(&damaged)?;
        damaged[8] ^= 1;
        damaged[37] ^= 1;
        file.write_all(&damaged)?;
        file.write_all(&record(&[0x2a, 0xff, 0xff]))?;
        file.write_all(&u64::MAX.to_le_bytes())?;
        file.write_all(&checksum(&u64::MAX.to_le_bytes()).to_le_bytes())?;
        let mut series = Series::default();
        let next = read(&mut file, 0, &mut series)?;
        assert!(series.is_empty());
        file.seek(SeekFrom::End(0))?;
        file.write_all(EXAMPLE)?;
        assert_eq!(read(&mut file, next, &mut series)?, file.metadata()?.len());
        assert_eq!(series.points(Metric::WorldModelLoss), &[(42, -1.5)]);
        Ok(())
    }

    #[test]
    fn several_scalars_at_default_step_and_non_scalar_tensor_filtering() -> io::Result<()> {
        let mut summary = tensor_value(
            "train/wm_loss",
            Tensor {
                dtype: 1,
                floats: vec![0.25],
                ..Default::default()
            },
        );
        summary.extend(tensor_value(
            "train/imagined_reward",
            Tensor {
                dtype: 2,
                content: 1.5_f64.to_le_bytes().to_vec(),
                ..Default::default()
            },
        ));
        for tensor in [
            Tensor {
                dtype: 1,
                floats: vec![f32::NAN],
                ..Default::default()
            },
            Tensor {
                dtype: 1,
                floats: vec![3.0, 4.0],
                ..Default::default()
            },
            Tensor {
                dtype: 1,
                floats: vec![4.0],
                shape: vec![0x12, 0x02, 0x08, 0x02],
                ..Default::default()
            },
            Tensor {
                dtype: 2,
                content: vec![0; 4],
                ..Default::default()
            },
        ] {
            summary.extend(tensor_value("train/wm_loss", tensor));
        }
        let mut file = tempfile::tempfile()?;
        let mut series = Series::default();
        file.write_all(&record(&bytes(0x2a, &summary)))?;
        read(&mut file, 0, &mut series)?;
        assert_eq!(series.points(Metric::WorldModelLoss), &[(0, 0.25)]);
        assert_eq!(series.points(Metric::ImaginedReward), &[(0, 1.5)]);
        Ok(())
    }

    #[test]
    fn skip_large_records_and_resume_at_window_boundary() -> io::Result<()> {
        for length in [READ_LIMIT - 24, READ_LIMIT + 1] {
            let mut file = tempfile::tempfile()?;
            let mut series = Series::default();
            file.write_all(&record(&vec![0; length as usize]))?;
            file.write_all(EXAMPLE)?;
            let next = read(&mut file, 0, &mut series)?;
            assert_eq!(next, length + 16);
            assert!(file.stream_position()? <= READ_LIMIT);
            assert!(series.is_empty());
            assert_eq!(read(&mut file, next, &mut series)?, file.metadata()?.len());
            assert_eq!(series.points(Metric::WorldModelLoss), &[(42, -1.5)]);
        }
        Ok(())
    }

    #[test]
    fn unknown_tags_are_not_retained_without_bound() {
        let mut summary = Vec::new();
        for index in 0..1000 {
            summary.extend(tensor_value(&format!("other/{index}"), Tensor::default()));
        }
        let mut series = Series::default();
        let mut tags = BTreeMap::new();
        add_summary(&summary, 5, &mut series, &mut tags);
        assert!(series.is_empty());
        assert!(tags.len() <= 128);
    }
}
