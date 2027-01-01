"""Paper reading checks without WebKit, GTK, a display or network access."""

from dataclasses import replace
import hashlib
import json
import os
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from browser_paper import (
    Annotation, PaperError, PaperFile, PaperStore, PaperWord, page_words, paper_text, paragraphs,
    translate_paper,
)


class SelectionTests(unittest.TestCase):
    def test_word_boxes_and_layout_are_relative_to_the_page(self):
        xml = """<!DOCTYPE html><html><head><title>ignored &amp; metadata</title></head>
        <page width="200" height="400">
          <flow><block>
            <line><word xMin="20" yMin="40" xMax="80" yMax="60">A&amp;B</word></line>
            <line><word xMin="50" yMin="80" xMax="100" yMax="100">文\x00字</word></line>
          </block><block>
            <line><word xMin="10" yMin="200" xMax="180" yMax="300">Next</word></line>
          </block></flow>
        </page></html>"""
        self.assertEqual(page_words(xml.encode()), [
            PaperWord("A&B", 0, 0, (0.1, 0.1, 0.4, 0.15)),
            PaperWord("文字", 0, 1, (0.25, 0.2, 0.5, 0.25)),
            PaperWord("Next", 1, 0, (0.05, 0.5, 0.9, 0.75)),
        ])

    def test_rejoin_adjacent_prose_but_keep_separate_columns_and_skip_cropped_text(self):
        xml = b"""<page width="100" height="100">
          <block><line><word xMin="5" yMin="10" xMax="40" yMax="15">Inter-</word></line></block>
          <block><line><word xMin="5" yMin="17" xMax="39" yMax="22">national</word></line></block>
          <block><line><word xMin="60" yMin="24" xMax="90" yMax="29">contrast</word></line></block>
          <block><line><word xMin="60" yMin="62" xMax="90" yMax="67">caption</word></line></block>
          <block><line><word xMin="60" yMin="106" xMax="90" yMax="111">hidden</word></line></block>
        </page>"""
        self.assertEqual(paragraphs(page_words(xml)), ["International", "contrast", "caption"])

    def test_missing_and_invalid_geometry_produces_no_selection(self):
        for xml in (b"", b'<page width="0" height="9"></page>', b'<page width="12"></page>',
                    b'<page width="4" height="2"><block></page>',
                    b'<page width="4" height="2"><block><line><word xMin="NaN" yMin="0" '
                    b'xMax="1" yMax="2">bad</word></line></block></page>'):
            with self.subTest(xml=xml):
                self.assertEqual(page_words(xml), [])

    def test_cross_line_selection_and_stale_annotations(self):
        words = [PaperWord(text, block, line, ()) for text, block, line in (
            ("A", 0, 0), ("multi-", 0, 0), ("line", 0, 1), ("result", 0, 1),
            ("研究", 1, 0), ("方法", 1, 1), ("Part-", 2, 0), ("II", 2, 1),
        )]
        self.assertEqual(paragraphs(words), ["A multiline result", "研究方法", "Part- II"])
        quote = "multiline result\n\n研究方法"
        self.assertEqual(paper_text(words, 1, 5), quote)
        mark = Annotation(1, 1, 5, quote, "批注")
        self.assertTrue(mark.matches(words))
        self.assertFalse(mark.matches(words[1:]))
        self.assertFalse(replace(mark, quote="旧选文").matches(words))
        self.assertFalse(replace(mark, first=-1).matches(words))
        self.assertFalse(replace(mark, last=len(words)).matches(words))
        self.assertFalse(replace(mark, first=6).matches(words))


class TranslationBridgeTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.base = Path(folder.name)
        for name in ("venv/bin/python", "model/model.bin"):
            path = self.base / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.touch()

    @patch("browser_paper.subprocess.run")
    def test_only_passes_selection_via_stdin_to_the_isolated_worker(self, run):
        run.return_value.stdout = json.dumps(["译文"]).encode()
        texts = ["Private paper content"]
        self.assertEqual(translate_paper(self.base, "worker", texts), ["译文"])
        command = run.call_args.args[0]
        self.assertIn("--unshare-all", command)
        self.assertIn("--clearenv", command)
        self.assertNotIn(texts[0], " ".join(command))
        self.assertEqual(json.loads(run.call_args.kwargs["input"]), texts)
        for bad in [b"[]", b"[123]", b"{}", b"not JSON"]:
            run.return_value.stdout = bad
            with self.assertRaises(PaperError):
                translate_paper(self.base, "worker", texts)

    @patch("browser_paper.subprocess.run")
    def test_missing_model_or_oversized_request_never_launches_a_worker(self, run):
        with self.assertRaisesRegex(PaperError, "24,000"):
            translate_paper(self.base, "worker", ["a" * 24000, "b"])
        (self.base / "model/model.bin").unlink()
        with self.assertRaisesRegex(PaperError, "setup-paper-translator"):
            translate_paper(self.base, "worker", ["Text"])
        run.assert_not_called()


class StoreTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "papers.sqlite"
        self.mark = Annotation(2, 1, 3, "研究方法", "方法 A")

    def open_store(self, document="paper-a"):
        database = sqlite3.connect(self.path)
        self.addCleanup(database.close)
        return PaperStore(database, document)

    def test_reopen_preserves_each_document_and_orders_marks_by_page(self):
        first = self.open_store()
        self.assertEqual(first.state(), ("", 1))
        first.save_notes("", "结论\n与展望")
        first.position(3)
        earlier = replace(self.mark, page=1)
        first.save_mark(self.mark, None)
        first.save_mark(earlier, None)
        second = PaperStore(first.db, "paper-b")
        self.assertEqual(second.state(), ("", 1))
        self.assertEqual(second.marks(), [])
        second.save_mark(self.mark, None)
        second.position(9)
        second.save_notes("", "另一篇")
        first.db.close()

        reopened = self.open_store()
        self.assertEqual(reopened.state(), ("结论\n与展望", 3))
        self.assertEqual(reopened.marks(), [earlier, self.mark])
        reopened.remove(self.mark)
        self.assertEqual(reopened.marks(), [earlier])
        other = self.open_store("paper-b")
        self.assertEqual(other.state(), ("另一篇", 9))
        self.assertEqual(other.marks(), [self.mark])

    def test_stale_notes_do_not_overwrite_the_other_tab_or_reading_position(self):
        left, right = self.open_store(), self.open_store()
        original, _ = right.state()
        left.save_notes(original, "新笔记")
        right.position(6)
        with self.assertRaises(PaperError):
            right.save_notes(original, "过期改动")
        self.assertEqual(right.state(), ("新笔记", 6))
        right.save_notes("新笔记", "")
        self.assertEqual(left.state(), ("", 6))

    def test_conflicting_insert_update_and_delete_leave_newer_mark_untouched(self):
        left, right = self.open_store(), self.open_store()
        left.save_mark(self.mark, None)
        changed = replace(self.mark, note="新批注")
        with self.assertRaises(PaperError):
            right.save_mark(changed, None)
        left.save_mark(changed, self.mark)
        with self.assertRaises(PaperError):
            right.save_mark(replace(self.mark, note="过期编辑"), self.mark)
        with self.assertRaises(PaperError):
            right.remove(self.mark)
        self.assertEqual(right.marks(), [changed])
        right.remove(changed)
        with self.assertRaises(PaperError):
            left.save_mark(self.mark, changed)
        self.assertEqual(left.marks(), [])

    def test_unicode_limits_reject_invalid_edits_without_losing_saved_data(self):
        store = self.open_store()
        notes = "字" * 65536
        store.save_notes("", notes)
        with self.assertRaises(PaperError):
            store.save_notes(notes, notes + "字")
        self.assertEqual(store.state(), (notes, 1))
        mark = replace(self.mark, quote="字" * 12000, note="文" * 8192)
        store.save_mark(mark, None)
        for invalid in (replace(mark, quote=""), replace(mark, quote=mark.quote + "字"),
                        replace(mark, note=mark.note + "文")):
            with self.assertRaises(PaperError):
                store.save_mark(replace(invalid, page=5), None)
        self.assertEqual(store.marks(), [mark])


