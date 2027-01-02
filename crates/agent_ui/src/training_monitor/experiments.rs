use super::{
    Run, Source, Status,
    artifacts::{Scanner, Weight},
    metrics::Series,
};
use anyhow::{Context as _, Result, ensure};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};
use tempfile::NamedTempFile;

fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn folder(base: &Path, roots: &[PathBuf]) -> Result<PathBuf> {
    ensure!(!roots.is_empty(), "请打开已信任的本地项目");
    Ok(base.join(digest(serde_json::to_vec(roots)?)))
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let meta = file.metadata()?;
    ensure!(
        meta.is_file()
            && meta.nlink() == 1
            && meta.mode() & 0o077 == 0
            && meta.len() <= 1024 * 1024,
        "实验记录文件无效或权限异常"
    );
    Ok(Some(serde_json::from_reader(file.take(1024 * 1024))?))
}

fn save(path: &Path, value: &impl Serialize) -> Result<()> {
    let directory = path.parent().context("实验路径无效")?;
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(directory)?;
    let meta = fs::symlink_metadata(directory)?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0,
        "实验目录必须是私有文件夹"
    );
    let mut temporary = NamedTempFile::new_in(directory)?;
    temporary.write_all(&serde_json::to_vec(value)?)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

pub(super) fn base() -> PathBuf {
    paths::data_dir().join("training-experiments")
}

pub(super) fn mark(
    base: &Path,
    roots: &[PathBuf],
    id: &str,
    weight: &Option<Weight>,
) -> Result<()> {
    ensure!(valid_id(id), "无效的实验标识");
    if let Some(weight) = weight {
        ensure!(weight.valid(roots), "该权重已移动或发生变化，请刷新");
    }
    save(&folder(base, roots)?.join(format!("{id}.best")), weight)
}

fn valid_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Experiment {
    pub id: String,
    pub name: String,
    pub source: String,
    pub started: i64,
    pub state: String,
    pub directory: Option<PathBuf>,
    pub series: Series,
    #[serde(skip)]
    pub live: bool,
    #[serde(skip)]
    pub weights: Vec<Weight>,
    #[serde(skip)]
    pub best: Option<Weight>,
    #[serde(skip)]
    pub parameters: BTreeMap<String, String>,
}

impl Experiment {
    fn empty(id: String, name: String, source: String, started: i64) -> Self {
        Self {
            id,
            name,
            source,
            started,
            state: "历史".to_owned(),
            directory: None,
            series: Series::default(),
            live: false,
            weights: Vec::new(),
            best: None,
            parameters: BTreeMap::new(),
        }
    }
}

pub(super) struct Reading {
    id: String,
    title: String,
    source: String,
    started: i64,
    state: &'static str,
    active: bool,
    directory: Option<PathBuf>,
    event: bool,
    text: Arc<str>,
}

impl Reading {
    pub fn from_run(run: &Run) -> Self {
        let (id, source) = match &run.source {
            Source::Local { pid, start } => (format!("local-{pid}-{start}"), format!("PID {pid}")),
            Source::Agent { thread, id, .. } => (
                format!(
                    "ai-{}-{}-{}",
                    thread.entity_id().as_u64(),
                    id.0,
                    run.created
                ),
                "AI 工具".to_owned(),
            ),
        };
        let state = match run.status {
            Status::Running => "运行中",
            Status::Paused => "等待中",
            Status::Completed => "工具完成",
            Status::Stopped => "已取消",
            Status::Failed => "失败",
            Status::Exited => "已退出",
            Status::Disconnected => "已断开",
        };
        Self {
            id,
            source,
            started: run.created,
            active: run.status.active(),
            state,
            title: run
                .file
                .clone()
                .filter(|f| !f.is_empty())
                .unwrap_or_else(|| run.label.clone()),
            directory: run.event_dir.clone().or_else(|| run.log_dir.clone()),
            event: run.event_dir.is_some(),
            text: run.output.clone(),
        }
    }
}

#[derive(Default, Clone)]
pub(super) struct Catalog {
    pub items: Vec<Arc<Experiment>>,
    pub notice: Option<String>,
}

