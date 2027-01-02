use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use agent_ui::{
    Agent, AgentPanel, AgentThreadSource, ThreadId,
    thread_metadata_store::{ThreadMetadata, ThreadMetadataStore},
};
use anyhow::Result;
use db::kvp::KeyValueStore;
use gpui::{
    App, Axis, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    Render, Task, WeakEntity, Window, prelude::*,
};
use project::trusted_worktrees::TrustedWorktrees;
use serde::{Deserialize, Serialize};
use terminal_view::TerminalView;
use ui::{ButtonStyle, Tooltip, prelude::*};
use util::ResultExt;
use workspace::{
    DockStructure, HideStatusItem, ItemHandle, Member, ModalView, NewCenterTerminal, Pane,
    SplitDirection, StatusItemView, Workspace, dock::PanelSizeState,
};

use super::{ProjectPanel, TerminalPanel, browser};

gpui::actions!(
    workbench,
    [
        SwitchMode,
        OpenServers,
        Programming,
        Research,
        Training,
        Writing,
        Browsing
    ]
);

const NAMESPACE: &str = "personal_work_modes_v1";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
enum Mode {
    #[default]
    Original,
    Code,
    Research,
    Training,
    Writing,
    Web,
}

const MODES: [Mode; 5] = [
    Mode::Code,
    Mode::Research,
    Mode::Training,
    Mode::Writing,
    Mode::Web,
];

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Original => "工作模式",
            Self::Code => "编程",
            Self::Research => "科研",
            Self::Training => "训练",
            Self::Writing => "写作",
            Self::Web => "浏览",
        }
    }

    fn preset(self) -> (IconName, &'static str) {
        match self {
            Self::Original => (IconName::Split, "切换前的布局"),
            Self::Code => (IconName::Code, "文件树 · 编辑器 · AI · 终端"),
            Self::Research => (IconName::Book, "论文库 · PDF 笔记 · AI"),
            Self::Training => (IconName::Server, "训练终端 · 监控日志 · 实验曲线"),
            Self::Writing => (IconName::Pencil, "LaTeX 源码 · 同名 PDF · AI"),
            Self::Web => (IconName::Bookmark, "浏览器 · 书签 · AI"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Tab {
    File(PathBuf),
    Browser(String),
    Terminal(usize),
}

fn file_path(workspace: &Workspace, item: &dyn ItemHandle, cx: &App) -> Option<PathBuf> {
    workspace
        .project()
        .read(cx)
        .absolute_path(&item.project_path(cx)?, cx)
}

fn tab(workspace: &Workspace, pane: &Pane, item: &dyn ItemHandle, cx: &App) -> Option<Tab> {
    if let Some(path) = file_path(workspace, item, cx) {
        return Some(Tab::File(path));
    }
    if let Some(key) = browser::tab_key(item, cx) {
        return Some(Tab::Browser(key));
    }
    if item.downcast::<TerminalView>().is_some() {
        return pane
            .items_of_type::<TerminalView>()
            .position(|terminal| terminal.entity_id() == item.item_id())
            .map(Tab::Terminal);
    }
    None
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
enum Split {
    Leaf,
    Group {
        horizontal: bool,
        ratios: Vec<f32>,
        children: Vec<Split>,
    },
}

impl Split {
    fn capture(member: &Member) -> Self {
        match member {
            Member::Pane(_) => Self::Leaf,
            Member::Axis(axis) => Self::Group {
                horizontal: axis.axis == Axis::Horizontal,
                ratios: axis.flexes.lock().clone(),
                children: axis.members.iter().map(Self::capture).collect(),
            },
        }
    }

    fn fits(&self, member: &Member) -> bool {
        match (self, member) {
            (Self::Leaf, Member::Pane(_)) => true,
            (
                Self::Group {
                    horizontal,
                    ratios,
                    children,
                },
                Member::Axis(axis),
            ) => {
                *horizontal == (axis.axis == Axis::Horizontal)
                    && valid_ratios(ratios, axis.members.len())
                    && children.len() == axis.members.len()
                    && children
                        .iter()
                        .zip(&axis.members)
                        .all(|(split, child)| split.fits(child))
            }
            _ => false,
        }
    }

    fn apply(&self, member: &Member) {
        if let (
            Self::Group {
                ratios, children, ..
            },
            Member::Axis(axis),
        ) = (self, member)
        {
            axis.flexes.lock().clone_from(ratios);
            for (split, child) in children.iter().zip(&axis.members) {
                split.apply(child);
            }
        }
    }
}

fn valid_ratios(ratios: &[f32], count: usize) -> bool {
    ratios.len() == count
        && ratios.iter().all(|size| *size > 0. && size.is_finite())
        && (ratios.iter().sum::<f32>() - count as f32).abs() < 0.001
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Layout {
    docks: DockStructure,
    sizes: BTreeMap<String, PanelSizeState>,
    split: Split,
    single_pane: bool,
    tabs: Vec<Option<Tab>>,
    focused: Option<usize>,
    thread: Option<ThreadId>,
}

fn thread_metadata(workspace: &Workspace, id: ThreadId, cx: &App) -> Option<ThreadMetadata> {
    let store = ThreadMetadataStore::try_global(cx)?;
    let record = store.read(cx).entry(id)?;
    let roots = workspace.root_paths(cx);
    let paths = record.folder_paths().paths();
    (!record.archived
        && !record.is_draft()
        && record.remote_connection.is_none()
        && !paths.is_empty()
        && paths.len() == roots.len()
        && roots.iter().all(|root| record.references_folder_path(root)))
    .then(|| record.clone())
}

impl Layout {
    fn capture(workspace: &Workspace, window: &Window, cx: &App) -> Self {
        let panes = workspace.center_pane_group().panes();
        let thread = workspace
            .panel::<AgentPanel>(cx)
            .and_then(|panel| panel.read(cx).active_thread_id(cx))
            .filter(|id| thread_metadata(workspace, *id, cx).is_some());
        Self {
            docks: workspace.capture_dock_state(window, cx),
            sizes: workspace
                .all_docks()
                .into_iter()
                .filter_map(|dock| {
                    let dock = dock.read(cx);
                    Some((
                        dock.active_panel()?.persistent_name().to_owned(),
                        dock.active_panel_size()?,
                    ))
                })
                .collect(),
            split: Split::capture(&workspace.center_pane_group().root),
            single_pane: panes.len() == 1 || workspace.is_pane_maximized(),
            tabs: panes
                .iter()
                .map(|pane| {
                    let pane = pane.read(cx);
                    tab(workspace, pane, pane.active_item()?.as_ref(), cx)
                })
                .collect(),
            focused: panes
                .iter()
                .position(|pane| *pane == workspace.active_pane()),
            thread,
        }
    }

    fn restore_panels(
        &self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) {
        workspace.set_dock_structure(self.docks.clone(), window, cx);
        for dock in workspace.all_docks() {
            dock.update(cx, |dock, cx| {
                if let Some(panel) = dock.visible_panel().cloned()
                    && let Some(size) = self.sizes.get(panel.persistent_name())
                {
                    dock.set_panel_size_state(panel.as_ref(), *size, cx);
                }
            });
        }
        let root = &workspace.center_pane_group().root;
        if self.split.fits(root) {
            self.split.apply(root);
        }
        cx.notify();
    }

    fn apply(&self, workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
        self.restore_panels(workspace, window, cx);
        let panes = workspace.center_pane_group().panes();
        for (index, pane) in panes.iter().enumerate() {
            let Some(Some(target)) = self.tabs.get(index) else {
                continue;
            };
            let position = pane.read(cx).items().position(|item| {
                tab(workspace, pane.read(cx), item.as_ref(), cx).as_ref() == Some(target)
            });
            if let Some(position) = position {
                let focus = self.focused == Some(index);
                pane.update(cx, |pane, cx| {
                    pane.activate_item(position, focus, focus, window, cx)
                });
            }
        }
        cx.notify();
    }
}

#[derive(Default, Serialize, Deserialize)]
struct Book {
    current: Mode,
    layouts: BTreeMap<Mode, Layout>,
}

fn project_key(workspace: &Workspace, cx: &App) -> Option<String> {
    let project = workspace.project().read(cx);
    if !project.is_local()
        || project.is_shared()
        || TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx)
    {
        return None;
    }
    let mut roots: Vec<_> = project
        .visible_worktrees(cx)
        .filter(|tree| !tree.read(cx).is_single_file())
        .map(|tree| tree.read(cx).abs_path())
        .collect();
    roots.sort();
    if roots.is_empty() {
        return None;
    }
    serde_json::to_string(&roots).log_err()
}

fn read_book(key: &str, cx: &App) -> Result<Book> {
    let value = KeyValueStore::global(cx).scoped(NAMESPACE).read(key)?;
    Ok(match value {
        Some(json) => serde_json::from_str(&json)?,
        None => Book::default(),
    })
}

fn notice(workspace: &mut Workspace, text: &str, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        workspace::Toast::new(
            workspace::notifications::NotificationId::unique::<ModeBar>(),
            text.to_owned(),
        ),
        cx,
    );
}

fn writing(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let open = workspace
        .active_item(cx)
        .into_iter()
        .chain(workspace.items(cx).cloned())
        .find_map(|item| {
            let path = file_path(workspace, item.as_ref(), cx)?;
            (path.extension()?.eq_ignore_ascii_case("tex")).then_some((item, path))
        });
    let (pane, source) = if let Some((item, path)) = open {
        let Some(pane) = workspace.pane_for_item_id(item.item_id()) else {
            return;
        };
        workspace.activate_item(item.as_ref(), true, true, window, cx);
        (pane, path)
    } else {
        let project = workspace.project().read(cx);
        let Some((path, file)) = workspace.root_paths(cx).iter().find_map(|root| {
            let file = root.join("main.tex");
            let path = project.find_project_path(&file, cx)?;
            project
                .entry_for_path(&path, cx)?
                .is_file()
                .then_some((path, file))
        }) else {
            notice(
                workspace,
                "请打开 .tex 源文件，再选择写作模式预览同名 PDF。",
                cx,
            );
            return;
        };
        let pane = workspace.active_pane().clone();
        workspace
            .open_path(path, Some(pane.downgrade()), true, window, cx)
            .detach_and_log_err(cx);
        (pane, file)
    };
    let preview = source.with_extension("pdf");
    let project = workspace.project().read(cx);
    if !project
        .find_project_path(&preview, cx)
        .and_then(|path| project.entry_for_path(&path, cx))
        .is_some_and(|entry| entry.is_file())
    {
        notice(
            workspace,
            "按 Ctrl+Alt+Shift+D 打开写作工作台，编译并预览 PDF。",
            cx,
        );
        return;
    }
    let split_needed = workspace.panes().len() == 1;
    let partner = workspace
        .center_pane_group()
        .panes()
        .into_iter()
        .find(|other| **other != pane)
        .cloned()
        .unwrap_or_else(|| workspace.split_pane(pane.clone(), SplitDirection::Right, window, cx));
    if split_needed
        && let Member::Axis(axis) = &workspace.center_pane_group().root
        && axis.members.len() == 2
    {
        *axis.flexes.lock() = vec![0.82, 1.18];
    }
    browser::activate_or_open(
        workspace,
        browser::Target::Paper(preview),
        Some(partner),
        window,
        cx,
    );
    window.focus(&pane.focus_handle(cx), cx);
}

fn preset(mode: Mode, workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    workspace.close_all_docks(window, cx);
    match mode {
        Mode::Original => return,
        Mode::Code => {
            workspace.open_panel::<ProjectPanel>(window, cx);
            workspace.open_panel::<TerminalPanel>(window, cx);
            if let Some(editor) = workspace.recent_active_item_by_type::<editor::Editor>(cx) {
                workspace.activate_item(&editor, true, true, window, cx);
            }
        }
        Mode::Research | Mode::Web => {
            let target = if mode == Mode::Research {
                browser::Target::Reading
            } else {
                browser::Target::Web
            };
            browser::activate_or_open(workspace, target, None, window, cx);
        }
        Mode::Training => {
            let dock = workspace.dock_at_position(workspace::dock::DockPosition::Bottom);
            dock.update(cx, |dock, cx| {
                if let Some(index) = dock.panel_index_for_persistent_name("TrainingMonitor", cx) {
                    dock.activate_panel(index, window, cx);
                    dock.set_open(true, window, cx);
                }
            });
            if let Some(terminal) = workspace.recent_active_item_by_type::<TerminalView>(cx) {
                workspace.activate_item(&terminal, true, true, window, cx);
            } else {
                TerminalView::deploy(workspace, &NewCenterTerminal::default(), window, cx);
            }
            return;
        }
        Mode::Writing => writing(workspace, window, cx),
    }
    workspace.open_panel::<AgentPanel>(window, cx);
    if let Some(panel) = workspace.panel::<AgentPanel>(cx) {
        let width = (window.viewport_size().width * 0.24).clamp(px(260.), px(375.));
        for dock in workspace.all_docks() {
            if dock.read(cx).panel_index_for_type::<AgentPanel>().is_none() {
                continue;
            }
            let flex = workspace.dock_flex_for_size(dock.read(cx).position(), width, window, cx);
            dock.update(cx, |dock, cx| {
                dock.set_panel_size_state(
                    &panel,
                    PanelSizeState {
                        size: Some(width),
                        flex,
                    },
                    cx,
                );
            });
        }
    }
}

#[derive(Default)]
struct ModeBar {
    key: Option<String>,
    book: Book,
    error: bool,
    tracking: bool,
    inherited: Option<ThreadId>,
    pending: Option<Task<()>>,
}

impl ModeBar {
    fn load(&mut self, workspace: &Workspace, cx: &mut Context<Self>) {
        let key = project_key(workspace, cx);
        if key == self.key {
            return;
        }
        self.tracking = false;
        self.inherited = None;
        let book = key.as_ref().map(|key| read_book(key, cx)).transpose();
        self.error = book.is_err();
        self.book = book.log_err().flatten().unwrap_or_default();
        self.key = key;
        cx.notify();
    }

    fn store(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.key.clone() else { return };
        let Some(data) = serde_json::to_string(&self.book).log_err() else {
            self.error = true;
            cx.notify();
            return;
        };
        let kvp = KeyValueStore::global(cx);
        let previous = self.pending.take();
        self.pending = Some(cx.spawn(async move |bar, cx| {
            if let Some(task) = previous {
                task.await;
            }
            let requested = key.clone();
            let result = cx
                .background_spawn(async move { kvp.scoped(NAMESPACE).write(key, data).await })
                .await;
            if result.log_err().is_none() {
                bar.update(cx, |bar, cx| {
                    if bar.key.as_ref() == Some(&requested) {
                        bar.error = true;
                        cx.notify();
                    }
                })
                .log_err();
            }
        }));
        cx.notify();
    }

    fn capture(
        &mut self,
        workspace: &Workspace,
        window: &Window,
        cx: &App,
        explicit: bool,
    ) -> bool {
        let mut layout = Layout::capture(workspace, window, cx);
        let previous = self.book.layouts.get(&self.book.current);
        // A dock can still be showing the conversation from the previous mode until
        // the user chooses to reconnect. Preserve the destination's own thread.
        if !explicit && (layout.thread.is_none() || layout.thread == self.inherited) {
            layout.thread = previous.and_then(|layout| layout.thread);
        } else {
            self.inherited = None;
        }
        if previous == Some(&layout) {
            return false;
        }
        self.book.layouts.insert(self.book.current, layout);
        true
    }
}

#[derive(Clone, Copy)]
enum Choice {
    Switch(Mode),
    Save,
    Reset,
    Resume,
}

fn choose(
    workspace: &mut Workspace,
    bar: &Entity<ModeBar>,
    choice: Choice,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    bar.update(cx, |bar, cx| bar.load(workspace, cx));
    if bar.read(cx).key.is_none() || bar.read(cx).error {
        notice(
            workspace,
            "请先打开已信任、未共享的本地项目，并确认工作区数据可用。",
            cx,
        );
        return;
    }
    let current = bar.read(cx).book.current;
    let target = match choice {
        Choice::Save => {
            bar.update(cx, |bar, cx| {
                bar.capture(workspace, window, cx, true);
                bar.tracking = current != Mode::Original;
                bar.store(cx);
            });
            return;
        }
        Choice::Resume => {
            let metadata = bar
                .read(cx)
                .book
                .layouts
                .get(&current)
                .and_then(|layout| layout.thread)
                .and_then(|id| thread_metadata(workspace, id, cx));
            let (Some(record), Some(panel)) = (metadata, workspace.panel::<AgentPanel>(cx)) else {
                notice(
                    workspace,
                    "该对话已不可用，请在对话管理中心查看本地备份。",
                    cx,
                );
                return;
            };
            workspace.reveal_panel::<AgentPanel>(window, cx);
            panel.update(cx, |panel, cx| {
                panel.load_agent_thread(
                    Agent::from(record.agent_id.clone()),
                    record.thread_id,
                    Some(record.folder_paths().clone()),
                    record.title(),
                    true,
                    AgentThreadSource::AgentPanel,
                    window,
                    cx,
                );
            });
            bar.update(cx, |bar, _| bar.inherited = None);
            return;
        }
        Choice::Reset => current,
        Choice::Switch(mode) => mode,
    };
    if target != current && (current == Mode::Original || bar.read(cx).tracking) {
        bar.update(cx, |bar, cx| {
            bar.capture(workspace, window, cx, current == Mode::Original);
        });
    }
    let saved = bar.read(cx).book.layouts.get(&target).cloned();
    if target == Mode::Original && saved.is_none() {
        return;
    }
    for dock in workspace.all_docks() {
        dock.update(cx, |dock, cx| dock.zoom_out(window, cx));
    }
    if workspace.is_pane_maximized() {
        workspace.toggle_editor_zoom(&workspace::ToggleEditorZoom, window, cx);
    }
    if let Some(layout) = &saved
        && !matches!(choice, Choice::Reset)
    {
        layout.apply(workspace, window, cx);
        if target == Mode::Writing {
            writing(workspace, window, cx);
        }
        if target == Mode::Training && workspace.item_of_type::<TerminalView>(cx).is_none() {
            TerminalView::deploy(workspace, &NewCenterTerminal::default(), window, cx);
        }
    } else {
        preset(target, workspace, window, cx);
    }
    if target != Mode::Writing
        && workspace.panes().len() > 1
        && !workspace.is_pane_maximized()
        && saved.as_ref().is_none_or(|layout| layout.single_pane)
    {
        workspace.toggle_editor_zoom(&workspace::ToggleEditorZoom, window, cx);
    }
    bar.update(cx, |bar, cx| {
        bar.book.current = target;
        bar.tracking = target != Mode::Original;
        bar.inherited = workspace
            .panel::<AgentPanel>(cx)
            .and_then(|panel| panel.read(cx).active_thread_id(cx));
        bar.capture(workspace, window, cx, saved.is_none());
        bar.store(cx);
    });
}

impl StatusItemView for ModeBar {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }
    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

impl Render for ModeBar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let mode = self.book.current;
        Button::new(
            "work-mode",
            if self.error {
                "布局读写失败"
            } else {
                mode.label()
            },
        )
        .start_icon(Icon::new(mode.preset().0).size(IconSize::Small))
        .tooltip(Tooltip::text("工作模式  Ctrl+Alt+O"))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(SwitchMode), cx))
    }
}

