use super::*;
use crate::conversation_backup::{Role, Snapshot};
use gpui::ScrollHandle;
use language::language_settings::SoftWrap;

const RECENT_SESSIONS: usize = 5;

pub(super) fn transcript(snapshot: &Snapshot) -> String {
    let mut text = format!("# {}\n\n", snapshot.title);
    for message in &snapshot.messages {
        let role = match message.role {
            Role::User => "用户",
            Role::Assistant => "助手",
        };
        text.push_str(&format!("## {role}\n\n"));
        text.push_str(&message.text);
        text.push_str("\n\n");
    }
    text
}

struct Digest {
    project: Vec<PathBuf>,
    notes: String,
    recent: Vec<Excerpt>,
    unreadable: usize,
}

struct Excerpt {
    title: String,
    date: String,
    content: String,
}

fn snippet(text: &str, limit: usize) -> String {
    let line = util::truncate(text.trim(), limit + 1)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    util::truncate_and_trailoff(&line, limit)
}

fn pending_line(line: &str) -> bool {
    let line = line.trim_start_matches([' ', '-', '*', '+', '\t', '#']);
    line.starts_with("[ ]")
        || line.starts_with("待办")
        || line.starts_with("下一步")
        || line.starts_with("TODO:")
        || line.starts_with("TODO：")
}

fn excerpt(snapshot: &Snapshot) -> String {
    let messages = &snapshot.messages;
    let user = |message: &&backup::Message| message.role == Role::User;
    let first = messages.iter().find(user);
    let last = messages
        .iter()
        .rposition(|message| message.role == Role::User);
    let answer = messages
        .iter()
        .enumerate()
        .rev()
        .find(|(_, message)| message.role == Role::Assistant);
    let mut lines = Vec::new();
    if let Some(first) = first {
        lines.push(format!("最初请求 · {}", snippet(&first.text, 220)));
    }
    if let Some(last) = last.and_then(|i| messages.get(i))
        && first.is_some_and(|first| first.text != last.text)
    {
        lines.push(format!("最近请求 · {}", snippet(&last.text, 260)));
    }
    if let Some((index, reply)) = answer {
        let label = if last.is_some_and(|last| last > index) {
            "上轮回复"
        } else {
            "最近回复"
        };
        lines.push(format!("{label} · {}", snippet(&reply.text, 480)));
        for item in reply.text.lines().filter(|line| pending_line(line)).take(3) {
            lines.push(format!("待核对 · {}", snippet(item, 200)));
        }
    }
    lines.join("\n\n")
}

impl Digest {
    fn load(root: &Path, project: Vec<PathBuf>) -> Result<Self> {
        let notes = backup::load_notes(root, &project)?;
        let mut recent = Vec::new();
        let mut unreadable = 0;
        // A multi-root workspace is a different project, even if it shares a folder.
        for record in backup::list(root)?
            .into_iter()
            .filter(|record| record.project == project)
            .take(RECENT_SESSIONS)
        {
            match backup::read(root, &record.id) {
                Ok(snapshot) if snapshot.project == project => recent.push(Excerpt {
                    date: record
                        .updated_at
                        .with_timezone(&chrono::Local)
                        .format("%m-%d %H:%M")
                        .to_string(),
                    title: snippet(&record.title, 96),
                    content: excerpt(&snapshot),
                }),
                _ => unreadable += 1,
            }
        }
        Ok(Self {
            project,
            notes,
            recent,
            unreadable,
        })
    }

