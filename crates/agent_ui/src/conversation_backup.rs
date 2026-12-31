use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

const MAX_NOTES: usize = 64 * 1024;
const MAX_MARKS: u64 = 4 * 1024 * 1024;
const MAX_HEADER: u64 = 64 * 1024;
const MAX_BODY: u64 = 64 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Message {
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Debug)]
pub(crate) struct Snapshot {
    pub session_id: String,
    pub title: String,
    pub project: Vec<PathBuf>,
    pub messages: Vec<Message>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Record {
    pub id: String,
    pub session_id: String,
    pub title: String,
    pub project: Vec<PathBuf>,
    pub updated_at: DateTime<Utc>,
    pub count: usize,
}

#[derive(Serialize, Deserialize)]
struct Header {
    record: Record,
    bytes: u64,
    digest: String,
}

pub(crate) fn root() -> PathBuf {
    paths::data_dir().join("conversation-backups")
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn key(project: &[PathBuf], session: Option<&str>) -> Result<(String, Vec<PathBuf>)> {
    ensure!(
        !project.is_empty()
            && project.iter().all(|path| {
                path.is_absolute()
                    && !path.as_os_str().as_encoded_bytes().contains(&0)
                    && !path.components().any(|part| part == Component::ParentDir)
            }),
        "需要有效的本地项目绝对路径。"
    );
    ensure!(
        session.is_none_or(|id| !id.trim().is_empty() && id.len() <= 4096),
        "会话 ID 为空或过长。"
    );
    // A project's worktree order can change between launches. Don't require the
    // folders to still exist when reading an old backup.
    let mut folders: Vec<PathBuf> = project
        .iter()
        .map(|path| path.components().collect())
        .collect();
    folders.sort();
    folders.dedup();
    let identity =
        serde_json::to_vec(&(&folders, session)).map_err(|_| anyhow!("项目路径无法编码。"))?;
    Ok((digest(&identity), folders))
}

fn notes_path(root: &Path, project: &[PathBuf]) -> Result<PathBuf> {
    let (id, _) = key(project, None)?;
    Ok(root.join(format!("{id}.notes")))
}

fn valid_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn file_path(root: &Path, id: &str) -> Result<PathBuf> {
    ensure!(valid_id(id), "无效的会话备份标识。");
    Ok(root.join(format!("{id}.backup")))
}

fn directory_exists(root: &Path) -> Result<bool> {
    let metadata = match fs::symlink_metadata(root) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    ensure!(metadata.is_dir(), "备份目录不能是符号链接或文件。");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "备份目录应仅限当前用户访问。"
        );
    }
    Ok(true)
}

fn open_private(path: &Path) -> Result<Option<File>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    ensure!(metadata.is_file(), "拒绝打开非常规文件或符号链接。");
    let file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        ensure!(
            opened.mode() & 0o077 == 0
                && opened.nlink() == 1
                && metadata.ino() == opened.ino()
                && metadata.dev() == opened.dev(),
            "备份文件权限或链接异常。"
        );
    }
    Ok(Some(file))
}

// Lock a separate, persistent inode: replacing a locked backup by rename
// would otherwise allow another process to lock the replacement immediately.
fn writer(root: &Path) -> Result<File> {
    let mut directory = fs::DirBuilder::new();
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        directory.mode(0o700);
        options.mode(0o600);
    }
    directory.recursive(true).create(root)?;
    ensure!(directory_exists(root)?, "备份目录不存在。");
    let lock = root.join(".lock");
    let file = match options.read(true).write(true).create_new(true).open(&lock) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            open_private(&lock)?.context("备份锁文件不存在。")?
        }
        Err(error) => return Err(error.into()),
    };
    file.lock()?;
    Ok(file)
}

fn replace(root: &Path, path: &Path, chunks: &[&[u8]]) -> Result<()> {
    let mut temporary = NamedTempFile::new_in(root)?;
    for chunk in chunks {
        temporary.write_all(chunk)?;
    }
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    #[cfg(unix)]
    File::open(root)?.sync_all()?;
    Ok(())
}

