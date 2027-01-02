mod artifacts;
mod center;
mod chart;
mod detection;
mod experiments;
mod logs;
mod metrics;
mod process;
mod resources;
mod tensorboard;
mod view;

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use acp_thread::{
    AcpThread, AcpThreadEvent, AgentThreadEntry, ThreadStatus, ToolCall, ToolCallStatus,
};
use agent_client_protocol::v2::schema as acp;
use gpui::{
    App, ClipboardItem, Context, Entity, FocusHandle, Task, UniformListScrollHandle, WeakEntity,
    Window, prelude::*,
};
use project::{Project, trusted_worktrees::TrustedWorktrees};
use serde_json::Value;
use workspace::Workspace;

gpui::actions!(training_monitor, [Toggle, CopyLog, OpenExperiments]);

const HISTORY_LIMIT: usize = 8;
const SAMPLE_INTERVAL: Duration = Duration::from_millis(1200);

pub fn install(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let owner = cx.weak_entity();
    let project = workspace.project().clone();
    let panel = cx.new(|cx| TrainingMonitor::new(owner, project, window, cx));
    workspace.add_panel(panel, window, cx);
    workspace.register_action(|workspace, _: &OpenExperiments, window, cx| {
        if let Some(panel) = workspace.panel::<TrainingMonitor>(cx) {
            workspace.toggle_modal(window, cx, |_, cx| center::Center::new(panel, cx));
        }
    });
    workspace.register_action(|workspace, _: &Toggle, window, cx| {
        if workspace
            .panel::<TrainingMonitor>(cx)
            .is_some_and(|panel| panel.read(cx).visible)
        {
            workspace.close_panel::<TrainingMonitor>(window, cx);
        } else {
            workspace.reveal_panel::<TrainingMonitor>(window, cx);
        }
    });
    workspace.register_action(|workspace, _: &CopyLog, _, cx| {
        if let Some(panel) = workspace.panel::<TrainingMonitor>(cx) {
            panel.update(cx, |panel, cx| panel.copy(cx));
        }
    });
}