    fn label(&self) -> String {
        self.project
            .iter()
            .map(|path| {
                path.file_name()
                    .unwrap_or(path.as_os_str())
                    .to_string_lossy()
            })
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn markdown(&self) -> String {
        let mut output = format!("# 项目记忆 · {}\n", self.label());
        if !self.notes.trim().is_empty() {
            output.push_str("\n## 项目备注\n\n");
            output.push_str(&self.notes);
            output.push('\n');
        }
        if !self.recent.is_empty() {
            output.push_str("\n## 最近会话摘录（仅供参考，请核对当前状态）\n");
            for item in &self.recent {
                output.push_str(&format!(
                    "\n### {} · {}\n\n{}\n",
                    item.date, item.title, item.content
                ));
            }
        }
        output
    }
}

pub(super) struct ProjectMemory {
    pub(super) editor: Entity<Editor>,
    digest: Digest,
    scroll: ScrollHandle,
}

impl ProjectMemory {
    fn dirty(&self, cx: &App) -> bool {
        self.notes(cx) != self.digest.notes
    }

    fn notes(&self, cx: &App) -> String {
        let mut text = self.editor.read(cx).text(cx);
        if text.trim().is_empty() {
            text.clear();
        }
        text
    }
}

impl ConversationCenter {
    pub(super) fn can_leave_memory(&mut self, cx: &mut Context<Self>) -> bool {
        if self.memory.as_ref().is_some_and(|memory| memory.dirty(cx)) {
            self.status = "请先保存或还原项目备注。".into();
            cx.notify();
            return false;
        }
        true
    }

