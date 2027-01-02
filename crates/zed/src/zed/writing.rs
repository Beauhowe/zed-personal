use std::{path::PathBuf, process::Stdio};

use agent_ui::{AgentPanel, ExternalSourcePrompt};
use anyhow::{Context as _, Result, ensure};
use editor::{Editor, EditorEvent, SelectionEffects};
use futures::AsyncWriteExt;
use gpui::{
    App, ClipboardItem, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    Render, Subscription, WeakEntity, Window, prelude::*,
};
use language::Point;
use project::trusted_worktrees::TrustedWorktrees;
use serde::Deserialize;
use serde_json::json;
use settings::Settings;
use ui::{ButtonStyle, prelude::*};
use util::ResultExt;
use workspace::{ItemHandle, ModalView, SplitDirection, Workspace};

use super::browser;

gpui::actions!(workbench, [OpenWriting, CompileLatex]);

#[derive(Clone, PartialEq)]
struct Source {
    editor: WeakEntity<Editor>,
    root: PathBuf,
    file: PathBuf,
}

impl Source {
    fn from_item(workspace: &Workspace, item: &dyn ItemHandle, cx: &App) -> Option<Self> {
        let project = workspace.project().read(cx);
        let path = item.project_path(cx)?;
        let file = project.absolute_path(&path, cx)?;
        if !file.extension()?.eq_ignore_ascii_case("tex")
            || !project.is_local()
            || project.is_shared()
            || TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx)
        {
            return None;
        }
        let editor = item.downcast::<Editor>()?;
        let tree = project.visible_worktrees(cx).find(|tree| {
            tree.read(cx).id() == path.worktree_id && !tree.read(cx).is_single_file()
        })?;
        Some(Self {
            editor: editor.downgrade(),
            root: tree.read(cx).abs_path().to_path_buf(),
            file,
        })
    }

    fn current(&self, workspace: &Workspace, cx: &App) -> Option<Entity<Editor>> {
        let editor = self.editor.upgrade()?;
        workspace.pane_for_item_id(editor.entity_id())?;
        (Self::from_item(workspace, &editor, cx)?.eq(self)).then_some(editor)
    }
}

#[derive(Deserialize, Clone)]
struct Diagnostic {
    path: PathBuf,
    line: u32,
    message: String,
}

#[derive(Deserialize)]
struct Reference {
    key: String,
    title: String,
}

impl Reference {
    fn matches(&self, query: &str) -> bool {
        query.is_empty()
            || self.key.to_lowercase().contains(query)
            || self.title.to_lowercase().contains(query)
    }
}

#[derive(Default, Deserialize)]
struct Report {
    ok: bool,
    message: String,
    engine: String,
    log: String,
    pdf: String,
    diagnostics: Vec<Diagnostic>,
    references: Vec<Reference>,
    text: String,
}

async fn run(request: serde_json::Value) -> Result<Report> {
    let mut child = smol::process::Command::new("/usr/bin/python3")
        .args(["-I", "-B", "-c", include_str!("latex.py")])
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("无法启动系统 Python 3")?;
    let mut input = child.stdin.take().context("无法打开写作工具输入")?;
    input.write_all(&serde_json::to_vec(&request)?).await?;
    drop(input);
    let output = child.output().await?;
    ensure!(
        output.status.success(),
        "写作工具异常退出 ({})",
        output.status
    );
    serde_json::from_slice(&output.stdout).context("无法读取写作工具的结果")
}

#[derive(Default)]
struct Desk {
    source: Option<Source>,
    engine: &'static str,
    report: Report,
    references: Vec<Reference>,
    reference_status: String,
    watch: Option<Subscription>,
    busy: bool,
    pending: bool,
}

fn notice(workspace: &mut Workspace, text: &str, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        workspace::Toast::new(
            workspace::notifications::NotificationId::unique::<Desk>(),
            text.to_owned(),
        ),
        cx,
    );
}

fn preview(
    workspace: &mut Workspace,
    source: &Source,
    pdf: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(editor) = source.current(workspace, cx) else {
        return;
    };
    let Some(pane) = workspace.pane_for_item_id(editor.entity_id()) else {
        return;
    };
    if workspace.is_pane_maximized() {
        workspace.toggle_editor_zoom(&workspace::ToggleEditorZoom, window, cx);
    }
    let partner = workspace
        .center_pane_group()
        .panes()
        .into_iter()
        .find(|other| **other != pane)
        .cloned()
        .unwrap_or_else(|| workspace.split_pane(pane.clone(), SplitDirection::Right, window, cx));
    browser::activate_or_open(
        workspace,
        browser::Target::Preview(pdf.into()),
        Some(partner),
        window,
        cx,
    );
    workspace.activate_item(&editor, true, true, window, cx);
}