pub(super) struct Request {
    pub readings: Vec<Reading>,
    pub open: bool,
    pub refresh: bool,
}

#[derive(Default)]
pub(super) struct Archive {
    scope: Vec<PathBuf>,
    records: BTreeMap<String, Arc<Experiment>>,
    observed: BTreeMap<String, String>,
    disk: BTreeMap<String, Arc<Experiment>>,
    invalid_marks: usize,
    scanner: Scanner,
    last_scan: Option<Instant>,
    loaded: bool,
    invalid: usize,
}

impl Archive {
    fn load(&mut self, folder: &Path) -> Result<()> {
        let meta = match fs::symlink_metadata(folder) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        ensure!(
            meta.is_dir() && meta.mode() & 0o077 == 0,
            "实验目录权限异常"
        );
        let mut paths = Vec::new();
        for entry in fs::read_dir(folder)?.flatten() {
            let path = entry.path();
            if path.extension().and_then(|s| s.to_str()) == Some("json")
                && entry.file_type().is_ok_and(|kind| kind.is_file())
                && let Ok(meta) = entry.metadata()
            {
                paths.push((meta.mtime(), path));
            }
        }
        paths.sort_unstable_by(|a, b| b.cmp(a));
        for (_, path) in paths.into_iter().take(256) {
            let Some(id) = path
                .file_stem()
                .and_then(|name| name.to_str())
                .filter(|id| valid_id(id))
            else {
                continue;
            };
            if self.records.contains_key(id) {
                continue;
            }
            match read::<Experiment>(&path) {
                Ok(Some(mut record)) if record.id == id => {
                    if matches!(record.state.as_str(), "运行中" | "等待中") {
                        record.state = "上次运行".to_owned();
                    }
                    self.records.insert(id.to_owned(), Arc::new(record));
                }
                _ => self.invalid += 1,
            }
        }
        Ok(())
    }