fn command_label(input: &Value) -> Option<String> {
    let command = input
        .get("command")
        .or_else(|| input.get("cmd"))
        .unwrap_or(input);
    match command {
        Value::String(command) => detection::detect_command(command),
        Value::Array(args) if args.len() <= 1024 => {
            let argv = args
                .iter()
                .map(|arg| arg.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()?;
            detection::detect_argv(&argv)
        }
        _ => None,
    }
}

fn start_label(call: &ToolCall) -> Option<String> {
    if call.status() != ToolCallStatus::InProgress
        || !(call.kind() == &acp::ToolKind::Execute
            || matches!(
                call.tool_name.as_deref(),
                Some("terminal" | "Bash" | "exec_command" | "shell")
            ))
    {
        return None;
    }
    command_label(call.raw_input.as_ref()?)
}

pub(super) fn observe(
    workspace: &WeakEntity<Workspace>,
    thread: &Entity<AcpThread>,
    event: &AcpThreadEvent,
    window: &mut Window,
    cx: &mut App,
) {
    let state = thread.read(cx);
    if state.status() != ThreadStatus::Generating || state.is_draft_thread() {
        return;
    }
    let index = match event {
        AcpThreadEvent::NewEntry => state.entries().len().saturating_sub(1),
        AcpThreadEvent::EntryUpdated(index) => *index,
        _ => return,
    };
    let Some(AgentThreadEntry::ToolCall(call)) = state.entries().get(index) else {
        return;
    };
    let Some(label) = start_label(call) else {
        return;
    };
    let source = Source::Agent {
        thread: thread.downgrade(),
        index,
        id: call.id.clone(),
    };
    let owner = workspace.clone();
    window.defer(cx, move |window, cx| {
        let Some(workspace) = owner.upgrade() else {
            return;
        };
        let Some(panel) = workspace.read(cx).panel::<TrainingMonitor>(cx) else {
            return;
        };
        panel.update(cx, |panel, cx| {
            if !panel.sync_scope(cx) || panel.runs.iter().any(|run| run.source == source) {
                return;
            }
            let mut run = Run::new(source, label);
            run.refresh_agent(cx);
            panel.insert(run, window, cx);
            panel.show_log(cx);
        });
    });
}

#[derive(PartialEq)]
enum Source {
    Agent {
        thread: WeakEntity<AcpThread>,
        index: usize,
        id: acp::ToolCallId,
    },
    Local {
        pid: u32,
        start: u64,
    },
}

#[derive(PartialEq, Clone, Copy)]
enum Status {
    Running,
    Paused,
    Completed,
    Failed,
    Stopped,
    Exited,
    Disconnected,
}

impl Status {
    fn active(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }
}

struct Run {
    source: Source,
    label: String,
    started: Instant,
    created: i64,
    event_dir: Option<PathBuf>,
    log_dir: Option<PathBuf>,
    status: Status,
    final_polls: u8,
    file: Option<String>,
    output: Arc<str>,
}

impl Run {
    fn new(source: Source, label: String) -> Self {
        Self {
            source,
            label,
            started: Instant::now(),
            created: chrono::Utc::now().timestamp_millis(),
            event_dir: None,
            log_dir: None,
            status: Status::Running,
            final_polls: 3,
            file: None,
            output: Arc::default(),
        }
    }

    // The protocol does not always supply a local PID. This is a hint for
    // choosing the visible source, never an identity for merging log text.
    fn related_source(&self, other: &Self) -> bool {
        self.label == other.label
            && self.started.max(other.started) - self.started.min(other.started)
                < Duration::from_secs(12)
            && matches!(
                (&self.source, &other.source),
                (Source::Local { .. }, Source::Agent { .. })
                    | (Source::Agent { .. }, Source::Local { .. })
            )
    }

    fn refresh_agent(&mut self, cx: &App) {
        let Source::Agent { thread, index, id } = &self.source else {
            return;
        };
        // A display terminal's last write may arrive after its exit status.
        // Retain a completed status even if the user closes the thread.
        let finished = !self.status.active();
        if finished {
            if self.final_polls == 0 {
                return;
            }
            self.final_polls -= 1;
        } else {
            self.status = Status::Disconnected;
        }
        let Some(thread) = thread.upgrade() else {
            return;
        };
        let thread = thread.read(cx);
        let Some(AgentThreadEntry::ToolCall(call)) = thread.entries().get(*index) else {
            return;
        };
        // Entry positions may be reused when editing or rewinding a conversation.
        if &call.id != id {
            return;
        }
        if !finished || self.status == Status::Disconnected {
            self.status = match call.status() {
                ToolCallStatus::Completed => Status::Completed,
                ToolCallStatus::Failed => Status::Failed,
                ToolCallStatus::Rejected | ToolCallStatus::Canceled => Status::Stopped,
                _ if thread.status() == ThreadStatus::Idle || thread.is_observation_closed() => {
                    Status::Disconnected
                }
                ToolCallStatus::InProgress => Status::Running,
                _ => Status::Paused,
            };
        }
        let text = logs::snapshot(call, cx);
        if !text.is_empty() && text != self.output.as_ref() {
            self.output = text.into();
        }
    }
}

struct TrainingMonitor {
    owner: WeakEntity<Workspace>,
    project: Entity<Project>,
    focus: FocusHandle,
    visible: bool,
    auto_open: bool,
    follow: bool,
    roots: Vec<PathBuf>,
    tracked: Vec<process::Tracked>,
    stats: resources::Snapshot,
    runs: Vec<Run>,
    selected: usize,
    manual_selection: bool,
    displayed: String,
    lines: Vec<gpui::SharedString>,
    scroll: UniformListScrollHandle,
    copied: bool,
    center: Option<WeakEntity<center::Center>>,
    catalog: experiments::Catalog,
    reload: bool,
    archive_error: Option<String>,
    _poll: Task<()>,
}

impl TrainingMonitor {
    fn new(
        owner: WeakEntity<Workspace>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let poll = cx.spawn_in(window, async move |this, cx| {
            let mut archive = experiments::Archive::default();
            loop {
                let Ok((roots, tracked, visible, cpu_time)) = this.update(cx, |panel, cx| {
                    panel.sync_scope(cx);
                    (
                        panel.roots.clone(),
                        panel.tracked.clone(),
                        panel.visible,
                        panel.stats.cpu_time,
                    )
                }) else {
                    break;
                };
                if visible || !roots.is_empty() {
                    let (roots, samples, stats) = cx
                        .background_spawn(async move {
                            let samples = if roots.is_empty() {
                                Vec::new()
                            } else {
                                process::scan(&roots, tracked)
                            };
                            let stats = visible.then(|| resources::sample(cpu_time));
                            (roots, samples, stats)
                        })
                        .await;
                    let Ok(request) = this.update_in(cx, |panel, window, cx| {
                        if let Some(stats) = stats {
                            panel.stats = stats;
                        }
                        panel.sync_scope(cx);
                        if roots != panel.roots {
                            return None;
                        }
                        panel.refresh(samples, window, cx);
                        let open = panel
                            .center
                            .as_ref()
                            .is_some_and(|center| center.upgrade().is_some());
                        if !open && panel.runs.is_empty() {
                            return None;
                        }
                        Some(experiments::Request {
                            readings: panel
                                .runs
                                .iter()
                                .map(experiments::Reading::from_run)
                                .collect(),
                            open,
                            refresh: std::mem::take(&mut panel.reload),
                        })
                    }) else {
                        break;
                    };
                    if let Some(request) = request {
                        let (roots, next, result) = cx
                            .background_spawn(async move {
                                let result = archive.update(&experiments::base(), &roots, request);
                                (roots, archive, result)
                            })
                            .await;
                        archive = next;
                        if this
                            .update(cx, |panel, cx| {
                                panel.sync_scope(cx);
                                if panel.roots != roots {
                                    return;
                                }
                                let mut changed = false;
                                let error = match result {
                                    Ok(catalog) => {
                                        if let Some(catalog) = catalog {
                                            changed = true;
                                            panel.catalog = catalog;
                                        }
                                        None
                                    }
                                    Err(error) => Some(format!("实验记录更新失败 · {error}")),
                                };
                                if changed || error != panel.archive_error {
                                    panel.archive_error = error;
                                    cx.notify();
                                }
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                } else {
                    archive = experiments::Archive::default();
                }
                cx.background_executor().timer(SAMPLE_INTERVAL).await;
            }
        });
        Self {
            owner,
            project,
            focus: cx.focus_handle(),
            visible: false,
            auto_open: true,
            follow: true,
            roots: Vec::new(),
            tracked: Vec::new(),
            stats: resources::Snapshot::default(),
            runs: Vec::new(),
            selected: 0,
            manual_selection: false,
            displayed: String::new(),
            lines: Vec::new(),
            scroll: UniformListScrollHandle::new(),
            copied: false,
            center: None,
            catalog: experiments::Catalog::default(),
            reload: false,
            archive_error: None,
            _poll: poll,
        }
    }

    fn sync_scope(&mut self, cx: &mut Context<Self>) -> bool {
        let project = self.project.read(cx);
        let mut roots = Vec::new();
        if project.is_local()
            && !project.is_shared()
            && !TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx)
        {
            roots.extend(project.visible_worktrees(cx).filter_map(|tree| {
                let tree = tree.read(cx);
                let path = tree.abs_path();
                (!tree.is_single_file() && path.parent().is_some()).then(|| path.to_path_buf())
            }));
            roots.sort();
        }
        if self.roots != roots {
            self.roots = roots;
            self.runs.clear();
            self.tracked.clear();
            self.catalog = experiments::Catalog::default();
            self.archive_error = None;
            cx.notify();
            self.selected = 0;
            self.manual_selection = false;
            self.show_log(cx);
        }
        !self.roots.is_empty()
    }

    fn refresh(
        &mut self,
        samples: Vec<process::Sample>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for run in &mut self.runs {
            run.refresh_agent(cx);
            // Missing samples (for example when /proc becomes unavailable)
            // cannot confirm that a previously observed process is still live.
            if matches!(run.source, Source::Local { .. }) && run.status.active() {
                run.status = Status::Disconnected;
            }
        }
        let mut next = Vec::new();
        for sample in samples {
            let process = sample.process;
            let source = Source::Local {
                pid: process.pid,
                start: process.start,
            };
            let previous = self
                .tracked
                .iter()
                .any(|p| p.pid == process.pid && p.start == process.start);
            if sample.running {
                next.push(process.clone());
            }
            let output = sample
                .output
                .as_deref()
                .map(logs::clean)
                .unwrap_or_default();
            if let Some(run) = self.runs.iter_mut().find(|run| run.source == source) {
                if process.event_dir.is_some() {
                    run.event_dir = process.event_dir.clone();
                }
                if let Some(dir) = process.log_dir() {
                    run.log_dir = Some(dir);
                }
                run.status = if sample.running {
                    Status::Running
                } else {
                    Status::Exited
                };
                if !output.is_empty() {
                    if run.output.as_ref() != output {
                        run.output = output.into();
                    }
                    run.file = sample.file;
                }
            } else if !previous && sample.running {
                let log_dir = process.log_dir();
                let mut run = Run::new(source, process.label);
                run.log_dir = log_dir;
                run.event_dir = process.event_dir;
                run.output = output.into();
                run.file = sample.file;
                self.insert(run, window, cx);
            }
        }
        self.tracked = next;
        self.show_log(cx);
    }

    fn insert(&mut self, run: Run, window: &mut Window, cx: &mut Context<Self>) {
        let paired = self
            .runs
            .iter()
            .filter(|prior| prior.status.active() && prior.related_source(&run))
            .count()
            == 1;
        if self.runs.len() >= HISTORY_LIMIT {
            let oldest = self
                .runs
                .iter()
                .position(|run| !run.status.active())
                .unwrap_or(0);
            self.runs.remove(oldest);
            self.selected = self
                .selected
                .saturating_sub(usize::from(oldest <= self.selected));
        }
        let select = self.runs.is_empty() || (self.follow && !paired);
        self.runs.push(run);
        if select {
            self.selected = self.runs.len() - 1;
            self.manual_selection = false;
            self.copied = false;
        }
        if !paired && self.auto_open && !self.visible {
            let owner = self.owner.clone();
            window.defer(cx, move |window, cx| {
                if let Some(workspace) = owner.upgrade() {
                    workspace.update(cx, |workspace, cx| {
                        workspace.open_panel::<TrainingMonitor>(window, cx)
                    });
                }
            });
        }
    }

    fn show_log(&mut self, cx: &mut Context<Self>) {
        // Python may open the file at launch but buffer its first write. Wait
        // for actual text and never override an explicit source selection.
        if self.follow
            && !self.manual_selection
            && let Some(selected) = self.runs.get(self.selected)
            && selected.output.is_empty()
        {
            let mut matches = self.runs.iter().enumerate().filter(|(_, other)| {
                other.status.active() && !other.output.is_empty() && selected.related_source(other)
            });
            if let Some((index, _)) = matches.next()
                && matches.next().is_none()
            {
                self.selected = index;
            }
        }
        let output = self
            .runs
            .get(self.selected)
            .map_or("", |run| run.output.as_ref());
        if self.displayed != output {
            self.displayed = output.to_owned();
            self.lines = output.lines().map(gpui::SharedString::from).collect();
            self.copied = false;
            if self.follow {
                self.scroll.scroll_to_bottom();
            }
        }
        if self.visible {
            cx.notify();
        }
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        if self.visible && self.sync_scope(cx) && !self.displayed.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.displayed.clone()));
            self.copied = true;
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn acp_v1_pending_live_and_final_output(cx: &mut gpui::TestAppContext) {
        use acp_thread::{AgentConnection, StubAgentConnection};
        use agent_client_protocol::v1::schema as v1;
        use fs::FakeFs;
        use std::{path::Path, rc::Rc};

        crate::test_support::init_test(cx);
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", serde_json::json!({"train.py": ""}))
            .await;
        let path = Path::new("/project");
        let project = Project::test(fs, [path], cx).await;
        let connection = Rc::new(StubAgentConnection::new());
        let thread = cx
            .update(|cx| {
                connection
                    .clone()
                    .new_session(project, workspace::PathList::new(&[path]), cx)
            })
            .await
            .expect("create test agent session");
        let session = thread.read_with(cx, |thread, _| thread.session_id().clone());
        let tool = v1::ToolCall::new("train", "Run command")
            .kind(v1::ToolKind::Execute)
            .raw_input(serde_json::json!({"command": "python -u train.py --key private"}))
            .status(v1::ToolCallStatus::Pending);
        cx.update(|cx| {
            connection.send_update(session.clone(), v1::SessionUpdate::ToolCall(tool), cx)
        });
        let read = |thread: &AcpThread, cx: &App| {
            let Some(AgentThreadEntry::ToolCall(call)) = thread.entries().last() else {
                panic!("missing test call")
            };
            (start_label(call), logs::snapshot(call, cx))
        };
        assert_eq!(thread.read_with(cx, read), (None, String::new()));
        for (status, text, expected) in [
            (
                v1::ToolCallStatus::InProgress,
                "epoch 1",
                Some("train.py".to_owned()),
            ),
            (v1::ToolCallStatus::Completed, "epoch 1\nepoch 2", None),
        ] {
            let fields = v1::ToolCallUpdateFields::new()
                .status(status)
                .content(vec![text.into()])
                .raw_output(serde_json::json!({"private":"do not copy"}));
            let update =
                v1::SessionUpdate::ToolCallUpdate(v1::ToolCallUpdate::new("train", fields));
            cx.update(|cx| connection.send_update(session.clone(), update, cx));
            assert_eq!(thread.read_with(cx, read), (expected, text.to_owned()));
        }
    }

    #[test]
    fn structured_commands_do_not_expose_private_arguments() {
        assert_eq!(
            command_label(&serde_json::json!({"cmd":["python","train.py","--private","abc"]}))
                .as_deref(),
            Some("train.py")
        );
        assert_eq!(
            command_label(
                &serde_json::json!({"command":"cd project && python -u train.py | tee train.log"})
            )
            .as_deref(),
            Some("train.py")
        );
        assert!(command_label(&serde_json::json!({"text":"run python train.py"})).is_none());
        assert!(command_label(&serde_json::json!({"cmd":["python",12,"train.py"]})).is_none());
    }
}
