use std::cell::{Cell, RefCell};
use std::process::Stdio;
use std::rc::Rc;

use anyhow::{Context as _, Result, bail};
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

gpui::actions!(browser, [NewTab, FocusAddress]);

pub(super) fn open(
    workspace: &mut Workspace,
    _: &NewTab,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_tab(workspace, None, window, cx);
}

fn open_tab(
    workspace: &mut Workspace,
    url: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let tab = cx.new(|cx| Browser::new(workspace.modal_layer(), url, window, cx));
    workspace.add_item_to_active_pane(Box::new(tab), None, true, window, cx);
}

#[derive(Serialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Command {
    Show(Placement),
    Navigate { url: String },
    Hide,
    Focus,
    Blur,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    Title { title: String },
    Focus,
    New { url: String },
    Close,
    Next,
    Previous,
    Palette,
    Error { message: String },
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
    commands: Sender<Command>,
    initial_url: RefCell<Option<String>>,
    placement: Cell<Option<Placement>>,
    generation: Cell<u64>,
}

impl Surface {
    fn send(&self, command: Command) {
        if let Err(error) = self.commands.try_send(command) {
            log::debug!("Browser process unavailable: {error}");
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
            if let Some(url) = self.initial_url.take() {
                self.send(Command::Navigate { url });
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
    _process: Option<Task<()>>,
}

impl Browser {
    fn new(
        modals: &Entity<ModalLayer>,
        url: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (commands, receiver) = smol::channel::unbounded();
        let surface = Rc::new(Surface {
            commands,
            initial_url: RefCell::new(url),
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
        let supported = parent_id(window).is_some();
        let process = supported.then(|| {
            cx.spawn_in(window, async move |view, cx| {
                let result = run_browser(receiver, |event| {
                    view.update_in(cx, |this, window, cx| this.handle(event, window, cx))?
                })
                .await;
                if let Err(error) = result {
                    log::error!("Embedded browser: {error:#}");
                    view.update(cx, |this, cx| {
                        this.surface.hide();
                        this.error = Some(format!("Browser unavailable: {error}").into());
                        cx.notify();
                    })
                    .log_err();
                }
            })
        });
        Self {
            focus,
            title: "Browser".into(),
            surface,
            blocked: modals.read(cx).has_active_modal(),
            error: (!supported).then(|| "The embedded browser requires X11 or XWayland.".into()),
            _process: process,
        }
    }

    fn handle(&mut self, event: Event, window: &mut Window, cx: &mut Context<Self>) -> Result<()> {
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
            Event::Error { message } => bail!("{message}"),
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
                    return Ok(());
                };
                // Changing the active tab synchronously would borrow this item again.
                let focus = self.focus.clone();
                window.defer(cx, move |window, cx| {
                    if focus.is_rendered(window)
                        && let Some(workspace) = Workspace::for_window(window, cx)
                    {
                        focus.focus(window, cx);
                        workspace.update(cx, |workspace, cx| open_tab(workspace, url, window, cx));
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
        Ok(())
    }
}

async fn run_browser(
    commands: Receiver<Command>,
    mut on_event: impl FnMut(Event) -> Result<()>,
) -> Result<()> {
    // Keep GTK's event loop separate from GPUI. Embed the helper at build time so
    // opening a project can never select a Python module from its working tree.
    let mut child = smol::process::Command::new("/usr/bin/python3")
        .args(["-I", "-B", "-u", "-c", include_str!("browser_webkit.py")])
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
