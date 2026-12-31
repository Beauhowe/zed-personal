use std::{collections::BTreeSet, time::Duration};

use super::*;
use backup::{Mark, Marks};
use regex::{Regex, RegexBuilder};
use ui::{ContextMenu, HighlightedLabel, PopoverMenu};

impl Entry {
    fn mark_key(&self) -> Option<String> {
        match self {
            Self::File(file) => Some(format!("file:{}", file.id)),
            Self::Backup(record) => Some(format!("backup:{}", record.id)),
            Self::Thread(_) => None,
        }
    }

    pub(super) fn read_copy(&self, files: &Path, backups: &Path) -> Result<(String, String)> {
        match self {
            Self::File(file) => Ok((
                file.title.clone(),
                conversation_files::read(files, &file.id)?,
            )),
            Self::Backup(record) => {
                let snapshot = backup::read(backups, &record.id)?;
                ensure!(
                    snapshot.project == record.project && snapshot.session_id == record.session_id,
                    "备份已变化，请重新加载"
                );
                let text = memory::transcript(&snapshot);
                Ok((snapshot.title, text))
            }
            Self::Thread(_) => anyhow::bail!("请选择本地副本"),
        }
    }
}

fn literal(input: &str) -> Result<Option<Regex>> {
    let input = input.trim();
    if input.is_empty() {
        return Ok(None);
    }
    ensure!(input.chars().count() <= 512, "搜索词最多 512 个字符。");
    let query = RegexBuilder::new(&regex::escape(input))
        .case_insensitive(true)
        .build()
        .context("无法搜索，请缩短搜索词。")?;
    Ok(Some(query))
}

pub(super) fn locate(query: &Regex, text: &mut String) -> Option<Range<usize>> {
    // Buffer::set_text normalizes line endings. Its selection uses UTF-8 byte offsets.
    text::LineEnding::normalize(text);
    query.find(text).map(|hit| hit.range())
}

struct Preview {
    line: String,
    highlight: Range<usize>,
}

fn preview(query: &Regex, text: &str) -> Option<Preview> {
    let hit = query.find(text)?;
    let before = text[..hit.start()]
        .rsplit(['\r', '\n'])
        .next()
        .unwrap_or_default();
    let after = text[hit.end()..]
        .split(['\r', '\n'])
        .next()
        .unwrap_or_default();
    let start = before
        .char_indices()
        .rev()
        .nth(13)
        .map_or(0, |(offset, _)| offset);
    let mut line = String::new();
    if start > 0 {
        line.push('…');
    }
    let inline = |c: char| if c.is_control() { ' ' } else { c };
    line.extend(before[start..].chars().map(inline));
    let start = line.len();
    line.extend(hit.as_str().chars().take(72).map(inline));
    let highlight = start..line.len();
    if hit.as_str().chars().count() <= 72 {
        line.extend(after.chars().take(70).map(inline));
    } else {
        line.push('…');
    }
    Some(Preview { line, highlight })
}

#[derive(Default)]
struct Results {
    entries: Vec<Entry>,
    previews: Vec<Option<Preview>>,
    query: Option<Regex>,
    marks: Option<Marks>,
    warnings: Vec<String>,
}

async fn scan(input: &str, files: &Path, backups: &Path) -> Result<Results> {
    let mut results = Results {
        query: literal(input)?,
        ..Results::default()
    };
    match backup::load_marks(backups) {
        Ok(marks) => results.marks = Some(marks),
        Err(error) => results.warnings.push(format!("收藏和分类不可用。{error}")),
    }
    let mut copies = Vec::new();
    match backup::list(backups) {
        Ok(records) => copies.extend(records.into_iter().map(Entry::Backup)),
        Err(_) => results.warnings.push("无法读取备份目录。".into()),
    }
    match conversation_files::list(files) {
        Ok(records) => copies.extend(records.into_iter().map(Entry::File)),
        Err(_) => results.warnings.push("无法读取本地文件库。".into()),
    }
    let mut unreadable = 0;
    let metadata = input.trim().to_lowercase();
    for entry in copies {
        let mut excerpt = None;
        if let Some(query) = &results.query {
            // Dropping pending_scan can stop an obsolete search between documents.
            futures_lite::future::yield_now().await;
            let Ok((_, text)) = entry.read_copy(files, backups) else {
                unreadable += 1;
                continue;
            };
            excerpt = preview(query, &text);
            if excerpt.is_none() && !entry.matches(&metadata) {
                continue;
            }
        }
        results.entries.push(entry);
        results.previews.push(excerpt);
    }
    if unreadable > 0 {
        results
            .warnings
            .push(format!("已跳过 {unreadable} 份无法读取的正文。"));
    }
    Ok(results)
}

