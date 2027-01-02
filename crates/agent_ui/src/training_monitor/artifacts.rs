use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

use super::{metrics::Series, tensorboard};

const ROOTS: &[&str] = &["logs", "runs", "outputs", "checkpoints", "weights"];
const MAX_ENTRIES: usize = 16_384;
const MAX_RUNS: usize = 128;
const MAX_EVENTS: usize = 256;
const MAX_WEIGHTS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Weight {
    pub path: PathBuf,
    pub bytes: u64,
    pub modified: i64,
    inode: u64,
    device: u64,
}

impl Weight {
    pub fn valid(&self, roots: &[PathBuf]) -> bool {
        weight(&self.path, roots).as_ref() == Some(self)
    }

    pub fn step(&self) -> Option<u64> {
        self.path
            .file_stem()?
            .to_str()?
            .rsplit(|c: char| !c.is_ascii_digit())
            .find(|text| !text.is_empty())?
            .parse()
            .ok()
    }

    pub fn name(&self) -> String {
        self.path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    }
}

fn regular(path: &Path, roots: &[PathBuf]) -> Option<fs::Metadata> {
    if !roots.iter().any(|root| path.starts_with(root)) || path.canonicalize().ok()? != path {
        return None;
    }
    let meta = fs::symlink_metadata(path).ok()?;
    (meta.is_file() && meta.nlink() == 1).then_some(meta)
}

fn open(path: &Path, roots: &[PathBuf]) -> Option<File> {
    let meta = regular(path, roots)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
        .open(path)
        .ok()?;
    let now = file.metadata().ok()?;
    (now.is_file() && now.dev() == meta.dev() && now.ino() == meta.ino() && now.nlink() == 1)
        .then_some(file)
}

fn weight(path: &Path, roots: &[PathBuf]) -> Option<Weight> {
    if !matches!(
        path.extension()?.to_str()?,
        "pt" | "pth" | "ckpt" | "safetensors" | "onnx"
    ) {
        return None;
    }
    // Checkpoints can contain arbitrary pickles. Never open or deserialize them.
    let meta = regular(path, roots)?;
    Some(Weight {
        path: path.to_owned(),
        bytes: meta.len(),
        modified: meta
            .mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(meta.mtime_nsec()),
        inode: meta.ino(),
        device: meta.dev(),
    })
}

fn parameters(directory: &Path, roots: &[PathBuf]) -> BTreeMap<String, String> {
    const KEYS: &[&str] = &[
        "algorithm",
        "backend",
        "task",
        "robot",
        "seed",
        "device",
        "num_envs",
        "max_iterations",
        "iterations",
        "num_steps_per_env",
        "learning_rate",
        "gamma",
        "lam",
        "clip_param",
        "entropy_coef",
        "save_interval",
        "learning_epochs",
        "minibatches",
    ];
    let mut params = BTreeMap::new();
    for file in ["params/agent.yaml", "params/env.yaml", "experiment.json"] {
        let Some(handle) = open(&directory.join(file), roots) else {
            continue;
        };
        let mut text = String::new();
        if handle.take(128 * 1024).read_to_string(&mut text).is_err() {
            continue;
        }
        let mut add = |key: &str, value: &str| {
            let value = value.trim().trim_matches(['\'', '"']);
            if KEYS.contains(&key)
                && !value.is_empty()
                && value.len() <= 96
                && value
                    .chars()
                    .all(|c| c.is_alphanumeric() || "_.:+-".contains(c))
            {
                params.insert(key.to_string(), value.to_owned());
            }
        };
        if file.ends_with(".json") {
            if let Ok(serde_json::Value::Object(values)) = serde_json::from_str(&text) {
                for (key, value) in values {
                    if let Some(value) = value.as_str() {
                        add(&key, value);
                    } else if value.is_number() {
                        add(&key, &value.to_string());
                    }
                }
            }
        } else {
            // Isaac Lab configs can contain Python tags. Treat only plain scalar lines as data.
            for line in text.lines() {
                if let Some((key, value)) = line.trim().split_once(':') {
                    add(key, value);
                }
            }
        }
    }
    params
}

#[derive(Default)]
struct EventFile {
    identity: (u64, u64),
    modified: (i64, i64),
    size: u64,
    offset: u64,
    series: Series,
}

impl EventFile {
    fn update(&mut self, mut file: File, budget: &mut u64) -> io::Result<bool> {
        let meta = file.metadata()?;
        let identity = (meta.dev(), meta.ino());
        let modified = (meta.mtime(), meta.mtime_nsec());
        if identity != self.identity
            || meta.len() < self.size
            || (self.size == meta.len() && modified != self.modified)
        {
            *self = Self {
                identity,
                ..Self::default()
            };
        }
        self.modified = modified;
        self.size = meta.len();
        if self.offset >= self.size {
            return Ok(false);
        }
        if *budget == 0 {
            return Ok(true);
        }
        *budget = budget.saturating_sub((self.size - self.offset).min(1024 * 1024));
        let next = tensorboard::read(&mut file, self.offset, &mut self.series)?;
        let progress = next > self.offset;
        self.offset = next;
        Ok(progress && self.offset < self.size)
    }
}

