"""Private paper reading tools, embedded in the browser helper by Zed."""

from dataclasses import dataclass
import hashlib
import json
import math
import os
from pathlib import Path
import re
import sqlite3
import stat
import struct
import subprocess
import sys
import threading
from xml.etree import ElementTree


class PaperError(Exception):
    pass


def offline_sandbox():
    # Both workers receive their input over stdin, without access to the network,
    # browser profile, session bus, display or project directory.
    return [
        "/usr/bin/bwrap", "--die-with-parent", "--new-session", "--unshare-all",
        "--ro-bind", "/usr", "/usr", "--symlink", "usr/lib", "/lib",
        "--symlink", "usr/lib64", "/lib64", "--dev", "/dev", "--proc", "/proc",
        "--tmpfs", "/tmp", "--clearenv", "--setenv", "LANG", "C.UTF-8",
    ]


def run_poppler(stream, program, *args):
    command = [
        "/usr/bin/prlimit", "--as=1073741824", "--fsize=33554432", "--cpu=20", "--",
        *offline_sandbox(), "--ro-bind", "/etc/fonts", "/etc/fonts",
        "--ro-bind-try", "/var/cache/fontconfig", "/var/cache/fontconfig",
        "/usr/bin/" + program, *args,
    ]
    stream.seek(0)
    try:
        with os.fdopen(os.memfd_create("zed-paper"), "w+b") as output:
            subprocess.run(command, stdin=stream, stdout=output, stderr=subprocess.DEVNULL,
                           timeout=25, check=True)
            output.seek(0)
            return output.read()
    except FileNotFoundError as error:
        raise PaperError("请安装 poppler-utils、bubblewrap 和 util-linux。") from error
    except subprocess.SubprocessError as error:
        raise PaperError("解析失败。请检查 PDF 是否损坏或加密，以及 Poppler 和沙箱是否可用。") from error


