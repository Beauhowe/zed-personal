use std::{
    collections::HashMap,
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use sha2::{Digest as _, Sha256};
use tempfile::NamedTempFile;

const MAX_JSON: u64 = 128 * 1024 * 1024;
const MAX_TEXT: u64 = 16 * 1024 * 1024;
const MAX_HEADER: u64 = 2048;

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) source: String,
    pub(crate) bytes: u64,
}

#[derive(Default, Debug)]
pub(crate) struct ImportReport {
    pub(crate) added: usize,
    pub(crate) duplicates: usize,
    pub(crate) skipped: usize,
}

fn title(value: &str) -> String {
    let title: String = value
        .chars()
        .filter(|c| !c.is_control())
        .take(160)
        .collect();
    let title = title.trim();
    if title.is_empty() {
        "未命名对话".to_string()
    } else {
        title.to_string()
    }
}

#[derive(Deserialize)]
struct Conversation<'a> {
    title: Option<String>,
    current_node: String,
    // Only decode messages on the active branch, not every regenerated answer.
    #[serde(borrow)]
    mapping: HashMap<String, &'a RawValue>,
}

fn transcript(raw: &RawValue) -> Result<(String, String)> {
    let Conversation {
        title: name,
        mut current_node,
        mut mapping,
    } = serde_json::from_str(raw.get())
        .map_err(|_| anyhow!("ChatGPT 会话缺少有效的当前节点或映射。"))?;
    let mut messages = Vec::new();
    let mut bytes = 0;
    loop {
        // Removing visited nodes makes cycles fail in the same way as missing parents.
        let raw = mapping
            .remove(&current_node)
            .context("ChatGPT 会话分支不完整或存在循环。")?;
        let node: Value =
            serde_json::from_str(raw.get()).map_err(|_| anyhow!("无法解析会话节点。"))?;
        if node.get("message").is_none() && !node["parent"].is_null() {
            bail!("ChatGPT 会话节点缺少消息。");
        }
        if !node["message"].is_null()
            && let Some(text) = visible_text(&node["message"])?
        {
            bytes += text.len() as u64;
            ensure!(bytes <= MAX_TEXT, "单条会话超过 16 MiB。");
            messages.push(text);
        }
        match node.get("parent") {
            Some(Value::Null) => break,
            Some(Value::String(parent)) => current_node.clone_from(parent),
            _ => bail!("ChatGPT 会话缺少有效的父节点。"),
        }
    }
    messages.reverse();
    Ok((
        title(name.as_deref().unwrap_or_default()),
        messages.join("\n\n"),
    ))
}

fn visible_text(message: &Value) -> Result<Option<String>> {
    let metadata = &message["metadata"];
    if metadata["is_visually_hidden_from_conversation"] == true
        || metadata["is_user_system_message"] == true
        || metadata["is_hidden"] == true
        || message["hidden"] == true
        || message["is_visually_hidden_from_conversation"] == true
        || message["recipient"]
            .as_str()
            .is_some_and(|recipient| recipient != "all")
        || message["channel"] == "analysis"
    {
        return Ok(None);
    }
    let role = match message["author"]["role"].as_str() {
        Some("user") => "用户",
        Some("assistant") => "助手",
        Some(_) => return Ok(None),
        None => bail!("ChatGPT 会话缺少消息角色。"),
    };
    let content = &message["content"];
    if !matches!(
        content["content_type"].as_str(),
        None | Some("text" | "multimodal_text")
    ) {
        return Ok(None);
    }
    let parts = content["parts"]
        .as_array()
        .context("ChatGPT 文本消息缺少 parts。")?;
    let texts: Vec<_> = parts
        .iter()
        .filter_map(|part| {
            if let Some(text) = part.as_str() {
                return Some(text);
            }
            let kind = part.get("content_type").or_else(|| part.get("type"));
            if kind.is_some_and(|kind| kind != "text") {
                return None;
            }
            part["text"].as_str()
        })
        .collect();
    let text = texts.join("\n");
    Ok((!text.trim().is_empty()).then(|| format!("## {role}\n\n{text}")))
}

fn check_directory(root: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(root)?;
    ensure!(metadata.is_dir(), "会话资料库需要独立的本地目录。");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "会话资料库应仅限当前用户访问。"
        );
    }
    Ok(())
}