impl Desk {
    fn scan(&mut self, source: Source, cx: &mut Context<Self>) {
        self.reference_status = "正在读取项目内的 .bib 文件…".into();
        cx.spawn(async move |desk, cx| {
            let request = json!({"op":"references","root":source.root});
            let result = cx.background_spawn(run(request)).await;
            desk.update(cx, |desk, cx| {
                if desk.source.as_ref() != Some(&source) {
                    return;
                }
                match result {
                    Ok(report) => {
                        desk.reference_status = report.message;
                        desk.references = report.references;
                    }
                    Err(error) => desk.reference_status = error.to_string(),
                }
                cx.notify();
            })
            .log_err();
        })
        .detach();
    }

    fn watch_saves(
        &mut self,
        owner: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.watch.take().is_none()
            && let Some(editor) = self
                .source
                .as_ref()
                .and_then(|source| source.editor.upgrade())
        {
            self.watch =
                Some(
                    cx.subscribe_in(&editor, window, move |desk, _, event, window, cx| {
                        if matches!(event, EditorEvent::Saved)
                            && let Some(owner) = owner.upgrade()
                        {
                            desk.compile(&owner, true, window, cx);
                        }
                    }),
                );
        } else {
            self.pending = false;
        }
        cx.notify();
    }

    fn compile(
        &mut self,
        owner: &Entity<Workspace>,
        automatic: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(source) = self.source.clone() else {
            return;
        };
        let Some(editor) = source.current(owner.read(cx), cx) else {
            self.watch = None;
            return;
        };
        if self.busy {
            self.pending = true;
            return;
        }
        if editor.is_dirty(cx) {
            owner.update(cx, |workspace, cx| {
                notice(workspace, "请先用 Ctrl+S 保存当前 .tex 文件。", cx)
            });
            return;
        }
        self.busy = true;
        cx.notify();
        let request = json!({
            "op":"compile", "source":source.file, "root":source.root, "engine":self.engine,
            "output":paths::data_dir().join("latex-previews"),
        });
        let owner = owner.downgrade();
        cx.spawn_in(window, async move |desk, cx| {
            let report = cx
                .background_spawn(run(request))
                .await
                .unwrap_or_else(|error| Report {
                    message: error.to_string(),
                    ..Report::default()
                });
            let Some(owner) = owner.upgrade() else { return };
            desk.update_in(cx, |desk, window, cx| {
                if desk.source.as_ref() != Some(&source) {
                    return;
                }
                desk.busy = false;
                cx.notify();
                if std::mem::take(&mut desk.pending) {
                    desk.compile(&owner, automatic, window, cx);
                    return;
                }
                desk.report = report;
                owner.update(cx, |workspace, cx| {
                    let Some(editor) = source.current(workspace, cx) else {
                        return;
                    };
                    let active = workspace
                        .active_item(cx)
                        .is_some_and(|item| item.item_id() == editor.entity_id());
                    let modal = workspace.active_modal::<Writing>(cx).is_some();
                    if !desk.report.ok {
                        if !modal {
                            notice(
                                workspace,
                                &format!("{}  Ctrl+Alt+Shift+D 查看详情", desk.report.message),
                                cx,
                            );
                        }
                    } else if (!automatic && modal)
                        || (active && editor.focus_handle(cx).contains_focused(window, cx))
                    {
                        if modal {
                            workspace.hide_modal(window, cx);
                        }
                        preview(workspace, &source, &desk.report.pdf, window, cx);
                    } else {
                        browser::refresh_preview(workspace, &desk.report.pdf, cx);
                    }
                });
            })
            .log_err();
        })
        .detach();
    }
}

pub(super) fn install(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let desk = cx.new(|_| Desk::default());
    workspace.register_action({
        let desk = desk.clone();
        move |workspace, _: &OpenWriting, window, cx| start(workspace, &desk, false, window, cx)
    });
    workspace.register_action(move |workspace, _: &CompileLatex, window, cx| {
        start(workspace, &desk, true, window, cx);
    });
}