struct CategoryEdit {
    key: String,
    title: String,
    editor: Entity<Editor>,
}

#[derive(Default)]
pub(super) struct FullText {
    pub(super) query: Option<Regex>,
    previews: Vec<Option<Preview>>,
    marks: Option<Marks>,
    favorite_only: bool,
    category: Option<String>,
    editing: Option<CategoryEdit>,
}

impl FullText {
    pub(super) fn category_editor(&self) -> Option<&Entity<Editor>> {
        self.editing.as_ref().map(|edit| &edit.editor)
    }

    pub(super) fn empty_hint(&self) -> &'static str {
        if self.favorite_only || self.category.is_some() {
            "当前筛选下没有匹配的对话，试试重置筛选"
        } else if self.query.is_some() {
            "没有匹配的本地对话"
        } else {
            "请先导入本地文件，或在开启自动备份后打开 Codex 会话"
        }
    }

    fn mark(&self, key: &str) -> Mark {
        self.marks
            .as_ref()
            .and_then(|marks| marks.get(key))
            .cloned()
            .unwrap_or_default()
    }

    fn accepts(&self, entry: &Entry) -> bool {
        if !self.favorite_only && self.category.is_none() {
            return true;
        }
        let Some(key) = entry.mark_key() else {
            return false;
        };
        let mark = self.mark(&key);
        (!self.favorite_only || mark.favorite)
            && self
                .category
                .as_ref()
                .is_none_or(|category| *category == mark.category)
    }
}

