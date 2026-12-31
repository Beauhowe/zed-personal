"""A sandboxed WebKitGTK child window, one process per Zed browser item."""

import ctypes
import json
import os
from pathlib import Path
import re
import sys
from urllib.parse import quote_plus, unquote, urlsplit


def send(event, **fields):
    print(json.dumps(dict(event=event, **fields)), file=output)


def fatal(error):
    send("error", message=str(error))
    if Gtk.main_level():
        Gtk.main_quit()


START = """<!doctype html><meta charset="utf-8"><title>新标签页</title>
<style>
body { margin:0; min-height:100vh; display:grid; place-content:center;
 font:14px system-ui,sans-serif; color:#abb4c4; background:#20242c;
 background-image:radial-gradient(ellipse at 50% 35%, #2b3545, transparent 65%) }
main { margin:20px; max-width:460px; line-height:1.9 }
h1 { margin:6px 0; font-size:25px; font-weight:550; color:#e5eaf2 }
small { color:#8cb5ef; font:600 12px system-ui,sans-serif; letter-spacing:3px }
kbd { background:#363f4d; border:1px solid #495565; border-radius:5px;
 padding:3px 6px; font:12px system-ui,sans-serif; color:#dde4ef }
</style><main><small>ZED &nbsp; / &nbsp; WEB</small><h1>浏览网页与论文</h1>
在地址栏输入网址、搜索词或本地 PDF 的绝对路径。<p>
<kbd>Ctrl L</kbd> 地址栏　 <kbd>Ctrl F</kbd> 页内查找　 <kbd>F6</kbd> 返回编辑器
</p></main>"""

STYLE = b"""
window { background:#20242c; color:#cdd5df; }
box.toolbar { padding:5px 7px; border-bottom:1px solid #181b21; }
button { min-height:28px; min-width:28px; padding:0; border:0; border-radius:5px;
 background:none; box-shadow:none; color:#cfd6e1; }
button:hover { background:#39414f; }
button:active { background:#455269; }
button:disabled { color:#606979; }
entry { min-height:27px; padding:0 9px; margin:0 4px; font-size:13px;
 border-radius:6px; border:1px solid #3b4350; box-shadow:none;
 background:#191d24; color:#e1e6ef; caret-color:#8bbafb; }
entry:focus { border-color:#698dc5; }
entry selection { background:#35537c; color:white; }
label { color:#cfd6e1; padding:4px; }
"""


def web_url(url):
    if not isinstance(url, str) or re.search(r"[\\\s\x00-\x1f\x7f]", url):
        return False
    try:
        parts = urlsplit(url)
        return (parts.scheme in ("http", "https") and bool(parts.hostname)
                and parts.username is None and parts.port != 0)
    except ValueError:
        return False


def address_url(value):
    value = value.strip()
    if web_url(value):
        return value
    if not value or value.startswith(("/", "~", ".", "\\")) or "://" in value or "\\" in value:
        return None
    host = re.split(r"[/?#]", value, maxsplit=1)[0]
    local = re.match(r"^(localhost|127\.0\.0\.1|\[::1\])(:|$)", host, re.I)
    if re.match(r"^[a-zA-Z][\w+.-]*:", value) and not (
        (local or "." in host) and re.search(r":\d+$", host)
    ):
        return None
    if re.search(r"\.pdf(?:[?#]|$)", value, re.I) and (
        (not local and "." not in host) or host.lower().endswith(".pdf")
    ):
        return None
    if not any(char.isspace() for char in value) and (
        "." in host or ":" in host or host.lower() == "localhost"
    ):
        scheme = "http" if local else "https"
        url = f"{scheme}://{value}"
        return url if web_url(url) else None
    if any(char in value for char in "/@"):
        return None
    return "https://duckduckgo.com/?q=" + quote_plus(value)