fn checked_file(path: &Path) -> Result<File> {
    let metadata = fs::symlink_metadata(path)?;
    ensure!(metadata.is_file(), "请选择常规文件，不能使用符号链接。");
    let file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        ensure!(
            opened.ino() == metadata.ino() && opened.dev() == metadata.dev(),
            "文件已更改。"
        );
    }
    Ok(file)
}

pub(crate) fn record_path(root: &Path, id: &str) -> Result<PathBuf> {
    ensure!(
        id.len() == 64
            && id
                .bytes()
                .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')),
        "无效的会话标识。"
    );
    Ok(root.join(format!("{id}.chat")))
}

fn digest(markdown: &str) -> String {
    format!("{:x}", Sha256::digest(markdown.as_bytes()))
}

fn save(root: &Path, name: String, source: &str, markdown: &str) -> Result<bool> {
    ensure!(
        !markdown.trim().is_empty() && !markdown.contains('\0'),
        "没有可导入的可见文本。"
    );
    ensure!(markdown.len() as u64 <= MAX_TEXT, "单条会话超过 16 MiB。");
    let record = Record {
        id: digest(markdown),
        title: name,
        source: source.to_string(),
        bytes: markdown.len() as u64,
    };
    let path = record_path(root, &record.id)?;
    let duplicate = || -> Result<bool> {
        ensure!(
            read(root, &record.id)? == markdown,
            "已有同名文件，未覆盖。"
        );
        Ok(false)
    };
    if path.try_exists()? {
        return duplicate();
    }
    // Keep the index header and the body together. Readers never see a half-written copy.
    let mut temporary = NamedTempFile::new_in(root)?;
    serde_json::to_writer(&mut temporary, &record)?;
    temporary.write_all(b"\n")?;
    temporary.write_all(markdown.as_bytes())?;
    temporary.as_file().sync_all()?;
    match temporary.persist_noclobber(path) {
        Ok(_) => Ok(true),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => duplicate(),
        Err(error) => Err(error.error.into()),
    }
}

fn import_file(root: &Path, path: &Path, count: &mut impl FnMut(Result<bool>)) -> Result<()> {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let limit = match extension.as_str() {
        "md" | "markdown" => MAX_TEXT,
        "json" => MAX_JSON,
        _ => bail!("仅支持 ChatGPT JSON 和 Markdown 文件。"),
    };
    let file = checked_file(path)?;
    let mut text = String::new();
    let too_large = "JSON 上限为 128 MiB，单条会话或 Markdown 上限为 16 MiB。";
    ensure!(file.metadata()?.len() <= limit, too_large);
    file.take(limit + 1)
        .read_to_string(&mut text)
        .context("需要 UTF-8 文本。")?;
    ensure!(text.len() as u64 <= limit, too_large);
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);

    if extension != "json" {
        let name = text
            .lines()
            .find_map(|line| line.trim_start().strip_prefix("# "))
            .or_else(|| path.file_stem()?.to_str())
            .unwrap_or_default();
        count(save(root, title(name), "Markdown", text));
        return Ok(());
    }

    // Borrow array elements so a large export needs a parsed mapping for only one chat at a time.
    let conversations: Vec<&RawValue> = if text.trim_start().starts_with('[') {
        serde_json::from_str(text)
    } else {
        serde_json::from_str(text).map(|single| vec![single])
    }
    .map_err(|_| anyhow!("JSON 格式无效或不完整。"))?;
    ensure!(!conversations.is_empty(), "没有可导入的会话。");
    for conversation in conversations {
        count(transcript(conversation).and_then(|(name, body)| save(root, name, "ChatGPT", &body)));
    }
    Ok(())
}

pub(crate) fn import(root: &Path, paths: &[PathBuf]) -> Result<ImportReport> {
    let mut directory = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        directory.mode(0o700);
    }
    directory.recursive(true).create(root)?;
    check_directory(root)?;
    let mut report = ImportReport::default();
    let mut failure = None;
    let mut count = |outcome| match outcome {
        Ok(true) => report.added += 1,
        Ok(false) => report.duplicates += 1,
        Err(error) => {
            report.skipped += 1;
            failure = Some(error);
        }
    };
    for path in paths {
        if let Err(error) = import_file(root, path, &mut count) {
            count(Err(error));
        }
    }
    if report.added + report.duplicates == 0
        && let Some(error) = failure
    {
        return Err(error);
    }
    Ok(report)
}

