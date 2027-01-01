use std::cell::{Cell, RefCell};
use std::process::Stdio;
use std::rc::Rc;

use agent_ui::AgentPanel;
use anyhow::{Context as _, Result, bail};
use collections::HashMap;
use futures::{AsyncBufReadExt, AsyncWriteExt, StreamExt, io::BufReader};
use gpui::{
    App, Bounds, Entity, EventEmitter, FocusHandle, Focusable, Pixels, Task, Window, canvas,
    prelude::*,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use smol::channel::{Receiver, Sender};
use ui::{Icon, IconName, prelude::*};
use util::ResultExt;
use workspace::{Item, ModalLayer, Workspace, item::ItemEvent, pane};

gpui::actions!(browser, [NewTab, FocusAddress, OpenPaperLibrary]);

pub(super) fn open(
    workspace: &mut Workspace,
    _: &NewTab,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_tab(workspace, None, window, cx);
}

pub(super) fn open_paper_library(
    workspace: &mut Workspace,
    _: &OpenPaperLibrary,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_tab(workspace, Some(Command::PaperLibrary), window, cx);
}

fn open_tab(
    workspace: &mut Workspace,
    initial: Option<Command>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let tab = cx.new(|cx| Browser::new(workspace.modal_layer(), initial, window, cx));
    workspace.add_item_to_active_pane(Box::new(tab), None, true, window, cx);
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    Show(Placement),
    PaperLibrary,
    Navigate { url: String },
    Notice { text: String },
    Dispose,
    Hide,
    Focus,
    Blur,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Title {
        title: String,
    },
    Focus,
    New {
        url: String,
    },
    Close,
    Next,
    Previous,
    Palette,
    Ask {
        text: String,
        #[serde(flatten)]
        selection: Selection,
    },
    Error {
        message: String,
    },
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Selection {
    Web {
        source: String,
    },
    Paper {
        page: u32,
    },
    Collection {
        excerpts: Vec<(String, u32, String)>,
    },
}

#[derive(Serialize, Deserialize)]
struct Packet<T> {
    tab: u64,
    #[serde(flatten)]
    payload: T,
}

// A single WebContext owns the cookie jar and website data for all windows.
// WebKit's backing stores must not be shared by independent network processes.
struct BrowserHost {
    commands: Sender<Packet<Command>>,
    routes: Rc<RefCell<HashMap<u64, Sender<Event>>>>,
    _process: Task<()>,
}

impl gpui::Global for BrowserHost {}

impl BrowserHost {
    fn start(cx: &mut App) -> Self {
        let (commands, receiver) = smol::channel::unbounded();
        let routes = Rc::new(RefCell::new(HashMap::<u64, Sender<Event>>::default()));
        let process = cx.spawn({
            let routes = routes.clone();
            async move |_| {
                let result = run_browser(receiver, |packet| {
                    if packet.tab == 0
                        && let Event::Error { message } = &packet.payload
                    {
                        bail!("{message}");
                    }
                    if let Some(sender) = routes.borrow().get(&packet.tab) {
                        sender.try_send(packet.payload).log_err();
                    }
                    Ok(())
                })
                .await;
                if let Err(error) = result {
                    log::error!("Embedded browser: {error:#}");
                    for (_, sender) in routes.borrow_mut().drain() {
                        sender
                            .try_send(Event::Error {
                                message: error.to_string(),
                            })
                            .log_err();
                    }
                }
            }
        });
        Self {
            commands,
            routes,
            _process: process,
        }
    }

    fn connect(tab: u64, events: Sender<Event>, cx: &mut App) -> Connection {
        if cx
            .try_global::<Self>()
            .is_none_or(|host| host.commands.is_closed())
        {
            let host = Self::start(cx);
            cx.set_global(host);
        }
        let host = cx.global::<Self>();
        host.routes.borrow_mut().insert(tab, events);
        Connection {
            tab,
            commands: host.commands.clone(),
            routes: host.routes.clone(),
        }
    }
}

struct Connection {
    tab: u64,
    commands: Sender<Packet<Command>>,
    routes: Rc<RefCell<HashMap<u64, Sender<Event>>>>,
}

impl Connection {
    fn send(&self, payload: Command) {
        if self
            .commands
            .try_send(Packet {
                tab: self.tab,
                payload,
            })
            .is_err()
        {
            log::debug!("Browser process unavailable");
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.routes.borrow_mut().remove(&self.tab);
        self.send(Command::Dispose);
    }
}

#[derive(Clone, Copy, PartialEq, Serialize)]
struct Placement {
    parent: u64,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn parent_id(window: &Window) -> Option<u64> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Xcb(handle) => Some(handle.window.get().into()),
        RawWindowHandle::Xlib(handle) => Some(handle.window as u64),
        _ => None,
    }
}

struct Surface {
    connection: Option<Connection>,
    initial: RefCell<Option<Command>>,
    placement: Cell<Option<Placement>>,
    generation: Cell<u64>,
}

impl Surface {
    fn send(&self, command: Command) {
        if let Some(connection) = &self.connection {
            connection.send(command);
        }
    }

    fn hide(&self) {
        if self.placement.take().is_some() {
            self.send(Command::Hide);
        }
    }

    fn place(&self, parent: u64, bounds: Bounds<Pixels>, scale: f32) {
        let device = |value: Pixels| (f32::from(value) * scale).round() as i32;
        let placement = Placement {
            parent,
            x: device(bounds.left()),
            y: device(bounds.top()),
            width: device(bounds.right()) - device(bounds.left()),
            height: device(bounds.bottom()) - device(bounds.top()),
        };
        if placement.width < 1 || placement.height < 1 {
            self.hide();
            return;
        }
        if self.placement.replace(Some(placement)) != Some(placement) {
            self.send(Command::Show(placement));
            if let Some(command) = self.initial.take() {
                self.send(command);
            }
        }
    }
}

// A native child is outside GPUI's scene. Hide it when its pane disappears
// without deactivating the item (e.g. another pane is zoomed).
struct VisibleSurface {
    surface: Rc<Surface>,
    generation: u64,
}

impl Drop for VisibleSurface {
    fn drop(&mut self) {
        if self.generation == self.surface.generation.get() {
            self.surface.hide();
        }
    }
}

struct Browser {
    focus: FocusHandle,
    title: SharedString,
    surface: Rc<Surface>,
    blocked: bool,
    error: Option<SharedString>,
    _events: Option<Task<()>>,
}

impl Browser {
    fn new(
        modals: &Entity<ModalLayer>,
        initial: Option<Command>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let supported = parent_id(window).is_some();
        let (events, receiver) = smol::channel::unbounded();
        let surface = Rc::new(Surface {
            connection: supported
                .then(|| BrowserHost::connect(cx.entity_id().as_u64(), events, cx)),
            initial: RefCell::new(initial),
            placement: Cell::new(None),
            generation: Cell::new(0),
        });
        let focus = cx.focus_handle();
        cx.on_blur(&focus, window, |this, window, _| {
            if !this.focus.is_focused(window) {
                this.surface.send(Command::Blur);
            }
        })
        .detach();
        cx.observe(modals, |this, layer, cx| {
            this.blocked = layer.read(cx).has_active_modal();
            if this.blocked {
                this.surface.hide();
            }
            cx.notify();
        })
        .detach();
        let events = supported.then(|| {
            cx.spawn_in(window, async move |view, cx| {
                while let Ok(event) = receiver.recv().await {
                    if view
                        .update_in(cx, |this, window, cx| this.handle(event, window, cx))
                        .log_err()
                        .is_none()
                    {
                        break;
                    }
                }
            })
        });
        Self {
            focus,
            title: "Browser".into(),
            surface,
            blocked: modals.read(cx).has_active_modal(),
            error: (!supported).then(|| "The embedded browser requires X11 or XWayland.".into()),
            _events: events,
        }
    }

    fn handle(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            Event::Title { title } => {
                let title: String = title.chars().filter(|c| !c.is_control()).take(80).collect();
                self.title = if title.trim().is_empty() {
                    "Browser".into()
                } else {
                    title.into()
                };
                cx.emit(ItemEvent::UpdateTab);
            }
            Event::Error { message } => {
                self.surface.hide();
                self.error = Some(format!("浏览器不可用。{message}").into());
                cx.notify();
            }
            _ if self.surface.placement.get().is_none() || self.blocked => {}
            Event::Close => cx.emit(ItemEvent::CloseItem),
            Event::New { url } => {
                let url = if url.is_empty() {
                    None
                } else if url::Url::parse(&url)
                    .is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
                {
                    Some(url)
                } else {
                    return;
                };
                // Changing the active tab synchronously would borrow this item again.
                let focus = self.focus.clone();
                window.defer(cx, move |window, cx| {
                    if focus.is_rendered(window)
                        && let Some(workspace) = Workspace::for_window(window, cx)
                    {
                        focus.focus(window, cx);
                        let initial = url.map(|url| Command::Navigate { url });
                        workspace
                            .update(cx, |workspace, cx| open_tab(workspace, initial, window, cx));
                    }
                });
            }
            Event::Ask { text, selection } => {
                let surface = self.surface.clone();
                window.defer(cx, move |window, cx| {
                    if surface.placement.get().is_none() {
                        return;
                    }
                    if let Err(error) = ask_codex(&text, selection, window, cx) {
                        surface.send(Command::Notice {
                            text: error.to_string(),
                        });
                    } else {
                        surface.send(Command::Blur);
                    }
                });
            }
            Event::Focus => self.focus.focus(window, cx),
            Event::Previous | Event::Next | Event::Palette => {
                self.surface.send(Command::Blur);
                self.focus.focus(window, cx);
                let action: Box<dyn gpui::Action> = match event {
                    Event::Next => Box::new(pane::ActivateNextItem::default()),
                    Event::Previous => Box::new(pane::ActivatePreviousItem::default()),
                    _ => Box::new(zed_actions::command_palette::Toggle),
                };
                window.dispatch_action(action, cx);
            }
        }
    }
}

fn ask_codex(text: &str, selection: Selection, window: &mut Window, cx: &mut App) -> Result<()> {
    let workspace = Workspace::for_window(window, cx).context("当前工作区已关闭。")?;
    let panel = workspace
        .read(cx)
        .panel::<AgentPanel>(cx)
        .context("请先启用 Agent 面板。")?;
    panel.update(cx, |panel, cx| match selection {
        Selection::Web { source } => panel.new_browser_draft(text, &source, window, cx),
        Selection::Paper { page } => panel.new_paper_draft(text, page, window, cx),
        Selection::Collection { excerpts } => {
            panel.new_paper_collection_draft(text, &excerpts, window, cx)
        }
    })?;
    workspace.update(cx, |workspace, cx| {
        workspace.focus_panel::<AgentPanel>(window, cx);
    });
    Ok(())
}

async fn run_browser(
    commands: Receiver<Packet<Command>>,
    mut on_event: impl FnMut(Packet<Event>) -> Result<()>,
) -> Result<()> {
    // Keep GTK's event loop separate from GPUI. Embed the helper at build time so
    // opening a project can never select a Python module from its working tree.
    let mut child = smol::process::Command::new("/usr/bin/python3")
        .args([
            "-I",
            "-B",
            "-u",
            "-c",
            concat!(
                include_str!("browser_downloads.py"),
                "\n",
                include_str!("browser_paper.py"),
                "\nexec(compile(sys.argv[3], 'paper_library.py', 'exec'))\n",
                include_str!("browser_webkit.py")
            ),
        ])
        .arg(paths::data_dir())
        .arg(include_str!("paper_translate.py"))
        // Linux limits each argv entry separately. Keep the collection modules
        // in their own build-time string, independent of the current project.
        .arg(concat!(
            include_str!("paper_index.py"),
            "\n",
            include_str!("paper_catalog.py"),
            "\n",
            include_str!("paper_library.py")
        ))
        .current_dir("/")
        .env("GDK_BACKEND", "x11")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .context("Could not start /usr/bin/python3")?;
    let mut input = child.stdin.take().context("Missing browser input pipe")?;
    let output = child.stdout.take().context("Missing browser output pipe")?;
    let write = async move {
        while let Ok(command) = commands.recv().await {
            let mut line = serde_json::to_vec(&command)?;
            line.push(b'\n');
            input.write_all(&line).await?;
        }
        Ok(())
    };
    let read = async {
        let mut lines = BufReader::new(output).lines();
        while let Some(line) = lines.next().await {
            on_event(serde_json::from_str(&line?).context("Invalid WebKit response")?)?;
        }
        bail!("WebKit exited. Check the Python GI, GTK 3 and WebKit2 4.1 packages.")
    };
    smol::future::race(write, read).await
}

impl EventEmitter<ItemEvent> for Browser {}

impl Item for Browser {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, emit: &mut dyn FnMut(ItemEvent)) {
        emit(*event);
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title.clone()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ToolWeb))
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn deactivated(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.surface.hide();
    }

    fn on_removed(&self, _: &mut Context<Self>) {
        self.surface.hide();
    }
}

