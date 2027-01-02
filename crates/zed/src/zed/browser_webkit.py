"""Sandboxed WebKitGTK views sharing the personal browser profile."""

import ctypes
from datetime import datetime
import fcntl
import json
import os
from pathlib import Path
import re
import sqlite3
import stat
import sys
import time
from urllib.parse import parse_qsl, quote_plus, unquote, urlsplit


def send(tab, event, **fields):
    print(json.dumps(dict(tab=tab, event=event, **fields)), file=output)


def fatal(error):
    send(0, "error", message=str(error))
    if Gtk.main_level():
        Gtk.main_quit()


START = """<!doctype html><meta charset="utf-8"><title>新标签页</title>
<style>
body { margin:0; min-height:100vh; display:grid; place-content:center;
 font:14px system-ui,sans-serif; color:#abb4c4; background:#20242c;
 background-image:radial-gradient(ellipse at 50% 35%, #2b3545, transparent 65%) }
main { margin:24px; max-width:540px; line-height:1.9 }
h1 { margin:6px 0; font-size:25px; font-weight:550; color:#e5eaf2 }
small { color:#8cb5ef; font:600 12px system-ui,sans-serif; letter-spacing:3px }
section { display:grid; grid-template-columns:auto 1fr; gap:10px 16px; align-items:center;
 border-top:1px solid #485367; padding-top:18px; margin-top:20px }
kbd { background:#363f4d; border:1px solid #495565; border-radius:5px;
 padding:4px 8px; font:12px system-ui,sans-serif; color:#dde4ef; justify-self:start }
</style><main><small>ZED PERSONAL &nbsp; / &nbsp; WEB</small><h1>浏览网页与论文</h1>
按 Ctrl+L 输入网址、搜索词或本地 PDF 的绝对路径。
<section><kbd>Ctrl D</kbd>收藏当前网页
<kbd>Ctrl Shift O</kbd>打开书签
<kbd>Ctrl H</kbd>查看历史与管理网站数据
<kbd>Ctrl S</kbd>下载当前网址的原始文件
<kbd>Ctrl Alt P</kbd>打开本地 PDF 的论文工作台
<kbd>Ctrl Alt K</kbd>论文库与全文检索
<kbd>Ctrl Shift A</kbd>将选文放入 Codex 草稿
<kbd>F6</kbd>返回编辑器</section></main>"""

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
box.library { padding:12px; }
box.library button { padding:2px 6px; }
label.heading { font-weight:600; color:#98c6ff; }
label.detail { color:#9daec4; font-size:12px; }
button.confirm { color:#ffba94; background:#493a39; }
button.ask { color:#a6caff; font-weight:bold; }
box.paper notebook, box.paper notebook stack { background:#222731; border:0; }
box.paper notebook header { background:#292f3b; border:0; }
box.paper notebook tab { padding:2px 5px; }
box.paper textview text { background:#191f29; color:#e2e7ee; caret-color:#99c4ff; }
box.paper textview text selection { background:#35537c; color:white; }
box.paper button { padding:0 3px; }
box.paper button.accent { background:#334764; color:#d5e9ff; }
box.paper button.accent:hover { background:#405b80; }
box.paper separator { background:#424959; min-width:4px; }
box.catalog { padding:10px 12px; }
box.catalog button { padding:2px 8px; }
box.catalog button.selected { background:#314259; }
box.catalog button.selected:hover { background:#374c67; }
box.catalog label.catalog-title { color:#e4ecfa; font-size:17px; font-weight:bold; }
box.catalog label.catalog-hit { color:#98c6ff; font-size:12px; }
box.catalog entry { margin:0; }
box.catalog checkbutton { color:#d7dfeb; }
box.catalog checkbutton label { padding:2px; }
box.catalog combobox button { padding:0 4px; }
box.catalog box.card { background:#252c37; border-radius:8px; padding:10px; }
box.catalog label.notice { color:#ffc998; }
box.catalog box.filters { padding-bottom:6px; border-bottom:1px solid #414956; }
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



HISTORY_LIMIT = 2000
PAGE_SIZE = 40


def profile_path(parent):
    parent = Path(parent)
    if not parent.is_absolute() or parent.name != "zed-personal":
        return None
    root = parent / "browser"
    for directory in (root, root / "data", root / "cache"):
        directory.mkdir(mode=0o700, exist_ok=True)
        info = directory.lstat()
        if (not stat.S_ISDIR(info.st_mode) or info.st_uid != os.getuid()
                or info.st_mode & 0o077):
            raise ValueError("浏览器目录必须为当前用户独享的本地目录。")
    for path in root.iterdir():
        info = path.lstat()
        if (info.st_uid != os.getuid() or not (stat.S_ISDIR(info.st_mode) or
                stat.S_ISREG(info.st_mode) and info.st_nlink == 1)):
            raise ValueError("浏览器数据目录含有不安全的链接或文件。")
    return root


def history_url(url):
    if not web_url(url) or len(url) > 8192:
        return None
    parts = urlsplit(url)
    sensitive = {"code", "token", "access_token", "refresh_token", "id_token",
                 "authorization", "password", "session", "session_id", "api_key",
                 "key", "signature", "x-amz-signature"}
    if any(key.casefold() in sensitive for key, _ in parse_qsl(parts.query)):
        return None
    return parts._replace(fragment="").geturl()


class Library:
    def __init__(self, root):
        self.db = sqlite3.connect(root / "library.sqlite3" if root else ":memory:", timeout=0.2)
        self.db.execute("PRAGMA secure_delete = ON")
        self.db.execute("PRAGMA trusted_schema = OFF")
        self.db.create_function("fold", 1, str.casefold)
        for table in ("history", "bookmarks"):
            self.db.execute(f"CREATE TABLE IF NOT EXISTS {table} "
                            "(url TEXT PRIMARY KEY, title TEXT NOT NULL, updated INTEGER NOT NULL)")
            self.db.execute(f"CREATE INDEX IF NOT EXISTS {table}_time ON {table}(updated DESC)")

    def bookmarked(self, url):
        return bool(self.db.execute("SELECT 1 FROM bookmarks WHERE url = ?", (url,)).fetchone())

    def toggle(self, url, title):
        if not web_url(url) or len(url) > 8192:
            raise ValueError("仅可收藏有效的 HTTP 或 HTTPS 网页。")
        with self.db:
            if self.bookmarked(url):
                self.db.execute("DELETE FROM bookmarks WHERE url = ?", (url,))
                return False
            self.db.execute("INSERT INTO bookmarks VALUES (?, ?, ?)", (url, title[:240], time.time_ns()))
            return True

    def visit(self, url, title):
        url = history_url(url)
        if url:
            updated = time.time_ns()
            with self.db:
                self.db.execute("INSERT OR REPLACE INTO history VALUES (?, ?, ?)",
                                (url, title[:240], updated))
                self.db.execute("DELETE FROM history WHERE url IN "
                                "(SELECT url FROM history ORDER BY updated DESC LIMIT -1 OFFSET ?)",
                                (HISTORY_LIMIT,))
            return url, updated
        return None

    def update_title(self, visit, title):
        # WebKit may send notify::title after FINISHED. Never resurrect a
        # deleted visit or replace a newer title from a second tab.
        with self.db:
            return self.db.execute("UPDATE history SET title=? WHERE url=? AND updated=?",
                                   (title[:240], *visit)).rowcount > 0

    def rows(self, history, query, offset):
        table = "history" if history else "bookmarks"
        query = query.strip().casefold()
        return self.db.execute(
            f"SELECT url, title, updated FROM {table} "
            "WHERE instr(fold(title), ?) OR instr(fold(url), ?) "
            "ORDER BY updated DESC LIMIT ? OFFSET ?",
            (query, query, PAGE_SIZE + 1, offset)
        ).fetchall()

    def remove(self, history, url):
        table = "history" if history else "bookmarks"
        with self.db:
            self.db.execute(f"DELETE FROM {table} WHERE url = ?", (url,))

    def clear_history(self):
        with self.db:
            self.db.execute("DELETE FROM history")


class LibraryView:
    def __init__(self, browser, layout):
        self.browser = browser
        self.library = browser.host.library
        self.history = False
        self.offset = 0
        self.pending = None
        self.box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
        self.box.get_style_context().add_class("library")
        top = Gtk.Box(spacing=6)
        self.box.add(top)
        self.heading = Gtk.Label()
        self.heading.get_style_context().add_class("heading")
        top.add(self.heading)
        self.filter = Gtk.Entry(placeholder_text="按标题或网址搜索", width_chars=6)
        self.filter.connect("changed", lambda _: self.render(0))
        self.filter.connect("activate", self.open_first)
        top.pack_start(self.filter, True, True, 0)
        browser.button(top, "window-close", "返回网页  Esc", self.hide)
        self.scroll = Gtk.ScrolledWindow()
        self.scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
        self.list = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2)
        self.scroll.add(self.list)
        self.box.pack_start(self.scroll, True, True, 0)
        controls = Gtk.Box(spacing=4)
        self.box.add(controls)
        self.prev = browser.button(controls, "go-previous", "上一页", lambda: self.render(self.offset - PAGE_SIZE))
        self.number = Gtk.Label()
        controls.add(self.number)
        self.next = browser.button(controls, "go-next", "下一页", lambda: self.render(self.offset + PAGE_SIZE))
        controls.pack_start(Gtk.Box(), True, True, 0)
        self.clear = Gtk.Button(label="清空历史")
        self.clear.connect("clicked", self.confirm, "history")
        self.clear.set_tooltip_text("删除所有浏览历史，保留书签和登录状态")
        controls.add(self.clear)
        self.sites = Gtk.Button(label="清除网站数据")
        self.sites.set_tooltip_text("清除所有网站的 Cookie、缓存和存储，可能退出登录")
        self.sites.connect("clicked", self.confirm, "sites")
        controls.add(self.sites)
        layout.pack_start(self.box, True, True, 0)
        self.box.show_all()
        self.box.set_no_show_all(True)
        self.box.hide()

    def reset_confirmation(self):
        self.pending = None
        for button, label in [(self.clear, "清空历史"), (self.sites, "清除网站数据")]:
            button.set_label(label)
            button.get_style_context().remove_class("confirm")

    def confirm(self, button, kind):
        if self.pending != kind:
            self.reset_confirmation()
            self.pending = kind
            button.set_label("确认清空全部历史" if kind == "history" else "确认清除并退出登录")
            button.get_style_context().add_class("confirm")
            return
        self.reset_confirmation()
        if kind == "history":
            try:
                self.library.clear_history()
                self.browser.host.refresh_libraries()
            except sqlite3.Error:
                self.browser.message("清空浏览历史失败。")
        else:
            self.sites.set_sensitive(False)
            manager = self.browser.host.context.get_website_data_manager()
            manager.clear(WebKit2.WebsiteDataTypes.ALL, 0, None, self.cleared)

    def cleared(self, manager, result):
        try:
            manager.clear_finish(result)
            self.browser.message("已清除网站数据。仍打开的页面可能会重新写入数据。")
        except GLib.Error:
            self.browser.message("无法清除网站数据。")
        if not self.browser.closed:
            self.sites.set_sensitive(True)

    def show(self, history):
        if self.box.get_visible() and self.history == history:
            self.hide()
            return
        if not self.browser.leave_paper():
            return
        self.browser.hide_find()
        self.history = history
        self.heading.set_text("浏览历史" if history else "我的书签")
        self.clear.set_visible(history)
        self.sites.set_visible(history)
        self.browser.view.hide()
        self.box.show()
        self.filter.set_text("")
        self.render(0)
        self.filter.grab_focus()

    def hide(self):
        self.reset_confirmation()
        self.box.hide()
        self.browser.view.show()
        self.browser.view.grab_focus()

    def remove(self, _, url):
        try:
            self.library.remove(self.history, url)
            self.browser.host.refresh_libraries()
        except sqlite3.Error:
            self.browser.message("记录移除失败。")

    def open_first(self, *_):
        if self.first:
            self.open_page(None, self.first)

    def open_page(self, _, url):
        if web_url(url):
            self.hide()
            self.browser.navigate(url)

    def render(self, offset):
        self.reset_confirmation()
        self.first = None
        self.offset = max(0, offset)
        for child in self.list.get_children():
            child.destroy()
        try:
            rows = self.library.rows(self.history, self.filter.get_text(), self.offset)
        except sqlite3.Error:
            self.browser.message("无法读取书签或历史。")
            rows = []
        if not rows and self.offset:
            self.render(self.offset - PAGE_SIZE)
            return
        self.prev.set_sensitive(self.offset > 0)
        self.next.set_sensitive(len(rows) > PAGE_SIZE)
        self.number.set_text(f"第 {self.offset // PAGE_SIZE + 1} 页")
        for url, title, updated in rows[:PAGE_SIZE]:
            if not web_url(url):
                continue
            if self.first is None:
                self.first = url
            row = Gtk.Box(spacing=8)
            link = Gtk.Button()
            labels = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
            date = datetime.fromtimestamp(updated / 1e9).strftime("%m-%d %H:%M")
            labels.add(Gtk.Label(label=title, xalign=0, ellipsize=Pango.EllipsizeMode.END))
            detail = Gtk.Label(label=f"{date}    {url}", xalign=0, ellipsize=Pango.EllipsizeMode.MIDDLE)
            detail.get_style_context().add_class("detail")
            labels.add(detail)
            link.add(labels)
            if len(url) > 56:
                link.set_tooltip_text(url)
            link.connect("clicked", self.open_page, url)
            row.pack_start(link, True, True, 0)
            remove = Gtk.Button.new_from_icon_name("user-trash-symbolic", Gtk.IconSize.MENU)
            remove.set_tooltip_text("删除这条历史" if self.history else "移除书签")
            remove.connect("clicked", self.remove, url)
            row.add(remove)
            self.list.add(row)
        if self.first is None:
            hint = "暂无浏览历史" if self.history else "按 Ctrl+D 收藏当前网页"
            self.list.add(Gtk.Label(label="没有匹配的记录" if self.filter.get_text() else hint, margin=24))
        self.list.show_all()
        self.scroll.get_vadjustment().set_value(0)


class ChildWindow:
    def __init__(self, window, emit):
        self.send = emit
        self.window = window
        window.set_decorated(False)
        window.set_focus_on_map(False)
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
        scale = self.window.get_scale_factor()
        self.window.resize(max(1, width // scale), max(1, height // scale))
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
        # X11 can deliver keys to a child under the pointer even with focus on
        # its parent. Stop selecting those events until the user returns here.
        surface = self.window.get_window()
        events = surface.get_events()
        keys = Gdk.EventMask.KEY_PRESS_MASK | Gdk.EventMask.KEY_RELEASE_MASK
        desired = events | keys if take else events & ~keys
        if desired != events:
            surface.set_events(Gdk.EventMask(desired))
            self.display.flush()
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
        self.send("focus")


class Browser:
    def __init__(self, host, tab):
        self.host = host
        self.closed = False
        self.navigation = 0
        self.loaded = False
        self.visit = None
        self.send = lambda event, **fields: send(tab, event, **fields)
        self.window = Gtk.Window(title="Zed WebKit")
        self.child = ChildWindow(self.window, self.send)
        self.window.connect("key-press-event", self.key)
        self.window.connect("delete-event", lambda *_: self.send("close") or True)
        self.pdf_uri = None
        self.local_pdfs = set()
        self._paper = None
        self.pending_reader = None
        self.last_location = {"kind": "start"}
        self.catalog = None
        self.notice_timer = None
        self.editing = False
        self.last_title = None
        self.view = WebKit2.WebView.new_with_context(host.context)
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
        self.view.connect("web-process-terminated", lambda _, reason: self.send("error", message=f"WebKit 进程终止。{reason.value_nick}"))
        self.view.connect("notify::title", self.title)
        self.view.connect("notify::uri", self.uri)
        self.view.connect("load-changed", self.loading)
        self.find = self.view.get_find_controller()

        layout = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.layout = layout
        # GTK otherwise enlarges its toplevel to fit the widest toolbar,
        # drawing outside the pane on splits. Only scroll when the contents
        # cannot shrink any further. WebKit and the reader scroll normally.
        overflow = Gtk.ScrolledWindow()
        overflow.set_overlay_scrolling(False)
        viewport = Gtk.Viewport(shadow_type=Gtk.ShadowType.NONE)
        viewport.add(layout)
        overflow.add(viewport)
        self.window.add(overflow)
        overflow.show_all()
        toolbar = self.toolbar = Gtk.Box(spacing=2)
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
        self.paper_button = Gtk.Button(label=" 论文 ")
        self.paper_button.get_style_context().add_class("ask")
        self.paper_button.set_tooltip_text("切换本地论文工作台  Ctrl+Alt+P")
        self.paper_button.set_no_show_all(True)
        self.paper_button.connect("clicked", lambda _: self.toggle_paper())
        toolbar.add(self.paper_button)
        self.star = self.button(toolbar, "non-starred", "收藏网页  Ctrl+D", self.bookmark)
        self.button(toolbar, "user-bookmarks", "我的书签  Ctrl+Shift+O", lambda: self.library.show(False))
        self.button(toolbar, "document-open-recent", "历史和网站数据  Ctrl+H", lambda: self.library.show(True))
        self.button(toolbar, "folder-download", "下载当前网址的原始文件  Ctrl+S", self.download_page)
        ask = Gtk.Button(label="AI")
        ask.get_style_context().add_class("ask")
        ask.set_tooltip_text("将选文放入 Codex 草稿  Ctrl+Shift+A")
        ask.set_focus_on_click(False)
        ask.connect("clicked", lambda _: self.ask())
        toolbar.add(ask)
        self.button(toolbar, "edit-find", "页内查找  Ctrl+F", self.show_find)
        self.button(toolbar, "tab-new", "新标签页  Ctrl+T", lambda: self.send("new", url=""))
        self.button(toolbar, "folder-documents", "论文库  Ctrl+Alt+K", self.toggle_catalog)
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
        self.notice = Gtk.Label(ellipsize=Pango.EllipsizeMode.END)
        layout.add(self.notice)
        self.downloads = Downloads(self, layout)
        self.library = LibraryView(self, layout)
        layout.pack_start(self.view, True, True, 0)
        layout.show_all()
        self.findbar.hide()
        self.notice.hide()
        if not host.root:
            self.message("当前为临时浏览。通过 zed-personal 启动可保留登录、书签与历史。")
        self.view.load_html(START, None)

    def button(self, box, icon, tooltip, callback):
        button = Gtk.Button.new_from_icon_name(icon + "-symbolic", Gtk.IconSize.MENU)
        button.set_tooltip_text(tooltip)
        button.set_focus_on_click(False)
        button.connect("clicked", lambda _: callback())
        box.add(button)
        return button

    def message(self, text):
        if self.closed:
            return
        if self.notice_timer:
            GLib.source_remove(self.notice_timer)
        self.notice.set_text(text)
        self.notice.set_tooltip_text(text)
        self.notice.show()

        def clear():
            self.notice_timer = None
            self.notice.hide()

        self.notice_timer = GLib.timeout_add_seconds(4, clear)

    def download_page(self):
        url = self.view.get_uri()
        if self.library.box.get_visible() or not web_url(url):
            self.message("请先打开要下载的 HTTP 或 HTTPS 网址。")
        elif self.downloads.active:
            self.message("请先完成或取消当前下载。")
        elif self.view.is_loading():
            self.message("请等待网页加载完成。")
        else:
            self.view.download_uri(url)

    def update_star(self):
        url = self.view.get_uri() or ""
        try:
            active = self.host.library.bookmarked(url)
        except sqlite3.Error:
            self.message("无法读取书签。")
            return
        self.star.get_image().set_from_icon_name(
            "starred-symbolic" if active else "non-starred-symbolic", Gtk.IconSize.MENU
        )
        self.star.set_sensitive(web_url(url))
        self.star.set_tooltip_text(("取消收藏" if active else "收藏网页") + "  Ctrl+D")

    def bookmark(self):
        try:
            added = self.host.library.toggle(self.view.get_uri(), self.page_title())
            self.host.refresh_libraries()
            self.message("已添加到书签。" if added else "已移除书签。")
        except ValueError as error:
            self.message(str(error))
        except sqlite3.Error:
            self.message("无法保存书签。")

    def ask(self):
        if self.paper:
            self.paper.ask()
            return
        url = self.view.get_uri()
        if self.library.box.get_visible() or not web_url(url):
            self.message("请在 HTTP 或 HTTPS 网页中选中文字。")
            return
        if not hasattr(self.view, "evaluate_javascript"):
            self.message("网页选文需要 WebKitGTK 2.40 或更新版本。")
            return
        # An isolated world prevents page scripts from replacing getSelection.
        script = """(() => {
            const node = document.activeElement;
            if (node && (node.isContentEditable || node.matches("input, textarea, iframe"))) return "";
            return Array.from(window.getSelection().toString().slice(0, 24002)).slice(0, 12001).join("");
        })()"""
        self.view.evaluate_javascript(script, -1, "zed-selection", None, None,
                                      self.selected, (url, self.navigation))

    def selected(self, view, result, page):
        if self.closed or (view.get_uri(), self.navigation) != page or not self.window.get_visible():
            return
        try:
            text = view.evaluate_javascript_finish(result).to_string()
        except GLib.Error:
            self.message("无法读取选文。")
            return
        if not text.strip():
            self.message("请先选中网页正文。表单和嵌入框中的选文不可用。")
        elif len(text) > 12000:
            self.message("选文超过 12,000 个字符，请缩小选择范围。")
        else:
            source = urlsplit(page[0])._replace(query="", fragment="").geturl()
            if len(source) > 8192:
                self.message("来源网址过长。")
                return
            self.send("ask", text=text.strip(), source=source)

    def close(self):
        if self.paper:
            self.paper.close(force=True)
        self.closed = True
        if self.catalog:
            self.catalog.cancel()
        self.downloads.close()
        if self.notice_timer:
            GLib.source_remove(self.notice_timer)
            self.notice_timer = None
        self.view.stop_loading()
        self.window.destroy()

    def new_window(self, _, action):
        url = action.get_request().get_uri()
        if action.is_user_gesture() and web_url(url):
            self.send("new", url=url)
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
                self.local_pdfs.add(url)
                self.pdf_uri = None
            elif url != "about:blank" and not web_url(url):
                decision.ignore()
                return True
        if kind == WebKit2.PolicyDecisionType.RESPONSE:
            if self.downloads.response(decision):
                return True
            response = decision.get_response()
            url = response.get_uri()
            if (not decision.is_mime_type_supported()
                    or (url.startswith("file:") and response.get_mime_type() != "application/pdf")):
                decision.ignore()
                self.message("已阻止不支持的文件或下载。")
                return True
        return False

    @property
    def paper(self):
        return self._paper

    @paper.setter
    def paper(self, desk):
        self._paper = desk
        if desk is not None:
            # The reader updates its page number after a successful render.
            # Ignore edits to the entry itself and use the committed page.
            desk.number.connect("changed", self.publish_location)
        self.publish_location()

    def publish_location(self, *_):
        if self.closed or not self.host.root or self.pending_reader:
            return
        if self.paper:
            location = dict(kind="pdf", path=str(self.paper.path), reader=True,
                            page=self.paper.page or self.paper.start_page)
        elif self.catalog and self.catalog.active:
            location = {"kind": "library"}
        elif self.pdf_path():
            location = dict(kind="pdf", path=str(self.pdf_path()), reader=False, page=None)
        elif url := history_url(self.view.get_uri()):
            location = dict(kind="web", url=urlsplit(url)._replace(query="", fragment="").geturl())
        else:
            location = {"kind": "start"}
        if self.last_location != location:
            self.last_location = location
            self.send("location", location=location)

    def restore(self, location):
        if not self.host.root:
            return
        kind = location["kind"]
        if kind == "library":
            self.toggle_catalog()
        elif kind == "web" and web_url(location["url"]):
            self.navigate(location["url"])
        elif kind == "pdf":
            # Even a previously granted path can have been deleted or replaced.
            path = location["path"]
            if not Path(path).is_absolute() or not self.allow_pdf(path):
                self.send("location", location={"kind": "start"})
                return
            if location["reader"]:
                self.pending_reader = (self.pdf_uri, location["page"])
            self.navigate(self.pdf_uri)

    def page_title(self):
        parts = urlsplit(self.view.get_uri() or "")
        fallback = Path(unquote(parts.path)).name if parts.scheme == "file" else parts.hostname
        return " ".join((self.view.get_title() or fallback or "新标签页").split())[:160]

    def title(self, *_):
        self.publish_location()
        page_title = self.page_title()
        title = self.catalog.tab_title if self.catalog and self.catalog.active else page_title
        if title != self.last_title:
            self.last_title = title
            self.send("title", title=title)
        if (self.visit and self.view.get_title()
                and history_url(self.view.get_uri()) == self.visit[0]):
            try:
                self.host.library.update_title(self.visit, page_title)
            except sqlite3.Error:
                self.message("无法保存网页标题。")

    def edited(self, *_):
        self.editing = True

    def restore_address(self, *_):
        self.editing = False
        self.uri()

    def uri(self, *_):
        self.publish_location()
        self.paper_button.set_visible(self.pdf_path() is not None)
        self.update_star()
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
        if event == WebKit2.LoadEvent.STARTED:
            if not (self.catalog and self.catalog.active) and not self.leave_paper():
                self.view.stop_loading()
                return
            self.navigation += 1
            self.loaded = False
            self.visit = None
        elif event == WebKit2.LoadEvent.COMMITTED:
            self.loaded = True
        elif not busy:
            if self.pending_reader and self.view.get_uri() == self.pending_reader[0]:
                _, page = self.pending_reader
                self.pending_reader = None
                if self.loaded and not (self.catalog and self.catalog.active):
                    self.toggle_paper(start_page=page)
            self.paper_button.set_visible(self.pdf_path() is not None)
            self.title()
            self.update_star()
            if self.loaded:
                try:
                    self.visit = self.host.library.visit(self.view.get_uri(), self.page_title())
                    self.host.refresh_libraries()
                except sqlite3.Error:
                    self.message("无法保存浏览历史。")

    def failed(self, _, event, url, error):
        self.loaded = False
        if not (error.matches(WebKit2.network_error_quark(), WebKit2.NetworkError.CANCELLED)
                or error.matches(WebKit2.policy_error_quark(),
                                 WebKit2.PolicyError.FRAME_LOAD_INTERRUPTED_BY_POLICY_CHANGE)):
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

    def pdf_path(self):
        uri = (self.view.get_uri() or "").split("#", 1)[0]
        if uri in self.local_pdfs:
            return Path(unquote(urlsplit(uri).path))
        return None

    def toggle_catalog(self):
        if not self.host.root:
            self.message("请通过 zed-personal 启动，以便在本地保存论文索引。")
            return
        if self.catalog and self.catalog.active:
            if self.paper:
                self.leave_paper()
            else:
                self.catalog.hide()
            return
        path = self.pdf_path()
        if not self.leave_paper():
            return
        if self.library.box.get_visible():
            self.library.hide()
        self.hide_find()
        if self.catalog is None:
            try:
                self.catalog = PaperLibrary(self)
            except sqlite3.Error:
                self.message("无法打开论文库，请检查本地数据库。")
                return
        self.catalog.show(path)

    def leave_paper(self):
        if self.paper:
            if not self.paper.close():
                return False
            self.paper = None
            if self.catalog and self.catalog.active:
                self.catalog.resume()
                return True
            self.paper_button.set_label(" 论文 ")
            self.view.show()
            self.view.grab_focus()
        return True

    def toggle_paper(self, *, start_page=None):
        if self.paper:
            self.leave_paper()
            return
        path = self.pdf_path()
        if not path or not self.loaded or self.view.is_loading():
            self.message("请先在地址栏输入本地 PDF 绝对路径，待加载完成后打开论文工作台。")
            return
        if not self.host.root:
            self.message("请通过 zed-personal 启动，以便在本地保存笔记和批注。")
            return
        if self.library.box.get_visible():
            self.library.hide()
        self.hide_find()
        self.view.hide()
        self.paper_button.set_label(" 预览 ")
        self.paper = PaperDesk(self, path, start_page=start_page)
        self.paper.start()

    def history(self, offset):
        if not self.leave_paper():
            return
        if self.library.box.get_visible():
            self.library.hide()
            return
        item = self.view.get_back_forward_list().get_nth_item(offset)
        if item:
            url = item.get_uri()
            if not url.startswith("file:") or self.allow_pdf(unquote(urlsplit(url).path)):
                self.view.go_to_back_forward_list_item(item)

    def reload(self, bypass=None):
        if not self.leave_paper():
            return
        if bypass is None and self.view.is_loading():
            self.view.stop_loading()
            return
        url = self.view.get_uri() or ""
        if url.startswith("file:"):
            path = Path(unquote(urlsplit(url).path))
            if not self.allow_pdf(path) or self.pdf_uri != path.as_uri():
                self.pdf_uri = None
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
        if not self.leave_paper():
            return
        if self.library.box.get_visible():
            self.library.hide()
        self.editing = False
        self.view.grab_focus()
        self.view.load_uri(url)

    def focus(self):
        self.child.focus_x11(True)
        if self.catalog and self.catalog.active:
            self.catalog.focus()
            return
        self.restore_address()
        self.address.grab_focus()
        self.address.select_region(-1, 0)

    def show_find(self):
        if self.paper:
            self.message("请返回 PDF 预览使用查找。")
            return
        if self.library.box.get_visible():
            self.library.filter.grab_focus()
            self.library.filter.select_region(0, -1)
            return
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
        shortcuts = {
            (False, Gdk.KEY_o): "switch_mode",
            (False, Gdk.KEY_v): "open_servers",
            (False, Gdk.KEY_n): "open_personal",
            (True, Gdk.KEY_d): "open_writing",
            (True, Gdk.KEY_t): "compile_latex",
        }
        action = shortcuts.get((bool(shift), key))
        if control and alt and action:
            self.child.focus_x11(False)
            self.send(action)
        elif control and alt and key == Gdk.KEY_k:
            self.toggle_catalog()
        elif self.catalog and self.catalog.active and self.catalog.key(key, control, shift, alt):
            return True
        elif control and alt and key == Gdk.KEY_p:
            self.toggle_paper()
        elif self.paper and self.paper.key(key, control, shift, alt):
            return True
        elif key == Gdk.KEY_F6:
            self.child.focus_x11(False)
        elif key == Gdk.KEY_Escape:
            if self.library.box.get_visible():
                self.library.hide()
            elif self.findbar.get_visible():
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
            self.send("new", url="")
        elif key == Gdk.KEY_w:
            self.send("close")
        elif key in (Gdk.KEY_Tab, Gdk.KEY_ISO_Left_Tab):
            self.send("previous" if shift else "next")
        elif key == Gdk.KEY_p and shift:
            self.child.focus_x11(False)
            self.send("palette")
        elif key == Gdk.KEY_d:
            self.bookmark()
        elif key == Gdk.KEY_s and not shift and not alt:
            self.download_page()
        elif key == Gdk.KEY_o and shift:
            self.library.show(False)
        elif key == Gdk.KEY_h:
            self.library.show(True)
        elif key == Gdk.KEY_a and shift:
            self.ask()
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
            focus = args.pop("focus", True)
            if self.child.attach(**args):
                if focus:
                    self.focus()
                else:
                    self.child.focus_x11(False)
        elif op == "hide":
            self.child.focus_x11(False)
            self.window.hide()
        elif op == "restore":
            self.restore(args["location"])
        elif op == "paper_library":
            self.toggle_catalog()
        elif op == "refresh_pdf" and self.pdf_path() and not self.paper:
            # Navigation consumes the one-time file grant, even for the same URI.
            self.reload(bypass=True)
        elif op == "focus":
            self.focus()
        elif op == "blur":
            self.child.focus_x11(False)
        elif op == "notice":
            self.message(args["text"])
        elif op == "navigate" and web_url(args["url"]):
            self.navigate(args["url"])


class BrowserHost:
    def __init__(self, parent):
        self.tabs = {}
        self.buffer = bytearray()
        self.root = profile_path(parent)
        if self.root is None:
            self.context = WebKit2.WebContext.new_ephemeral()
        else:
            self.lock = (self.root / ".lock").open("a")
            try:
                fcntl.flock(self.lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                raise RuntimeError("另一进程正在使用这份浏览器数据，请关闭后重试。") from None
            manager = WebKit2.WebsiteDataManager(
                base_data_directory=str(self.root / "data"),
                base_cache_directory=str(self.root / "cache"),
            )
            manager.get_cookie_manager().set_persistent_storage(
                str(self.root / "cookies.sqlite3"), WebKit2.CookiePersistentStorage.SQLITE
            )
            self.context = WebKit2.WebContext.new_with_website_data_manager(manager)
        self.context.set_sandbox_enabled(True)
        if not self.context.get_sandbox_enabled():
            raise RuntimeError("无法启用 WebKit 沙箱。")
        self.context.connect("download-started", self.download)
        self.library = Library(self.root)
        self.catalog = PaperCatalog(self.library.db)
        if self.root:
            self.catalog.initialize()

    def download(self, _, download):
        for browser in self.tabs.values():
            if download.get_web_view() == browser.view:
                browser.downloads.started(download)
                return
        download.connect("decide-destination", lambda *_: True)
        download.cancel()

    def refresh_libraries(self):
        for browser in self.tabs.values():
            browser.update_star()
            if browser.library.box.get_visible():
                browser.library.render(browser.library.offset)

    def command(self, tab, op, **args):
        if tab not in self.tabs:
            if op != "show":
                return
            self.tabs[tab] = Browser(self, tab)
        if op == "dispose":
            self.tabs.pop(tab).close()
        else:
            self.tabs[tab].command(op, **args)

    def read(self, *_):
        try:
            chunk = os.read(0, 65536)
            if not chunk:
                Gtk.main_quit()
                return False
            self.buffer.extend(chunk)
            while b"\n" in self.buffer:
                line, _, self.buffer = self.buffer.partition(b"\n")
                packet = json.loads(line)
                try:
                    self.command(**packet)
                except Exception as error:
                    send(packet["tab"], "error", message=str(error))
        except Exception as error:
            fatal(error)
            return False
        return True

    def close(self):
        for tab in list(self.tabs):
            self.tabs.pop(tab).close()
        self.library.db.close()


def main():
    global output, Gdk, GdkPixbuf, GdkX11, GLib, Gtk, Pango, WebKit2
    os.umask(0o077)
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
        from gi.repository import Gdk, GdkPixbuf, GdkX11, GLib, Gtk, Pango, WebKit2
    except (ImportError, ValueError) as error:
        send(0, "error", message=f"需要安装 GTK 3 和 WebKit2 4.1 的 Python GI 支持。{error}")
        return 1
    try:
        if not Gtk.init_check()[0]:
            raise RuntimeError("无法连接到 X11 显示。")
        provider = Gtk.CssProvider()
        provider.load_from_data(STYLE)
        Gtk.StyleContext.add_provider_for_screen(
            Gdk.Screen.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        )
        Gtk.Settings.get_default().set_property("gtk-application-prefer-dark-theme", True)
        host = BrowserHost(sys.argv[1])
        GLib.io_add_watch(0, GLib.PRIORITY_DEFAULT, GLib.IO_IN | GLib.IO_HUP | GLib.IO_ERR, host.read)
        try:
            Gtk.main()
        finally:
            host.close()
    except Exception as error:
        send(0, "error", message=str(error))
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
