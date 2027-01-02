use std::{
    fs,
    io::{self, ErrorKind, Read},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, ExitStatus, Stdio},
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub(super) struct CpuTime {
    busy: u64,
    idle: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Memory {
    pub used_mib: u64,
    pub total_mib: u64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct GpuProcess {
    pub pid: u32,
    pub used_mib: Option<u64>,
}

#[derive(Clone, Debug)]
pub(super) struct Gpu {
    pub index: u32,
    pub name: String,
    pub used_mib: Option<u64>,
    pub total_mib: Option<u64>,
    pub utilization: Option<f32>,
    pub temperature: Option<f32>,
    pub power_watts: Option<f32>,
    pub processes: Vec<GpuProcess>,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Snapshot {
    pub cpu_time: Option<CpuTime>,
    pub cpu_percent: Option<f32>,
    pub memory: Option<Memory>,
    pub gpus: Vec<Gpu>,
    pub gpu_warning: Option<&'static str>,
}

impl CpuTime {
    fn parse(stat: &str) -> Option<Self> {
        let mut fields = stat.lines().next()?.split_ascii_whitespace();
        if fields.next()? != "cpu" {
            return None;
        }
        let mut busy = 0u64;
        let mut idle = 0u64;
        let mut count = 0;
        // guest and guest_nice are already included in user and nice.
        for (index, value) in fields.take(8).enumerate() {
            let ticks = value.parse::<u64>().ok()?;
            if matches!(index, 3 | 4) {
                idle = idle.checked_add(ticks)?;
            } else {
                busy = busy.checked_add(ticks)?;
            }
            count += 1;
        }
        (count >= 4).then_some(Self { busy, idle })
    }

    fn percent_since(self, previous: Self) -> Option<f32> {
        let busy = self.busy.checked_sub(previous.busy)?;
        let idle = self.idle.checked_sub(previous.idle)?;
        let elapsed = busy.checked_add(idle)?;
        (elapsed > 0).then(|| (100. * busy as f64 / elapsed as f64) as f32)
    }
}

fn memory(info: &str) -> Option<Memory> {
    let kib = |label| {
        info.lines()
            .find_map(|line| line.strip_prefix(label))?
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse::<u64>()
            .ok()
    };
    let total = kib("MemTotal:")?;
    let used = total.checked_sub(kib("MemAvailable:")?)?;
    (total >= 1024).then_some(Memory {
        used_mib: used / 1024,
        total_mib: total / 1024,
    })
}

// A wedged driver can keep a killed process in uninterruptible sleep. Reap
// off the sampling worker and skip further launches until the driver recovers.
static REAPERS: Mutex<Vec<thread::JoinHandle<io::Result<ExitStatus>>>> = Mutex::new(Vec::new());

fn nvidia_smi(fields: &str) -> io::Result<String> {
    let mut reapers = REAPERS
        .lock()
        .map_err(|_| io::Error::other("GPU cleanup failed"))?;
    if reapers.iter().any(|thread| !thread.is_finished()) {
        return Err(io::Error::from(ErrorKind::TimedOut));
    }
    for thread in reapers.drain(..) {
        thread
            .join()
            .map_err(|_| io::Error::other("GPU cleanup failed"))??;
    }
    drop(reapers);
    let mut command = Command::new("/usr/bin/nvidia-smi");
    command.args([fields, "--format=csv,noheader,nounits"]);
    query(command, Duration::from_millis(1200))
}

#[allow(
    clippy::disallowed_methods,
    reason = "only called from a background sample, with a bounded wait for the GPU driver"
)]
fn query(mut command: Command, timeout: Duration) -> io::Result<String> {
    // Drain while polling the child: many compute contexts can fill an OS pipe
    // before nvidia-smi exits, making a wait-then-read timeout misleading.
    const LIMIT: u64 = 256 * 1024;
    let (reader, writer) = UnixStream::pair()?;
    reader.set_nonblocking(true)?;
    let mut reader = reader.take(LIMIT + 1);
    let mut child = command
        .current_dir("/")
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::from(OwnedFd::from(writer)))
        .stderr(Stdio::null())
        .spawn()?;
    drop(command);
    let start = Instant::now();
    let mut output = Vec::new();
    let error = loop {
        if start.elapsed() >= timeout {
            break io::Error::from(ErrorKind::TimedOut);
        }
        match reader.read_to_end(&mut output) {
            Ok(_) if output.len() as u64 > LIMIT => break io::Error::from(ErrorKind::InvalidData),
            Ok(_) => match child.try_wait() {
                Ok(Some(status)) if status.success() => {
                    return String::from_utf8(output)
                        .map_err(|_| io::Error::from(ErrorKind::InvalidData));
                }
                Ok(Some(_)) => return Err(io::Error::other("GPU query failed")),
                Ok(None) => {}
                Err(error) => break error,
            },
            Err(error) if error.kind() == ErrorKind::WouldBlock => {}
            Err(error) => break error,
        }
        thread::sleep(Duration::from_millis(10));
    };
    let killed = child.kill();
    let reaper = thread::Builder::new().spawn(move || child.wait())?;
    REAPERS
        .lock()
        .map_err(|_| io::Error::other("GPU cleanup failed"))?
        .push(reaper);
    killed?;
    Err(error)
}