class ChildWindow:
    def __init__(self, window):
        self.window = window
        window.set_decorated(False)
        window.set_focus_on_map(False)
        window.set_default_size(640, 480)
        self.parent_id = None
        self.display = window.get_display()
        if not isinstance(self.display, GdkX11.X11Display):
            raise RuntimeError("浏览器需要 X11 显示。")
        self.xlib = ctypes.CDLL("libX11.so.6")
        self.connection = ctypes.c_void_p(hash(self.display.get_xdisplay()))
        self.click = Gtk.GestureMultiPress.new(window)
        self.click.set_button(0)
        self.click.set_propagation_phase(Gtk.PropagationPhase.CAPTURE)
        self.click.connect("pressed", self.clicked)

    def attach(self, parent, x, y, width, height):
        first = self.parent_id is None
        if first:
            self.window.realize()
            self.window.get_window().set_override_redirect(True)
            self.child_id = self.window.get_window().get_xid()
        self.display.error_trap_push()
        if self.parent_id != parent:
            self.xlib.XReparentWindow(self.connection, self.child_id, parent, x, y)
            self.parent_id = parent
        self.window.show()
        # Keep the host's device-pixel bounds even on scaled X11 monitors.
        self.xlib.XMoveResizeWindow(self.connection, self.child_id, x, y, width, height)
        if self.display.error_trap_pop():
            raise RuntimeError("无法将浏览器嵌入当前 Zed 窗口。")
        return first

    def sibling(self, xid):
        # Only transfer input between panes of this Zed window. The previous
        # focus owner can disappear while we ask X11 for its parent.
        root, parent = ctypes.c_ulong(), ctypes.c_ulong()
        children, count = ctypes.c_void_p(), ctypes.c_uint()
        self.display.error_trap_push()
        found = self.xlib.XQueryTree(
            self.connection, xid, ctypes.byref(root), ctypes.byref(parent),
            ctypes.byref(children), ctypes.byref(count)
        )
        error = self.display.error_trap_pop()
        if children.value:
            self.xlib.XFree(children)
        return found and not error and parent.value == self.parent_id

    def focus_x11(self, take):
        if self.parent_id is None or not self.window.get_visible():
            return
        current, revert = ctypes.c_ulong(), ctypes.c_int()
        self.xlib.XGetInputFocus(self.connection, ctypes.byref(current), ctypes.byref(revert))
        source, target = (self.parent_id, self.child_id) if take else (self.child_id, self.parent_id)
        if current.value == source or (
            take and current.value > 1 and current.value != target and self.sibling(current)
        ):
            self.xlib.XSetInputFocus(self.connection, target, 2, Gdk.CURRENT_TIME)
            self.display.flush()

    def clicked(self, *_):
        self.focus_x11(True)
        send("focus")


