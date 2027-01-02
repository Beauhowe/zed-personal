"""GTK research workspace, embedded after the paper catalogue and reader."""

from contextlib import closing
import re
import sqlite3
import threading

if __name__ != "__main__":
    from browser_paper import PaperError, editor_text, paper_button, paper_editor, paper_label
    from paper_catalog import export_paper_markdown, paper_fragment
    from paper_library import library_action, library_column, library_combo
    from paper_research import (
        RESEARCH_GLOSSARY, RESEARCH_TASKS, _research_pattern, read_glossary,
        research_draft, save_glossary, search_evidence, verify_evidence,
    )


class ResearchView:
    def __init__(self, library):
        self.library = library
        self.db = library.catalog.db
        self.tell = library.tell
        self.stop = self.current = self.draft = None
        self.documents = ()
        self.selected = {}
        self.buttons = {}
        self.checks = {}
        self.stack = Gtk.Stack()
        library.stack.add_named(self.stack, "research")
        self.build_search()
        self.build_preview()
        self.build_glossary()
        self.stack.show_all()

    def build_search(self):
        view = library_column(8)
        self.stack.add_named(view, "search")
        top = Gtk.Box(spacing=6)
        view.add(top)
        paper_button(top, "返回论文库", self.back)
        top.add(paper_label("科研助手", "catalog-title"))
        self.scope = library_combo([])
        self.scope.connect("changed", self.change_scope)
        top.add(self.scope)
        self.question = Gtk.Entry(placeholder_text="输入问题或多个关键词，按回车检索    Ctrl+F",
                                  width_chars=8, max_length=300)
        self.question.connect("activate", lambda *_: self.search())
        self.question.connect("changed", self.edited)
        top.pack_start(self.question, True, True, 0)
        self.search_button = paper_button(top, "检索", self.search, True)
        self.expand = Gtk.CheckButton(label="扩展检索")
        self.expand.set_active(True)
        self.expand.connect("toggled", self.edited)
        self.expand.set_tooltip_text("根据本机术语表匹配中英文同义词和缩写")
        top.add(self.expand)
        paper_button(top, "术语表", self.edit_glossary)

        panes = Gtk.Paned(orientation=Gtk.Orientation.HORIZONTAL)
        self.layout_width = 0
        panes.connect("size-allocate", self.adjust_panes)
        view.pack_start(panes, True, True, 0)
        left = library_column()
        panes.pack1(left, True, True)
        self.count = paper_label("原文检索", "heading")
        left.add(self.count)
        self.scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        left.pack_start(self.scroll, True, True, 0)
        self.rows = library_column(4)
        self.scroll.add(self.rows)

        right = library_column()
        right.get_style_context().add_class("card")
        right.set_margin_start(8)
        right.set_size_request(340, -1)
        panes.pack2(right, True, True)
        top = Gtk.Box(spacing=6)
        right.add(top)
        self.title = paper_label("", "heading")
        top.pack_start(self.title, True, True, 0)
        self.jump_button = paper_button(top, "查看原页", self.jump)
        self.source = paper_editor(right, editable=False)
        self.source.get_buffer().create_tag("match", background="#354e72", foreground="#e0efff")
        self.basket_title = paper_label("", "heading")
        right.add(self.basket_title)
        self.basket = library_column(2)
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER)
        scroll.set_propagate_natural_height(True)
        scroll.set_max_content_height(180)
        scroll.add(self.basket)
        right.add(scroll)
        actions = Gtk.Box(spacing=6)
        right.add(actions)
        actions.add(paper_label("任务"))
        self.task = library_combo(RESEARCH_TASKS)
        self.task.set_tooltip_text("选择自定问答、单篇精读、多篇对比或研究空白")
        actions.add(self.task)
        self.clear_button = paper_button(actions, "清空", self.clear)
        actions.pack_start(Gtk.Box(), True, True, 0)
        self.preview_button = paper_button(actions, "预览草稿", self.preview, True)
        self.preview_button.set_tooltip_text("只预览所选原文、问题和任务要求    Ctrl+Shift+A")

    def adjust_panes(self, panes, allocation):
        if allocation.width > 200 and allocation.width != self.layout_width:
            self.layout_width = allocation.width
            panes.set_position(min(540, int(allocation.width * 0.42)))

    def build_preview(self):
        view = library_column(8)
        self.stack.add_named(view, "preview")
        view.add(paper_label("核对草稿与引用页码", "catalog-title"))
        view.add(paper_label("仅传递下方问题与原文证据。不附加文件路径、笔记、批注或术语表。"))
        self.preview_text = paper_editor(view, editable=False)
        self.preview_text.get_buffer().create_tag("citation", foreground="#a5ceff", weight=600)
        bottom = Gtk.Box(spacing=6)
        view.add(bottom)
        paper_button(bottom, "返回修改", self.back)
        bottom.pack_start(Gtk.Box(), True, True, 0)
        paper_button(bottom, "导出 Markdown", self.export)
        self.create_button = paper_button(bottom, "生成 Codex 草稿", self.create, True)

    def build_glossary(self):
        view = library_column(8)
        self.stack.add_named(view, "glossary")
        view.add(paper_label("本地术语表", "catalog-title"))
        view.add(paper_label("每行一组同义词，例如「近端策略优化 = PPO | proximal policy optimization」。"
                             "每组 2–8 个词，合计最多 256 个词。"))
        self.glossary = paper_editor(view)
        bottom = Gtk.Box(spacing=6)
        view.add(bottom)
        paper_button(bottom, "取消", self.back)
        paper_button(bottom, "还原示例", lambda: self.glossary.get_buffer().set_text(RESEARCH_GLOSSARY))
        bottom.pack_start(Gtk.Box(), True, True, 0)
        paper_button(bottom, "保存到本机", self.save, True)

    def open(self):
        self.documents = tuple(self.library.chosen)
        self.scope.remove_all()
        self.scope.append_text("全部论文")
        if self.documents:
            self.scope.append_text(f"已勾选 {len(self.documents)} 篇")
        self.scope.set_active(1 if self.documents else 0)
        self.question.set_text(self.library.query.get_text()[:300])
        self.stack.set_visible_child_name("search")
        self.library.stack.set_visible_child_name("research")
        self.library.resume()
        self.tell("仅检索已入库的 PDF 正文。可在论文库先勾选范围，检索后挑选最多 5 个页面。")

    def focus(self):
        page = self.stack.get_visible_child_name()
        if page == "preview":
            self.preview_text.grab_focus()
        elif page == "glossary":
            self.glossary.grab_focus()
        else:
            self.question.grab_focus()

    def key(self, key, control, shift):
        page = self.stack.get_visible_child_name()
        if key == Gdk.KEY_Escape:
            self.back()
        elif control and key == Gdk.KEY_f and page == "search":
            self.focus()
            self.question.select_region(0, -1)
        elif control and shift and key == Gdk.KEY_a and page == "search":
            self.preview()
        elif control and key == Gdk.KEY_s and page == "glossary":
            self.save()
        else:
            return False
        return True

    def back(self):
        self.cancel()
        if self.stack.get_visible_child_name() != "search":
            self.draft = None
            self.stack.set_visible_child_name("search")
            self.focus()
            self.tell("可修改问题或继续选择证据。")
        else:
            self.library.stack.set_visible_child_name("main")
            self.library.resume()
            self.tell("已返回论文库。")

    def cancel(self):
        if self.stop:
            self.stop.set()
            self.stop = None
            self.search_button.set_label("检索")
            self.count.set_text("检索已停止")

    @library_action
    def edit_glossary(self):
        self.cancel()
        self.original = read_glossary(self.db)
        self.glossary.get_buffer().set_text(self.original)
        self.stack.set_visible_child_name("glossary")
        self.focus()
        self.tell("术语表保存在本机论文库，所有标签共用。清空并保存即可去掉全部术语。")

    @library_action
    def save(self):
        save_glossary(self.db, self.original, editor_text(self.glossary))
        self.back()
        self.expand.set_active(True)
        self.tell("术语表已保存。请重新检索以应用新词。")

    def edited(self, *_):
        if self.stop:
            self.cancel()
            self.count.set_text("检索已取消，请按回车重新检索。")
        if self.buttons or self.selected:
            self.tell("已保留上次结果和已选证据。按回车重新检索，或用新问题预览草稿。")

    def change_scope(self, *_):
        self.cancel()
        self.clear_results()
        self.clear()
        self.count.set_text("原文检索")
        self.show_examples()
        self.tell("已切换检索范围并清空证据。")

    def show_examples(self):
        self.rows.add(paper_label("点击示例检索，或在上方输入自己的问题。"))
        for mode, prompt in [
            ("单篇精读", "PPO 如何设计奖励函数？"),
            ("多篇对比", "不同方法采用了哪些数据集和评估指标？"),
            ("研究空白", "消融实验揭示了哪些局限性？"),
        ]:
            button = Gtk.Button()
            labels = library_column(2)
            labels.add(paper_label(mode, "heading"))
            labels.add(paper_label(prompt))
            button.add(labels)
            button.connect("clicked", lambda _, name=mode, text=prompt: self.example(name, text))
            self.rows.add(button)
        self.rows.show_all()

    def example(self, mode, prompt):
        self.task.set_active(list(RESEARCH_TASKS).index(mode))
        self.question.set_text(prompt)
        self.search()

    def clear_results(self):
        self.buttons.clear()
        self.checks.clear()
        for child in self.rows.get_children():
            child.destroy()
        self.show_hit(None)

    @library_action
    def search(self):
        if self.stop:
            self.cancel()
            self.count.set_text("检索已取消")
            return
        question = self.question.get_text()
        glossary = read_glossary(self.db) if self.expand.get_active() else ""
        docs = self.documents if self.scope.get_active() == 1 else None
        uri = (self.library.root / "library.sqlite3").as_uri() + "?mode=ro"
        self.clear_results()
        self.count.set_text("正在检索论文正文…")
        self.search_button.set_label("取消")
        stop = self.stop = threading.Event()

        def run():
            try:
                with closing(sqlite3.connect(uri, uri=True)) as db:
                    db.execute("PRAGMA trusted_schema=OFF")
                    db.set_progress_handler(lambda: int(stop.is_set()), 2000)
                    result = search_evidence(db, question, documents=docs, glossary=glossary,
                                             cancelled=stop.is_set)
            except PaperError as error:
                result = str(error)
            except (sqlite3.Error, UnicodeError):
                result = "无法读取本地索引，请返回论文库后重试。"
            if not stop.is_set():
                GLib.idle_add(self.results, stop, result)

        threading.Thread(target=run, daemon=True).start()

    def results(self, stop, result):
        if self.stop is not stop or stop.is_set() or self.library.browser.closed:
            return
        self.cancel()
        if isinstance(result, str):
            self.count.set_text("无法检索")
            self.tell(result)
            return
        summary = f"{result.papers} 篇  ·  {result.pages} 页命中  ·  显示 {len(result.hits)} 页"
        self.count.set_text(summary)
        for hit in result.hits:
            row = Gtk.Box(spacing=4)
            check = Gtk.CheckButton()
            check.set_tooltip_text("加入草稿证据")
            check.set_active(hit.key in self.selected)
            check.connect("toggled", self.toggle, hit)
            self.checks[hit.key] = check
            row.add(check)
            button = Gtk.Button()
            self.buttons[hit.key] = button
            labels = library_column(1)
            labels.add(paper_label(f"第 {hit.page} 页    {hit.label}", "heading"))
            terms = "   ·   ".join(hit.matches)
            if hit.key in self.selected and self.selected[hit.key].text != hit.text:
                terms = "此页已选其他摘录，取消后可重选    " + terms
            labels.add(paper_label(terms, "catalog-hit"))
            labels.add(paper_label(paper_fragment(hit.text, hit.matches[0], 120)))
            button.add(labels)
            button.connect("clicked", lambda _, item=hit: self.show_hit(item))
            row.pack_start(button, True, True, 0)
            self.rows.add(row)
        self.rows.show_all()
        self.scroll.get_vadjustment().set_value(0)
        if result.hits:
            self.show_hit(result.hits[0])
            groups = [" / ".join(group) for group in result.groups]
            self.tell("优先展示不同论文，每篇最多 6 页。匹配任一组    " + "   ·   ".join(groups))
        else:
            self.show_examples()
            self.tell("未命中正文。可精简关键词、编辑术语表或更换范围。扫描件需要先做 OCR。")

    def show_hit(self, hit):
        self.current = hit
        for key, button in self.buttons.items():
            style = button.get_style_context()
            if hit and key == hit.key:
                style.add_class("selected")
            else:
                style.remove_class("selected")
        self.jump_button.set_sensitive(bool(hit))
        self.title.set_text(f"第 {hit.page} 页   ·   {hit.label}" if hit else "原文证据")
        self.title.set_tooltip_text(hit.label if hit else None)
        buffer = self.source.get_buffer()
        if not hit:
            buffer.set_text("输入问题或多个关键词检索已入库的正文。例如「PPO 奖励函数 消融实验」。\n\n"
                            "点击结果核对原文，勾选页面后选择任务并预览草稿。")
            return
        buffer.set_text(hit.text)
        for word in hit.matches:
            for match in re.finditer(_research_pattern(word), hit.text, re.IGNORECASE):
                buffer.apply_tag_by_name("match", buffer.get_iter_at_offset(match.start()),
                                         buffer.get_iter_at_offset(match.end()))
        buffer.place_cursor(buffer.get_start_iter())
        self.source.scroll_to_mark(buffer.get_insert(), 0, True, 0, 0)

    @library_action
    def jump(self):
        if self.current:
            self.cancel()
            self.library.open_page(*self.current.key)

    def toggle(self, check, hit):
        if not check.get_active():
            self.selected.pop(hit.key, None)
        elif len(self.selected) >= 5:
            check.set_active(False)
            self.tell("最多选择 5 个页面。请先移除一条证据。")
            return
        else:
            self.selected[hit.key] = hit
            self.show_hit(hit)
        self.render_basket()

    def remove(self, key):
        if key in self.checks:
            self.checks[key].set_active(False)
        else:
            self.selected.pop(key, None)
            self.render_basket()

    def clear(self):
        self.selected.clear()
        for check in self.checks.values():
            check.set_active(False)
        self.render_basket()

    def render_basket(self):
        count = len(self.selected)
        self.basket_title.set_text(f"已选证据    {count} / 5 页")
        self.preview_button.set_sensitive(bool(count))
        self.clear_button.set_sensitive(bool(count))
        for child in self.basket.get_children():
            child.destroy()
        for index, hit in enumerate(self.selected.values(), 1):
            row = Gtk.Box(spacing=4)
            button = Gtk.Button()
            button.add(paper_label(f"{index}    第 {hit.page} 页   ·   {hit.label}"))
            button.set_tooltip_text("核对已选摘录")
            button.connect("clicked", lambda _, item=hit: self.show_hit(item))
            row.pack_start(button, True, True, 0)
            paper_button(row, "移除", lambda key=hit.key: self.remove(key))
            self.basket.add(row)
        self.basket.show_all()

    @library_action
    def preview(self):
        items = list(self.selected.values())
        draft = research_draft(self.task.get_active_text(), self.question.get_text(), items)
        verify_evidence(self.db, items)
        self.cancel()
        self.draft = draft
        buffer = self.preview_text.get_buffer()
        preview = draft.preview()
        buffer.set_text(preview)
        for match in re.finditer(r"(?m)^\[论文 \d+，第 \d+ 页\]\n> 标题《.*》$", preview):
            buffer.apply_tag_by_name("citation", buffer.get_iter_at_offset(match.start()),
                                     buffer.get_iter_at_offset(match.end()))
        buffer.place_cursor(buffer.get_start_iter())
        self.preview_text.scroll_to_mark(buffer.get_insert(), 0, True, 0, 0)
        self.create_button.set_sensitive(True)
        self.stack.set_visible_child_name("preview")
        self.focus()
        self.tell("可在本机导出 Markdown，或新建 Codex 草稿，审核后手动发送。")

    @library_action
    def create(self):
        if self.draft and self.create_button.get_sensitive():
            verify_evidence(self.db, self.selected.values())
            self.create_button.set_sensitive(False)
            self.library.browser.send("ask", text=self.draft.text, excerpts=self.draft.excerpts)
            self.tell("请在 Codex 中检查草稿后手动发送。")

    @library_action
    def export(self):
        if self.draft:
            verify_evidence(self.db, self.selected.values())
            self.library.exported = export_paper_markdown(
                self.library.root.parent / "paper-exports", "科研助手", self.draft.markdown())
            self.library.copy_path.show()
            self.tell(f"已导出  {self.library.exported}")