fn start(
    workspace: &mut Workspace,
    desk: &Entity<Desk>,
    compile: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let source = workspace
        .active_item(cx)
        .and_then(|item| Source::from_item(workspace, item.as_ref(), cx))
        .or_else(|| {
            let mut sources = workspace
                .items(cx)
                .filter_map(|item| Source::from_item(workspace, item.as_ref(), cx));
            let source = sources.next()?;
            sources.next().is_none().then_some(source)
        });
    let Some(source) = source else {
        notice(
            workspace,
            "请在已信任且未共享的本地项目中切换到 .tex 文件。",
            cx,
        );
        return;
    };
    if desk.read(cx).busy && desk.read(cx).source.as_ref() != Some(&source) {
        notice(workspace, "请等待上一份文稿编译结束。", cx);
        return;
    }
    desk.update(cx, |desk, cx| {
        if desk.source.as_ref() != Some(&source) {
            *desk = Desk {
                source: Some(source.clone()),
                engine: "auto",
                ..Desk::default()
            };
        }
        if !compile {
            desk.scan(source, cx);
        }
    });
    let owner = cx.weak_entity();
    if compile {
        let desk = desk.clone();
        window.defer(cx, move |window, cx| {
            if let Some(owner) = owner.upgrade() {
                desk.update(cx, |desk, cx| desk.compile(&owner, false, window, cx));
            }
        });
    } else {
        workspace.toggle_modal(window, cx, |window, cx| {
            let filter = cx.new(|cx| {
                let mut editor = Editor::single_line(window, cx);
                editor.set_placeholder_text("搜索 BibTeX 引用键或标题…", window, cx);
                editor
            });
            cx.subscribe(&filter, |_, _, event, cx| {
                if matches!(event, EditorEvent::Edited { .. }) {
                    cx.notify();
                }
            })
            .detach();
            cx.observe(desk, |_, _, cx| cx.notify()).detach();
            Writing {
                owner,
                desk: desk.clone(),
                filter,
                feedback: String::new(),
            }
        });
    }
}

struct Writing {
    owner: WeakEntity<Workspace>,
    desk: Entity<Desk>,
    filter: Entity<Editor>,
    feedback: String,
}

impl EventEmitter<DismissEvent> for Writing {}
impl ModalView for Writing {}
impl Focusable for Writing {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Writing {
    fn editor(&self, cx: &App) -> Option<Entity<Editor>> {
        self.desk
            .read(cx)
            .source
            .as_ref()?
            .current(self.owner.upgrade()?.read(cx), cx)
    }

    fn cite(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor(cx) else {
            return;
        };
        let inserted = editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            if editor.selections.count() != 1
                || !editor.selections.newest::<Point>(&snapshot).is_empty()
                || editor.read_only(cx)
            {
                return false;
            }
            editor.insert(&format!("\\cite{{{key}}}"), window, cx);
            true
        });
        if inserted {
            cx.emit(DismissEvent);
            window.defer(cx, move |window, cx| {
                window.focus(&editor.focus_handle(cx), cx)
            });
        } else {
            self.feedback = "请在可编辑的正文里放置一个光标，取消选区后再插入引用。".into();
            cx.notify();
        }
    }

    fn polish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.editor(cx) else {
            return;
        };
        let text = editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            let range = editor.selections.newest::<Point>(&snapshot).range();
            snapshot
                .buffer_snapshot()
                .text_for_range(range)
                .flat_map(str::chars)
                .take(12001)
                .collect::<String>()
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(run(json!({"op":"polish","text":text})))
                .await;
            view.update_in(cx, |view, window, cx| {
                let draft = || -> Result<()> {
                    let report = result?;
                    ensure!(report.ok, "{}", report.message);
                    let prompt = ExternalSourcePrompt::new(&report.text)
                        .context("请先选中需要润色的文字。")?;
                    let owner = view.owner.upgrade().context("工作区已关闭")?;
                    view.editor(cx).context("源文件已关闭或项目状态已改变")?;
                    let panel = owner
                        .read(cx)
                        .panel::<AgentPanel>(cx)
                        .context("请先启用 Agent 面板。")?;
                    panel.update(cx, |panel, cx| {
                        panel.new_selection_draft(prompt, window, cx)
                    })?;
                    cx.emit(DismissEvent);
                    window.defer(cx, move |window, cx| {
                        owner.update(cx, |workspace, cx| {
                            workspace.focus_panel::<AgentPanel>(window, cx);
                        });
                    });
                    Ok(())
                };
                if let Err(error) = draft() {
                    view.feedback = error.to_string();
                    cx.notify();
                }
            })
            .log_err();
        })
        .detach();
    }

    fn jump(&mut self, diagnostic: &Diagnostic, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        let Some(source) = self.desk.read(cx).source.as_ref() else {
            return;
        };
        if !diagnostic.path.starts_with(&source.root) || self.editor(cx).is_none() {
            return;
        }
        let Some(path) = owner
            .read(cx)
            .project()
            .read(cx)
            .find_project_path(&diagnostic.path, cx)
        else {
            self.feedback = "错误所在文件已移出项目。".into();
            cx.notify();
            return;
        };
        let pane = owner
            .read(cx)
            .pane_for_item_id(source.editor.entity_id())
            .map(|pane| pane.downgrade());
        let row = diagnostic.line.saturating_sub(1);
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            owner.update(cx, |workspace, cx| {
                let open = workspace.open_path(path, pane, true, window, cx);
                cx.spawn_in(window, async move |owner, cx| {
                    let item = open.await;
                    owner
                        .update_in(cx, |workspace, window, cx| {
                            if let Some(editor) =
                                item.log_err().and_then(|item| item.downcast::<Editor>())
                            {
                                editor.update(cx, |editor, cx| {
                                    let last =
                                        editor.buffer().read(cx).snapshot(cx).max_point().row;
                                    let point = Point::new(row.min(last), 0);
                                    editor.change_selections(
                                        SelectionEffects::default(),
                                        window,
                                        cx,
                                        |selections| {
                                            selections.select_ranges([point..point]);
                                        },
                                    );
                                });
                            } else {
                                notice(workspace, "无法打开错误所在文件。", cx);
                            }
                        })
                        .log_err();
                })
                .detach();
            });
        });
    }
}

