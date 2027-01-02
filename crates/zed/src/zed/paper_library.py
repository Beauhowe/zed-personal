"""Personal paper library, embedded alongside the GTK reader."""

from contextlib import closing
from functools import wraps
from pathlib import Path
import sqlite3
import threading

if __name__ != "__main__":
    from browser_paper import PaperError, PaperStore
    from paper_catalog import PaperCatalog
    from paper_index import index_paper, scan_papers


def import_papers(db, paths, cancelled, progress):
    files = scan_papers(paths, cancelled)
    if not files:
        raise PaperError("所选位置没有 PDF。")
    catalog = PaperCatalog(db)
    seen = set()
    added = duplicates = 0
    errors = []
    for number, path in enumerate(files, 1):
        if cancelled():
            break
        progress(f"正在索引 {number} / {len(files)}   ·   {path.name}")
        try:
            paper = index_paper(path, cancelled)
            if cancelled():
                break
            if paper.digest in seen or not catalog.add(paper):
                duplicates += 1
            else:
                added += 1
            seen.add(paper.digest)
        except PaperError as error:
            if cancelled():
                break
            errors.append(f"{path.name}  {error}")
    state = "已取消，保留已完成的索引" if cancelled() else "导入完成"
    message = f"{state}   ·   新增 {added} 篇   ·   重复 {duplicates} 篇"
    if errors:
        message += f"   ·   失败 {len(errors)} 篇\n" + "\n".join(errors[:8])
    return message


def library_action(callback):
    @wraps(callback)
    def checked(self, *args):
        try:
            return callback(self, *args)
        except PaperError as error:
            self.tell(str(error))
        except (sqlite3.Error, OSError):
            self.tell("无法读写论文库或导出文件。请检查目录权限和可用空间。")
    return checked


def library_column(spacing=6):
    return Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=spacing)


def library_combo(items):
    combo = Gtk.ComboBoxText()
    for item in items:
        combo.append_text(item)
    combo.set_active(0)
    return combo


