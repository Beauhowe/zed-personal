use super::detection::detect_argv;
use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, File, OpenOptions},
    io::Read,
    os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const TAIL_BYTES: usize = 64 * 1024;
const LOG_LIMIT: usize = 8;

#[derive(Clone, Debug)]
pub(super) struct Tracked {
    pub pid: u32,
    pub start: u64,
    pub label: String,
    pub event_dir: Option<PathBuf>,
    logs: Vec<Log>,
    ended: bool,
}

impl Tracked {
    pub fn log_dir(&self) -> Option<PathBuf> {
        Some(self.logs.first()?.path.parent()?.to_owned())
    }
}

#[derive(Debug)]
pub(super) struct Sample {
    pub process: Tracked,
    pub running: bool,
    pub output: Option<String>,
    pub file: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Log {
    path: PathBuf,
    device: u64,
    inode: u64,
}

fn in_project(path: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| path.starts_with(root))
}

impl Log {
    fn from_descriptor(
        directory: &Path,
        descriptor: u32,
        path: PathBuf,
        roots: &[PathBuf],
        uid: u32,
        tee: bool,
    ) -> Option<Self> {
        if !in_project(&path, roots) {
            return None;
        }
        let extension = path.extension()?.to_str()?.to_ascii_lowercase();
        if !is_event(&path)
            && extension != "log"
            && !((descriptor <= 2 || tee)
                && matches!(extension.as_str(), "txt" | "out" | "err" | "jsonl"))
        {
            return None;
        }
        // A training process can also have datasets, configs and input logs open.
        let mut info = String::new();
        File::open(directory.join(format!("fdinfo/{descriptor}")))
            .ok()?
            .take(1024)
            .read_to_string(&mut info)
            .ok()?;
        let flags = info.lines().find_map(|line| line.strip_prefix("flags:"))?;
        let mode = i32::from_str_radix(flags.trim(), 8).ok()? & libc::O_ACCMODE;
        if !matches!(mode, libc::O_WRONLY | libc::O_RDWR) {
            return None;
        }
        let metadata = fs::metadata(directory.join(format!("fd/{descriptor}"))).ok()?;
        let log = Self {
            path,
            device: metadata.dev(),
            inode: metadata.ino(),
        };
        log.matches(&metadata, uid).then_some(log)
    }

    fn matches(&self, metadata: &fs::Metadata, uid: u32) -> bool {
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.nlink() == 1
            && self.device == metadata.dev()
            && self.inode == metadata.ino()
    }