fn open_record(root: &Path, id: &str) -> Result<(Record, BufReader<File>)> {
    let file = checked_file(&record_path(root, id)?)?;
    let size = file.metadata()?.len();
    let mut reader = BufReader::new(file);
    let mut header = String::new();
    reader.by_ref().take(MAX_HEADER).read_line(&mut header)?;
    let record: Record =
        serde_json::from_str(&header).map_err(|_| anyhow!("导入副本的索引已损坏。"))?;
    ensure!(
        header.ends_with('\n')
            && record.id == id
            && record.bytes <= MAX_TEXT
            && record.bytes + header.len() as u64 == size,
        "导入副本不完整。"
    );
    Ok((record, reader))
}

pub(crate) fn list(root: &Path) -> Result<Vec<Record>> {
    if !root.try_exists()? {
        return Ok(Vec::new());
    }
    check_directory(root)?;
    let mut records = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "chat")
            && let Some(id) = path.file_stem().and_then(|stem| stem.to_str())
        {
            match open_record(root, id) {
                Ok((record, _)) => records.push(record),
                Err(_) => log::warn!("Skipped a damaged or unreadable local conversation record"),
            }
        }
    }
    records.sort_by_cached_key(|record| record.title.to_lowercase());
    Ok(records)
}

pub(crate) fn read(root: &Path, id: &str) -> Result<String> {
    check_directory(root)?;
    let (record, reader) = open_record(root, id)?;
    let mut body = String::new();
    reader.take(record.bytes + 1).read_to_string(&mut body)?;
    ensure!(digest(&body) == id, "导入副本内容校验失败。");
    Ok(body)
}