fn parse_gpu(line: &str) -> Option<(&str, Gpu)> {
    let mut fields = line.splitn(8, ',').map(str::trim);
    let index = fields.next()?.parse().ok()?;
    let uuid = fields.next()?;
    if !uuid.starts_with("GPU-") {
        return None;
    }
    let used_mib = fields.next()?.parse().ok();
    let total_mib = fields.next()?.parse().ok().filter(|value| *value > 0);
    let number = |text: &str| text.parse::<f32>().ok().filter(|value| value.is_finite());
    let utilization = number(fields.next()?).filter(|value| (0.0..=100.0).contains(value));
    let temperature = number(fields.next()?);
    let power_watts = number(fields.next()?).filter(|value| *value >= 0.);
    let name = fields.next()?.trim_matches('"');
    if name.is_empty() || name.len() > 160 || name.chars().any(char::is_control) {
        return None;
    }
    Some((
        uuid,
        Gpu {
            index,
            name: name.to_owned(),
            used_mib,
            total_mib,
            utilization,
            temperature,
            power_watts,
            processes: Vec::new(),
        },
    ))
}

fn assign_process(line: &str, cards: &mut [(&str, Gpu)]) -> Option<()> {
    let mut fields = line.split(',').map(str::trim);
    let uuid = fields.next()?;
    let pid = fields.next()?.parse::<u32>().ok()?;
    let used_mib = fields.next()?.parse().ok();
    if pid == 0 || fields.next().is_some() {
        return None;
    }
    let (_, card) = cards.iter_mut().find(|(id, _)| *id == uuid)?;
    card.processes.push(GpuProcess { pid, used_mib });
    Some(())
}

fn gpus(mut run: impl FnMut(&str) -> io::Result<String>) -> (Vec<Gpu>, Option<&'static str>) {
    let devices = match run(
        "--query-gpu=index,uuid,memory.used,memory.total,utilization.gpu,temperature.gpu,power.draw,name",
    ) {
        Ok(output) => output,
        Err(error) => {
            return (
                Vec::new(),
                Some(match error.kind() {
                    ErrorKind::NotFound => "未安装 /usr/bin/nvidia-smi，已跳过 GPU 采样。",
                    ErrorKind::TimedOut => "GPU 采样超时，请检查驱动状态。",
                    _ => "无法读取 NVIDIA GPU，请检查设备和驱动。",
                }),
            );
        }
    };
    let mut cards = Vec::new();
    let mut warning = None;
    for line in devices.lines().filter(|line| !line.trim().is_empty()) {
        if let Some(card) = parse_gpu(line) {
            cards.push(card);
        } else {
            warning = Some("部分 GPU 信息无法读取。");
        }
    }
    if cards.is_empty() {
        return (Vec::new(), warning.or(Some("未检测到 NVIDIA GPU。")));
    }
    match run("--query-compute-apps=gpu_uuid,pid,used_gpu_memory") {
        Ok(processes) => {
            for line in processes.lines().filter(|line| !line.trim().is_empty()) {
                if assign_process(line, &mut cards).is_none() {
                    warning = Some("部分 GPU 或计算进程信息无法读取。");
                }
            }
        }
        Err(_) => warning = Some("无法读取 GPU 计算进程，设备指标仍可用。"),
    }
    cards.sort_by_key(|(_, card)| card.index);
    let devices = cards.into_iter().map(|(_, mut card)| {
        card.processes
            .sort_by_key(|process| (std::cmp::Reverse(process.used_mib), process.pid));
        card
    });
    (devices.collect(), warning)
}