pub(crate) fn is_enabled(root: &Path) -> Result<bool> {
    if !directory_exists(root)? {
        return Ok(true);
    }
    let Some(file) = open_private(&root.join("enabled"))? else {
        return Ok(true);
    };
    let mut flag = Vec::new();
    file.take(2).read_to_end(&mut flag)?;
    match flag.as_slice() {
        b"0" => Ok(false),
        b"1" => Ok(true),
        _ => bail!("自动备份配置损坏，已暂停写入。"),
    }
}

pub(crate) fn set_enabled(root: &Path, enabled: bool) -> Result<()> {
    let _lock = writer(root)?;
    let path = root.join("enabled");
    drop(open_private(&path)?);
    replace(root, &path, &[if enabled { b"1" } else { b"0" }])
}

fn header(file: File, id: &str) -> Result<(Header, BufReader<File>)> {
    let size = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    reader
        .by_ref()
        .take(MAX_HEADER)
        .read_until(b'\n', &mut line)?;
    let header: Header = serde_json::from_slice(&line).map_err(|_| anyhow!("备份索引已损坏。"))?;
    let record = &header.record;
    ensure!(
        line.ends_with(b"\n")
            && record.id == id
            && record.count > 0
            && key(&record.project, Some(&record.session_id))?.0 == id
            && header.bytes <= MAX_BODY
            && header.bytes + line.len() as u64 == size,
        "备份索引无效或文件不完整。"
    );
    Ok((header, reader))
}

fn decode(file: File, id: &str) -> Result<Snapshot> {
    let (header, reader) = header(file, id)?;
    let mut body = Vec::new();
    reader.take(header.bytes + 1).read_to_end(&mut body)?;
    ensure!(digest(&body) == header.digest, "备份内容校验失败。");
    let messages: Vec<Message> =
        serde_json::from_slice(&body).map_err(|_| anyhow!("备份消息格式无效。"))?;
    ensure!(messages.len() == header.record.count, "备份消息数量不符。");
    let record = header.record;
    Ok(Snapshot {
        session_id: record.session_id,
        title: record.title,
        project: record.project,
        messages,
    })
}

fn extends(previous: &[Message], next: &[Message]) -> bool {
    // ACP can stream both user and assistant messages in chunks. Only the
    // final message can grow; preceding messages must be preserved verbatim.
    next.ends_with(previous)
        || previous.split_last().is_some_and(|(last, prefix)| {
            next.starts_with(prefix)
                && next.get(prefix.len()).is_some_and(|message| {
                    message.role == last.role && message.text.starts_with(&last.text)
                })
        })
}

fn partial_replay(history: &[Message], replay: &[Message]) -> bool {
    // Restoring a session can omit earlier turns. Match them in order so
    // an edited branch isn't silently mistaken for stale data.
    let mut history = history.iter();
    replay.iter().enumerate().all(|(index, message)| {
        history.any(|saved| {
            saved == message
                || (index + 1 == replay.len()
                    && saved.role == message.role
                    && saved.text.starts_with(&message.text))
        })
    })
}

