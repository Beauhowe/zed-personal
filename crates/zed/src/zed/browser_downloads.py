"""Embedded in the WebKit process alongside browser_webkit.py."""

import os
from pathlib import Path
import tempfile
import unicodedata
from urllib.parse import urlsplit


def download_name(suggestion):
    name = (suggestion or "").replace("\\", "/").rsplit("/", 1)[-1]
    name = "".join("_" if unicodedata.category(c).startswith("C") else c for c in name)
    name = " ".join(name.split()).strip(" .-") or "download"
    # Leave room for a collision suffix and keep the actual extension visible.
    if len(name.encode()) > 200:
        suffix = Path(name).suffix
        if len(suffix.encode()) > 60:
            suffix = ".download"
        name = name.encode()[:140].decode(errors="ignore") + suffix
    return name


def download_path(folder, suggestion):
    name = download_name(suggestion)
    path = folder / name
    for index in range(1000):
        target = path if not index else folder / f"{path.stem} ({index}){path.suffix}"
        if not os.path.lexists(target):
            return target
    raise FileExistsError("Too many matching downloads")


class Downloads:
    def __init__(self, browser, layout):
        from gi.repository import Pango

        self.browser = browser
        self.active = self.target = self.staging = None
        self.closed = False
        self.bar = Gtk.Box(spacing=6)
        self.bar.get_style_context().add_class("toolbar")
        self.bar.add(Gtk.Image.new_from_icon_name("folder-download-symbolic", Gtk.IconSize.MENU))
        self.label = Gtk.Label(xalign=0, ellipsize=Pango.EllipsizeMode.MIDDLE)
        self.bar.pack_start(self.label, True, True, 0)
        self.save = Gtk.Button(label="保存", width_request=46)
        self.stop = Gtk.Button(label="取消", width_request=46)
        self.save.connect("clicked", self.accept)
        self.stop.connect("clicked", self.cancel)
        self.bar.add(self.save)
        self.bar.add(self.stop)
        layout.add(self.bar)
        self.bar.show_all()
        self.bar.set_no_show_all(True)
        self.bar.hide()

    def response(self, decision):
        response = decision.get_response()
        if not web_url(response.get_uri()):
            return False
        headers = response.get_http_headers()
        disposition = (headers.get_one("Content-Disposition") if headers else None) or ""
        attachment = disposition.split(";", 1)[0].strip().lower() == "attachment"
        if decision.is_mime_type_supported() and not attachment:
            return False
        if not decision.is_main_frame_main_resource():
            decision.ignore()
        elif not 200 <= response.get_status_code() < 300:
            decision.ignore()
            self.browser.message("下载请求失败，请检查网址或登录状态。")
        elif self.active:
            decision.ignore()
            self.browser.message("请先完成或取消当前下载。")
        else:
            decision.download()
        return True

    def started(self, download):
        # The default handler writes into Downloads. Always consume the signal,
        # even if the main handler raises or the tab closes first.
        download.connect("decide-destination", self.decide)
        download.connect("decide-destination", lambda *_: True)
        if self.closed or self.active or not web_url(download.get_request().get_uri()):
            download.cancel()
            if not self.closed:
                self.browser.message("仅支持 HTTP(S)，每个标签页同时限一个下载。")
            return
        self.active = download
        download.set_allow_overwrite(False)
        download.connect("notify::estimated-progress", self.progress)
        download.connect("failed", self.failed)
        download.connect("finished", self.finished)
        self.label.set_text("正在等待下载信息…")
        self.label.set_tooltip_text(None)
        self.stop.set_label("取消")
        self.save.hide()
        self.bar.show()

    def decide(self, download, suggestion):
        if download != self.active:
            return True
        response = download.get_response()
        if (WebKit2.get_major_version(), WebKit2.get_minor_version()) < (2, 40):
            self.cancel()
            self.browser.message("下载确认需要 WebKitGTK 2.40 或更新版本。")
            return True
        if not response or not web_url(response.get_uri()) or not 200 <= response.get_status_code() < 300:
            self.cancel()
            self.browser.message("下载地址或响应无效。")
            return True
        try:
            directory = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD)
            folder = Path(directory) if directory else Path.home() / "Downloads"
            if not folder.is_absolute() or folder == Path.home():
                folder = Path.home() / "Downloads"
            self.target = download_path(folder, suggestion)
        except (OSError, ValueError, RuntimeError):
            self.cancel()
            self.browser.message("无法确定下载目录或文件名。")
            return True
        size = response.get_content_length()
        prefix = f"{GLib.format_size(size)} · " if 0 < size < 2**63 else ""
        origin = urlsplit(response.get_uri()).netloc
        self.label.set_text(f"{origin} · {prefix}{self.target.name}")
        self.label.set_tooltip_text(f"{origin}\n将保存到 {self.target}")
        self.save.show()
        # WebKitGTK 2.40+ waits until set_destination() or cancel().
        return True

    def accept(self, *_):
        if not self.active or self.staging or not self.target:
            return
        self.save.hide()
        try:
            self.target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            # Only expose completed files. A same-filesystem link at completion
            # also prevents a concurrent download from overwriting our target.
            self.staging = tempfile.TemporaryDirectory(prefix=".zed-", dir=self.target.parent)
            destination = Path(self.staging.name) / "payload"
            self.label.set_text(f"正在下载 · {self.target.name}")
            self.active.set_destination(destination.as_uri())
        except (OSError, ValueError):
            self.cancel()
            self.browser.message("下载失败，请检查目录权限和可用空间。")

    def progress(self, download, *_):
        if download == self.active and self.staging:
            percent = download.get_estimated_progress()
            self.label.set_text(f"正在下载 {percent:.0%} · {self.target.name}")

    def failed(self, download, _error):
        if download == self.active:
            self.reset()
            self.browser.message("下载失败，请检查网络和下载目录。")

    def finished(self, download):
        # WebKit emits finished after failed, including cancellation.
        if download != self.active:
            return
        target = self.target
        try:
            if not self.staging:
                self.browser.message("下载未保存。")
                return
            os.link(Path(self.staging.name) / "payload", target)
        except FileExistsError:
            self.browser.message("同名文件已存在，请重新下载。")
            return
        except OSError:
            self.browser.message("无法保存文件，请检查下载目录。")
            return
        finally:
            self.reset()
        self.label.set_text(f"已保存到 {target}")
        self.label.set_tooltip_text(str(target))
        self.stop.set_label("关闭")
        self.save.hide()
        self.bar.show()

    def reset(self):
        self.bar.hide()
        self.active = self.target = None
        if self.staging:
            staging, self.staging = self.staging, None
            try:
                staging.cleanup()
            except OSError:
                if not self.closed:
                    self.browser.message("下载临时文件未能清理。")

    def cancel(self, *_):
        download = self.active
        self.reset()
        if download:
            download.cancel()

    def close(self):
        self.closed = True
        self.cancel()