    pub(super) fn load_memory(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let project = match self.current_project(cx) {
            Ok(project) => project,
            Err(error) => {
                self.status = error.to_string().into();
                return;
            }
        };
        self.status = "正在读取本项目的备份和备注…".into();
        let task = cx.background_spawn(async move {
            ensure!(
                paths::data_dir().ends_with("zed-personal"),
                "请通过 zed-personal 启动个人版"
            );
            Digest::load(&backup::root(), project)
        });
        self.pending_scan = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                this.pending_scan = None;
                match result {
                    Ok(digest) => {
                        let editor = cx.new(|cx| {
                            let mut editor = Editor::auto_height(3, 5, window, cx);
                            editor.set_soft_wrap_mode(SoftWrap::EditorWidth, cx);
                            editor.set_show_gutter(false, cx);
                            editor.set_placeholder_text(
                                "写下项目背景、已确认的决定和下一步…",
                                window,
                                cx,
                            );
                            editor.set_text(digest.notes.clone(), window, cx);
                            editor
                        });
                        cx.subscribe(&editor, |this, _, event, cx| {
                            if matches!(event, EditorEvent::BufferEdited) {
                                this.status = if this.memory.as_ref().is_some_and(|m| m.dirty(cx)) {
                                    "备注尚未保存。".into()
                                } else {
                                    "项目备注仅保存在本机。".into()
                                };
                                cx.notify();
                            }
                        })
                        .detach();
                        this.status = if digest.unreadable > 0 {
                            format!("{} 份备份读取失败，已跳过。", digest.unreadable).into()
                        } else {
                            "仅在本机整理，接续前请核对摘录。".into()
                        };
                        window.focus(&editor.read(cx).focus_handle(cx), cx);
                        this.memory = Some(ProjectMemory {
                            editor,
                            digest,
                            scroll: ScrollHandle::new(),
                        });
                    }
                    Err(error) => this.status = error.to_string().into(),
                }
                cx.notify();
            })
            .log_err();
        }));
    }

    fn save_memory(&mut self, cx: &mut Context<Self>) {
        let Some(memory) = self.memory.as_ref() else {
            return;
        };
        if self.busy || !memory.dirty(cx) {
            return;
        }
        let project = memory.digest.project.clone();
        if self.current_project(cx).ok().as_ref() != Some(&project) {
            self.status = "项目已切换，请核对工作区。".into();
            cx.notify();
            return;
        }
        let previous = memory.digest.notes.clone();
        let notes = memory.notes(cx);
        self.busy = true;
        self.status = "正在保存项目备注…".into();
        cx.notify();
        let task = cx.background_spawn(async move {
            backup::save_notes(&backup::root(), &project, &previous, &notes)?;
            anyhow::Ok(notes)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                if let Some(memory) = this.memory.as_mut() {
                    this.status = match result {
                        Ok(saved) => {
                            memory.digest.notes = saved;
                            if memory.dirty(cx) {
                                "仍有新的改动未保存。".into()
                            } else {
                                "项目备注已保存到本机。".into()
                            }
                        }
                        Err(error) => error.to_string().into(),
                    };
                }
                cx.notify();
            })
        })
        .detach_and_log_err(cx);
    }

    fn open_memory(&mut self, draft: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(memory) = &self.memory else { return };
        if self.busy || memory.dirty(cx) {
            return;
        }
        let title = format!("项目记忆 · {}", memory.digest.label());
        let markdown = memory.digest.markdown();
        let project = memory.digest.project.clone();
        self.open_document(
            move || Ok((title, markdown)),
            Some(project),
            draft,
            window,
            cx,
        );
    }

    pub(super) fn render_memory(
        &self,
        height: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let Some(memory) = self.memory.as_ref() else {
            return v_flex()
                .h(height)
                .items_center()
                .justify_center()
                .child(Label::new(self.status.clone()).color(Color::Muted))
                .into_any_element();
        };
        let dirty = memory.dirty(cx);
        let digest = &memory.digest;
        let disabled =
            self.busy || dirty || (digest.notes.trim().is_empty() && digest.recent.is_empty());
        let path = digest
            .project
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" · ");
        v_flex()
            .px_3()
            .pt_2()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(Icon::new(IconName::FolderOpen).color(Color::Accent))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(Label::new(path).truncate_middle()),
                    ),
            )
            .child(
                h_flex()
                    .gap_1()
                    .child(Label::new("项目备注").weight(gpui::FontWeight::SEMIBOLD))
                    .child(div().flex_1())
                    .when(dirty, |row| {
                        row.child(
                            Button::new("revert-notes", "还原")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    if let Some(memory) = this.memory.as_ref() {
                                        memory.editor.update(cx, |editor, cx| {
                                            editor.set_text(memory.digest.notes.clone(), window, cx)
                                        });
                                    }
                                })),
                        )
                    })
                    .child(
                        Button::new("save-notes", "保存备注")
                            .style(ButtonStyle::Filled)
                            .disabled(!dirty || self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.save_memory(cx))),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().colors().border)
                    .bg(cx.theme().colors().editor_background)
                    .child(memory.editor.clone()),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new("最近会话摘录").weight(gpui::FontWeight::SEMIBOLD))
                    .child(
                        Label::new(format!(
                            "{} 条 · 最多显示最近 {RECENT_SESSIONS} 条",
                            digest.recent.len()
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    ),
            )
            .child(
                div()
                    .h(height * 0.55)
                    .w_full()
                    .child(
                        div()
                            .id("memory-activity")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&memory.scroll)
                            .when(digest.recent.is_empty(), |view| {
                                view.child(
                                    Label::new(
                                        "本项目暂无备份。可以先写下备注，或打开一条 Codex 会话。",
                                    )
                                    .color(Color::Muted),
                                )
                            })
                            .children(digest.recent.iter().map(|item| {
                                v_flex()
                                    .pb_3()
                                    .pr_3()
                                    .gap_1()
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                Label::new(item.date.clone())
                                                    .size(LabelSize::Small)
                                                    .color(Color::Muted),
                                            )
                                            .child(
                                                div().min_w_0().flex_1().child(
                                                    Label::new(item.title.clone())
                                                        .color(Color::Accent)
                                                        .truncate(),
                                                ),
                                            ),
                                    )
                                    .child(div().text_sm().child(item.content.clone()))
                            })),
                    )
                    .vertical_scrollbar_for(&memory.scroll, window, cx),
            )
            .child(
                h_flex()
                    .gap_2()
                    .py_2()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        div().flex_1().min_w_0().child(
                            Label::new(self.status.clone())
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        ),
                    )
                    .child(
                        Button::new("preview-memory", "查看 Markdown")
                            .style(ButtonStyle::Outlined)
                            .disabled(disabled)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_memory(false, window, cx)
                            })),
                    )
                    .child(
                        Button::new("continue-memory", "接续到 Codex")
                            .style(ButtonStyle::Filled)
                            .disabled(disabled)
                            .tooltip(Tooltip::text(
                                "创建一条待审核的新草稿，使用项目备注和最近的会话摘录。",
                            ))
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_memory(true, window, cx)
                            })),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation_backup::Message;

    fn message(role: Role, text: &str) -> Message {
        Message {
            role,
            text: text.to_owned(),
        }
    }

    fn fixture(path: &Path, title: &str) -> Snapshot {
        Snapshot {
            project: vec![path.to_owned()],
            session_id: title.to_owned(),
            title: title.to_owned(),
            messages: vec![
                message(Role::User, "整理调查记录"),
                message(Role::Assistant, "上次的回答"),
                message(Role::User, "新样本呢？"),
                message(
                    Role::Assistant,
                    "已整理\n- [x] 已完成\n- [ ] 复查\n下一步 补图",
                ),
            ],
        }
    }

    #[test]
    fn summary_keeps_original_roles_and_does_not_mark_completed_items_as_pending() {
        let mut snapshot = fixture(Path::new("/survey"), "样本");
        let recent = excerpt(&snapshot);
        assert!(recent.contains("最初请求 · 整理调查记录"));
        assert!(recent.contains("最近请求 · 新样本呢？"));
        assert!(recent.contains("最近回复 · 已整理"));
        assert!(!recent.contains("上次的回答"));
        assert!(recent.contains("待核对 · - [ ] 复查"));
        assert!(!recent.contains("待核对 · - [x]"));
        assert!(transcript(&snapshot).contains("## 助手\n\n上次的回答"));
        snapshot.messages.push(message(Role::User, "还在等回复"));
        assert!(excerpt(&snapshot).contains("上轮回复"));
    }

    #[test]
    fn memory_is_scoped_to_the_exact_workspace_and_works_while_paused() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("library");
        let path = directory.path().join("survey");
        let other = directory.path().join("other");
        let project = vec![path.clone()];
        let mut multi = fixture(&path, "shared root");
        multi.project.push(other.clone());
        for snapshot in [
            multi,
            fixture(&other, "elsewhere"),
            fixture(&path, "fieldwork"),
        ] {
            backup::save(&root, &snapshot)?;
        }
        backup::set_enabled(&root, false)?;
        backup::save_notes(&root, &project, "", "确认目标")?;
        let digest = Digest::load(&root, project)?;
        let text = digest.markdown();
        assert_eq!(digest.recent.len(), 1);
        assert!(text.contains("确认目标") && text.contains("fieldwork"));
        assert!(!text.contains("elsewhere") && !text.contains("shared root"));
        assert!(
            !Digest::load(&root, vec![other])?
                .markdown()
                .contains("确认目标")
        );
        Ok(())
    }

    #[test]
    fn memory_is_bounded_without_truncating_the_full_transcript() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let root = directory.path().join("library");
        let path = directory.path().join("survey");
        let long = format!("{}end", "📝".repeat(1_000));
        for index in 0..RECENT_SESSIONS + 2 {
            let mut snapshot = fixture(&path, &format!("project {index}"));
            snapshot.messages.push(message(Role::Assistant, &long));
            backup::save(&root, &snapshot)?;
        }
        let digest = Digest::load(&root, vec![path])?;
        assert_eq!(digest.recent.len(), RECENT_SESSIONS);
        assert!(!digest.markdown().contains(&long));
        let record = backup::list(&root)?.pop().context("missing backup")?;
        assert!(transcript(&backup::read(&root, &record.id)?).contains(&long));
        Ok(())
    }
}