def two_page_pdf(rotation=0):
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Count 2 /Kids [4 0 R 6 0 R] /MediaBox [0 0 300 400] "
        b"/Resources << /Font << /F1 3 0 R >> >> >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    for label in (b"First page", b"Second page"):
        content = b"BT /F1 14 Tf 50 300 Td (" + label + b") Tj ET\n"
        objects.append(b"<< /Type /Page /Parent 2 0 R /Rotate %d /Contents %d 0 R >>" %
                       (rotation, len(objects) + 2))
        objects.append(b"<< /Length %d >>\nstream\n" % len(content) + content + b"endstream")
    pdf = bytearray(b"%PDF-1.4\n")
    offsets = [b"0000000000 65535 f \n"]
    for number, body in enumerate(objects, 1):
        offsets.append(b"%010d 00000 n \n" % len(pdf))
        pdf.extend(b"%d 0 obj\n" % number + body + b"\nendobj\n")
    start = len(pdf)
    pdf.extend(b"xref\n0 %d\n" % len(offsets) + b"".join(offsets))
    pdf.extend(b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n" % (len(offsets), start))
    return bytes(pdf) + b"%%EOF\n"


class PaperFileTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / "论文.PDF"
        self.path.write_bytes(two_page_pdf())

    def test_rejects_invalid_inputs_before_starting_a_parser(self):
        link = self.path.with_name("link.pdf")
        link.symlink_to(self.path)
        with patch("browser_paper.run_poppler") as parser:
            for path in (Path("relative.pdf"), self.path.with_suffix(".txt")):
                with self.assertRaises(PaperError):
                    PaperFile(path)
            with self.assertRaises(OSError):
                PaperFile(link)
            self.path.write_bytes(b"not a PDF")
            with self.assertRaises(PaperError):
                PaperFile(self.path)
            with self.path.open("wb") as stream:
                stream.write(b"%PDF-")
                stream.truncate(256 * 1024 * 1024 + 1)
            with self.assertRaises(PaperError):
                PaperFile(self.path)
            parser.assert_not_called()

    def test_page_range_and_replaced_document_are_checked_before_rendering(self):
        with patch("browser_paper.run_poppler", return_value=b"Pages: 2\n") as parser:
            paper = PaperFile(self.path)
            parser.reset_mock()
            for page in (0, 3):
                with self.assertRaises(PaperError):
                    paper.read_page(page)
            replacement = self.path.with_name("new.pdf")
            replacement.write_bytes(self.path.read_bytes())
            replacement.replace(self.path)
            with self.assertRaises(PaperError):
                paper.read_page(1)
            parser.assert_not_called()

    def test_invalid_page_counts_and_mid_render_changes_are_rejected(self):
        with patch("browser_paper.run_poppler") as parser:
            for info in (b"", b"Pages: 0\n", b"Pages: 100001\n"):
                parser.return_value = info
                with self.assertRaises(PaperError):
                    PaperFile(self.path)
            parser.return_value = b"Pages: 2\n"
            paper = PaperFile(self.path)

            def render(stream, program, *args):
                if program == "pdftoppm":
                    with self.path.open("ab") as writer:
                        writer.write(b"\n% Updated\n")
                    return b"\x89PNG\r\n\x1a\n"
                return b'<page width="300" height="400"></page>'

            parser.side_effect = render
            with self.assertRaises(PaperError):
                paper.read_page(1)

    @unittest.skipUnless(
        hasattr(os, "memfd_create") and all(os.access("/usr/bin/" + program, os.X_OK)
            for program in ("bwrap", "prlimit", "pdfinfo", "pdftoppm", "pdftotext")),
        "Linux, bubblewrap, util-linux and Poppler required",
    )
    def test_sandboxed_poppler_renders_and_extracts_only_the_requested_page(self):
        paper = PaperFile(self.path)
        self.assertEqual(paper.count, 2)
        self.assertEqual(paper.digest, hashlib.sha256(self.path.read_bytes()).hexdigest())
        for page, expected in ((2, "Second page"), (1, "First page")):
            png, words = paper.read_page(page)
            self.assertTrue(png.startswith(b"\x89PNG\r\n\x1a\n"))
            self.assertEqual(paper_text(words, 0, len(words) - 1), expected)
            for word in words:
                left, top, right, bottom = word.box
                self.assertTrue(0 <= left < right <= 1 and 0 <= top < bottom <= 1)

        self.path.write_bytes(two_page_pdf(rotation=90))
        _, rotated = PaperFile(self.path).read_page(1)
        self.assertAlmostEqual(rotated[0].box[1], 50 / 300, places=3)
        self.assertAlmostEqual(rotated[0].box[0], 0.74, places=2)