    fn tail(&self, roots: &[PathBuf], uid: u32, limit: usize) -> Option<String> {
        if !in_project(&self.path, roots)
            || !self.matches(&fs::symlink_metadata(&self.path).ok()?, uid)
            || self.path.canonicalize().ok()? != self.path
        {
            return None;
        }
        // Never duplicate or read the process's descriptor. A path can be
        // replaced by a FIFO, terminal or symlink between discovery and polling.
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(&self.path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !self.matches(&metadata, uid) {
            return None;
        }
        let size = metadata.len().min(limit as u64);
        let mut bytes = vec![0; size as usize];
        file.read_exact_at(&mut bytes, metadata.len() - size).ok()?;
        if bytes.contains(&0) {
            return None;
        }
        let start = bytes
            .iter()
            .position(|byte| byte & 0xc0 != 0x80)
            .unwrap_or(0);
        bytes.drain(..start);
        String::from_utf8(bytes).ok()
    }
}

fn stat(directory: &Path) -> Option<(u32, u64)> {
    let stat = fs::read_to_string(directory.join("stat")).ok()?;
    // The parenthesized comm field can itself contain spaces and ')'.
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace();
    if matches!(fields.next()?, "Z" | "X" | "x") {
        return None;
    }
    let parent = fields.next()?.parse().ok()?;
    let start = fields.nth(17)?.parse().ok()?;
    Some((parent, start))
}

fn pipe(path: &Path) -> Option<u64> {
    path.to_str()?
        .strip_prefix("pipe:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

fn training_label(argv: &[String]) -> Option<String> {
    let name = Path::new(argv.first()?).file_name()?.to_str()?;
    if matches!(name, "bash" | "sh" | "zsh" | "dash")
        && argv
            .iter()
            .skip(1)
            .take_while(|arg| arg.starts_with('-'))
            .any(|arg| !arg.starts_with("--") && arg.contains('c'))
    {
        return None;
    }
    detect_argv(argv)
}

fn is_event(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"events.out.tfevents."))
}

struct Candidate {
    start: u64,
    label: String,
    logs: Vec<Log>,
    event_dir: Option<PathBuf>,
    pipes: Vec<u64>,
}

fn inspect(
    directory: &Path,
    start: u64,
    uid: u32,
    roots: &[PathBuf],
    tees: &mut HashMap<u64, Vec<Log>>,
) -> Option<Candidate> {
    let mut data = Vec::new();
    File::open(directory.join("cmdline"))
        .ok()?
        .take(65537)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() > 65536 {
        return None;
    }
    let argv: Vec<_> = data
        .strip_suffix(&[0])?
        .split(|byte| *byte == 0)
        .map(|arg| String::from_utf8_lossy(arg).into_owned())
        .collect();
    let tee = Path::new(argv.first()?).file_name()? == "tee"
        && fs::read_link(directory.join("exe")).ok()?.file_name()? == "tee";
    let input = if tee {
        Some(pipe(&fs::read_link(directory.join("fd/0")).ok()?)?)
    } else {
        None
    };
    let label = if tee {
        String::new()
    } else {
        training_label(&argv)?
    };
    let mut logs = Vec::new();
    let mut event_dir = None;
    let mut pipes = Vec::new();
    if let Ok(entries) = fs::read_dir(directory.join("fd")) {
        for entry in entries.flatten().take(4096) {
            let Some(descriptor) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.parse::<u32>().ok())
            else {
                continue;
            };
            if descriptor == 0 {
                continue;
            }
            let Ok(path) = fs::read_link(entry.path()) else {
                continue;
            };
            if descriptor <= 2
                && let Some(id) = pipe(&path)
            {
                pipes.push(id);
            } else if logs.len() < LOG_LIMIT
                && let Some(log) =
                    Log::from_descriptor(directory, descriptor, path, roots, uid, tee)
                && !logs.contains(&log)
            {
                if is_event(&log.path) {
                    event_dir = log.path.parent().map(Path::to_owned);
                } else {
                    logs.push(log);
                }
            }
        }
    }
    if stat(directory)?.1 != start
        || fs::metadata(directory).ok()?.uid() != uid
        || !in_project(&fs::read_link(directory.join("cwd")).ok()?, roots)
    {
        return None;
    }
    if let Some(input) = input {
        tees.insert(input, logs);
        return None;
    }
    Some(Candidate {
        start,
        label,
        logs,
        event_dir,
        pipes,
    })
}

fn sample(process: Tracked, roots: &[PathBuf], uid: u32) -> Sample {
    let mut names = Vec::new();
    let mut text = String::new();
    let limit = TAIL_BYTES / process.logs.len().max(1);
    for log in &process.logs {
        if let Some(tail) = log.tail(roots, uid, limit.saturating_sub(1))
            && let Some(name) = log.path.file_name()
        {
            names.push(
                name.to_string_lossy()
                    .chars()
                    .filter(|c| {
                        !c.is_control()
                            && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                    })
                    .collect::<String>(),
            );
            if !tail.is_empty() {
                text.push_str(&tail);
                if !text.ends_with('\n') {
                    text.push('\n');
                }
            }
        }
    }
    Sample {
        running: !process.ended,
        process,
        output: (!text.is_empty()).then_some(text),
        file: (!names.is_empty()).then(|| names.join("、")),
    }
}

fn project_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .filter(|root| root.is_absolute())
        .filter_map(|root| root.canonicalize().ok())
        .filter(|root| root.parent().is_some() && root.is_dir())
        .collect()
}

pub(super) fn scan(roots: &[PathBuf], previous: Vec<Tracked>) -> Vec<Sample> {
    let roots = project_roots(roots);
    if roots.is_empty() {
        return Vec::new();
    }
    let Ok(user) = fs::metadata("/proc/self") else {
        return Vec::new();
    };
    scan_proc(Path::new("/proc"), &roots, user.uid(), previous)
}