pub(crate) fn save(root: &Path, snapshot: &Snapshot) -> Result<()> {
    let messages = &snapshot.messages;
    if messages.is_empty()
        || messages
            .iter()
            .any(|message| message.text.trim().is_empty())
    {
        return Ok(());
    }
    let (id, project) = key(&snapshot.project, Some(&snapshot.session_id))?;
    let path = file_path(root, &id)?;
    let _lock = writer(root)?;
    if !is_enabled(root)? {
        return Ok(());
    }
    let mut title: String = snapshot
        .title
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    if let Some(file) = open_private(&path)? {
        let previous = decode(file, &id)?;
        if !extends(&previous.messages, messages) {
            ensure!(
                partial_replay(&previous.messages, messages),
                "当前对话与已有备份分叉，已保留原备份。请在新会话中继续，以便单独备份。"
            );
            return Ok(());
        }
        if previous.messages == *messages && (title.is_empty() || title == previous.title) {
            return Ok(());
        }
        if title.is_empty() {
            title = previous.title;
        }
    }
    if title.is_empty() {
        title = "未命名对话".to_string();
    }
    let body = serde_json::to_vec(messages)?;
    ensure!(body.len() as u64 <= MAX_BODY, "会话备份超过 64 MiB。");
    let record = Record {
        id,
        session_id: snapshot.session_id.clone(),
        title,
        project,
        updated_at: std::time::SystemTime::now().into(),
        count: messages.len(),
    };
    let index = serde_json::to_vec(&Header {
        record,
        bytes: body.len() as u64,
        digest: digest(&body),
    })?;
    ensure!((index.len() as u64) < MAX_HEADER, "备份索引过大。");
    replace(root, &path, &[&index, b"\n", &body])
}

pub(crate) fn list(root: &Path) -> Result<Vec<Record>> {
    if !directory_exists(root)? {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "backup")
            && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
        {
            let result =
                open_private(&path).and_then(|file| header(file.context("备份已移除。")?, id));
            match result {
                Ok((header, _)) => records.push(header.record),
                Err(_) => log::warn!("Skipped an invalid or unreadable conversation backup"),
            }
        }
    }
    records.sort_by_key(|record| std::cmp::Reverse(record.updated_at));
    Ok(records)
}

pub(crate) fn read(root: &Path, id: &str) -> Result<Snapshot> {
    ensure!(directory_exists(root)?, "备份目录不存在。");
    let file = open_private(&file_path(root, id)?)?.context("备份不存在。")?;
    decode(file, id)
}

pub(crate) fn remove(root: &Path, id: &str) -> Result<()> {
    let path = file_path(root, id)?;
    let _lock = writer(root)?;
    open_private(&path)?.context("备份不存在。")?;
    fs::remove_file(path)?;
    Ok(())
}

pub(crate) fn load_notes(root: &Path, project: &[PathBuf]) -> Result<String> {
    let path = notes_path(root, project)?;
    let mut notes = String::new();
    if directory_exists(root)?
        && let Some(file) = open_private(&path)?
    {
        file.take(MAX_NOTES as u64 + 1).read_to_string(&mut notes)?;
        ensure!(notes.len() <= MAX_NOTES, "项目备注超过 64 KiB。");
    }
    Ok(notes)
}