impl ConversationCenter {
    pub(super) fn search_local(&mut self, cx: &mut Context<Self>) {
        self.pending_scan = None;
        self.entries.clear();
        self.filtered.clear();
        self.full_text.previews.clear();
        self.full_text.query = None;
        self.full_text.editing = None;
        cx.notify();
        if let Err(error) = self.local_workspace(cx) {
            self.status = error.to_string().into();
            return;
        }
        let input = self.search.read(cx).text(cx);
        self.status = "正在搜索本机副本…".into();
        let timer = cx.background_executor().timer(Duration::from_millis(180));
        let task = cx.background_spawn(async move {
            ensure!(
                paths::data_dir().ends_with("zed-personal"),
                "请通过 zed-personal 启动个人版"
            );
            if !input.trim().is_empty() {
                timer.await;
            }
            scan(&input, &library(), &backup::root()).await
        });
        self.pending_scan = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.pending_scan = None;
                match result.and_then(|result| this.local_workspace(cx).map(|_| result)) {
                    Ok(results) => {
                        this.entries = results.entries;
                        this.full_text.query = results.query;
                        this.full_text.previews = results.previews;
                        this.full_text.marks = results.marks;
                        if this.full_text.marks.is_none() {
                            this.full_text.favorite_only = false;
                            this.full_text.category = None;
                        }
                        this.status = if results.warnings.is_empty() {
                            "仅搜索自动备份与已导入的本地文件。查看时选中首个正文匹配。".into()
                        } else {
                            results.warnings.join(" ").into()
                        };
                    }
                    Err(error) => this.status = error.to_string().into(),
                }
                this.filter_marks(cx);
            })
            .log_err();
        }));
    }

    fn filter_marks(&mut self, cx: &mut Context<Self>) {
        let filtered: Vec<_> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| self.full_text.accepts(entry).then_some(index))
            .collect();
        if self.filtered != filtered {
            self.filtered = filtered;
            self.scroll = UniformListScrollHandle::new();
        }
        cx.notify();
    }

    fn edit_category(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.entries.get(index) else {
            return;
        };
        let Some(key) = entry.mark_key() else { return };
        let category = self.full_text.mark(&key).category;
        let editor = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text("输入分类名，留空可清除", window, cx);
            editor.set_text(category, window, cx);
            editor
        });
        window.focus(&editor.read(cx).focus_handle(cx), cx);
        self.full_text.editing = Some(CategoryEdit {
            key,
            title: entry.title(),
            editor,
        });
        cx.notify();
    }

    pub(super) fn close_category(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.busy {
            self.full_text.editing = None;
            window.focus(&self.search.read(cx).focus_handle(cx), cx);
            cx.notify();
        }
    }

    fn save_category(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(edit) = &self.full_text.editing {
            let mut next = self.full_text.mark(&edit.key);
            next.category = edit.editor.read(cx).text(cx);
            self.write_mark(edit.key.clone(), next, window, cx);
        }
    }

    fn write_mark(&mut self, key: String, next: Mark, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.full_text.marks.is_none() {
            return;
        }
        if let Err(error) = self.local_workspace(cx) {
            self.status = error.to_string().into();
            cx.notify();
            return;
        }
        let expected = self.full_text.mark(&key);
        self.busy = true;
        cx.notify();
        let task = cx.background_spawn(async move {
            backup::save_mark(&backup::root(), &library(), &key, &expected, &next)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(marks) => {
                        this.full_text.marks = Some(marks);
                        this.status = "收藏和分类已保存到本机。".into();
                        this.close_category(window, cx);
                        this.filter_marks(cx);
                    }
                    Err(error) => {
                        this.status = error.to_string().into();
                        cx.notify();
                    }
                }
            })
        })
        .detach_and_log_err(cx);
    }

    fn category_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let category_label = |name: &str| match name {
            "未分类" | "全部分类" => format!("分类「{name}」"),
            _ => name.to_owned(),
        };
        let selected = self.full_text.category.clone();
        let label = match selected.as_deref() {
            None => "全部分类".to_string(),
            Some("") => "未分类".to_string(),
            Some(name) => util::truncate_and_trailoff(&category_label(name), 12),
        };
        let this = cx.weak_entity();
        PopoverMenu::new("category-filter")
            .trigger(
                Button::new("choose-category", label)
                    .end_icon(Icon::new(IconName::ChevronDown).size(IconSize::XSmall))
                    .disabled(self.busy || self.full_text.marks.is_none()),
            )
            .menu(move |window, cx| {
                let categories = this
                    .read_with(cx, |this, _| {
                        this.full_text
                            .marks
                            .iter()
                            .flat_map(|marks| marks.values())
                            .filter(|mark| !mark.category.is_empty())
                            .map(|mark| mark.category.clone())
                            .collect::<BTreeSet<_>>()
                    })
                    .log_err()?;
                Some(ContextMenu::build(window, cx, |mut menu, _, _| {
                    let options = [
                        (None, "全部分类".to_owned()),
                        (Some(String::new()), "未分类".to_owned()),
                    ]
                    .into_iter()
                    .chain(
                        categories
                            .into_iter()
                            .map(|name| (Some(name.clone()), category_label(&name))),
                    );
                    for (value, label) in options {
                        let this = this.clone();
                        menu = menu.toggleable_entry(
                            label,
                            value == selected,
                            IconPosition::End,
                            None,
                            move |_, cx| {
                                this.update(cx, |this, cx| {
                                    this.full_text.category = value.clone();
                                    this.filter_marks(cx);
                                })
                                .log_err();
                            },
                        );
                    }
                    menu
                }))
            })
    }

    pub(super) fn search_toolbar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        if let Some(edit) = &self.full_text.editing {
            return v_flex()
                .px_3()
                .py_2()
                .gap_1()
                .on_action(
                    cx.listener(|this, _: &menu::Confirm, window, cx| {
                        this.save_category(window, cx)
                    }),
                )
                .child(Label::new(format!("设置分类 · {}", edit.title)).truncate())
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .p_1p5()
                                .rounded_md()
                                .border_1()
                                .border_color(cx.theme().colors().border_focused)
                                .bg(cx.theme().colors().editor_background)
                                .child(edit.editor.clone()),
                        )
                        .child(
                            Label::new("最多 24 字")
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                        .child(
                            Button::new("save-category", "保存")
                                .style(ButtonStyle::Filled)
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.save_category(window, cx)
                                })),
                        )
                        .child(
                            Button::new("cancel-category", "取消")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.close_category(window, cx)
                                })),
                        ),
                )
                .into_any_element();
        }
        let favorite = self.full_text.favorite_only;
        h_flex()
            .px_3()
            .pb_2()
            .gap_2()
            .flex_wrap()
            .child(
                Button::new("only-favorites", "仅收藏")
                    .start_icon(
                        Icon::new(if favorite {
                            IconName::StarFilled
                        } else {
                            IconName::Star
                        })
                        .size(IconSize::Small),
                    )
                    .when(favorite, |button| {
                        button.style(ButtonStyle::Tinted(ui::TintColor::Accent))
                    })
                    .toggle_state(favorite)
                    .disabled(self.busy || self.full_text.marks.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.full_text.favorite_only = !this.full_text.favorite_only;
                        this.filter_marks(cx);
                    })),
            )
            .child(self.category_menu(cx))
            .when(favorite || self.full_text.category.is_some(), |row| {
                row.child(
                    Button::new("reset-marks", "重置筛选")
                        .color(Color::Muted)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.full_text.favorite_only = false;
                            this.full_text.category = None;
                            this.filter_marks(cx);
                        })),
                )
            })
            .child(div().flex_1())
            .child(
                Button::new("refresh-local", "刷新")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.search_local(cx))),
            )
            .into_any_element()
    }

    pub(super) fn search_row(
        &self,
        index: usize,
        entry: &Entry,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let key = entry.mark_key()?;
        let mark = self.full_text.mark(&key);
        let favorite = mark.favorite;
        let disabled = self.busy || self.full_text.editing.is_some();
        let locked = disabled || self.full_text.marks.is_none();
        let preview = self.full_text.previews.get(index)?.as_ref();
        let details = match entry {
            Entry::Backup(_) => format!("Codex   ·   {}", entry.detail()),
            _ => entry.detail(),
        };
        let metadata = h_flex()
            .gap_2()
            .min_w_0()
            .overflow_hidden()
            .when(!mark.category.is_empty(), |row| {
                row.child(
                    Label::new(util::truncate_and_trailoff(&mark.category, 10))
                        .size(LabelSize::Small)
                        .color(Color::Accent),
                )
            })
            .child(
                Label::new(details)
                    .size(LabelSize::Small)
                    .color(Color::Muted)
                    .truncate_middle(),
            );
        let content = v_flex()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .child(
                Label::new(entry.title())
                    .weight(gpui::FontWeight::MEDIUM)
                    .truncate(),
            )
            .when_some(preview, |view, preview| {
                view.child(
                    HighlightedLabel::from_ranges(
                        preview.line.clone(),
                        vec![preview.highlight.clone()],
                    )
                    .size(LabelSize::Small)
                    .truncate(),
                )
            })
            .child(metadata);
        Some(
            h_flex()
                .id(("local-result", index))
                .w_full()
                .h(rems(if self.full_text.query.is_some() {
                    5.0
                } else {
                    3.65
                }))
                .px_3()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().colors().border_variant)
                .hover(|style| style.bg(cx.theme().colors().element_hover))
                .child(
                    IconButton::new(
                        ("favorite", index),
                        if favorite {
                            IconName::StarFilled
                        } else {
                            IconName::Star
                        },
                    )
                    .icon_color(if favorite {
                        Color::Accent
                    } else {
                        Color::Muted
                    })
                    .tooltip(Tooltip::text(if favorite {
                        "取消收藏"
                    } else {
                        "收藏"
                    }))
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let mut next = this.full_text.mark(&key);
                        next.favorite = !next.favorite;
                        this.write_mark(key.clone(), next, window, cx);
                    })),
                )
                .child(content)
                .child(
                    Button::new(("category", index), "分类")
                        .disabled(locked)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.edit_category(index, window, cx)
                        })),
                )
                .child(
                    Button::new(("draft", index), "接续到 Codex")
                        .style(ButtonStyle::Outlined)
                        .disabled(disabled)
                        .tooltip(Tooltip::text(
                            "按完整对话生成草稿，超过 32,000 字符时保留首尾。不会自动发送。",
                        ))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_copy(index, true, window, cx)
                        })),
                )
                .child(
                    Button::new(("view", index), "查看")
                        .style(ButtonStyle::Filled)
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_copy(index, false, window, cx)
                        })),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backup::{Message, Role, Snapshot};
    use futures_lite::future::block_on;
    use std::fs;

    #[test]
    fn preview_and_selection_preserve_utf8_and_normalize_line_endings() -> Result<()> {
        let query = literal("  测试[Ä].*  ")?.context("缺少搜索词")?;
        let mut text = format!(
            "İ🙂\r\n{}\r\n前文测试[ä].*结果\n测试[Ä].*",
            "内容".repeat(100)
        );
        let hit = preview(&query, &text).context("缺少摘录")?;
        assert_eq!(hit.line, "前文测试[ä].*结果");
        let clipped = preview(&query, &format!("{}测试[ä].*结果", "很长的前文".repeat(20)))
            .context("缺少摘录")?;
        assert!(clipped.line.starts_with('…'));
        assert!(!hit.line.contains(['\r', '\n']));
        assert_eq!(hit.line.get(hit.highlight), Some("测试[ä].*"));
        assert!(preview(&query, "测试Ä123").is_none());
        let range = locate(&query, &mut text).context("缺少选区")?;
        assert!(!text.contains('\r'));
        assert_eq!(text.get(range), Some("测试[ä].*"));
        assert!(literal("  ")?.is_none());
        assert!(literal(&"字".repeat(513)).is_err());
        let long = "长".repeat(512);
        let pattern = literal(&long)?.context("缺少搜索词")?;
        let hit = preview(&pattern, &long).context("缺少长摘录")?;
        assert!(hit.line.chars().count() <= 73);
        Ok(())
    }

    fn seed(folder: &Path) -> Result<(PathBuf, PathBuf)> {
        let files = folder.join("files");
        let backups = folder.join("backups");
        let path = folder.join("import.md");
        fs::write(
            &path,
            format!("# 笔记\n\n{}\n共同关键词", "很长的正文".repeat(9000)),
        )?;
        assert_eq!(conversation_files::import(&files, &[path])?.added, 1);
        backup::save(
            &backups,
            &Snapshot {
                project: vec![folder.join("robotics")],
                session_id: "Session-987".into(),
                title: "方法".into(),
                messages: vec![
                    Message {
                        role: Role::User,
                        text: "场景设计".into(),
                    },
                    Message {
                        role: Role::Assistant,
                        text: "共同关键词。共同关键词。".into(),
                    },
                ],
            },
        )?;
        Ok((files, backups))
    }

    #[test]
    fn search_includes_both_sources_beyond_draft_limit_and_each_copy_once() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (files, backups) = seed(temp.path())?;
        let find = |input| block_on(scan(input, &files, &backups));
        let all = find("")?;
        assert_eq!(all.entries.len(), 2);
        assert!(all.previews.iter().all(Option::is_none));
        let found = find("共同关键词")?;
        assert_eq!(found.entries.len(), 2);
        assert!(found.previews.iter().all(Option::is_some));
        for query in [
            "ROBOTICS",
            "session-987",
            "方法",
            "场景设计",
            "笔记",
            "markdown",
        ] {
            assert_eq!(find(query)?.entries.len(), 1, "{query}");
        }
        assert!(find("没有的关键词")?.entries.is_empty());
        assert!(backup::load_marks(&backups)?.is_empty());
        Ok(())
    }

    #[test]
    fn only_favorites_intersects_category_and_unclassified() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (files, backups) = seed(temp.path())?;
        let results = block_on(scan("", &files, &backups))?;
        let key = results
            .entries
            .first()
            .and_then(Entry::mark_key)
            .context("缺少标识")?;
        let marks = backup::save_mark(
            &backups,
            &files,
            &key,
            &Mark::default(),
            &Mark {
                favorite: true,
                category: "论文".into(),
            },
        )?;
        let mut state = FullText {
            marks: Some(marks),
            favorite_only: true,
            ..FullText::default()
        };
        let visible = |state: &FullText| {
            results
                .entries
                .iter()
                .filter(|entry| state.accepts(entry))
                .count()
        };
        assert_eq!(visible(&state), 1);
        state.category = Some("论文".into());
        assert_eq!(visible(&state), 1);
        state.category = Some(String::new());
        assert_eq!(visible(&state), 0);
        state.favorite_only = false;
        assert_eq!(visible(&state), 1);
        state.category = None;
        assert_eq!(visible(&state), 2);
        Ok(())
    }

    #[test]
    fn damaged_body_or_marks_do_not_hide_healthy_results_or_expose_text() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (files, backups) = seed(temp.path())?;
        let record = conversation_files::list(&files)?
            .pop()
            .context("缺少记录")?;
        let file = files.join(format!("{}.chat", record.id));
        let mut data = fs::read(&file)?;
        *data.last_mut().context("空正文")? = b'!';
        fs::write(file, data)?;
        let marks = backups.join("marks.json");
        fs::write(&marks, "private")?;
        let results = block_on(scan("共同关键词", &files, &backups))?;
        assert_eq!(results.entries.len(), 1);
        assert!(matches!(results.entries.first(), Some(Entry::Backup(_))));
        assert!(results.marks.is_none());
        assert_eq!(results.warnings.len(), 2);
        assert!(
            results
                .warnings
                .iter()
                .all(|message| !message.contains("private") && !message.contains("关键词"))
        );
        assert_eq!(fs::read_to_string(marks)?, "private");
        Ok(())
    }
}