pub(super) fn sample(previous: Option<CpuTime>) -> Snapshot {
    let cpu_time = fs::read_to_string("/proc/stat")
        .ok()
        .and_then(|text| CpuTime::parse(&text));
    let memory = fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|text| memory(&text));
    let (gpus, gpu_warning) = gpus(nvidia_smi);
    Snapshot {
        cpu_time,
        cpu_percent: cpu_time
            .zip(previous)
            .and_then(|(now, before)| now.percent_since(before)),
        memory,
        gpus,
        gpu_warning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_excludes_guest_ticks_and_counts_io_wait_as_idle() {
        let first = CpuTime::parse("cpu   20 2 8 60 10 0 0 0 5 0\ncpu0 2 0 1 90")
            .expect("first CPU sample");
        let next = CpuTime::parse("cpu 30 3 13 125 20 4 3 2 12 1").expect("second CPU sample");
        assert_eq!(next.percent_since(first), Some(25.));
        assert_eq!(next.percent_since(next), None);
        assert_eq!(first.percent_since(next), None);
    }

    #[test]
    fn invalid_samples_do_not_fabricate_cpu_or_ram_values() {
        for stat in [
            "cpu0 1 2 3 4",
            "cpu 1 2 3",
            "cpu 1 2 error 4",
            "cpu 18446744073709551615 1 1 1",
        ] {
            assert!(CpuTime::parse(stat).is_none());
        }
        let ram = memory("MemTotal:   8192 kB\nMemFree: 1024 kB\nMemAvailable:  3072 kB");
        assert_eq!(ram.map(|m| (m.used_mib, m.total_mib)), Some((5, 8)));
        assert!(memory("MemTotal: 8192 kB\nMemFree: 1024 kB").is_none());
        assert!(memory("MemTotal: 8192 kB\nMemAvailable: 9216 kB").is_none());
    }

    #[test]
    fn process_memory_is_attributed_by_uuid_not_row_order() {
        let (cards, warning) = gpus(|fields| {
            if fields.starts_with("--query-gpu=") {
                return Ok("1, GPU-B, 2048, 32768, 41, 55, 45.2, Card B\n\
                           0, GPU-A, 1024, 8192, 90, 62, 120, \"Card A, model 2\"\n"
                    .to_owned());
            }
            assert_eq!(fields, "--query-compute-apps=gpu_uuid,pid,used_gpu_memory");
            Ok("GPU-B, 45, 90\nGPU-A, 45, 512\nGPU-A, 12, [N/A]\nGPU-B, 33, 256".to_owned())
        });
        assert_eq!(warning, None);
        assert_eq!(cards.len(), 2);
        let first = cards.first().expect("missing first device");
        let second = cards.last().expect("missing second device");
        assert_eq!(first.index, 0);
        assert_eq!(first.name, "Card A, model 2");
        assert_eq!(first.used_mib, Some(1024));
        assert_eq!(first.total_mib, Some(8192));
        assert_eq!(first.utilization, Some(90.));
        assert_eq!(first.temperature, Some(62.));
        assert_eq!(second.power_watts, Some(45.2));
        let processes = |card: &Gpu| {
            card.processes
                .iter()
                .map(|p| (p.pid, p.used_mib))
                .collect::<Vec<_>>()
        };
        assert_eq!(processes(first), [(45, Some(512)), (12, None)]);
        assert_eq!(processes(second), [(33, Some(256)), (45, Some(90))]);
    }

    #[test]
    fn unavailable_metrics_and_unknown_processes_preserve_other_data() {
        let (cards, warning) = gpus(|fields| {
            if fields.starts_with("--query-gpu=") {
                return Ok("0, GPU-A, 512, [N/A], 101, NaN, [Not Supported], Test".to_owned());
            }
            Ok("GPU-B, 45, 12\nGPU-A, 0, 0\nGPU-A, 52, 128\ninvalid".to_owned())
        });
        assert!(warning.is_some());
        let card = cards.first().expect("missing valid device");
        assert_eq!(card.used_mib, Some(512));
        assert_eq!(card.total_mib, None);
        assert_eq!(card.utilization, None);
        assert_eq!(card.temperature, None);
        assert_eq!(card.power_watts, None);
        assert_eq!(card.processes.len(), 1);
        assert_eq!(card.processes.first().map(|process| process.pid), Some(52));
    }

    #[test]
    fn missing_command_and_timeout_degrade_independently() {
        for kind in [
            ErrorKind::NotFound,
            ErrorKind::TimedOut,
            ErrorKind::PermissionDenied,
        ] {
            let (cards, warning) = gpus(|_| Err(io::Error::from(kind)));
            assert!(cards.is_empty());
            assert!(warning.is_some());
        }
        let (cards, warning) = gpus(|fields| {
            if fields.starts_with("--query-gpu=") {
                return Ok("0, GPU-A, 512, 1024, 1, 51, 90, Test".to_owned());
            }
            Err(io::Error::from(ErrorKind::TimedOut))
        });
        assert!(warning.is_some());
        assert_eq!(cards.len(), 1);
        assert!(cards.first().is_some_and(|card| card.processes.is_empty()));
    }

    #[test]
    fn timeout_and_output_budget_stop_subprocesses() {
        let mut slow = Command::new("/usr/bin/sleep");
        slow.arg("3");
        let error = query(slow, Duration::ZERO).expect_err("deadline should stop query");
        assert_eq!(error.kind(), ErrorKind::TimedOut);

        let mut large = Command::new("/usr/bin/head");
        large.args(["-c", "262145", "/dev/zero"]);
        let error = query(large, Duration::from_secs(3)).expect_err("oversized sample");
        assert_eq!(error.kind(), ErrorKind::InvalidData);
    }
}