struct Picker {
    owner: WeakEntity<Workspace>,
    bar: Entity<ModeBar>,
    key: Option<String>,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for Picker {}
impl ModalView for Picker {}
impl Focusable for Picker {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Picker {
    fn select(&self, choice: Choice, window: &mut Window, cx: &mut Context<Self>) {
        let owner = self.owner.clone();
        let bar = self.bar.clone();
        let key = self.key.clone();
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| {
            owner
                .update(cx, |workspace, cx| {
                    if project_key(workspace, cx) == key {
                        choose(workspace, &bar, choice, window, cx);
                    }
                })
                .log_err();
        });
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let bar = self.bar.read(cx);
        let current = bar.book.current;
        let enabled = self.key.is_some() && !bar.error;
        let saved = bar.book.layouts.get(&current);
        let resume = saved
            .and_then(|layout| layout.thread)
            .and_then(|id| thread_metadata(self.owner.upgrade()?.read(cx), id, cx));
        let message = if bar.error {
            "无法读写工作区记忆。请检查本地数据库后重新打开项目。"
        } else if !enabled {
            "请先打开已信任、未共享的本地项目。"
        } else if current == Mode::Training {
            "Ctrl+Alt+X 查看实验曲线。切换模式会保留运行中的终端。"
        } else {
            "切换时自动记住布局和活动标签。已打开的文件、网页与终端保持可用。"
        };
        v_flex()
            .id("mode-picker")
            .key_context("ModePicker")
            .track_focus(&self.focus)
            .w(rems(39.))
            .max_w(window.viewport_size().width * 0.94)
            .max_h(window.viewport_size().height * 0.78)
            .elevation_3(cx)
            .overflow_y_scroll()
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                if enabled
                    && event.keystroke.modifiers == gpui::Modifiers::default()
                    && let Ok(number) = event.keystroke.key.parse::<usize>()
                    && let Some(mode) = number.checked_sub(1).and_then(|number| MODES.get(number))
                {
                    cx.stop_propagation();
                    this.select(Choice::Switch(*mode), window, cx);
                }
            }))
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .gap_2()
                    .border_b_1()
                    .border_color(cx.theme().colors().border)
                    .child(Icon::new(IconName::Split).color(Color::Accent))
                    .child(Label::new("工作模式").weight(gpui::FontWeight::SEMIBOLD))
                    .child(
                        Label::new("按 1 – 5 切换")
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(div().flex_1())
                    .child(
                        IconButton::new("close", IconName::Close)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                    ),
            )
            .child(
                v_flex()
                    .p_2()
                    .gap_1()
                    .children(MODES.into_iter().enumerate().map(|(index, mode)| {
                        let (icon, hint) = mode.preset();
                        let active = current == mode;
                        let memory = bar.book.layouts.contains_key(&mode);
                        h_flex()
                            .id(("mode", index))
                            .gap_3()
                            .px_3()
                            .py_2p5()
                            .rounded_md()
                            .when(active, |row| row.bg(cx.theme().colors().element_selected))
                            .when(enabled, |row| {
                                row.cursor_pointer()
                                    .hover(|style| style.bg(cx.theme().colors().element_hover))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.select(Choice::Switch(mode), window, cx)
                                    }))
                            })
                            .child(
                                Label::new((index + 1).to_string())
                                    .color(Color::Muted)
                                    .size(LabelSize::Small),
                            )
                            .child(Icon::new(icon).color(if active {
                                Color::Accent
                            } else {
                                Color::Default
                            }))
                            .child(Label::new(mode.label()).weight(gpui::FontWeight::MEDIUM))
                            .child(Label::new(hint).size(LabelSize::Small).color(Color::Muted))
                            .child(div().flex_1())
                            .child(
                                Label::new(if active {
                                    "当前"
                                } else if memory {
                                    "已记住"
                                } else {
                                    "预设"
                                })
                                .size(LabelSize::Small)
                                .color(if active {
                                    Color::Accent
                                } else {
                                    Color::Muted
                                }),
                            )
                    })),
            )
            .when_some(resume, |view, record| {
                view.child(
                    h_flex()
                        .px_4()
                        .pb_2()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .overflow_hidden()
                                .child(Label::new(record.display_title()).truncate()),
                        )
                        .child(Button::new("resume", "接续对话").on_click(cx.listener(
                            |this, _, window, cx| this.select(Choice::Resume, window, cx),
                        ))),
                )
            })
            .child(
                v_flex()
                    .gap_2()
                    .px_4()
                    .py_3()
                    .border_t_1()
                    .border_color(cx.theme().colors().border)
                    .child(
                        Label::new(message)
                            .size(LabelSize::Small)
                            .color(if enabled {
                                Color::Muted
                            } else {
                                Color::Warning
                            }),
                    )
                    .when(enabled && current != Mode::Original, |view| {
                        view.child(
                            h_flex()
                                .gap_2()
                                .child(Button::new("original", "回到原布局").on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.select(Choice::Switch(Mode::Original), window, cx)
                                    },
                                )))
                                .child(div().flex_1())
                                .child(Button::new("reset", "恢复默认布局").on_click(cx.listener(
                                    |this, _, window, cx| this.select(Choice::Reset, window, cx),
                                )))
                                .child(
                                    Button::new("save", "保存当前布局")
                                        .style(ButtonStyle::Filled)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.select(Choice::Save, window, cx)
                                        })),
                                ),
                        )
                    }),
            )
    }
}