#[derive(Default)]
pub(super) struct Directory {
    pub series: Series,
    pub weights: Vec<Weight>,
    pub parameters: BTreeMap<String, String>,
    pub modified: i64,
    pub has_events: bool,
}

#[derive(Default)]
pub(super) struct Scanner {
    events: BTreeMap<PathBuf, EventFile>,
    pub limited: bool,
    pub more: bool,
    pub invalid: usize,
}

impl Scanner {
    pub fn scan(
        &mut self,
        roots: &[PathBuf],
        active: &BTreeSet<PathBuf>,
    ) -> BTreeMap<PathBuf, Directory> {
        self.limited = false;
        self.more = false;
        self.invalid = 0;
        let roots: Vec<_> = roots
            .iter()
            .filter_map(|root| root.canonicalize().ok())
            .filter(|root| root.parent().is_some() && root.is_dir())
            .collect();
        let mut stack = Vec::new();
        for path in active {
            if roots.iter().any(|root| path.starts_with(root))
                && path.canonicalize().ok().as_ref() == Some(path)
            {
                stack.push((path.clone(), 5));
            }
        }
        // Traverse normal roots before the deep active-directory fallbacks so
        // the visited set cannot mask descendants of an active parent.
        stack.extend(roots.iter().map(|root| (root.clone(), 0usize)));
        let mut visited = BTreeSet::new();
        let mut entries = 0;
        let mut budget = 16 * 1024 * 1024;
        let mut seen_events = BTreeSet::new();
        let mut result = BTreeMap::new();
        while let Some((directory, depth)) = stack.pop() {
            if !visited.insert(directory.clone()) {
                continue;
            }
            if entries >= MAX_ENTRIES || result.len() >= MAX_RUNS {
                self.limited = true;
                break;
            }
            if !fs::symlink_metadata(&directory).is_ok_and(|meta| meta.is_dir()) {
                continue;
            }
            let Ok(contents) = fs::read_dir(&directory) else {
                continue;
            };
            let mut files = Vec::new();
            for entry in contents.flatten() {
                entries += 1;
                if entries > MAX_ENTRIES {
                    self.limited = true;
                    break;
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if name.starts_with('.')
                    || name.chars().any(|c| {
                        c.is_control()
                            || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
                    })
                {
                    continue;
                }
                if kind.is_dir() && depth < 6 && (depth > 0 || ROOTS.contains(&name)) {
                    stack.push((entry.path(), depth + 1));
                } else if kind.is_file() {
                    files.push(entry.path());
                }
            }
            files.sort();
            let mut run = Directory::default();
            for path in files {
                if path.file_name().is_some_and(|name| {
                    name.as_encoded_bytes().starts_with(b"events.out.tfevents.")
                }) {
                    if seen_events.len() >= MAX_EVENTS {
                        self.limited = true;
                        continue;
                    }
                    let Some(file) = open(&path, &roots) else {
                        continue;
                    };
                    let Ok(meta) = file.metadata() else { continue };
                    run.modified = run.modified.max(meta.mtime());
                    run.has_events = true;
                    seen_events.insert(path.clone());
                    let event = self.events.entry(path).or_default();
                    match event.update(file, &mut budget) {
                        Ok(more) => self.more |= more,
                        Err(_) => self.invalid += 1,
                    }
                    run.series.merge(&event.series);
                } else if let Some(weight) = weight(&path, &roots) {
                    run.modified = run.modified.max(weight.modified / 1_000_000_000);
                    run.weights.push(weight);
                }
            }
            if run.has_events || !run.weights.is_empty() {
                result.insert(directory, run);
            }
        }
        self.events.retain(|key, _| seen_events.contains(key));
        // Common layouts keep events in the run and checkpoints one level below it.
        let nested: Vec<_> = result
            .keys()
            .filter(|path| {
                path.file_name().is_some_and(|name| {
                    matches!(name.to_str(), Some("checkpoints" | "weights" | "models"))
                }) && path
                    .parent()
                    .is_some_and(|dir| result.get(dir).is_some_and(|run| run.has_events))
                    && result.get(*path).is_some_and(|run| !run.has_events)
            })
            .cloned()
            .collect();
        for path in nested {
            if let Some(child) = result.remove(&path)
                && let Some(parent) = path.parent().and_then(|dir| result.get_mut(dir))
            {
                parent.weights.extend(child.weights);
            }
        }
        for (directory, run) in &mut result {
            run.parameters = parameters(directory, &roots);
            run.weights.sort_by_cached_key(|weight| {
                std::cmp::Reverse((weight.step(), weight.modified, weight.name()))
            });
            if run.weights.len() > MAX_WEIGHTS {
                run.weights.truncate(MAX_WEIGHTS);
                self.limited = true;
            }
        }
        result
    }
}

#[cfg(test)]
mod tests;