pub(crate) fn save_notes(
    root: &Path,
    project: &[PathBuf],
    expected: &str,
    notes: &str,
) -> Result<()> {
    ensure!(notes.len() <= MAX_NOTES, "项目备注超过 64 KiB。");
    let path = notes_path(root, project)?;
    let _lock = writer(root)?;
    let current = load_notes(root, project)?;
    ensure!(
        current == expected,
        "其他窗口已修改项目备注，请重新打开后合并更改。"
    );
    if current == notes {
        return Ok(());
    }
    if notes.trim().is_empty() {
        if !current.is_empty() {
            fs::remove_file(path)?;
        }
        return Ok(());
    }
    replace(root, &path, &[notes.as_bytes()])
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Mark {
    pub favorite: bool,
    pub category: String,
}

pub(crate) type Marks = collections::HashMap<String, Mark>;

fn valid_mark_key(key: &str) -> bool {
    key.strip_prefix("backup:")
        .or_else(|| key.strip_prefix("file:"))
        .is_some_and(valid_id)
}

fn valid_category(category: &str) -> bool {
    category.chars().count() <= 24 && !category.chars().any(char::is_control)
}

pub(crate) fn load_marks(root: &Path) -> Result<Marks> {
    if !directory_exists(root)? {
        return Ok(Marks::default());
    }
    let Some(file) = open_private(&root.join("marks.json"))? else {
        return Ok(Marks::default());
    };
    let mut bytes = Vec::new();
    file.take(MAX_MARKS + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_MARKS,
        "收藏和分类文件超过 4 MiB。"
    );
    let marks: Marks = serde_json::from_slice(&bytes)
        .map_err(|_| anyhow!("收藏和分类文件损坏，已保留原文件。"))?;
    ensure!(
        marks.iter().all(|(key, mark)| {
            valid_mark_key(key)
                && (mark.favorite || !mark.category.is_empty())
                && mark.category.trim() == mark.category
                && valid_category(&mark.category)
        }),
        "收藏和分类文件包含无效记录，已保留原文件。"
    );
    Ok(marks)
}

pub(crate) fn save_mark(
    root: &Path,
    files: &Path,
    key: &str,
    expected: &Mark,
    next: &Mark,
) -> Result<Marks> {
    ensure!(valid_mark_key(key), "无效的对话标识。");
    let next = Mark {
        favorite: next.favorite,
        category: next.category.trim().to_string(),
    };
    ensure!(
        valid_category(&next.category),
        "分类最多 24 个字符，不能包含控制字符。"
    );
    let _lock = writer(root)?;
    // Another window may have removed this copy while the category editor was open.
    let path = if let Some(id) = key.strip_prefix("backup:") {
        file_path(root, id)?
    } else {
        crate::conversation_files::record_path(
            files,
            key.strip_prefix("file:").context("无效的副本标识。")?,
        )?
    };
    ensure!(
        fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file()),
        "副本已移除或无法读取，请刷新后重试。"
    );
    let mut marks = load_marks(root)?;
    let empty = Mark::default();
    let current = marks.get(key).unwrap_or(&empty);
    ensure!(
        current == expected,
        "其他窗口已修改这条对话的收藏或分类，请刷新后重试。"
    );
    if current == &next {
        return Ok(marks);
    }
    if next == empty {
        marks.remove(key);
    } else {
        marks.insert(key.to_owned(), next);
    }
    write_marks(root, &marks)?;
    Ok(marks)
}

fn write_marks(root: &Path, marks: &Marks) -> Result<()> {
    let bytes = serde_json::to_vec(marks)?;
    ensure!(
        bytes.len() as u64 <= MAX_MARKS,
        "收藏和分类文件超过 4 MiB。"
    );
    replace(root, &root.join("marks.json"), &[&bytes])
}