pub(crate) fn remove(root: &Path, id: &str) -> Result<()> {
    check_directory(root)?;
    open_record(root, id)?;
    fs::remove_file(record_path(root, id)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    fn conversation() -> Value {
        json!({
            "title": "旅行笔记",
            "current_node": "answer",
            "mapping": {
                "root": {"parent": null, "message": null},
                "system": {"parent": "root", "message": {
                    "author": {"role": "system"}, "content":{"parts":["系统指令"]}
                }},
                "user": {"parent": "system", "message": {
                    "author": {"role": "user"},
                    "content": {"content_type": "multimodal_text", "parts": [
                        "第一句", {"content_type":"image_asset_pointer","text":"图片"},
                        {"type":"text","text":"第二句"}
                    ]}
                }},
                "old": {"parent":"user", "message": {
                    "author":{"role":"assistant"}, "content":{"parts":["旧分支"]}
                }},
                "hidden": {"parent":"user", "message": {
                    "author":{"role":"assistant"}, "content":{"parts":["隐藏"]},
                    "metadata":{"is_visually_hidden_from_conversation":true}
                }},
                "tool": {"parent":"hidden", "message": {
                    "author":{"role":"tool"}, "content":{"parts":["工具输出"]}
                }},
                "answer": {"parent":"tool", "message": {
                    "author":{"role":"assistant"}, "content":{"parts":["答复 **一**"]}
                }}
            }
        })
    }

    #[test]
    fn imports_only_the_active_visible_text() -> Result<()> {
        let folder = tempdir()?;
        let root = folder.path().join("library");
        let input = folder.path().join("chat.json");
        fs::write(&input, conversation().to_string())?;
        assert!(list(&root)?.is_empty());
        assert_eq!(import(&root, &[input])?.added, 1);
        let record = list(&root)?.pop().context("missing import")?;
        assert_eq!((&*record.title, &*record.source), ("旅行笔记", "ChatGPT"));
        let text = read(&root, &record.id)?;
        assert_eq!(text, "## 用户\n\n第一句\n第二句\n\n## 助手\n\n答复 **一**");
        assert_eq!(text.len() as u64, record.bytes);
        Ok(())
    }

    #[test]
    fn isolates_invalid_chats_and_invalid_input_files() -> Result<()> {
        let folder = tempdir()?;
        let root = folder.path().join("library");
        let input = folder.path().join("conversations.json");
        let mut broken = conversation();
        broken["current_node"] = json!("missing");
        let mut cyclic = conversation();
        cyclic["mapping"]["root"]["parent"] = json!("answer");
        let mut duplicate = conversation();
        duplicate["title"] = json!("另一个标题");
        let conversations = json!([cyclic, conversation(), broken, duplicate, {}]);
        fs::write(&input, conversations.to_string())?;
        let report = import(&root, &[folder.path().join("bad.zip"), input])?;
        assert_eq!((report.added, report.duplicates, report.skipped), (1, 1, 4));
        assert_eq!(list(&root)?.len(), 1);
        Ok(())
    }

    #[test]
    fn markdown_round_trip_and_removal_preserve_originals() -> Result<()> {
        let folder = tempdir()?;
        let root = folder.path().join("library");
        let first = folder.path().join("test.MD");
        let other = folder.path().join("other.markdown");
        let markdown = "# ../../假的文件名\n\n内容  \n";
        fs::write(&first, markdown)?;
        fs::write(&other, markdown)?;
        let report = import(&root, &[first.clone(), other.clone()])?;
        assert_eq!((report.added, report.duplicates), (1, 1));
        let record = list(&root)?.pop().context("missing Markdown")?;
        assert_eq!(record.source, "Markdown");
        assert_eq!(record.title, "../../假的文件名");
        assert_eq!(read(&root, &record.id)?, markdown);
        assert!(read(&root, "../test.MD").is_err());
        assert!(remove(&root, "../test.MD").is_err());
        remove(&root, &record.id)?;
        assert!(list(&root)?.is_empty());
        assert_eq!(fs::read_to_string(first)?, markdown);
        assert_eq!(fs::read_to_string(other)?, markdown);
        Ok(())
    }

    #[test]
    fn errors_do_not_include_text_and_oversized_files_are_rejected() -> Result<()> {
        let folder = tempdir()?;
        let root = folder.path().join("library");
        let path = folder.path().join("data.json");
        fs::write(
            &path,
            r#"{"title":"private detail","mapping":{"secret":"broken""#,
        )?;
        let error = import(&root, std::slice::from_ref(&path))
            .err()
            .context("accepted bad JSON")?;
        assert!(!format!("{error:#}").contains("private detail"));
        File::create(&path)?.set_len(MAX_JSON + 1)?;
        assert!(import(&root, &[path]).is_err());
        let text = folder.path().join("data.md");
        File::create(&text)?.set_len(MAX_TEXT + 1)?;
        assert!(import(&root, &[text]).is_err());
        assert!(list(&root)?.is_empty());
        Ok(())
    }

    #[test]
    fn concurrent_imports_publish_one_copy_and_check_its_contents() -> Result<()> {
        let folder = tempdir()?;
        let root = folder.path().join("library");
        let input = folder.path().join("test.md");
        fs::write(&input, "first")?;
        let run = || import(&root, std::slice::from_ref(&input));
        let (first, second) = std::thread::scope(|scope| -> Result<_> {
            let background = scope.spawn(run);
            let foreground = run()?;
            Ok((
                foreground,
                background.join().map_err(|_| anyhow!("import failed"))??,
            ))
        })?;
        assert_eq!(first.added + second.added, 1);
        assert_eq!(first.duplicates + second.duplicates, 1);
        let id = digest("first");
        let path = record_path(&root, &id)?;
        let altered = fs::read_to_string(&path)?.replace("first", "other");
        fs::write(path, altered)?;
        assert!(read(&root, &id).is_err());
        assert!(run().is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn private_files_without_symlink_following_or_overwrites() -> Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let folder = tempdir()?;
        let root = folder.path().join("library");
        let original = folder.path().join("real.md");
        fs::write(&original, "private text")?;
        let paths = std::slice::from_ref(&original);
        import(&root, paths)?;
        let id = digest("private text");
        let record = record_path(&root, &id)?;
        assert_eq!(root.metadata()?.permissions().mode() & 0o777, 0o700);
        assert_eq!(record.metadata()?.permissions().mode() & 0o777, 0o600);
        fs::write(&record, "unrelated")?;
        assert!(import(&root, paths).is_err());
        assert_eq!(fs::read_to_string(&record)?, "unrelated");
        fs::remove_file(&record)?;
        symlink(&original, &record)?;
        assert!(read(&root, &id).is_err());
        assert!(remove(&root, &id).is_err());
        assert!(import(&root, paths).is_err());
        assert_eq!(fs::read_to_string(original)?, "private text");
        Ok(())
    }
}