pub(super) fn install(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let bar = cx.new(|_| ModeBar::default());
    workspace.status_bar().update(cx, |status, cx| {
        status.add_left_item(bar.clone(), window, cx)
    });
    workspace.register_action({
        let bar = bar.clone();
        move |workspace, _: &SwitchMode, window, cx| {
            bar.update(cx, |bar, cx| bar.load(workspace, cx));
            let owner = cx.weak_entity();
            let key = bar.read(cx).key.clone();
            workspace.toggle_modal(window, cx, |_, cx| Picker {
                owner,
                bar: bar.clone(),
                key,
                focus: cx.focus_handle(),
            });
        }
    });
    fn register<A: gpui::Action>(workspace: &mut Workspace, bar: &Entity<ModeBar>, mode: Mode) {
        let bar = bar.clone();
        workspace.register_action(move |workspace, _: &A, window, cx| {
            choose(workspace, &bar, Choice::Switch(mode), window, cx);
        });
    }
    register::<Programming>(workspace, &bar, Mode::Code);
    register::<Research>(workspace, &bar, Mode::Research);
    register::<Training>(workspace, &bar, Mode::Training);
    register::<Writing>(workspace, &bar, Mode::Writing);
    register::<Browsing>(workspace, &bar, Mode::Web);
    cx.spawn_in(window, async move |workspace, cx| {
        loop {
            cx.background_executor()
                .timer(Duration::from_millis(1500))
                .await;
            if workspace
                .update_in(cx, |workspace, window, cx| {
                    let startup = bar.update(cx, |bar, cx| {
                        bar.load(workspace, cx);
                        if bar.error || bar.book.current == Mode::Original {
                            return None;
                        }
                        if bar.tracking {
                            if bar.capture(workspace, window, cx, false) {
                                bar.store(cx);
                            }
                            return None;
                        }
                        workspace.panel::<ProjectPanel>(cx)?;
                        workspace.panel::<TerminalPanel>(cx)?;
                        let saved = bar.book.layouts.get(&bar.book.current)?.clone();
                        bar.inherited = workspace
                            .panel::<AgentPanel>(cx)
                            .and_then(|panel| panel.read(cx).active_thread_id(cx));
                        bar.tracking = true;
                        Some(saved)
                    });
                    if let Some(saved) = startup {
                        // Retain the native loader's selection when files were requested on the command line.
                        saved.restore_panels(workspace, window, cx);
                        if saved.single_pane
                            && workspace.panes().len() > 1
                            && !workspace.is_pane_maximized()
                        {
                            workspace.toggle_editor_zoom(&workspace::ToggleEditorZoom, window, cx);
                        }
                    }
                })
                .is_err()
            {
                break;
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_apply_corrupt_or_mismatched_pane_sizes() {
        assert!(valid_ratios(&[1.25, 0.75], 2));
        assert!(!valid_ratios(&[1.25, 0.75], 3));
        assert!(!valid_ratios(&[-0.1, 2.1], 2));
        assert!(!valid_ratios(&[0.8, 0.8], 2));
        assert!(!valid_ratios(&[f32::NAN, 1.], 2));
    }

    #[test]
    fn every_mode_keeps_distinct_tabs_and_docks() -> Result<()> {
        let mut book = Book::default();
        for (index, mode) in MODES.into_iter().enumerate() {
            let mut docks = DockStructure::default();
            docks.left.visible = index % 2 == 0;
            book.layouts.insert(
                mode,
                Layout {
                    docks,
                    sizes: BTreeMap::new(),
                    split: Split::Leaf,
                    single_pane: true,
                    focused: Some(0),
                    tabs: vec![
                        Some(Tab::File(format!("{}.tex", mode.label()).into())),
                        Some(Tab::Terminal(index)),
                    ],
                    thread: Some(ThreadId::new()),
                },
            );
            book.current = mode;
        }
        let copy: Book = serde_json::from_str(&serde_json::to_string(&book)?)?;
        assert_eq!(copy.layouts.len(), 5);
        assert_eq!(copy.current, Mode::Web);
        assert_eq!(copy.layouts, book.layouts);
        Ok(())
    }
}