fn scan_proc(proc_root: &Path, roots: &[PathBuf], uid: u32, previous: Vec<Tracked>) -> Vec<Sample> {
    let Ok(entries) = fs::read_dir(proc_root) else {
        return Vec::new();
    };
    let mut parents = HashMap::new();
    let mut candidates = BTreeMap::new();
    let mut tees = HashMap::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let directory = entry.path();
        if !entry.metadata().is_ok_and(|metadata| metadata.uid() == uid)
            || !fs::read_link(directory.join("cwd")).is_ok_and(|cwd| in_project(&cwd, roots))
        {
            continue;
        }
        let Some((parent, start)) = stat(&directory) else {
            continue;
        };
        parents.insert(pid, parent);
        if let Some(candidate) = inspect(&directory, start, uid, roots, &mut tees) {
            candidates.insert(pid, candidate);
        }
    }
    let mut groups = BTreeMap::new();
    for (&pid, candidate) in &candidates {
        let mut top = pid;
        let mut ancestor = pid;
        for _ in 0..64 {
            let Some(&parent) = parents.get(&ancestor) else {
                break;
            };
            if candidates.contains_key(&parent) {
                top = parent;
            }
            ancestor = parent;
        }
        let Some(root) = candidates.get(&top) else {
            continue;
        };
        let tracked = groups.entry(top).or_insert_with(|| Tracked {
            pid: top,
            start: root.start,
            label: root.label.clone(),
            event_dir: None,
            logs: Vec::new(),
            ended: false,
        });
        if tracked.event_dir.is_none() {
            tracked.event_dir = candidate.event_dir.clone();
        }
        let piped = candidate
            .pipes
            .iter()
            .filter_map(|pipe| tees.get(pipe))
            .flatten();
        for log in candidate.logs.iter().chain(piped) {
            if tracked.logs.len() < LOG_LIMIT && !tracked.logs.contains(log) {
                tracked.logs.push(log.clone());
            }
        }
    }
    let mut result = Vec::new();
    for mut old in previous {
        if old.ended
            || groups
                .get(&old.pid)
                .is_some_and(|current| current.start == old.start)
        {
            continue;
        }
        // The process may have changed directory or executed another program.
        // Only use its last known file handles for a final read on actual exit.
        let directory = proc_root.join(old.pid.to_string());
        if fs::metadata(&directory).is_ok_and(|metadata| metadata.uid() != uid)
            || stat(&directory).is_some_and(|(_, start)| start == old.start)
        {
            old.logs.clear();
        }
        old.ended = true;
        result.push(sample(old, roots, uid));
    }
    result.extend(
        groups
            .into_values()
            .map(|tracked| sample(tracked, roots, uid)),
    );
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io, os::unix::fs::symlink};

    fn fake_task(root: &Path, pid: u32, parent: u32, args: &str) -> io::Result<PathBuf> {
        let directory = root.join(pid.to_string());
        fs::create_dir_all(directory.join("fdinfo"))?;
        fs::create_dir(directory.join("fd"))?;
        symlink(root.join("project"), directory.join("cwd"))?;
        fs::write(directory.join("cmdline"), args.as_bytes())?;
        fs::write(
            directory.join("stat"),
            format!(
                "{pid} (training ) job) S {parent} {}{} 1 2",
                "0 ".repeat(17),
                pid + 1000
            ),
        )?;
        Ok(directory)
    }

    fn descriptor(task: &Path, number: u32, target: &Path, flags: &str) -> io::Result<()> {
        symlink(target, task.join(format!("fd/{number}")))?;
        fs::write(
            task.join(format!("fdinfo/{number}")),
            format!("flags:\t{flags}\n"),
        )
    }

    #[test]
    fn project_scope_excludes_files_and_aliases_of_root() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let alias = temp.path().join("root");
        let file = temp.path().join("train.py");
        symlink("/", &alias)?;
        fs::write(&file, "")?;
        let roots = project_roots(&[
            PathBuf::from("/"),
            PathBuf::from("."),
            alias,
            file,
            temp.path().to_owned(),
        ]);
        assert_eq!(roots, [temp.path().canonicalize()?]);
        Ok(())
    }

    #[test]
    fn only_local_training_jobs_and_open_writable_logs_are_visible() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let project = root.join("project");
        fs::create_dir(&project)?;
        let uid = root.metadata()?.uid();
        let main = fake_task(root, 1, 0, "python\0train.py\0--token\0secret\0")?;
        fake_task(root, 2, 1, "python\0train.py\0")?;
        fake_task(root, 3, 0, "bash\0-lc\0python train.py\0")?;
        let foreign = fake_task(root, 4, 0, "python\0train.py\0")?;
        fs::remove_file(foreign.join("cwd"))?;
        symlink(root.join("project-copy"), foreign.join("cwd"))?;
        for (number, name, flags) in [
            (1, "train.out", "1"),
            (3, "input.log", "0"),
            (4, "extra.log", "0102001"),
            (5, "config.txt", "2"),
            (6, "data.jsonl", "1"),
        ] {
            let path = project.join(name);
            fs::write(&path, name)?;
            descriptor(&main, number, &path, flags)?;
        }
        let outside = root.join("private.log");
        fs::write(&outside, "private")?;
        descriptor(&main, 2, &outside, "1")?;
        let roots = [project];
        assert!(scan_proc(root, &roots, uid.wrapping_add(1), vec![]).is_empty());
        let samples = scan_proc(root, &roots, uid, vec![]);
        assert_eq!(samples.len(), 1);
        let sample = samples.first().expect("one training job");
        assert_eq!(sample.process.label, "train.py");
        assert_eq!((sample.process.pid, sample.process.start), (1, 1001));
        let mut lines: Vec<_> = sample
            .output
            .as_deref()
            .unwrap_or_default()
            .lines()
            .collect();
        lines.sort();
        assert_eq!(lines, ["extra.log", "train.out"]);
        Ok(())
    }

    #[test]
    fn tee_by_pipe_inode_and_final_tail_on_exit() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let roots = [root.join("project")];
        fs::create_dir(&roots[0])?;
        let uid = root.metadata()?.uid();
        let task = fake_task(root, 10, 0, "python\0-m\0pkg.train\0")?;
        let tee = fake_task(root, 11, 0, "/usr/bin/tee\0run.txt\0")?;
        symlink("/usr/bin/tee", tee.join("exe"))?;
        symlink("pipe:[177]", task.join("fd/1"))?;
        symlink("pipe:[177]", tee.join("fd/0"))?;
        let path = roots[0].join("run.txt");
        fs::write(&path, "测".repeat(TAIL_BYTES))?;
        descriptor(&tee, 3, &path, "1")?;
        let first = scan_proc(root, &roots, uid, vec![])
            .pop()
            .expect("tee sample");
        assert!(first.running);
        assert_eq!(first.file.as_deref(), Some("run.txt"));
        let text = first.output.expect("log tail");
        assert!(text.len() <= TAIL_BYTES && text.starts_with('测'));
        fs::write(&path, "finished")?;
        fs::write(task.join("stat"), "10 (python) Z 0")?;
        let last = scan_proc(root, &roots, uid, vec![first.process])
            .pop()
            .expect("final sample");
        assert!(!last.running);
        assert_eq!(last.output.as_deref(), Some("finished\n"));
        assert!(scan_proc(root, &roots, uid, vec![last.process]).is_empty());
        Ok(())
    }

    #[test]
    fn reused_pid_and_replaced_log_do_not_inherit_old_output() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let roots = [root.join("project")];
        fs::create_dir(&roots[0])?;
        let uid = root.metadata()?.uid();
        let task = fake_task(root, 17, 0, "python\0train.py\0")?;
        let path = roots[0].join("train.log");
        fs::write(&path, "step 1")?;
        descriptor(&task, 1, &path, "1")?;
        let old = scan_proc(root, &roots, uid, vec![])
            .pop()
            .expect("old task")
            .process;
        fs::rename(&path, roots[0].join("rotated.log"))?;
        fs::write(&path, "step 2")?;
        fs::write(
            task.join("stat"),
            format!("17 (python) S 0 {}2024", "0 ".repeat(17)),
        )?;
        let samples = scan_proc(root, &roots, uid, vec![old]);
        assert_eq!(samples.len(), 2);
        assert!(
            samples
                .iter()
                .any(|s| !s.running && s.process.start == 1017 && s.output.is_none())
        );
        assert!(samples.iter().any(|s| s.running
            && s.process.start == 2024
            && s.output.as_deref() == Some("step 2\n")));
        Ok(())
    }
}