impl Focusable for Browser {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Browser {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let surface = self.surface.clone();
        let blocked = self.blocked;
        div()
            .id(("embedded-browser", cx.entity_id()))
            .key_context("Browser")
            .track_focus(&self.focus)
            .on_action(
                cx.listener(|this, _: &FocusAddress, _, _| this.surface.send(Command::Focus)),
            )
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().colors().editor_background)
            .child(if let Some(error) = &self.error {
                Label::new(error.clone()).into_any_element()
            } else {
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let Some(parent) = parent_id(window) else {
                            surface.hide();
                            return;
                        };
                        if blocked || window.has_active_prompt() {
                            surface.hide();
                            return;
                        }
                        window.use_state(cx, |_, _| {
                            let generation = surface.generation.get().wrapping_add(1);
                            surface.generation.set(generation);
                            VisibleSurface {
                                surface: surface.clone(),
                                generation,
                            }
                        });
                        surface.place(
                            parent,
                            bounds.intersect(&window.content_mask().bounds),
                            window.scale_factor(),
                        );
                        // X11 marks the parent inactive when the child takes focus.
                        // At that point clicking a sibling may no longer fire on_blur.
                        window.on_mouse_event(move |event: &gpui::MouseDownEvent, phase, _, _| {
                            if phase.capture() && !bounds.contains(&event.position) {
                                surface.send(Command::Blur);
                            }
                        });
                    },
                )
                .size_full()
                .into_any_element()
            })
    }
}
