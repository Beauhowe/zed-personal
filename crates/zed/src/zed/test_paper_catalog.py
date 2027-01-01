"""Paper library checks using synthetic page text and isolated SQLite connections."""

from dataclasses import replace
from itertools import count
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from browser_paper import Annotation, PaperError, PaperStore
from paper_catalog import CATALOG_PAGE_SIZE, PaperCatalog, export_paper, paper_markdown
from paper_index import IndexedPaper
from paper_library import import_papers


class CatalogTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name)
        self.catalog = self.open_catalog()
        self.paper = IndexedPaper(
            self.folder / "original.pdf", "a" * 64, "移动机器人", "Álvarez", "2023",
            "10.1234/navigation", ["摘要", "Straße 观察 100%_ 效率", "进一步观察"],
        )
        self.mark = Annotation(2, 0, 1, "高亮内容", "批注\n说明")
        clock = patch("paper_catalog.time.time_ns", side_effect=count(1))
        clock.start()
        self.addCleanup(clock.stop)

    def open_catalog(self):
        connection = sqlite3.connect(self.folder / "papers.sqlite")
        self.addCleanup(connection.close)
        catalog = PaperCatalog(connection)
        catalog.initialize()
        return catalog

    def edit(self, record, **changes):
        fields = ("title", "author", "year", "doi", "category", "tags", "starred", "status")
        values = {field: getattr(record, field) for field in fields}
        self.catalog.update(record, **(values | changes))
        return self.catalog.get(record.doc)

    def test_batch_skips_bad_file_and_keeps_first_path_of_duplicate(self):
        copy = replace(self.paper, path=self.folder / "copy.pdf")
        paths = [self.paper.path, self.folder / "damaged.pdf", copy.path]
        progress = []
        with patch("paper_library.scan_papers", return_value=paths), patch(
            "paper_library.index_paper", side_effect=[self.paper, PaperError("损坏"), copy]
        ):
            message = import_papers(self.catalog.db, paths, lambda: False, progress.append)
        self.assertEqual(len(progress), 3)
        self.assertIn("新增 1 篇", message)
        self.assertIn("重复 1 篇", message)
        self.assertIn("damaged.pdf", message)
        self.assertEqual(self.catalog.get(self.paper.digest).path, str(self.paper.path))

    def test_cancel_batch_preserves_only_the_completed_records(self):
        other = replace(self.paper, path=self.folder / "other.pdf", digest="b" * 64)
        paths = [self.paper.path, other.path]
        progress = []
        with patch("paper_library.scan_papers", return_value=paths), patch(
            "paper_library.index_paper", side_effect=[self.paper, other]
        ):
            message = import_papers(self.catalog.db, paths, lambda: len(progress) == 2, progress.append)
        self.assertIn("已取消", message)
        self.assertEqual(self.catalog.search()[0], 1)
        self.assertEqual(self.catalog.get(self.paper.digest).path, str(self.paper.path))

    def test_no_fallback_filename_in_ai_excerpt(self):
        self.catalog.add(replace(self.paper, title=self.paper.path.stem))
        title, page, text = self.catalog.excerpt(self.paper.digest, 2)
        self.assertNotIn(self.paper.path.stem, title)
        self.assertEqual((page, text), (2, self.paper.pages[1]))

    def test_duplicate_and_relocated_copy_keep_manual_metadata_and_pages(self):
        self.assertTrue(self.catalog.add(self.paper))
        original = self.catalog.get(self.paper.digest)
        self.assertEqual((original.pages, original.status, original.page), (3, "未读", 1))
        edited = self.edit(original, title="  修订\n题目  ", author="作者乙", category=" 导航 ",
                           tags="论文，算法, 论文,,实验", starred=True, status="已读")
        self.assertEqual((edited.title, edited.category, edited.tags), ("修订 题目", "导航", "论文,算法,实验"))
        self.assertFalse(self.catalog.add(self.paper))
        self.assertEqual(self.catalog.get(original.doc), edited)
        moved = replace(self.paper, path=self.folder / "new.pdf")
        self.assertFalse(self.catalog.add(moved))
        reopened = self.open_catalog()
        record = reopened.get(original.doc)
        self.assertNotEqual(edited.modified, record.modified)
        self.assertEqual(record, replace(edited, path=str(moved.path), modified=record.modified))
        self.assertEqual(reopened.search()[0], 1)
        self.assertEqual(reopened.excerpt(record.doc, 3), (edited.title, 3, "进一步观察"))

    def test_metadata_validation_does_not_change_existing_record(self):
        self.catalog.add(self.paper)
        original = self.catalog.get(self.paper.digest)
        for changes in (dict(title=" \n"), dict(title="字" * 513), dict(author="a" * 513),
                        dict(year="23"), dict(year="２0２６"), dict(doi="/" * 257),
                        dict(category="字" * 81), dict(tags="a" * 257), dict(status="无效")):
            with self.subTest(field=next(iter(changes))), self.assertRaises(PaperError):
                self.edit(original, **changes)
        self.assertEqual(self.catalog.get(original.doc), original)
        self.assertEqual(self.edit(original, year="").year, "")

    def test_access_order_paging_and_combined_filters(self):
        documents = [f"doc-{i}" for i in range(CATALOG_PAGE_SIZE + 3)]
        for doc in documents:
            self.catalog.add(replace(self.paper, digest=doc, path=self.folder / f"{doc}.pdf"))
        first, second = documents[:2]
        self.catalog.record_read(first)
        self.catalog.record_read(second)
        total, page = self.catalog.search()
        remaining, tail = self.catalog.search(offset=CATALOG_PAGE_SIZE)
        self.assertEqual((total, remaining), (len(documents), len(documents)))
        self.assertEqual((len(page), len(tail)), (CATALOG_PAGE_SIZE, 3))
        self.assertEqual([hit.record.doc for hit in page + tail],
                         [second, first, *reversed(documents[2:])])
        self.assertEqual(self.catalog.search(offset=total), (total, []))
        self.assertEqual(self.catalog.search(status="在读")[0], 2)
        self.edit(self.catalog.get(first), category="导航", starred=True, status="已读")
        self.edit(self.catalog.get(second), category="导航", starred=True)
        self.catalog.record_read(first)
        self.assertEqual(self.catalog.get(first).status, "已读")
        self.assertEqual(self.catalog.search()[1][0].record.doc, first)
        total, page = self.catalog.search("观察", category="导航", starred=True, status="已读")
        self.assertEqual((total, page[0].record.doc), (1, first))

    def test_body_and_metadata_search_use_literal_unicode_terms_once_per_document(self):
        self.catalog.add(self.paper)
        self.edit(self.catalog.get(self.paper.digest), category="视觉", tags="测试,视觉")
        for query in ("STRASSE", "  straße \n 观察 ", "100%_", "观察"):
            with self.subTest(query=query):
                total, hits = self.catalog.search(query)
                self.assertEqual(total, 1)
                self.assertEqual((hits[0].source, hits[0].page, hits[0].snippet),
                                 ("正文", 2, self.paper.pages[1]))
        for term in ("移动", "álvarez", "2023", "10.1234/NAVIGATION", "视觉", "测试", "ORIGINAL.PDF"):
            with self.subTest(term=term):
                self.assertEqual(self.catalog.search(term)[1][0].source, "信息")
        for term in ("' OR 1=1 --", "100%效", "a.*e", str(self.folder)):
            self.assertEqual(self.catalog.search(term), (0, []))

    def test_page_scan_cancellation_never_returns_a_partial_result(self):
        self.catalog.add(self.paper)
        for checks_before_cancel in (0, 1, 2):
            calls = count()
            with self.subTest(checks=checks_before_cancel), self.assertRaisesRegex(PaperError, "取消"):
                self.catalog.search("不存在", cancelled=lambda: next(calls) >= checks_before_cancel)

    def test_annotations_notes_and_position_follow_the_reader(self):
        self.catalog.add(self.paper)
        reader = PaperStore(self.catalog.db, self.paper.digest)
        reader.position(3)
        self.assertEqual(self.catalog.search(annotated=True), (0, []))
        reader.save_mark(self.mark, None)
        reader.save_notes("", "总结\n段落")
        record = self.catalog.get(self.paper.digest)
        self.assertEqual((record.page, record.marks, record.has_notes), (3, 1, 1))
        for term, source, page in (("批注 说明", "批注", 2), ("高亮内容", "高亮", 2), ("总结 段落", "笔记", 0)):
            with self.subTest(term=term):
                count_hits, hits = self.catalog.search(term, annotated=True)
                self.assertEqual((count_hits, hits[0].source, hits[0].page), (1, source, page))
        self.assertEqual(self.catalog.search("观察", annotated=True), (0, []))
        reader.remove(self.mark)
        self.assertEqual(self.catalog.search(annotated=True)[0], 1)
        reader.save_notes("总结\n段落", "")
        self.assertEqual(self.catalog.search(annotated=True), (0, []))

    def test_stale_tabs_cannot_overwrite_changes_or_remove_relinked_documents(self):
        self.catalog.add(self.paper)
        other = self.open_catalog()
        original = other.get(self.paper.digest)
        self.catalog.record_read(original.doc)
        with self.assertRaises(PaperError):
            self.edit(original, title="过期编辑")
        saved = self.edit(self.catalog.get(original.doc), title="已核对")
        with self.assertRaises(PaperError):
            other.remove(original)
        other.add(replace(self.paper, path=self.folder / "relocated.pdf"))
        with self.assertRaises(PaperError):
            self.catalog.remove(saved)
        self.assertEqual(self.catalog.get(original.doc).title, "已核对")

    def test_removal_clears_index_only_and_reimport_reconnects_reader(self):
        self.paper.path.write_bytes(b"original document")
        self.catalog.add(self.paper)
        reader = PaperStore(self.catalog.db, self.paper.digest)
        reader.position(2)
        reader.save_notes("", "保留笔记")
        reader.save_mark(self.mark, None)
        record = self.catalog.get(self.paper.digest)
        self.catalog.remove(record)
        self.assertEqual(self.catalog.search("观察"), (0, []))
        with self.assertRaises(PaperError):
            self.catalog.get(record.doc)
        self.assertEqual(self.paper.path.read_bytes(), b"original document")
        self.assertEqual(reader.state(), ("保留笔记", 2))
        self.assertEqual(reader.marks(), [self.mark])
        self.assertTrue(self.catalog.add(self.paper))
        restored = self.catalog.get(record.doc)
        self.assertEqual((restored.page, restored.marks, restored.has_notes, restored.status),
                         (2, 1, 1, "在读"))
        with self.assertRaises(PaperError):
            self.catalog.remove(record)

    def test_long_excerpt_and_snippet_follow_casefolded_hit_and_normalized_whitespace(self):
        body = "ß" * 2400 + "target value" + "字" * 2500
        self.catalog.add(replace(self.paper, title="题" * 300, pages=["", body, "最后一页"]))
        query = "  TARGET    value "
        hit = self.catalog.search(query)[1][0]
        self.assertEqual(hit.page, 2)
        self.assertIn("target value", hit.snippet)
        title, page, excerpt = self.catalog.excerpt(hit.record.doc, hit.page, query)
        self.assertEqual((title, page), ("题" * 240, 2))
        self.assertLessEqual(len(excerpt), 2000)
        self.assertTrue(excerpt.startswith("…") and excerpt.endswith("…"))
        self.assertIn("target value", excerpt)
        self.assertEqual(self.catalog.excerpt(hit.record.doc, 1)[1], 2)
        self.assertEqual(self.catalog.excerpt(hit.record.doc, 3)[1:], (3, "最后一页"))

    def test_image_only_paper_remains_searchable_without_an_invented_excerpt(self):
        self.catalog.add(replace(self.paper, pages=["", ""]))
        self.assertEqual(self.catalog.search("移动")[0], 1)
        with self.assertRaisesRegex(PaperError, "OCR"):
            self.catalog.excerpt(self.paper.digest, 1)

    def test_export_quotes_untrusted_markdown_and_excludes_path_digest_and_page_text(self):
        self.catalog.add(self.paper)
        record = self.edit(self.catalog.get(self.paper.digest), title="../../[标题](link)",
                           author="<img src='remote'>")
        notes = "~~~md\n![图](https://example.org)\n~~~\n<script>alert()</script>"
        mark = replace(self.mark, quote="论点\n# 假标题", note="**批注**")
        folder = self.folder / "exports"
        result = export_paper(folder, record, notes, [mark])
        self.assertEqual(result.parent, folder)
        self.assertEqual(result.suffix, ".md")
        self.assertEqual(folder.stat().st_mode & 0o777, 0o700)
        self.assertEqual(result.stat().st_mode & 0o777, 0o600)
        body = result.read_text(encoding="utf-8")
        self.assertEqual(body, paper_markdown(record, notes, [mark]))
        self.assertIn("### 第 2 页", body)
        for line in (notes + "\n" + mark.quote + "\n" + mark.note).splitlines():
            self.assertIn("    " + line, body.splitlines())
        for private in (record.path, record.doc, "original.pdf", self.paper.pages[1], record.title, record.author):
            self.assertNotIn(private, body)

    def test_export_never_overwrites_or_follows_a_symlink(self):
        self.catalog.add(self.paper)
        record = self.catalog.get(self.paper.digest)
        folder = self.folder / "exports"
        first = export_paper(folder, record, "原笔记", [])
        link = first.with_name(first.stem + " (1).md")
        link.symlink_to(first)
        second = export_paper(folder, record, "新笔记", [])
        self.assertEqual(second.name, first.stem + " (2).md")
        self.assertTrue(link.is_symlink())
        self.assertEqual(first.read_text(encoding="utf-8"), paper_markdown(record, "原笔记", []))
        self.assertEqual(second.read_text(encoding="utf-8"), paper_markdown(record, "新笔记", []))
        directory_link = self.folder / "linked"
        directory_link.symlink_to(folder)
        with self.assertRaises((OSError, PaperError)):
            export_paper(directory_link, record, "", [])
        folder.chmod(0o755)
        with self.assertRaises(PaperError):
            export_paper(folder, record, "", [])