def file_identity(stream):
    info = os.fstat(stream.fileno())
    if not stat.S_ISREG(info.st_mode) or info.st_size > 256 * 1024 * 1024:
        raise PaperError("论文工作台支持不超过 256 MiB 的常规 PDF 文件。")
    return info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def open_paper(path):
    if not path.is_absolute() or path.suffix.lower() != ".pdf":
        raise PaperError("请从地址栏打开本地 PDF。")
    return os.fdopen(os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb")


class PaperFile:
    def __init__(self, path):
        self.path = path
        with open_paper(path) as stream:
            self.identity = file_identity(stream)
            if stream.read(5) != b"%PDF-":
                raise PaperError("文件不是有效的 PDF。")
            stream.seek(0)
            digest = hashlib.sha256()
            while data := stream.read(1024 * 1024):
                digest.update(data)
            self.digest = digest.hexdigest()
            self.info = info = run_poppler(stream, "pdfinfo", "-isodates", "-")
            pages = re.search(rb"^Pages:\s+(\d+)", info, re.M)
            if not pages or len(pages[1]) > 6 or not 1 <= int(pages[1]) <= 100000:
                raise PaperError("未找到可读取的 PDF 页面。")
            self.count = int(pages[1])
            self.check(stream)

    def check(self, stream):
        if file_identity(stream) != self.identity:
            raise PaperError("文件已变化，请重新打开论文工作台。")

    def read_page(self, page):
        if not 1 <= page <= self.count:
            raise PaperError("页码超出范围。")
        with open_paper(self.path) as stream:
            self.check(stream)
            options = ("-f", str(page), "-l", str(page), "-cropbox")
            png = run_poppler(stream, "pdftoppm", *options, "-scale-to", "2100", "-singlefile", "-png", "-")
            xml = run_poppler(stream, "pdftotext", *options, "-enc", "UTF-8", "-bbox-layout", "-", "-")
            self.check(stream)
        if len(png) < 24 or not png.startswith(b"\x89PNG\r\n\x1a\n"):
            raise PaperError("无法渲染当前页。")
        dimensions = struct.unpack(">II", png[16:24])
        if not all(0 < size <= 2101 for size in dimensions):
            raise PaperError("当前页面的图像尺寸异常。")
        return png, page_words(xml, dimensions)


@dataclass(frozen=True)
class PaperWord:
    text: str
    block: int
    line: int
    box: tuple


def page_words(xml, dimensions=None):
    # Only parse the page, never PDF metadata or the enclosing HTML doctype.
    start, end = xml.find(b"<page "), xml.find(b"</page>")
    if start < 0 or end <= start:
        return []
    try:
        page = ElementTree.fromstring(re.sub(rb"[\0-\x08\x0b\x0c\x0e-\x1f]", b"", xml[start:end + 7]))
        width, height = float(page.attrib["width"]), float(page.attrib["height"])
        if not (0 < width < math.inf and 0 < height < math.inf):
            return []
        # Poppler reports unrotated PDF dimensions but rotated word coordinates.
        if dimensions and (dimensions[0] > dimensions[1]) != (width > height):
            width, height = height, width
        words = []
        line_start = None
        for block_index, block in enumerate(page.iter("block")):
            line_index = 0
            for line in block.iter("line"):
                first_word = True
                for node in line.iter("word"):
                    box = tuple(float(node.attrib[key]) / size for key, size in (
                        ("xMin", width), ("yMin", height), ("xMax", width), ("yMax", height)
                    ))
                    if not node.text or not all(math.isfinite(n) for n in box):
                        continue
                    left, top, right, bottom = box
                    if not (max(0, left) < min(1, right) and max(0, top) < min(1, bottom)):
                        continue
                    # Some generators emit a separate block for every typeset line.
                    # Rejoin unfinished prose only across aligned, adjacent lines.
                    if first_word:
                        first_word = False
                        if words and line_index == 0 and line_start is not None:
                            prev = words[-1]
                            gap = top - prev.box[3]
                            line_height = bottom - top
                            if (abs(left - line_start) < 0.02 and -0.15 * line_height <= gap < 0.75 * line_height
                                    and prev.box[2] - line_start > 0.18 and node.text[0].islower()
                                    and not prev.text.endswith((".", "?", "!", ":", "。"))):
                                block_index = prev.block
                                line_index = prev.line + 1
                        line_start = left
                    words.append(PaperWord(node.text, block_index, line_index, box))
                line_index += 1
        return words
    except (ElementTree.ParseError, KeyError, ValueError):
        return []


def paragraphs(words):
    result = []
    previous = None
    for word in words:
        if previous is None or word.block != previous.block:
            result.append(word.text)
        elif previous.line != word.line and result[-1].endswith("-") and word.text[0].islower():
            result[-1] = result[-1][:-1] + word.text
        else:
            space = "" if previous.text[-1] >= "\u3000" and word.text[0] >= "\u3000" else " "
            result[-1] += space + word.text
        previous = word
    return result


def paper_text(words, first, last):
    return "\n\n".join(paragraphs(words[first:last + 1]))


@dataclass(frozen=True)
class Annotation:
    page: int
    first: int
    last: int
    quote: str
    note: str

    def matches(self, words):
        return (0 <= self.first <= self.last < len(words)
                and self.quote == paper_text(words, self.first, self.last))


class PaperStore:
    def __init__(self, database, digest, *, initialize=True):
        self.db = database
        self.doc = digest
        if initialize:
            self.ensure_schema(database)

    @staticmethod
    def ensure_schema(database):
        database.execute("""CREATE TABLE IF NOT EXISTS paper_notes (
            doc TEXT PRIMARY KEY, body TEXT NOT NULL DEFAULT '', page INTEGER NOT NULL DEFAULT 1)""")
        database.execute("""CREATE TABLE IF NOT EXISTS paper_marks (
            doc TEXT NOT NULL, page INTEGER NOT NULL, first INTEGER NOT NULL, last INTEGER NOT NULL,
            quote TEXT NOT NULL, note TEXT NOT NULL, PRIMARY KEY(doc, page, first, last))""")

    def state(self):
        return self.db.execute("SELECT body,page FROM paper_notes WHERE doc=?", (self.doc,)).fetchone() or ("", 1)

    def position(self, page):
        with self.db:
            self.db.execute("INSERT INTO paper_notes(doc,page) VALUES(?,?) "
                            "ON CONFLICT(doc) DO UPDATE SET page=excluded.page", (self.doc, page))

    def save_notes(self, before, after):
        if len(after) > 65536:
            raise PaperError("论文笔记上限为 65,536 个字符。")
        with self.db:
            self.db.execute("INSERT OR IGNORE INTO paper_notes(doc) VALUES(?)", (self.doc,))
            if not self.db.execute("UPDATE paper_notes SET body=? WHERE doc=? AND body=?",
                                   (after, self.doc, before)).rowcount:
                raise PaperError("其他标签已更新笔记，请先复制当前输入，再重新读取。")

    def marks(self):
        rows = self.db.execute("SELECT page,first,last,quote,note FROM paper_marks "
                               "WHERE doc=? ORDER BY page,first,last", (self.doc,))
        return [Annotation(*row) for row in rows]

    def save_mark(self, mark, previous):
        if not mark.quote or len(mark.quote) > 12000 or len(mark.note) > 8192:
            raise PaperError("选文上限为 12,000 字符，批注上限为 8,192 字符。")
        params = (self.doc, mark.page, mark.first, mark.last, mark.quote, mark.note)
        with self.db:
            if previous is None:
                changed = self.db.execute("INSERT OR IGNORE INTO paper_marks VALUES(?,?,?,?,?,?)", params)
            else:
                changed = self.db.execute("UPDATE paper_marks SET note=? WHERE doc=? AND page=? "
                                          "AND first=? AND last=? AND quote=? AND note=?",
                                          (mark.note, *params[:-1], previous.note))
            if not changed.rowcount:
                raise PaperError("其他标签已修改这条批注，请重新读取核对。")

    def remove(self, mark):
        with self.db:
            if not self.db.execute("DELETE FROM paper_marks WHERE doc=? AND page=? AND first=? "
                                   "AND last=? AND quote=? AND note=?",
                                   (self.doc, mark.page, mark.first, mark.last, mark.quote, mark.note)).rowcount:
                raise PaperError("批注已变化，请重新读取核对。")




def translate_paper(base, script, texts):
    python = base / "venv/bin/python"
    if not python.is_file() or not (base / "model/model.bin").is_file():
        raise PaperError("请先在个人版源码目录运行 script/setup-paper-translator 安装离线英译中模型。")
    if sum(map(len, texts)) > 24000:
        raise PaperError("单次翻译上限为 24,000 字符，请缩短选文。")
    try:
        process = subprocess.run(
            [*offline_sandbox(), "--ro-bind", str(base), "/translator",
             "/translator/venv/bin/python", "-I", "-B", "-c", script, "/translator"],
            input=json.dumps(texts, ensure_ascii=False).encode(),
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, timeout=90, check=True,
        )
        result = json.loads(process.stdout)
        if (not isinstance(result, list) or len(result) != len(texts)
                or not all(isinstance(line, str) for line in result)):
            raise ValueError()
        return result
    except subprocess.TimeoutExpired as error:
        raise PaperError("翻译超时，请改用较短的选文。") from error
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        raise PaperError("离线翻译失败，请检查本机模型或缩短选文。") from error


class PaperCanvas:
    """A fixed-resolution page with a scaled copy and transient selection overlay."""

    def __init__(self, report):
        self.report = report
        self.words = []
        self.marked = []
        self.selection = None
        self.anchor = None
        self.zoom = 1.0
        self.source = self.scaled = None
        self.scroll = Gtk.ScrolledWindow()
        self.scroll.set_min_content_width(120)
        self.events = Gtk.EventBox(can_focus=True, halign=Gtk.Align.CENTER, valign=Gtk.Align.START)
        self.image = Gtk.Image()
        self.events.add(self.image)
        self.scroll.add(self.events)
        self.events.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON1_MOTION_MASK
                               | Gdk.EventMask.BUTTON_RELEASE_MASK)
        self.events.connect("button-press-event", self.press)
        self.events.connect("motion-notify-event", self.drag)
        self.events.connect("button-release-event", self.release)
        self.resize_id = None
        self.scroll.connect("size-allocate", self.resize)
        self.scroll.connect("destroy", self.cancel_resize)

    def cancel_resize(self, *_):
        if self.resize_id is not None:
            GLib.source_remove(self.resize_id)
            self.resize_id = None

    def resize(self, *_):
        # Replacing an image inside size-allocate can leave the old EventBox
        # allocation clipped when GPUI opens a second pane.
        if self.resize_id is None:
            self.resize_id = GLib.idle_add(self.fit_after_layout)

    def fit_after_layout(self):
        self.resize_id = None
        self.fit()

    def load(self, png, words):
        loader = GdkPixbuf.PixbufLoader.new_with_type("png")
        loader.write(png)
        loader.close()
        self.source = loader.get_pixbuf()
        self.words = words
        self.marked = []
        self.scaled = self.anchor = self.selection = None
        self.fit()
        self.scroll.get_vadjustment().set_value(0)
        self.scroll.get_hadjustment().set_value(0)
        self.events.grab_focus()

    def fit(self):
        if self.source is None:
            return
        width = min(4000, max(100, int((self.scroll.get_allocated_width() - 14) * self.zoom)))
        height = max(1, round(width * self.source.get_height() / self.source.get_width()))
        if height > 6000:
            width, height = max(1, round(width * 6000 / height)), 6000
        if self.scaled and self.scaled.get_width() == width:
            return
        self.scaled = self.source.scale_simple(width, height, GdkPixbuf.InterpType.BILINEAR)
        self.paint()

    def adjust(self, delta):
        self.zoom = min(3, max(0.5, self.zoom + delta)) if delta else 1.0
        self.fit()

    def paint(self):
        if not self.scaled:
            return
        shown = self.scaled.copy()
        width, height = shown.get_width(), shown.get_height()
        color = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, False, 8, 1, 1)

        def shade(first, last, tint):
            color.fill(tint)
            for word in self.words[first:last + 1]:
                left, top, right, bottom = word.box
                x, y = max(0, int(left * width)), max(0, int(top * height))
                w, h = min(width, math.ceil(right * width)) - x, min(height, math.ceil(bottom * height)) - y
                if w > 0 and h > 0:
                    color.composite(shown, x, y, w, h, x, y, w, h, GdkPixbuf.InterpType.NEAREST, 106)

        for mark in self.marked:
            shade(mark.first, mark.last, 0xFFAB46FF if mark.note else 0xFFDB23FF)
        if self.selection:
            shade(*self.selection, 0x519AFFFF)
        self.image.set_from_pixbuf(shown)

    def hit(self, event):
        if not self.scaled:
            return None
        width, height = self.scaled.get_width(), self.scaled.get_height()
        best, distance = None, 12
        for index, word in enumerate(self.words):
            left, top, right, bottom = word.box
            dx = max(left * width - event.x, event.x - right * width, 0)
            dy = max(top * height - event.y, event.y - bottom * height, 0)
            if dx + dy < distance:
                best, distance = index, dx + dy
                if not distance:
                    break
        return best

    def select(self, pair):
        self.selection = pair
        self.paint()
        self.report()

    def press(self, _, event):
        if event.button != 1:
            return False
        self.events.grab_focus()
        self.anchor = index = self.hit(event)
        if index is None:
            self.select(None)
        elif event.type == Gdk.EventType.DOUBLE_BUTTON_PRESS:
            block = self.words[index].block
            indices = [i for i, word in enumerate(self.words) if word.block == block]
            self.anchor = None
            self.select((indices[0], indices[-1]))
        else:
            self.select((index, index))
        return True

    def drag(self, _, event):
        if self.anchor is not None:
            target = self.hit(event)
            if target is not None:
                pair = (min(self.anchor, target), max(self.anchor, target))
                if self.selection != pair:
                    self.select(pair)
        return True

    def release(self, _, event):
        self.drag(None, event)
        self.anchor = None
        return True

    def text(self):
        return paper_text(self.words, *self.selection) if self.selection else ""