class PaperLibrary:
    def __init__(self, browser):
        self.browser = browser
        self.catalog = browser.host.catalog
        self.root = browser.host.root
        self.active = False
        self.tab_title = "论文库"
        self.timer = self.search_stop = self.import_stop = None
        self.record = self.hit = None
        self.dirty = self.changing = self.searching = False
        self.offset = 0
        self.chosen = {}
        self.research = None
        self.preview_rows = []
        self.exported = None
        self.box = library_column(8)
        self.box.get_style_context().add_class("paper")
        self.box.get_style_context().add_class("catalog")
        browser.layout.pack_start(self.box, True, True, 0)
        self.readbar = Gtk.Box(spacing=8)
        self.readbar.get_style_context().add_class("toolbar")
        self.read_title = paper_label("", "heading")
        self.readbar.pack_start(self.read_title, True, True, 0)
        self.return_button = paper_button(self.readbar, "返回论文库", browser.leave_paper)
        browser.layout.add(self.readbar)
        self.stack = Gtk.Stack()
        self.box.pack_start(self.stack, True, True, 0)
        self.main = library_column(10)
        self.stack.add_named(self.main, "main")
        self.header()
        self.content()
        self.compare_panel()
        footer = Gtk.Box(spacing=6)
        self.box.add(footer)
        self.notice = paper_label("")
        self.notice.set_selectable(True)
        footer.pack_start(self.notice, True, True, 0)
        self.copy_path = paper_button(footer, "复制导出路径", self.copy_export)
        self.copy_path.set_no_show_all(True)
        self.box.show_all()
        self.box.hide()
        self.stack.set_visible_child_name("main")

    def header(self):
        top = Gtk.Box(spacing=6)
        self.main.add(top)
        top.add(paper_label("论文库", "catalog-title"))
        self.path = Gtk.Entry(placeholder_text="粘贴 PDF 或目录绝对路径，回车导入    Ctrl+L", width_chars=8)
        self.path.connect("activate", lambda *_: self.import_path())
        top.pack_start(self.path, True, True, 6)
        self.import_button = paper_button(top, "导入", self.import_path, True)
        self.files = paper_button(top, "选文件", lambda: self.choose(False))
        self.folder = paper_button(top, "选目录", lambda: self.choose(True))
        self.browser.button(top, "window-close", "返回浏览器   Esc", self.hide)

        filters = Gtk.Box(spacing=6)
        filters.get_style_context().add_class("filters")
        self.main.add(filters)
        self.query = Gtk.SearchEntry(placeholder_text="查正文、批注、笔记或信息    Ctrl+F",
                                     width_chars=6, max_length=512)
        filters.pack_start(self.query, True, True, 0)
        self.query.connect("changed", self.queue_search)
        self.query.connect("activate", self.open_result)
        self.filter_status = library_combo(["全部状态", *READING_STATES])
        self.filter_category = library_combo(["全部分类"])
        for renderer in self.filter_category.get_cells():
            renderer.set_property("ellipsize", Pango.EllipsizeMode.END)
            renderer.set_property("max-width-chars", 12)
            renderer.set_property("width-chars", 8)
        self.filter_star = Gtk.CheckButton(label="收藏")
        self.filter_notes = Gtk.CheckButton(label="有笔记或标记")
        for widget in (self.filter_status, self.filter_category, self.filter_star, self.filter_notes):
            widget.connect("toggled" if isinstance(widget, Gtk.CheckButton) else "changed", self.queue_search)
            filters.add(widget)
        self.browser.button(filters, "view-refresh", "清除筛选并刷新", self.clear_filters)

    def content(self):
        self.panes = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
        self.main.pack_start(self.panes, True, True, 0)
        left = library_column()
        self.panes.pack1(left, True, True)
        nav = Gtk.Box(spacing=4)
        left.add(nav)
        self.total = paper_label("全部论文", "heading")
        nav.pack_start(self.total, True, True, 0)
        self.prev = self.browser.button(nav, "go-previous", "上一页",
                                        lambda: self.find(self.offset - CATALOG_PAGE_SIZE))
        self.nav_label = Gtk.Label()
        nav.add(self.nav_label)
        self.next = self.browser.button(nav, "go-next", "下一页",
                                        lambda: self.find(self.offset + CATALOG_PAGE_SIZE))
        self.scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        self.rows = library_column(4)
        self.scroll.add(self.rows)
        left.pack_start(self.scroll, True, True, 0)
        actions = Gtk.Box(spacing=6)
        left.add(actions)
        self.checked = paper_label("勾选 1–5 篇", "heading")
        actions.pack_start(self.checked, True, True, 0)
        paper_button(actions, "科研助手", self.open_research).set_tooltip_text(
            "按问题检索全库或勾选的论文，挑选原文证据并预览 AI 草稿    Ctrl+Shift+R")
        self.clear_choice = paper_button(actions, "清空", self.clear_selection)
        self.preview_button = paper_button(actions, "预览提问", self.preview, True)
        self.update_count()

        self.info = library_column(8)
        self.info.get_style_context().add_class("card")
        self.info.set_margin_start(10)
        side = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        side.set_size_request(385, -1)
        side.add(self.info)
        self.panes.pack2(side, False, True)
        self.side = side
        self.heading = paper_label("选择论文查看详情", "heading")
        self.info.add(self.heading)
        self.subtitle = paper_label("")
        self.info.add(self.subtitle)
        actions = Gtk.Box(spacing=5)
        self.info.add(actions)
        self.read = paper_button(actions, "阅读", self.open_current, True)
        self.star = Gtk.CheckButton(label="收藏")
        self.star.connect("toggled", self.edited)
        actions.add(self.star)
        self.status = library_combo(READING_STATES)
        self.status.connect("changed", self.edited)
        actions.add(self.status)
        paper_button(actions, "导出 MD", self.export).set_tooltip_text("导出本篇的元数据、批注和笔记为 Markdown")
        self.entries = {}
        for key, name in (("category", "分类"), ("tags", "标签")):
            self.field(self.info, key, name)
        self.entries["tags"].set_placeholder_text("多个标签用逗号分隔")
        details = Gtk.Expander(label="编辑标题、作者、年份和 DOI")
        self.info.add(details)
        fields = library_column()
        details.add(fields)
        for key, name in (("title", "标题"), ("author", "作者"), ("year", "年份"), ("doi", "DOI")):
            self.field(fields, key, name)
        self.origin = paper_label("")
        fields.add(self.origin)
        actions = Gtk.Box(spacing=4)
        self.info.add(actions)
        self.save_button = paper_button(actions, "保存", self.save, True)
        paper_button(actions, "还原", self.reload_current)
        actions.pack_start(Gtk.Box(), True, True, 0)
        self.remove_button = paper_button(actions, "移出库", self.remove)
        self.remove_button.set_tooltip_text("移除索引和分类，保留 PDF 原件、批注和笔记")
        self.summary = paper_label("笔记与标记", "heading")
        self.info.add(self.summary)
        self.annotations = library_column()
        self.info.add(self.annotations)
        self.info.set_sensitive(False)

    def field(self, parent, key, name):
        row = Gtk.Box(spacing=6)
        parent.add(row)
        row.add(Gtk.Label(label=name, width_chars=4, xalign=0))
        entry = Gtk.Entry(width_chars=6)
        entry.connect("changed", self.edited)
        self.entries[key] = entry
        row.pack_start(entry, True, True, 0)

    def compare_panel(self):
        area = library_column(8)
        self.stack.add_named(area, "preview")
        area.add(paper_label("核对论文和摘录", "catalog-title"))
        area.add(paper_label("仅将下方标题、页码和正文摘录放入新草稿。笔记、批注和文件路径不会附加。"))
        self.question = Gtk.Entry(max_length=500)
        self.question.set_text("请比较所选论文的研究问题、方法和主要结论，指出差异与证据不足之处。")
        area.add(self.question)
        adjust = Gtk.Box(spacing=6)
        area.add(adjust)
        self.picker = library_combo([])
        self.picker.connect("changed", self.pick_paper)
        adjust.add(self.picker)
        self.page = Gtk.SpinButton.new_with_range(1, 1000, 1)
        self.page.set_numeric(True)
        adjust.add(self.page)
        self.page_count = paper_label("")
        adjust.add(self.page_count)
        paper_button(adjust, "换用该页", self.swap_page)
        self.preview_text = paper_editor(area, editable=False)
        self.preview_text.get_buffer().create_tag("paper", foreground="#a5ceff", weight=600,
                                                  pixels_above_lines=8, pixels_below_lines=8)
        buttons = Gtk.Box(spacing=6)
        area.add(buttons)
        paper_button(buttons, "返回选择", self.back)
        buttons.pack_start(Gtk.Box(), True, True, 0)
        paper_button(buttons, "生成 Codex 草稿", self.draft, True)

    def tell(self, text):
        self.notice.set_text(text.replace("\n", "  ·  "))
        self.notice.set_tooltip_text(text)

    def focus(self):
        if self.browser.paper:
            self.browser.paper.canvas.events.grab_focus()
        elif self.stack.get_visible_child_name() == "research":
            self.research.focus()
        elif self.stack.get_visible_child_name() == "preview":
            self.question.grab_focus()
        else:
            self.query.grab_focus()
            self.query.select_region(0, -1)

    def show(self, path=None):
        self.active = True
        self.browser.toolbar.hide()
        self.browser.view.hide()
        if path:
            self.path.set_text(str(path))
        self.tell("只索引所选位置的 PDF。路径、正文和笔记保存在本机，原文件不变。")
        self.resume()

    def resume(self):
        self.readbar.hide()
        self.box.show()
        if self.stack.get_visible_child_name() == "research":
            self.tab_title = "科研助手"
            self.browser.title()
            self.research.focus()
            return
        self.tab_title = "论文库"
        self.browser.title()
        self.categories()
        self.find(self.offset)
        self.focus()

    def stop_search(self):
        if self.timer is not None:
            GLib.source_remove(self.timer)
            self.timer = None
        if self.search_stop:
            self.search_stop.set()

    def cancel(self):
        self.stop_search()
        if self.research:
            self.research.cancel()
        if self.import_stop:
            self.import_stop.set()

    def ready(self):
        if self.dirty:
            self.tell("请先保存右侧修改，或点「还原」放弃本次修改。")
            return False
        return True

    def hide(self):
        if not self.ready():
            return
        if self.import_stop:
            self.tell("导入中，请先取消或等待导入完成。")
            return
        self.cancel()
        self.active = False
        self.box.hide()
        self.stack.set_visible_child_name("main")
        self.browser.toolbar.show()
        self.browser.view.show()
        self.browser.view.grab_focus()
        self.browser.title()

    def key(self, key, control, shift, alt):
        if self.browser.paper:
            if control and alt and key == Gdk.KEY_p:
                self.browser.leave_paper()
                return True
            if control and key == Gdk.KEY_l:
                self.browser.leave_paper()
                return True
            if self.browser.paper.key(key, control, shift, alt):
                return True
            if control and shift and key == Gdk.KEY_a:
                self.browser.paper.ask()
                return True
        elif self.stack.get_visible_child_name() == "research":
            if self.research.key(key, control, shift):
                return True
        elif self.stack.get_visible_child_name() == "preview":
            if key == Gdk.KEY_Escape:
                self.back()
                return True
        elif control and shift and key == Gdk.KEY_r:
            self.open_research()
            return True
        elif control and key == Gdk.KEY_l:
            self.path.grab_focus()
            self.path.select_region(0, -1)
            return True
        elif control and key == Gdk.KEY_f:
            self.focus()
            return True
        elif control and key == Gdk.KEY_s:
            self.save()
            return True
        elif control and shift and key == Gdk.KEY_a:
            self.preview()
            return True
        elif key == Gdk.KEY_Escape:
            self.hide()
            return True
        if control and key == Gdk.KEY_w and not self.ready():
            return True
        # A hidden WebView must never respond to shortcuts on library data.
        return bool(key == Gdk.KEY_F5 or alt and key in (Gdk.KEY_Left, Gdk.KEY_Right)
                    or control and key in (Gdk.KEY_l, Gdk.KEY_f, Gdk.KEY_h, Gdk.KEY_d, Gdk.KEY_s,
                                            Gdk.KEY_r, Gdk.KEY_o, Gdk.KEY_plus, Gdk.KEY_minus,
                                            Gdk.KEY_equal, Gdk.KEY_0)
                    or control and shift and key == Gdk.KEY_a
                    or control and alt and key == Gdk.KEY_p)

    @library_action
    def choose(self, folder):
        action = Gtk.FileChooserAction.SELECT_FOLDER if folder else Gtk.FileChooserAction.OPEN
        picker = Gtk.FileChooserDialog(title="导入论文", transient_for=self.browser.window,
                                       modal=True, action=action)
        picker.add_buttons("取消", Gtk.ResponseType.CANCEL, "导入", Gtk.ResponseType.OK)
        picker.set_local_only(True)
        picker.set_select_multiple(not folder)
        if not folder:
            pdf = Gtk.FileFilter()
            pdf.set_name("PDF")
            pdf.add_pattern("*.[Pp][Dd][Ff]")
            picker.add_filter(pdf)
        try:
            if picker.run() == Gtk.ResponseType.OK:
                paths = [Path(name) for name in picker.get_filenames()]
                if paths and not self.browser.closed:
                    self.start_import(paths)
        finally:
            picker.destroy()

    def import_path(self):
        if self.import_stop:
            self.import_stop.set()
            self.tell("正在取消，等待当前解析结束…")
            return
        path = Path(self.path.get_text().strip())
        if not path.is_absolute():
            self.tell("请粘贴 PDF 或目录的绝对路径，也可以点击右侧按钮选择。")
            return
        self.start_import([path])

    def start_import(self, paths):
        if self.import_stop or not self.ready():
            return
        stop = self.import_stop = threading.Event()
        self.import_button.set_label("取消")
        for widget in (self.files, self.folder, self.path):
            widget.set_sensitive(False)
        self.tell("正在扫描所选位置…")

        def progress(message):
            if not self.browser.closed and self.import_stop is stop and not stop.is_set():
                self.tell(message)

        def run():
            try:
                with closing(sqlite3.connect(self.root / "library.sqlite3", timeout=3)) as db:
                    db.execute("PRAGMA trusted_schema=OFF")
                    db.execute("PRAGMA secure_delete=ON")
                    message = import_papers(db, paths, stop.is_set, lambda value: GLib.idle_add(progress, value))
            except PaperError as error:
                message = str(error)
            except (OSError, sqlite3.Error, UnicodeError):
                message = "导入中断，请检查目录权限、文件名和磁盘空间。已完成的记录会保留。"
            GLib.idle_add(self.import_finished, message)

        threading.Thread(target=run, daemon=True).start()

    @library_action
    def import_finished(self, message):
        if self.browser.closed:
            return
        self.import_stop = None
        self.import_button.set_label("导入")
        for widget in (self.files, self.folder, self.path):
            widget.set_sensitive(True)
        self.tell(message)
        self.categories()
        if not self.browser.paper and not self.dirty:
            self.find(0)

    def categories(self):
        self.changing = True
        try:
            current = self.filter_category.get_active_text()
            self.filter_category.remove_all()
            self.filter_category.append_text("全部分类")
            selected = 0
            for index, (category,) in enumerate(self.catalog.db.execute(
                    "SELECT DISTINCT category FROM paper_catalog WHERE category!='' ORDER BY category"), 1):
                self.filter_category.append_text(category)
                if current == category:
                    selected = index
            self.filter_category.set_active(selected)
        finally:
            self.changing = False

    def clear_filters(self):
        if not self.ready():
            return
        self.changing = True
        self.query.set_text("")
        self.filter_category.set_active(0)
        self.filter_status.set_active(0)
        self.filter_star.set_active(False)
        self.filter_notes.set_active(False)
        self.changing = False
        self.find(0)

    def queue_search(self, *_):
        if self.changing:
            return
        self.stop_search()
        self.timer = GLib.timeout_add(170, self.debounced)

    def debounced(self):
        self.timer = None
        self.find(0)

    def open_result(self, *_):
        if self.searching or self.timer:
            self.find(0, open_first=True)
        else:
            self.open_current()

    def find(self, offset, open_first=False):
        if not self.ready() or self.browser.paper:
            return
        self.stop_search()
        self.offset = max(0, offset)
        self.searching = True
        stop = self.search_stop = threading.Event()
        self.total.set_text("查找中…")
        term = self.query.get_text()
        options = dict(status=self.filter_status.get_active_text() if self.filter_status.get_active() > 0 else "",
                       category=self.filter_category.get_active_text() if self.filter_category.get_active() > 0 else "",
                       starred=self.filter_star.get_active(), annotated=self.filter_notes.get_active(),
                       offset=self.offset, cancelled=stop.is_set)

        def run():
            try:
                uri = (self.root / "library.sqlite3").as_uri() + "?mode=ro"
                with closing(sqlite3.connect(uri, uri=True)) as db:
                    db.execute("PRAGMA trusted_schema=OFF")
                    db.set_progress_handler(lambda: int(stop.is_set()), 2000)
                    result = PaperCatalog(db).search(term, **options)
            except (sqlite3.Error, PaperError):
                result = None
            if not stop.is_set():
                GLib.idle_add(self.results, stop, result, open_first)

        threading.Thread(target=run, daemon=True).start()

    @library_action
    def results(self, stop, result, open_first):
        if stop.is_set() or self.browser.closed or self.browser.paper:
            return
        self.searching = False
        if not self.ready():
            return
        if result is None:
            self.total.set_text("无法读取索引，请刷新后重试。")
            return
        count, hits = result
        if not hits and self.offset:
            self.find(0)
            return
        self.total.set_text(f"{count} 篇   ·   最近阅读优先")
        self.nav_label.set_text(f"{self.offset // CATALOG_PAGE_SIZE + 1} / {max(1, (count + CATALOG_PAGE_SIZE - 1) // CATALOG_PAGE_SIZE)}")
        self.prev.set_sensitive(self.offset > 0)
        self.next.set_sensitive(self.offset + CATALOG_PAGE_SIZE < count)
        for child in self.rows.get_children():
            child.destroy()
        self.links = {}
        self.checkboxes = {}
        for hit in hits:
            record = hit.record
            row = Gtk.Box(spacing=4)
            check = Gtk.CheckButton()
            check.set_tooltip_text("加入提问，使用本次命中页的正文摘录")
            check.set_active(record.doc in self.chosen)
            check.connect("toggled", self.choose_hit, hit)
            self.checkboxes[record.doc] = check
            row.add(check)
            link = Gtk.Button()
            self.links[record.doc] = link
            labels = library_column(1)
            link.add(labels)
            labels.add(paper_label(("★  " if record.starred else "") + record.title, "heading"))
            details = (record.status, f"{record.page} / {record.pages} 页", record.category,
                       record.year, record.author, record.tags)
            labels.add(paper_label("   ·   ".join(value for value in details if value)))
            if hit.source:
                source = f"{hit.source} · 第 {hit.page} 页" if hit.page else hit.source
                labels.add(paper_label(f"{source}    {hit.snippet}", "catalog-hit"))
            elif record.marks or record.has_notes:
                labels.add(paper_label(f"{record.marks} 处标记" + ("   ·   有笔记" if record.has_notes else "")))
            link.connect("clicked", lambda _, selected=hit: self.select(selected))
            row.pack_start(link, True, True, 0)
            self.rows.add(row)
        if not hits:
            filtered = (self.query.get_text() or self.filter_category.get_active() > 0 or
                        self.filter_status.get_active() > 0 or self.filter_notes.get_active() or
                        self.filter_star.get_active())
            welcome = library_column(10)
            welcome.set_halign(Gtk.Align.CENTER)
            welcome.set_margin_top(60)
            welcome.add(Gtk.Image.new_from_icon_name("folder-documents-symbolic", Gtk.IconSize.DIALOG))
            welcome.add(Gtk.Label(label="没有符合条件的论文" if filtered else "把论文放在一起阅读和检索"))
            if filtered:
                paper_button(welcome, "清除筛选条件", self.clear_filters)
            else:
                welcome.add(Gtk.Label(label="导入文件或目录后，可以按关键词跳到原页。"))
                welcome.add(Gtk.Label(label="批注和笔记会按论文内容自动关联。"))
                paper_button(welcome, "选择 PDF 文件", lambda: self.choose(False), True)
            self.rows.add(welcome)
        self.side.set_visible(bool(hits))
        self.rows.show_all()
        self.scroll.get_vadjustment().set_value(0)
        previous = self.record.doc if self.record else None
        current = next((hit for hit in hits if hit.record.doc == previous), None)
        self.select(hits[0] if hits and (open_first or not current) else current)
        if open_first and hits:
            self.open_current()

    def edited(self, *_):
        if self.changing or not self.record:
            return
        self.dirty = True
        self.save_button.set_sensitive(True)
        self.remove_button.set_label("移出库")
        self.tell("修改未保存    Ctrl+S 保存    还原可重新读取当前记录")

    @library_action
    def select(self, hit):
        if not self.ready():
            return
        self.hit = hit
        self.record = record = self.catalog.get(hit.record.doc) if hit else None
        self.info.set_sensitive(bool(hit))
        self.heading.set_text(record.title if record else "选择论文查看详情")
        self.subtitle.set_text("")
        for child in self.annotations.get_children():
            child.destroy()
        self.changing = True
        try:
            for key, entry in self.entries.items():
                entry.set_text(getattr(record, key) if record else "")
            self.status.set_active(READING_STATES.index(record.status) if record else 0)
            self.star.set_active(bool(record and record.starred))
        finally:
            self.changing = False
        self.remove_button.set_label("移出库")
        self.save_button.set_sensitive(False)
        self.origin.set_text(record.path if record else "")
        self.origin.set_tooltip_text(record.path if record else None)
        self.summary.set_text("笔记与标记")
        if not record:
            return
        for doc, link in self.links.items():
            style = link.get_style_context()
            if doc == record.doc:
                style.add_class("selected")
            else:
                style.remove_class("selected")
        self.read.set_label(f"读第 {hit.page or record.page} 页")
        self.subtitle.set_text("   ·   ".join(x for x in (record.author, record.year, record.doi) if x)
                               or Path(record.path).name)
        store = PaperStore(self.catalog.db, record.doc)
        notes, _ = store.state()
        marks = store.marks()
        self.summary.set_text(f"笔记与标记   ·   {len(marks)} 处")
        if notes:
            label = Gtk.Label(label=notes, xalign=0, wrap=True, wrap_mode=Pango.WrapMode.WORD_CHAR,
                              max_width_chars=32, selectable=True)
            self.annotations.add(label)
        if not notes and not marks:
            self.annotations.add(paper_label("阅读时添加的笔记和高亮会显示在这里。"))
        for mark in marks:
            button = Gtk.Button()
            lines = library_column(1)
            lines.add(paper_label(f"第 {mark.page} 页   {' '.join(mark.quote.split())}", "heading"))
            if mark.note:
                lines.add(paper_label(" ".join(mark.note.split())))
            button.add(lines)
            button.connect("clicked", lambda _, item=mark: self.open_current(item))
            self.annotations.add(button)
        self.annotations.show_all()
        self.side.get_vadjustment().set_value(0)

    @library_action
    def save(self):
        if not self.dirty:
            return
        self.catalog.update(self.record, **{k: e.get_text() for k, e in self.entries.items()},
                            starred=self.star.get_active(), status=self.status.get_active_text())
        self.dirty = False
        self.tell("已保存论文信息。")
        self.categories()
        self.find(self.offset)

    def reload_current(self):
        self.dirty = False
        self.tell("已重新读取论文库。")
        self.categories()
        self.find(self.offset)

    @library_action
    def remove(self):
        if not self.ready():
            return
        if self.remove_button.get_label() != "确认移出":
            self.remove_button.set_label("确认移出")
            self.tell("再次点击将移除索引和分类。PDF 原件、笔记与批注会保留。")
            return
        self.catalog.remove(self.record)
        self.chosen.pop(self.record.doc, None)
        self.update_count()
        self.tell("已移出论文库，原件、笔记与批注已保留。")
        self.categories()
        self.find(self.offset)

    @library_action
    def open_current(self, mark=None):
        if not self.record or not self.ready():
            return
        self.open_page(self.record.doc, mark.page if mark else self.hit.page, mark)

    def open_page(self, doc, page, mark=None):
        self.stop_search()
        record = self.catalog.get(doc)
        self.tab_title = record.title
        self.browser.title()
        self.box.hide()
        self.read_title.set_text(record.title)
        research = self.stack.get_visible_child_name() == "research"
        self.return_button.set_label("返回科研助手" if research else "返回论文库")
        self.readbar.show_all()
        self.browser.paper = PaperDesk(self.browser, Path(record.path), expected=record.doc,
                                       start_page=page, start_mark=mark)
        self.browser.paper.start()

    @library_action
    def export(self):
        if not self.ready():
            return
        record = self.catalog.get(self.record.doc)
        store = PaperStore(self.catalog.db, record.doc)
        self.exported = export_paper(self.root.parent / "paper-exports", record, store.state()[0], store.marks())
        self.tell(f"已导出  {self.exported}")
        self.copy_path.show()

    def copy_export(self):
        Gtk.Clipboard.get(Gdk.SELECTION_CLIPBOARD).set_text(str(self.exported), -1)
        self.tell(f"已复制  {self.exported}")

    def choose_hit(self, button, hit):
        doc = hit.record.doc
        if not button.get_active():
            self.chosen.pop(doc, None)
        elif len(self.chosen) == 5:
            button.set_active(False)
            self.tell("一次最多选择 5 篇论文。")
            return
        else:
            self.chosen[doc] = (hit.page, self.query.get_text() if hit.source == "正文" else "")
        self.update_count()

    def clear_selection(self):
        self.chosen.clear()
        for button in self.checkboxes.values():
            button.set_active(False)
        self.update_count()

    def update_count(self):
        count = len(self.chosen)
        self.checked.set_text(f"已选 {count} / 5 篇" if count else "勾选 1–5 篇")
        self.preview_button.set_sensitive(bool(count))
        self.clear_choice.set_sensitive(bool(count))

    @library_action
    def open_research(self):
        if not self.ready():
            return
        if self.import_stop:
            self.tell("请等待导入完成后再检索。")
            return
        self.stop_search()
        if self.research is None:
            self.research = ResearchView(self)
        self.research.open()

    @library_action
    def preview(self):
        if not self.ready() or not self.chosen:
            return
        self.preview_rows = [self.catalog.excerpt(doc, page, term)
                             for doc, (page, term) in self.chosen.items()]
        self.picker.remove_all()
        for index in range(len(self.chosen)):
            self.picker.append_text(f"论文 {index + 1}")
        self.picker.set_active(0)
        self.render_preview()
        self.stack.set_visible_child_name("preview")
        self.tell("每篇最多 2,000 字符，优先使用勾选时的命中页，否则取首个有正文的页面。")
        self.preview_text.grab_focus()

    @library_action
    def pick_paper(self, *_):
        selected = self.picker.get_active()
        if selected >= 0 and self.preview_rows:
            record = self.catalog.get(list(self.chosen)[selected])
            self.page.set_range(1, record.pages)
            self.page.set_value(self.preview_rows[selected][1])
            self.page_count.set_text(f"/ {record.pages} 页")

    @library_action
    def swap_page(self):
        self.page.update()
        selected = self.picker.get_active()
        if selected < 0:
            return
        doc = list(self.chosen)[selected]
        wanted = self.page.get_value_as_int()
        excerpt = self.catalog.excerpt(doc, wanted)
        if excerpt[1] != wanted:
            self.tell("该页没有可提取的正文，已保留原摘录。")
            return
        self.preview_rows[selected] = excerpt
        self.chosen[doc] = (wanted, "")
        self.render_preview(selected)
        self.tell(f"已替换论文 {selected + 1} 的摘录，请核对原文和页码。")

    def render_preview(self, selected=0):
        buffer = self.preview_text.get_buffer()
        buffer.set_text("")
        for index, (title, page, text) in enumerate(self.preview_rows):
            if index == selected:
                start = buffer.get_char_count()
            buffer.insert_with_tags_by_name(buffer.get_end_iter(),
                                            f"论文 {index + 1}   /   第 {page} 页     {title}\n", "paper")
            buffer.insert(buffer.get_end_iter(), text + "\n\n")
        buffer.place_cursor(buffer.get_iter_at_offset(start))
        self.preview_text.scroll_to_mark(buffer.get_insert(), 0, True, 0, 0)

    def back(self):
        self.stack.set_visible_child_name("main")
        self.preview_rows = []
        self.tell("已返回论文库。")
        self.focus()

    def draft(self):
        question = self.question.get_text().strip()
        if not question:
            self.tell("请先输入问题。")
            return
        if self.preview_rows:
            self.question.select_region(-1, -1)
            self.preview_text.grab_focus()
            self.browser.send("ask", text=question, excerpts=self.preview_rows)
            self.tell("请在 Codex 中检查草稿后手动发送。")