pub(crate) fn clear_mark(root: &Path, key: &str) -> Result<()> {
    if directory_exists(root)? {
        let _lock = writer(root)?;
        let mut marks = load_marks(root)?;
        if marks.remove(key).is_some() {
            write_marks(root, &marks)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_survive_reload_and_keep_sources_separate() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let id = digest(b"example");
        let file = format!("file:{id}");
        let backup = format!("backup:{id}");
        assert!(load_marks(root)?.is_empty());
        clear_mark(root, &file)?;
        assert!(!root.exists());
        set_enabled(root, true)?;
        replace(root, &file_path(root, &id)?, &[b"backup"])?;
        let file_copy = root.join(format!("{id}.chat"));
        replace(root, &file_copy, &[b"file"])?;
        let empty = Mark::default();
        let favorite = Mark {
            favorite: true,
            category: String::new(),
        };
        let category = Mark {
            favorite: false,
            category: "论文".repeat(12),
        };
        save_mark(root, root, &file, &empty, &favorite)?;
        let mut padded = category.clone();
        padded.category = format!("  {}  ", padded.category);
        let saved = save_mark(root, root, &backup, &empty, &padded)?;
        assert_eq!(saved.get(&file), Some(&favorite));
        assert_eq!(saved.get(&backup), Some(&category));
        assert_eq!(load_marks(root)?, saved);
        assert!(save_mark(root, root, &file, &empty, &category).is_err());
        assert_eq!(load_marks(root)?, saved);
        let remaining = save_mark(root, root, &file, &favorite, &empty)?;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining.get(&backup), Some(&category));
        fs::remove_file(file_copy)?;
        assert!(save_mark(root, root, &file, &empty, &favorite).is_err());
        clear_mark(root, &backup)?;
        clear_mark(root, &backup)?;
        assert!(load_marks(root)?.is_empty());
        Ok(())
    }

    #[test]
    fn invalid_marks_or_damaged_storage_do_not_overwrite_data() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let file = format!("file:{}", digest(b"example"));
        let empty = Mark::default();
        let category = Mark {
            favorite: true,
            category: "文献".into(),
        };
        for key in ["file:../../example", "backup:xyz", "unknown"] {
            assert!(save_mark(root, root, key, &empty, &category).is_err());
        }
        for invalid in ["字".repeat(25), "文\n献".to_string()] {
            let next = Mark {
                favorite: true,
                category: invalid,
            };
            assert!(save_mark(root, root, &file, &empty, &next).is_err());
        }
        assert!(!root.exists());
        set_enabled(root, true)?;
        replace(
            root,
            &root.join(format!("{}.chat", digest(b"example"))),
            &[b"file"],
        )?;
        save_mark(root, root, &file, &empty, &category)?;
        let path = root.join("marks.json");
        for corrupted in [
            r#"{"sensitive":{"category":"text","favorite":true}}"#,
            "sensitive",
        ] {
            fs::write(&path, corrupted)?;
            let error = load_marks(root).expect_err("应提示收藏文件已损坏");
            assert!(!error.to_string().contains("sensitive"));
            assert!(save_mark(root, root, &file, &category, &empty).is_err());
            assert!(clear_mark(root, &file).is_err());
            assert_eq!(fs::read_to_string(&path)?, corrupted);
        }
        Ok(())
    }

    #[test]
    fn simultaneous_edits_to_one_mark_do_not_silently_overwrite() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        save(root, &snapshot(temp.path(), "示例"))?;
        let key = &format!("backup:{}", list(root)?.pop().context("缺少备份")?.id);
        let winners = std::thread::scope(|scope| -> Result<Vec<_>> {
            let mut tasks = Vec::new();
            for category in ["论文", "实验", "会议"] {
                tasks.push(scope.spawn(move || {
                    let mark = Mark {
                        favorite: false,
                        category: category.into(),
                    };
                    save_mark(root, root, key, &Mark::default(), &mark)
                }));
            }
            let mut winners = Vec::new();
            for task in tasks {
                match task.join().map_err(|_| anyhow!("写入线程意外退出"))? {
                    Ok(marks) => winners.push(marks),
                    Err(error) => assert!(error.to_string().contains("其他窗口")),
                }
            }
            Ok(winners)
        })?;
        assert_eq!(winners.len(), 1);
        assert_eq!(winners.first(), Some(&load_marks(root)?));
        Ok(())
    }

    fn snapshot(folder: &Path, answer: &str) -> Snapshot {
        Snapshot {
            session_id: "../../untrusted/session".into(),
            project: vec![folder.join("论文")],
            title: "野外考察".into(),
            messages: vec![
                Message {
                    role: Role::User,
                    text: "上次的结论？".into(),
                },
                Message {
                    role: Role::Assistant,
                    text: answer.into(),
                },
            ],
        }
    }

    #[test]
    fn streaming_and_append_keep_complete_history() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let partial = snapshot(temp.path(), "第一");
        let mut full = snapshot(temp.path(), "第一行\n第二行");
        let mut user = partial.clone();
        user.messages.truncate(1);
        user.messages.first_mut().context("缺少提问")?.text = "上次".into();
        save(root, &user)?;
        save(root, &partial)?;
        save(root, &user)?;
        save(root, &full)?;
        let record = list(root)?.pop().context("缺少备份")?;
        assert_eq!(read(root, &record.id)?.messages, full.messages);
        full.messages.push(Message {
            role: Role::User,
            text: "继续".into(),
        });
        save(root, &full)?;
        let before = list(root)?.pop().context("缺少更新后的备份")?;
        assert_eq!(before.count, 3);
        save(root, &full)?;
        save(root, &partial)?;
        let mut stale = full.clone();
        stale.title = "过期".into();
        stale.messages.remove(0);
        save(root, &stale)?;
        stale.messages.truncate(1);
        save(root, &stale)?;
        stale.messages.clear();
        save(root, &stale)?;
        let records = list(root)?;
        assert_eq!(records.len(), 1);
        let after = records.first().context("缺少最终备份")?;
        assert_eq!(after.updated_at, before.updated_at);
        assert_eq!(after.title, full.title);
        assert_eq!(read(root, &record.id)?.messages, full.messages);
        Ok(())
    }

    #[test]
    fn incompatible_branch_reports_conflict_without_replacing_history() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let full = snapshot(temp.path(), "原有回答");
        save(root, &full)?;
        let mut branch = snapshot(temp.path(), "不同回答");
        let error = save(root, &branch).expect_err("应提示分叉");
        assert!(error.to_string().contains("分叉"));
        branch.messages.push(Message {
            role: Role::User,
            text: "追问".into(),
        });
        assert!(save(root, &branch).is_err());
        branch.messages.truncate(1);
        branch.messages.first_mut().context("缺少提问")?.text = "改写的问题".into();
        assert!(save(root, &branch).is_err());
        let record = list(root)?.pop().context("缺少原备份")?;
        assert_eq!(read(root, &record.id)?.messages, full.messages);
        Ok(())
    }

    #[test]
    fn project_scope_and_opaque_ids() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let mut first = snapshot(temp.path(), "结论");
        first.project.push(temp.path().join("附件"));
        let mut other = snapshot(temp.path(), "另一份");
        first.project.reverse();
        first.project.push(temp.path().join("附件"));
        save(root, &first)?;
        let indexed = list(root)?.pop().context("缺少项目索引")?.project;
        assert_eq!(indexed.len(), 2);
        assert!(indexed.is_sorted());
        first.project = indexed;
        save(root, &first)?;
        save(root, &other)?;
        let records = list(root)?;
        assert_eq!(records.len(), 2);
        assert!(records.is_sorted_by_key(|record| std::cmp::Reverse(record.updated_at)));
        let (id, _) = key(&first.project, Some(&first.session_id))?;
        assert!(!id.contains('/'));
        assert_eq!(read(root, &id)?.messages, first.messages);
        assert!(remove(root, "../enabled").is_err());
        assert!(read(root, "../enabled").is_err());
        remove(root, &id)?;
        assert!(read(root, &id).is_err());
        let remaining = list(root)?.pop().context("其他项目不应被删除")?;
        assert_eq!(read(root, &remaining.id)?.messages, other.messages);
        other.project = vec![PathBuf::from("relative")];
        assert!(save(root, &other).is_err());
        other.project = vec![temp.path().join("../outside")];
        assert!(save(root, &other).is_err());
        Ok(())
    }

    #[test]
    fn concurrent_snapshots_keep_longest_answer() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        std::thread::scope(|scope| -> Result<()> {
            let mut tasks = Vec::new();
            for length in 1..=8 {
                let input = snapshot(temp.path(), &"字".repeat(length));
                tasks.push(scope.spawn(move || save(root, &input)));
            }
            for task in tasks {
                task.join().map_err(|_| anyhow!("写入线程意外退出"))??;
            }
            Ok(())
        })?;
        let record = list(root)?.pop().context("缺少并发备份")?;
        assert_eq!(
            read(root, &record.id)?.messages,
            snapshot(temp.path(), &"字".repeat(8)).messages
        );
        Ok(())
    }

    #[test]
    fn disabled_or_corrupt_switch_blocks_writes_but_not_project_notes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let input = snapshot(temp.path(), "回答");
        let project = &input.project;
        assert!(is_enabled(root)?);
        assert_eq!(load_notes(root, project)?, "");
        assert!(!root.exists());
        set_enabled(root, false)?;
        assert!(!is_enabled(root)?);
        save(root, &input)?;
        assert!(list(root)?.is_empty());
        let limit = "a".repeat(MAX_NOTES);
        save_notes(root, project, "", &limit)?;
        assert!(save_notes(root, project, &limit, &format!("{limit}字")).is_err());
        assert!(save_notes(root, project, "", "过期编辑").is_err());
        assert_eq!(load_notes(root, project)?, limit);
        assert_eq!(load_notes(root, &[temp.path().join("其他")])?, "");
        save_notes(root, project, &limit, "")?;
        assert_eq!(load_notes(root, project)?, "");
        fs::write(root.join("enabled"), b"10")?;
        assert!(is_enabled(root).is_err());
        assert!(save(root, &input).is_err());
        assert!(list(root)?.is_empty());
        set_enabled(root, true)?;
        save(root, &input)?;
        assert_eq!(list(root)?.len(), 1);
        Ok(())
    }

    #[test]
    fn corruption_does_not_replace_or_disclose_contents() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let input = snapshot(temp.path(), "sensitive");
        save(root, &input)?;
        let record = list(root)?.pop().context("缺少备份")?;
        let path = file_path(root, &record.id)?;
        let corrupted = fs::read_to_string(&path)?.replace("sensitive", "different");
        fs::write(&path, &corrupted)?;
        assert_eq!(list(root)?.len(), 1);
        let error = read(root, &record.id).expect_err("应检测到同长度内容变化");
        assert!(!error.to_string().contains("different"));
        assert!(save(root, &input).is_err());
        assert_eq!(fs::read_to_string(&path)?, corrupted);
        fs::write(&path, b"invalid header")?;
        assert!(list(root)?.is_empty());
        assert!(read(root, &record.id).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn private_permissions_and_no_symlinks() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir()?;
        let root = &temp.path().join("private");
        let input = snapshot(temp.path(), "回答");
        save(root, &input)?;
        save_notes(root, &input.project, "", "内容")?;
        set_enabled(root, true)?;
        let key = format!("backup:{}", list(root)?.pop().context("缺少备份")?.id);
        let favorite = Mark {
            favorite: true,
            category: String::new(),
        };
        save_mark(root, root, &key, &Mark::default(), &favorite)?;
        assert_eq!(fs::metadata(root)?.permissions().mode() & 0o777, 0o700);
        for entry in fs::read_dir(root)? {
            assert_eq!(entry?.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        let linked = temp.path().join("linked");
        symlink(root, &linked)?;
        assert!(save(&linked, &input).is_err());
        assert!(list(&linked).is_err());
        let id = list(root)?.pop().context("缺少备份")?.id;
        let path = file_path(root, &id)?;
        fs::remove_file(&path)?;
        symlink(root.join("enabled"), &path)?;
        assert!(read(root, &id).is_err());
        assert!(save(root, &input).is_err());
        assert!(remove(root, &id).is_err());
        let notes = notes_path(root, &input.project)?;
        fs::remove_file(&notes)?;
        symlink(root.join("enabled"), &notes)?;
        assert!(save_notes(root, &input.project, "1", "0").is_err());
        let marks_path = root.join("marks.json");
        fs::remove_file(&marks_path)?;
        symlink(root.join("enabled"), &marks_path)?;
        assert!(load_marks(root).is_err());
        assert!(clear_mark(root, &key).is_err());
        assert!(is_enabled(root)?);
        fs::remove_file(root.join(".lock"))?;
        symlink(root.join("enabled"), root.join(".lock"))?;
        assert!(set_enabled(root, false).is_err());
        assert!(is_enabled(root)?);
        Ok(())
    }
}