def paper_label(text, style="detail"):
    label = Gtk.Label(label=text, xalign=0, ellipsize=Pango.EllipsizeMode.END)
    label.get_style_context().add_class(style)
    return label


def paper_button(row, text, callback, accent=False):
    button = Gtk.Button(label=text)
    if accent:
        button.get_style_context().add_class("accent")
    button.set_focus_on_click(False)
    button.connect("clicked", lambda _: callback())
    row.add(button)
    return button


def paper_editor(box, editable=True, expand=True):
    editor = Gtk.TextView(wrap_mode=Gtk.WrapMode.WORD_CHAR, editable=editable,
                          cursor_visible=editable, left_margin=12, right_margin=12,
                          top_margin=10, bottom_margin=10, pixels_below_lines=4)
    scroll = Gtk.ScrolledWindow()
    scroll.add(editor)
    scroll.set_min_content_height(92)
    box.pack_start(scroll, expand, True, 0)
    return editor


def editor_text(editor):
    buffer = editor.get_buffer()
    return buffer.get_text(*buffer.get_bounds(), False)


class PaperDesk:
    def __init__(self, browser, path, *, expected=None, start_page=None, start_mark=None):
        self.expected = expected
        self.start_page = start_page
        self.start_mark = start_mark
        self.browser = browser
        self.path = path
        self.closed = self.loading = self.translating = False
        self.document = self.store = self.editing = self.previous = None
        self.page = self.request = 0
        self.body = ""
        self.marks = []
        self.box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
        self.box.get_style_context().add_class("paper")
        browser.layout.pack_start(self.box, True, True, 0)
        self.canvas = PaperCanvas(self.selection_changed)
        self.toolbar = Gtk.Box(spacing=3)
        self.toolbar.get_style_context().add_class("toolbar")
        self.box.add(self.toolbar)
        self.controls()
        self.panes = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
        self.box.pack_start(self.panes, True, True, 0)
        self.panes.pack1(self.canvas.scroll, True, True)
        self.tabs = Gtk.Notebook()
        self.panes.pack2(self.tabs, False, True)
        self.layout_width = 0
        self.panes.connect("size-allocate", self.layout_changed)
        self.sidebar()
        footer = Gtk.Box(spacing=4)
        self.status = paper_label("正在本地读取 PDF…")
        footer.pack_start(self.status, True, True, 0)
        self.reload = paper_button(footer, "重新读取", self.reload_records)
        self.reload.set_no_show_all(True)
        self.box.add(footer)
        self.box.show_all()
        self.toolbar.set_sensitive(False)
        self.tabs.set_sensitive(False)

    def controls(self):
        row = self.toolbar
        self.prev = self.browser.button(row, "go-previous", "上一页  Page Up", lambda: self.goto(self.page - 1))
        self.number = Gtk.Entry(width_chars=3, max_length=6, xalign=0.5)
        self.number.connect("activate", self.jump)
        row.add(self.number)
        self.count = Gtk.Label(label="/ –")
        row.add(self.count)
        self.next = self.browser.button(row, "go-next", "下一页  Page Down", lambda: self.goto(self.page + 1))
        self.browser.button(row, "zoom-out", "缩小  Ctrl+−", lambda: self.canvas.adjust(-0.2))
        self.browser.button(row, "zoom-in", "放大  Ctrl++", lambda: self.canvas.adjust(0.2))
        self.translate_word = paper_button(row, "选文翻译", lambda: self.translate(False), True)
        self.translate_page = paper_button(row, "整页双语", lambda: self.translate(True))
        paper_button(row, "高亮", lambda: self.annotate(True))
        paper_button(row, "批注", lambda: self.annotate(False))
        paper_button(row, "笔记", self.show_notes)
        paper_button(row, "问 AI", self.ask).get_style_context().add_class("ask")
        paper_button(row, "返回", self.browser.leave_paper)
        if not self.expected:
            paper_button(row, "论文库", self.browser.toggle_catalog)

    def layout_changed(self, panes, area):
        if area.width > 200 and self.layout_width != area.width:
            self.layout_width = area.width
            GLib.idle_add(self.position_sidebar)

    def position_sidebar(self):
        if not self.closed:
            sidebar = min(360, max(224, int(self.layout_width * 0.36)))
            self.panes.set_position(self.layout_width - sidebar)

    def section(self, title):
        panel = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin=9)
        self.tabs.append_page(panel, Gtk.Label(label=title))
        return panel

    def sidebar(self):
        bilingual = self.section("双语")
        self.heading = paper_label("离线英译中", "heading")
        bilingual.add(self.heading)
        self.result = paper_editor(bilingual, editable=False)
        buffer = self.result.get_buffer()
        buffer.create_tag("chinese", foreground="#a5ceff", pixels_below_lines=16)
        buffer.create_tag("original", foreground="#d7dfeb")
        self.instructions()

        annotations = self.section("批注")
        self.quote = paper_label("选中文字后点「批注」", "heading")
        annotations.add(self.quote)
        self.comment = paper_editor(annotations, expand=False)
        self.comment.set_sensitive(False)
        self.save_button = paper_button(annotations, "保存批注", self.save_comment, True)
        self.save_button.set_sensitive(False)
        self.summary = paper_label("全文标记")
        annotations.add(self.summary)
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        self.listing = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        scroll.add(self.listing)
        annotations.pack_start(scroll, True, True, 0)

        notes = self.section("笔记")
        notes.add(paper_label("整篇笔记  ·  仅保存在本机", "heading"))
        self.notes = paper_editor(notes)
        paper_button(notes, "保存笔记   Ctrl+S", self.save_notes, True)

    def instructions(self):
        self.result.get_buffer().set_text(
            "在左侧拖选文字，或双击选中一段。\n\n"
            "「选文翻译」只翻译选中的内容。\n「整页双语」按段落显示原文和译文。\n\n"
            "你也可以把选文高亮、加批注，或放入 Codex 草稿。\n\n"
            "翻译在本机完成。专业术语和公式请对照原文核实。"
        )


    def tell(self, text):
        self.status.set_text(text)
        self.status.set_tooltip_text(text)

    def background(self, work, done):
        def finish(result, error):
            if not self.closed:
                try:
                    done(result, error)
                except sqlite3.Error:
                    self.tell("无法读取或保存论文记录，请检查本地磁盘。")

        def run():
            try:
                result = work()
            except PaperError as error:
                GLib.idle_add(finish, None, str(error))
            except OSError:
                GLib.idle_add(finish, None, "本地文件不可用，请检查文件和依赖。")
            else:
                GLib.idle_add(finish, result, None)

        threading.Thread(target=run, daemon=True).start()

    def start(self):
        self.background(lambda: PaperFile(self.path), self.opened)

    def opened(self, document, error):
        if not error and self.expected and document.digest != self.expected:
            error = "文件内容与入库时不同，请重新导入，原笔记仍保留。"
        if error:
            self.browser.leave_paper()
            self.browser.message(error)
            return
        self.document = document
        self.count.set_text(f"/ {document.count}")
        self.store = PaperStore(self.browser.host.library.db, document.digest)
        self.body, page = self.store.state()
        self.notes.get_buffer().set_text(self.body)
        page = self.start_page or page
        self.goto(page if 1 <= page <= document.count else 1, self.start_mark)

    def jump(self, entry):
        try:
            page = int(entry.get_text())
        except ValueError:
            page = 0
        entry.set_text(str(self.page))
        self.goto(page)

    def goto(self, page, mark=None):
        if self.closed or self.loading or not self.document:
            return
        if not 1 <= page <= self.document.count:
            self.tell(f"请输入 1 到 {self.document.count} 之间的页码。")
            return
        if not self.flush_comment():
            return
        if page == self.page:
            if mark:
                self.locate(mark)
            return
        self.loading = True
        self.toolbar.set_sensitive(False)
        self.canvas.events.set_sensitive(False)
        self.tabs.set_sensitive(False)
        self.tell(f"正在读取第 {page} 页…")

        def loaded(result, error):
            self.loading = False
            self.toolbar.set_sensitive(True)
            self.canvas.events.set_sensitive(True)
            if error:
                self.tabs.set_sensitive(bool(self.page))
                if not self.page:
                    self.browser.leave_paper()
                    self.browser.message(error)
                else:
                    self.tell(error)
                return
            self.request += 1
            self.page = page
            self.number.set_text(str(page))
            self.prev.set_sensitive(page > 1)
            self.next.set_sensitive(page < self.document.count)
            self.canvas.load(*result)
            self.edit(None)
            self.tabs.set_sensitive(True)
            self.heading.set_text(f"第 {page} 页  ·  离线英译中")
            self.instructions()
            self.selection_changed()
            self.refresh_marks()
            self.store.position(page)
            if self.browser.host.root:
                self.browser.host.catalog.record_read(self.document.digest)
            if mark:
                self.locate(mark)

        self.background(lambda: self.document.read_page(page), loaded)

    def selection_changed(self):
        if not self.page:
            return
        if self.canvas.selection:
            self.tell(f"第 {self.page} 页   ·   已选 {len(self.canvas.text()):,} 字符    Ctrl+C 复制    Ctrl+Shift+A 问 AI")
        elif not self.canvas.words:
            self.tell("本页未检测到文字层，仍可阅读和记笔记。扫描件需先做 OCR。")
        else:
            self.tell("拖选文字   ·   双击选段   ·   Page Up / Down 翻页   ·   Ctrl+0 适合宽度")

    def selected(self):
        text = self.canvas.text()
        if not text.strip():
            self.tell("请先在左页拖选文字，或双击一个段落。")
            return ""
        return text

    def ask(self):
        if self.loading:
            return
        text = self.selected()
        if len(text) > 12000:
            self.tell("请将选文缩短至 12,000 字符以内。")
        elif text:
            self.browser.send("ask", text=text, page=self.page)
            self.tell("请在 Codex 中检查选文和问题，确认后手动发送。")

    def translate(self, whole):
        if self.translating or not self.canvas.words:
            self.selection_changed()
            return
        words = self.canvas.words
        if not whole:
            if not self.selected():
                return
            first, last = self.canvas.selection
            words = words[first:last + 1]
        texts = paragraphs(words)
        base = self.browser.host.root.parent / "paper-translator"
        self.tabs.set_current_page(0)
        self.translating = True
        self.translate_page.set_sensitive(False)
        self.translate_word.set_sensitive(False)
        self.heading.set_text(f"第 {self.page} 页  ·  {'整页双语' if whole else '选文翻译'}")
        buffer = self.result.get_buffer()
        buffer.set_text("正在本机翻译…")
        request = self.request

        def show(translations, error):
            self.translating = False
            self.translate_page.set_sensitive(True)
            self.translate_word.set_sensitive(True)
            if request != self.request:
                return
            if error:
                buffer.set_text(error)
                return
            buffer.set_text("")
            for source, target in zip(texts, translations):
                buffer.insert_with_tags_by_name(buffer.get_end_iter(), source + "\n", "original")
                if source != target:
                    buffer.insert_with_tags_by_name(buffer.get_end_iter(), target + "\n", "chinese")
            buffer.place_cursor(buffer.get_start_iter())
            self.result.scroll_to_mark(buffer.get_insert(), 0, True, 0, 0)

        self.background(lambda: translate_paper(base, sys.argv[2], texts), show)

    def refresh_marks(self):
        self.marks = self.store.marks()
        self.canvas.marked = [m for m in self.marks if m.page == self.page and m.matches(self.canvas.words)]
        self.canvas.paint()
        for row in self.listing.get_children():
            row.destroy()
        self.summary.set_text(f"全文标记  ·  {len(self.marks)} 处")
        for mark in self.marks:
            row = Gtk.Box(spacing=4)
            self.listing.add(row)
            jump = Gtk.Button()
            shown = (mark.note or mark.quote).replace("\n", " ")
            jump.add(paper_label(f"{mark.page}   {shown}", "heading" if mark.note else "detail"))
            jump.connect("clicked", lambda _, m=mark: self.goto(m.page, m))
            row.pack_start(jump, True, True, 0)
            delete = Gtk.Button(label="×", tooltip_text="删除标记")
            delete.connect("clicked", self.remove, mark)
            row.add(delete)
        self.listing.show_all()

    def remove(self, button, mark):
        if button.get_label() != "确认删除":
            button.set_label("确认删除")
            button.get_style_context().add_class("confirm")
            return
        try:
            self.store.remove(mark)
            if self.previous == mark:
                self.edit(None)
            self.refresh_marks()
            self.tell("已删除标记。")
        except (PaperError, sqlite3.Error) as error:
            self.failure(error)

    def locate(self, mark):
        if not mark.matches(self.canvas.words):
            self.tell("当前页文字与原标记不一致，无法定位。")
            return
        self.canvas.select((mark.first, mark.last))
        self.edit(mark, mark)

        def scroll():
            if self.closed or self.page != mark.page:
                return
            box = self.canvas.words[mark.first].box
            for adjustment, start, end, size in (
                (self.canvas.scroll.get_vadjustment(), box[1], box[3], self.canvas.scaled.get_height()),
                (self.canvas.scroll.get_hadjustment(), box[0], box[2], self.canvas.scaled.get_width()),
            ):
                visible = adjustment.get_value()
                if start * size < visible or end * size > visible + adjustment.get_page_size():
                    adjustment.set_value(max(0, start * size - 60))

        GLib.idle_add(scroll)

    def edit(self, mark, previous=None):
        self.editing = mark
        self.previous = previous
        quote = " ".join(mark.quote.split()) if mark else ""
        self.quote.set_text(f"第 {mark.page} 页   {quote}" if mark else "选中文字后点「批注」")
        self.quote.set_tooltip_text(mark.quote[:500] if mark else None)
        self.comment.get_buffer().set_text(mark.note if mark else "")
        self.comment.set_sensitive(bool(mark))
        self.save_button.set_sensitive(bool(mark))
        if mark:
            self.tabs.set_current_page(1)
            self.comment.grab_focus()

    def annotate(self, highlight):
        text = self.selected()
        if not text or not self.flush_comment():
            return
        first, last = self.canvas.selection
        previous = next((m for m in self.canvas.marked if m.first == first and m.last == last), None)
        mark = previous or Annotation(self.page, first, last, text, "")
        if highlight and not previous:
            try:
                self.store.save_mark(mark, None)
                self.refresh_marks()
            except (PaperError, sqlite3.Error) as error:
                self.failure(error)
                return
            previous = mark
        self.edit(mark, previous)
        if highlight:
            self.canvas.select(None)
            self.canvas.events.grab_focus()
            self.tell("高亮已保存。可以在右侧补充批注。")

    def reload_records(self):
        if self.reload.get_label() == "重新读取":
            self.reload.set_label("放弃未保存的笔记和批注并重新读取")
            return
        try:
            self.body, _ = self.store.state()
            self.notes.get_buffer().set_text(self.body)
            self.edit(None)
            self.refresh_marks()
        except sqlite3.Error as error:
            self.failure(error)
            return
        self.reload.set_label("重新读取")
        self.reload.hide()
        self.tell("已重新读取本地笔记和批注。")

    def failure(self, error):
        message = str(error) if isinstance(error, PaperError) else "无法保存论文记录，请检查本地磁盘。"
        self.reload.set_label("重新读取")
        self.reload.show()
        self.tell(message)
        self.browser.message(message)
        return False

    def save_comment(self):
        if not self.editing:
            self.tell("请先选文并点击「批注」。")
            return False
        current = self.editing
        mark = Annotation(current.page, current.first, current.last, current.quote, editor_text(self.comment))
        try:
            self.store.save_mark(mark, self.previous)
            self.editing = self.previous = mark
            self.refresh_marks()
        except (PaperError, sqlite3.Error) as error:
            return self.failure(error)
        self.tell("批注已保存。" if mark.note else "高亮已保存。")
        return True

    def flush_comment(self):
        return (not self.editing or self.editing.note == editor_text(self.comment)
                or self.save_comment())

    def show_notes(self):
        self.tabs.set_current_page(2)
        self.notes.grab_focus()

    def save_notes(self):
        after = editor_text(self.notes)
        if self.body != after:
            try:
                self.store.save_notes(self.body, after)
            except (PaperError, sqlite3.Error) as error:
                return self.failure(error)
            self.body = after
        self.tell("笔记已保存。")
        return True

    def flush(self):
        return self.flush_comment() and (self.body == editor_text(self.notes) or self.save_notes())

    def close(self, force=False):
        if not self.flush() and not force:
            return False
        self.closed = True
        self.box.destroy()
        return True

    def key(self, key, control, shift, alt):
        if control and key == Gdk.KEY_w:
            return not self.flush()
        if key == Gdk.KEY_Escape:
            self.canvas.select(None)
            self.canvas.events.grab_focus()
        elif not (control or alt or shift) and key in (Gdk.KEY_Page_Up, Gdk.KEY_Page_Down):
            if self.browser.address.is_focus() or self.notes.is_focus() or self.comment.is_focus():
                return False
            self.goto(self.page + (1 if key == Gdk.KEY_Page_Down else -1))
        elif not control or alt:
            return False
        elif key == Gdk.KEY_c and self.canvas.events.is_focus():
            text = self.selected()
            if text:
                Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).set_text(text, -1)
        elif key == Gdk.KEY_s and not shift:
            if self.loading or not self.page:
                return True
            if self.tabs.get_current_page() == 1:
                self.save_comment()
            elif self.tabs.get_current_page() == 2 and self.store:
                self.save_notes()
            else:
                self.tell("请切换到批注或笔记后保存。")
        elif key in (Gdk.KEY_plus, Gdk.KEY_equal, Gdk.KEY_minus, Gdk.KEY_0):
            self.canvas.adjust(0 if key == Gdk.KEY_0 else (-0.2 if key == Gdk.KEY_minus else 0.2))
        else:
            return False
        return True