    fn record(&mut self, folder: &Path, sample: Reading) -> Result<String> {
        static BOOT: LazyLock<String> = LazyLock::new(|| {
            fs::read_to_string("/proc/sys/kernel/random/boot_id")
                .unwrap_or_else(|_| Utc::now().timestamp_millis().to_string())
        });
        let key = digest(format!("{}-{}", *BOOT, sample.id));
        let mut signature = Sha256::new();
        signature.update(format!(
            "{}{}{:?}",
            sample.state, sample.event, sample.directory
        ));
        signature.update(sample.text.as_bytes());
        let signature = format!("{:x}", signature.finalize());
        let id = if sample.event
            && let Some(directory) = &sample.directory
        {
            digest(directory.as_os_str().as_encoded_bytes())
        } else {
            key.clone()
        };
        if self.observed.get(&key) == Some(&signature) && self.records.contains_key(&id) {
            return Ok(id);
        }
        let path = folder.join(format!("{id}.json"));
        let mut record = if let Some(old) = self.records.get(&id) {
            (**old).clone()
        } else if let Some(old) = read::<Experiment>(&path)? {
            ensure!(old.id == id, "实验记录标识不匹配");
            old
        } else {
            Experiment::empty(
                id.clone(),
                sample.title.clone(),
                sample.source.clone(),
                sample.started,
            )
        };
        if id != key
            && let Some(old) = self.records.get(&key)
        {
            record.series.merge(&old.series);
        }
        record.source = sample.source;
        record.live = sample.active;
        record.state = sample.state.to_owned();
        if let Some(directory) = sample.directory {
            record.directory = Some(directory);
        }
        if !sample.event {
            record.name = sample.title;
        } else if let Some(name) = record.directory.as_ref().and_then(|dir| dir.file_name()) {
            record.name = name.to_string_lossy().into_owned();
        }
        record.series.ingest(&sample.text);
        save(&path, &record)?;
        if id != key && self.records.contains_key(&key) {
            match fs::remove_file(folder.join(format!("{key}.json"))) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if key != id {
            self.records.remove(&key);
        }
        self.records.insert(id.clone(), Arc::new(record));
        self.observed.insert(key, signature);
        Ok(id)
    }

    fn scan(&mut self, folder: &Path) {
        let active = self
            .records
            .values()
            .filter(|item| item.live)
            .filter_map(|item| item.directory.clone())
            .collect::<BTreeSet<_>>();
        let directories = self.scanner.scan(&self.scope, &active);
        self.disk.clear();
        self.invalid_marks = 0;
        for (path, dir) in directories {
            let id = digest(path.as_os_str().as_encoded_bytes());
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            let mut record = Experiment::empty(
                id.clone(),
                name,
                if dir.has_events {
                    "TensorBoard"
                } else {
                    "权重目录"
                }
                .to_owned(),
                dir.modified.saturating_mul(1000),
            );
            record.directory = Some(path);
            record.series = dir.series;
            record.parameters = dir.parameters;
            record.weights = dir.weights;
            match read::<Option<Weight>>(&folder.join(format!("{id}.best"))) {
                Ok(value) => record.best = value.flatten().filter(|w| record.weights.contains(w)),
                Err(_) => self.invalid_marks += 1,
            }
            self.disk.insert(id, Arc::new(record));
        }
        self.last_scan = Some(Instant::now());
    }

    fn items(&self) -> Vec<Arc<Experiment>> {
        // Keep snapshots from process output separate from the file cache:
        // rotating or removing an event file must also remove its old points.
        let mut merged = self.records.clone();
        for (id, directory) in &self.disk {
            let mut item = directory.clone();
            if let Some(live) = self.records.get(id) {
                let item = Arc::make_mut(&mut item);
                item.live = live.live;
                item.started = live.started;
                item.source = live.source.clone();
                item.state = live.state.clone();
                let mut joined = live.series.clone();
                joined.merge(&item.series);
                item.series = joined;
            }
            merged.insert(id.clone(), item);
        }
        let mut items = merged.into_values().collect::<Vec<_>>();
        items.sort_by_cached_key(|item| std::cmp::Reverse((item.live, item.started)));
        items
    }

    pub fn update(
        &mut self,
        base: &Path,
        roots: &[PathBuf],
        request: Request,
    ) -> Result<Option<Catalog>> {
        if roots != self.scope {
            *self = Self {
                scope: roots.to_vec(),
                ..Self::default()
            };
        }
        if roots.is_empty()
            || (!request.open && request.readings.is_empty() && self.records.is_empty())
        {
            return Ok(None);
        }
        let folder = folder(base, roots)?;
        if request.open && (!self.loaded || request.refresh) {
            self.invalid = 0;
            self.load(&folder)?;
            self.loaded = true;
        }
        let mut active = BTreeSet::new();
        let mut failed = 0;
        for reading in request.readings {
            let live = reading.active;
            match self.record(&folder, reading) {
                Ok(id) if live => {
                    active.insert(id);
                }
                Ok(_) => {}
                Err(_) => failed += 1,
            }
        }
        for (id, record) in &mut self.records {
            let live = active.contains(id);
            if record.live != live {
                let record = Arc::make_mut(record);
                record.live = live;
                record.state = if live { "运行中" } else { "已断开" }.to_owned();
            }
        }
        if !request.open {
            self.last_scan = None;
            ensure!(failed == 0, "部分训练记录保存失败，请检查个人版数据目录");
            return Ok(None);
        }
        if request.refresh
            || self.scanner.more
            || self
                .last_scan
                .is_none_or(|scan| scan.elapsed() >= Duration::from_secs(4))
            || self
                .records
                .values()
                .any(|r| r.live && r.directory.is_some())
        {
            self.scan(&folder);
        }
        let mut items = self.items();
        let notice = if failed > 0 {
            Some("部分训练记录保存失败，请检查个人版数据目录".to_owned())
        } else if self.invalid > 0 || self.invalid_marks > 0 || self.scanner.invalid > 0 {
            Some("部分记录无法读取，已跳过".to_owned())
        } else if self.scanner.limited || items.len() > 256 {
            Some("已达到扫描上限，仅显示部分记录".to_owned())
        } else if self.scanner.more {
            Some("正在加载其余指标…".to_owned())
        } else {
            None
        };
        items.truncate(256);
        Ok(Some(Catalog { items, notice }))
    }
}

#[cfg(test)]
mod tests;