class Browser:
    def __init__(self):
        self.window = Gtk.Window(title="Zed WebKit")
        self.child = ChildWindow(self.window)
        self.window.connect("key-press-event", self.key)
        self.window.connect("destroy", lambda *_: Gtk.main_quit())
        self.buffer = bytearray()
        self.pdf_uri = None
        self.notice_timer = None
        self.editing = False
        self.last_title = None
        context = WebKit2.WebContext.new_ephemeral()
        context.set_sandbox_enabled(True)
        if not context.get_sandbox_enabled():
            raise RuntimeError("无法启用 WebKit 沙箱。")
        context.connect("download-started", self.cancel_download)
        self.view = WebKit2.WebView.new_with_context(context)
        settings = self.view.get_settings()
        settings.set_allow_file_access_from_file_urls(False)
        settings.set_allow_universal_access_from_file_urls(False)
        settings.set_javascript_can_open_windows_automatically(False)
        settings.set_enable_fullscreen(False)
        settings.set_enable_write_console_messages_to_stdout(False)
        self.view.connect("permission-request", lambda _, request: request.deny() or True)
        self.view.connect("run-file-chooser", lambda _, request: request.cancel() or True)
        self.view.connect("decide-policy", self.policy)
        self.view.connect("create", self.new_window)
        self.view.connect("load-failed", self.failed)
        self.view.connect("web-process-terminated", lambda _, reason: fatal(f"WebKit 进程终止。{reason.value_nick}"))
        self.view.connect("notify::title", self.title)
        self.view.connect("notify::uri", self.uri)
        self.view.connect("load-changed", self.loading)
        self.find = self.view.get_find_controller()

        provider = Gtk.CssProvider()
        provider.load_from_data(STYLE)
        Gtk.StyleContext.add_provider_for_screen(
            self.window.get_screen(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        )
        Gtk.Settings.get_default().set_property("gtk-application-prefer-dark-theme", True)
        layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.window.add(layout)
        toolbar = Gtk.Box(spacing=2)
        toolbar.get_style_context().add_class("toolbar")
        layout.add(toolbar)
        self.back = self.button(toolbar, "go-previous", "后退  Alt+←", lambda: self.history(-1))
        self.forward = self.button(toolbar, "go-next", "前进  Alt+→", lambda: self.history(1))
        self.refresh = self.button(toolbar, "view-refresh", "刷新或停止  Ctrl+R", self.reload)
        self.address = Gtk.Entry(placeholder_text="输入网址、搜索词或 PDF 绝对路径", width_chars=8)
        self.address.connect("activate", self.enter)
        self.address.connect("changed", self.edited)
        self.address.connect("focus-out-event", self.restore_address)
        toolbar.pack_start(self.address, True, True, 0)
        self.button(toolbar, "edit-find", "页内查找  Ctrl+F", self.show_find)
        self.button(toolbar, "tab-new", "新标签页  Ctrl+T", lambda: send("new", url=""))
        self.findbar = Gtk.Box(spacing=2)
        self.findbar.get_style_context().add_class("toolbar")
        self.search = Gtk.Entry(placeholder_text="在此页查找")
        self.findbar.pack_start(self.search, True, True, 0)
        self.search.connect("changed", self.find_text)
        self.search.connect("activate", lambda _: self.find.search_next())
        self.matches = Gtk.Label()
        self.findbar.add(self.matches)
        self.find.connect("found-text", lambda _, count: self.matches.set_text(f"{count} 处"))
        self.find.connect("failed-to-find-text", lambda _: self.matches.set_text("无匹配"))
        self.button(self.findbar, "go-up", "上一处", self.find.search_previous)
        self.button(self.findbar, "go-down", "下一处", self.find.search_next)
        self.button(self.findbar, "window-close", "退出查找  Esc", self.hide_find)
        layout.add(self.findbar)
        self.notice = Gtk.Label()
        layout.add(self.notice)
        layout.pack_start(self.view, True, True, 0)
        layout.show_all()
        self.findbar.hide()
        self.notice.hide()
        self.view.load_html(START, None)

    def button(self, box, icon, tooltip, callback):
        button = Gtk.Button.new_from_icon_name(icon + "-symbolic", Gtk.IconSize.MENU)
        button.set_tooltip_text(tooltip)
        button.set_focus_on_click(False)
        button.connect("clicked", lambda _: callback())
        box.add(button)
        return button

    def message(self, text):
        if self.notice_timer:
            GLib.source_remove(self.notice_timer)
        self.notice.set_text(text)
        self.notice.show()

        def clear():
            self.notice_timer = None
            self.notice.hide()

        self.notice_timer = GLib.timeout_add_seconds(4, clear)

    def cancel_download(self, _, download):
        download.cancel()
        self.message("此浏览器不保存下载文件。")

    def new_window(self, _, action):
        url = action.get_request().get_uri()
        if action.is_user_gesture() and web_url(url):
            send("new", url=url)
        return None

    def policy(self, view, decision, kind):
        if kind == WebKit2.PolicyDecisionType.NEW_WINDOW_ACTION:
            self.new_window(view, decision.get_navigation_action())
            decision.ignore()
            return True
        if kind == WebKit2.PolicyDecisionType.NAVIGATION_ACTION:
            url = decision.get_navigation_action().get_request().get_uri()
            # A file navigation needs a single-use grant from the address bar.
            if url == self.pdf_uri:
                self.pdf_uri = None
            elif url != "about:blank" and not web_url(url):
                decision.ignore()
                return True
        if kind == WebKit2.PolicyDecisionType.RESPONSE:
            response = decision.get_response()
            url = response.get_uri()
            if (not decision.is_mime_type_supported()
                    or (url.startswith("file:") and response.get_mime_type() != "application/pdf")):
                decision.ignore()
                self.message("已阻止不支持的文件或下载。")
                return True
        return False

    def title(self, *_):
        parts = urlsplit(self.view.get_uri() or "")
        fallback = Path(unquote(parts.path)).name if parts.scheme == "file" else parts.hostname
        title = " ".join((self.view.get_title() or fallback or "新标签页").split())[:160]
        if title != self.last_title:
            self.last_title = title
            send("title", title=title)

    def edited(self, *_):
        self.editing = True

    def restore_address(self, *_):
        self.editing = False
        self.uri()

    def uri(self, *_):
        if not self.editing:
            url = self.view.get_uri() or ""
            if url.startswith("file:"):
                url = unquote(urlsplit(url).path)
            self.address.set_text("" if url == "about:blank" else url)
            self.address.set_position(0)
            self.editing = False

    def loading(self, _, event):
        busy = event != WebKit2.LoadEvent.FINISHED
        self.refresh.get_image().set_from_icon_name(
            "process-stop-symbolic" if busy else "view-refresh-symbolic", Gtk.IconSize.MENU
        )
        self.back.set_sensitive(self.view.can_go_back())
        self.forward.set_sensitive(self.view.can_go_forward())
        if not busy:
            self.title()

    def failed(self, _, event, url, error):
        if not error.matches(WebKit2.network_error_quark(), WebKit2.NetworkError.CANCELLED):
            self.message("页面加载失败，请检查网址和网络。")
        return True

    def allow_pdf(self, value):
        try:
            path = Path(value).resolve(strict=True)
            if path.suffix.lower() != ".pdf" or not path.is_file():
                raise ValueError()
            with path.open("rb") as stream:
                if stream.read(5) != b"%PDF-":
                    raise ValueError()
        except (OSError, ValueError, RuntimeError):
            self.message("请输入可读取的本地 PDF 文件绝对路径。")
            return False
        self.pdf_uri = path.as_uri()
        return True

    def history(self, offset):
        item = self.view.get_back_forward_list().get_nth_item(offset)
        if item:
            url = item.get_uri()
            if not url.startswith("file:") or self.allow_pdf(unquote(urlsplit(url).path)):
                self.view.go_to_back_forward_list_item(item)

    def reload(self, bypass=None):
        if bypass is None and self.view.is_loading():
            self.view.stop_loading()
            return
        url = self.view.get_uri() or ""
        if url.startswith("file:") and not self.allow_pdf(unquote(urlsplit(url).path)):
            return
        if bypass:
            self.view.reload_bypass_cache()
        else:
            self.view.reload()

    def enter(self, entry):
        value = entry.get_text().strip()
        if value.startswith("/"):
            if not self.allow_pdf(value):
                return
            url = self.pdf_uri
        else:
            url = address_url(value)
            if not url:
                self.message("仅支持 HTTP、HTTPS 和本地 PDF 绝对路径。")
                return
        self.navigate(url)

    def navigate(self, url):
        self.editing = False
        self.view.grab_focus()
        self.view.load_uri(url)

    def focus(self):
        self.child.focus_x11(True)
        self.restore_address()
        self.address.grab_focus()
        self.address.select_region(-1, 0)

    def show_find(self):
        self.findbar.show()
        self.search.grab_focus()
        self.search.select_region(0, -1)
        self.find_text()

    def hide_find(self):
        self.find.search_finish()
        self.findbar.hide()
        self.view.grab_focus()

    def find_text(self, *_):
        text = self.search.get_text()
        self.matches.set_text("")
        if text:
            options = WebKit2.FindOptions
            self.find.search(text, options.CASE_INSENSITIVE | options.WRAP_AROUND, 10000)
        else:
            self.find.search_finish()

    def key(self, _, event):
        key = Gdk.keyval_to_lower(event.keyval)
        control = event.state & Gdk.ModifierType.CONTROL_MASK
        alt = event.state & Gdk.ModifierType.MOD1_MASK
        shift = event.state & Gdk.ModifierType.SHIFT_MASK
        if key == Gdk.KEY_F6:
            self.child.focus_x11(False)
        elif key == Gdk.KEY_Escape:
            if self.findbar.get_visible():
                self.hide_find()
            elif self.address.is_focus():
                self.view.grab_focus()
            elif self.view.is_loading():
                self.view.stop_loading()
            else:
                return False
        elif alt and key in (Gdk.KEY_Left, Gdk.KEY_Right):
            self.history(-1 if key == Gdk.KEY_Left else 1)
        elif key == Gdk.KEY_F5 or control and key == Gdk.KEY_r:
            self.reload(bool(shift))
        elif not control:
            return False
        elif key == Gdk.KEY_t or alt and key == Gdk.KEY_u:
            send("new", url="")
        elif key == Gdk.KEY_w:
            send("close")
        elif key in (Gdk.KEY_Tab, Gdk.KEY_ISO_Left_Tab):
            send("previous" if shift else "next")
        elif key == Gdk.KEY_p and shift:
            self.child.focus_x11(False)
            send("palette")
        elif key == Gdk.KEY_l:
            self.focus()
        elif key == Gdk.KEY_f:
            self.show_find()
        elif key in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_minus, Gdk.KEY_0):
            level = self.view.get_zoom_level() + (-0.1 if key == Gdk.KEY_minus else 0.1)
            self.view.set_zoom_level(1.0 if key == Gdk.KEY_0 else min(4.0, max(0.3, level)))
        else:
            return False
        return True

    def command(self, op, **args):
        if op == "show":
            if self.child.attach(**args):
                self.focus()
        elif op == "hide":
            self.child.focus_x11(False)
            self.window.hide()
        elif op == "focus":
            self.focus()
        elif op == "blur":
            self.child.focus_x11(False)
        elif op == "navigate" and web_url(args["url"]):
            self.navigate(args["url"])

    def read(self, *_):
        try:
            chunk = os.read(0, 65536)
            if not chunk:
                Gtk.main_quit()
                return False
            self.buffer.extend(chunk)
            while b"\n" in self.buffer:
                line, _, self.buffer = self.buffer.partition(b"\n")
                self.command(**json.loads(line))
        except Exception as error:
            fatal(error)
            return False
        return True


def main():
    global output, Gdk, GdkX11, GLib, Gtk, WebKit2
    # Keep WebKit and its descendants' diagnostics out of the protocol.
    output = os.fdopen(os.dup(1), "w", encoding="utf-8", buffering=1)
    os.dup2(2, 1)
    os.environ["GDK_BACKEND"] = "x11"
    os.environ.pop("WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS", None)
    try:
        import gi

        gi.require_version("Gtk", "3.0")
        gi.require_version("Gdk", "3.0")
        gi.require_version("GdkX11", "3.0")
        gi.require_version("WebKit2", "4.1")
        from gi.repository import Gdk, GdkX11, GLib, Gtk, WebKit2
    except (ImportError, ValueError) as error:
        send("error", message=f"需要安装 GTK 3 和 WebKit2 4.1 的 Python GI 支持。{error}")
        return 1
    try:
        if not Gtk.init_check()[0]:
            raise RuntimeError("无法连接到 X11 显示。")
        browser = Browser()
        GLib.io_add_watch(0, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, browser.read)
        Gtk.main()
    except Exception as error:
        send("error", message=str(error))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