fn next_engine(engine: &str) -> &'static str {
    match engine {
        "auto" => "xelatex",
        "xelatex" => "lualatex",
        "lualatex" => "pdflatex",
        "pdflatex" => "tectonic",
        _ => "auto",
    }
}

impl Render for Writing {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let desk = self.desk.read(cx);
        let title = desk
            .source
            .as_ref()
            .map(|source| {
                source
                    .file
                    .strip_prefix(&source.root)
                    .unwrap_or(&source.file)
                    .display()
                    .to_string()
            })
            .unwrap_or_default();
        let query = self.filter.read(cx).text(cx).trim().to_lowercase();
        let report = &desk.report;
        let status = if desk.busy {
            "正在后台编译…".into()
        } else if report.message.is_empty() {
            "Ctrl+Alt+Shift+T 编译已保存的文稿，成功后在右侧预览。".into()
        } else if report.engine.is_empty() {
            report.message.clone()
        } else {
            format!("{} · {}", report.engine, report.message)
        };
        let error = !desk.busy && !report.ok && !report.message.is_empty();
        v_flex()
            .key_context("Writing")
            .elevation_3(cx)
            .w(rems(40.))
            .max_w_full()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .child(
                h_flex()
                    .p_3()
                    .gap_2()
                    .child(Icon::new(IconName::Pencil))
                    .child(Label::new("LaTeX 写作"))
                    .child(
                        div()
                            .flex_1()
                            .overflow_hidden()
                            .child(Label::new(title).color(Color::Muted).truncate()),
                    )
                    .child(
                        Button::new("close", "关闭")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(
                v_flex()
                    .px_3()
                    .pb_3()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(
                                Button::new(
                                    "compile",
                                    if desk.busy {
                                        "编译中…"
                                    } else {
                                        "编译并预览"
                                    },
                                )
                                .disabled(desk.busy)
                                .style(ButtonStyle::Filled)
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.feedback.clear();
                                        if let Some(owner) = this.owner.upgrade() {
                                            this.desk.update(cx, |desk, cx| {
                                                desk.compile(&owner, false, window, cx)
                                            });
                                        }
                                    },
                                )),
                            )
                            .child(
                                Button::new(
                                    "engine",
                                    format!(
                                        "引擎 · {}",
                                        if desk.engine == "auto" {
                                            "自动"
                                        } else {
                                            desk.engine
                                        }
                                    ),
                                )
                                .disabled(desk.busy)
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.desk.update(cx, |desk, cx| {
                                            desk.engine = next_engine(desk.engine);
                                            cx.notify();
                                        });
                                    },
                                )),
                            )
                            .child(
                                Button::new(
                                    "automatic",
                                    if desk.watch.is_some() {
                                        "保存时编译 ✓"
                                    } else {
                                        "保存时编译"
                                    },
                                )
                                .toggle_state(desk.watch.is_some())
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.desk.update(cx, |desk, cx| {
                                            desk.watch_saves(this.owner.clone(), window, cx)
                                        });
                                    },
                                )),
                            )
                            .when(
                                !project::DisableAiSettings::get_global(cx).disable_ai,
                                |row| {
                                    row.child(Button::new("draft", "AI 润色草稿").on_click(
                                        cx.listener(|this, _, window, cx| this.polish(window, cx)),
                                    ))
                                },
                            ),
                    )
                    .child(
                        Label::new(status)
                            .color(if error { Color::Error } else { Color::Muted })
                            .size(LabelSize::Small)
                            .truncate(),
                    )
                    .when(!self.feedback.is_empty(), |view| {
                        view.child(
                            Label::new(self.feedback.clone())
                                .size(LabelSize::Small)
                                .color(Color::Warning),
                        )
                    })
                    .when(!report.log.is_empty() || !report.pdf.is_empty(), |view| {
                        view.child(
                            h_flex()
                                .gap_2()
                                .when(!report.log.is_empty(), |row| {
                                    row.child(Button::new("log", "复制编译日志").on_click(
                                        cx.listener(|this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(
                                                this.desk.read(cx).report.log.clone(),
                                            ));
                                            this.feedback = "已复制编译日志。".into();
                                            cx.notify();
                                        }),
                                    ))
                                })
                                .when(!report.pdf.is_empty(), |row| {
                                    row.child(Button::new("preview", "打开预览").on_click(
                                        cx.listener(|this, _, window, cx| {
                                            let desk = this.desk.read(cx);
                                            if let Some(owner) = this.owner.upgrade()
                                                && let Some(source) = desk.source.clone()
                                            {
                                                let pdf = desk.report.pdf.clone();
                                                cx.emit(DismissEvent);
                                                window.defer(cx, move |window, cx| {
                                                    owner.update(cx, |workspace, cx| {
                                                        preview(
                                                            workspace, &source, &pdf, window, cx,
                                                        )
                                                    })
                                                });
                                            }
                                        }),
                                    ))
                                    .child(
                                        Button::new("path", "复制 PDF 路径").on_click(cx.listener(
                                            |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(
                                                    this.desk.read(cx).report.pdf.clone(),
                                                ));
                                                this.feedback = "已复制 PDF 路径。".into();
                                                cx.notify();
                                            },
                                        )),
                                    )
                                }),
                        )
                    })
                    .children(report.diagnostics.iter().take(3).enumerate().map(
                        |(index, diagnostic)| {
                            let diagnostic = diagnostic.clone();
                            let message = diagnostic.message.clone();
                            let filename = diagnostic
                                .path
                                .file_name()
                                .unwrap_or_default()
                                .to_string_lossy();
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new(
                                        ("diagnostic", index),
                                        format!("{filename}:{}", diagnostic.line),
                                    )
                                    .on_click(cx.listener(
                                        move |this, _, window, cx| {
                                            this.jump(&diagnostic, window, cx)
                                        },
                                    )),
                                )
                                .child(
                                    div().flex_1().overflow_hidden().child(
                                        Label::new(message).truncate().size(LabelSize::Small),
                                    ),
                                )
                        },
                    )),
            )
            .child(
                v_flex()
                    .p_3()
                    .gap_2()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        Label::new(desk.reference_status.clone())
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        div()
                            .bg(cx.theme().colors().editor_background)
                            .rounded_md()
                            .p_2()
                            .child(self.filter.clone()),
                    )
                    .child(
                        v_flex()
                            .id("citations")
                            .max_h(rems(13.))
                            .overflow_y_scroll()
                            .children(
                                desk.references
                                    .iter()
                                    .filter(|entry| entry.matches(&query))
                                    .take(50)
                                    .enumerate()
                                    .map(|(index, entry)| {
                                        let key = entry.key.clone();
                                        h_flex()
                                            .gap_2()
                                            .py_1()
                                            .child(
                                                div().flex_1().overflow_hidden().child(
                                                    Label::new(format!(
                                                        "{}   {}",
                                                        entry.key, entry.title
                                                    ))
                                                    .truncate(),
                                                ),
                                            )
                                            .child(
                                                Button::new(("cite", index), "插入引用").on_click(
                                                    cx.listener(move |this, _, window, cx| {
                                                        this.cite(&key, window, cx)
                                                    }),
                                                ),
                                            )
                                    }),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engines_cycle_back_to_auto() {
        let mut engine = "auto";
        for value in ["xelatex", "lualatex", "pdflatex", "tectonic", "auto"] {
            engine = next_engine(engine);
            assert_eq!(engine, value);
        }
    }

    #[test]
    fn citation_filter_matches_titles_and_keys() {
        let entry = Reference {
            key: "Smith2026".into(),
            title: "LaTeX 排版".into(),
        };
        for query in ["", "smith", "latex", "排版"] {
            assert!(entry.matches(query));
        }
        assert!(!entry.matches("missing"));
    }
}
