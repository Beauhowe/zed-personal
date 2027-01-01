"""Only synthetic PDF data and private temporary directories are used."""

import hashlib
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from browser_paper import PaperError
from paper_index import index_paper, scan_papers
from test_browser_paper import two_page_pdf


def active():
    return False


class PaperIndexTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.library = self.root / "文献"
        self.library.mkdir()
        self.path = self.library / "sample.PDF"
        self.path.write_bytes(two_page_pdf())

    def test_scan_is_recursive_and_deduplicates_overlapping_roots_and_hard_links(self):
        subfolder = self.library / "nested"
        subfolder.mkdir()
        paper = subfolder / "paper.pdf"
        paper.write_bytes(two_page_pdf())
        (self.library / "alias.pdf").hardlink_to(self.path)
        (subfolder / "text.txt").write_text("ignored")
        os.mkfifo(subfolder / "pipe.pdf")
        found = scan_papers([self.path, self.library, self.library, subfolder, paper], active)
        self.assertEqual(found, sorted([paper, self.path]))

    def test_links_and_noncanonical_paths_never_grant_access(self):
        other = self.root / "other"
        other.mkdir()
        (other / "outside.pdf").write_bytes(two_page_pdf())
        link = self.library / "folder"
        link.symlink_to(other)
        alias = self.library / "alias.pdf"
        alias.symlink_to(other / "outside.pdf")
        (self.library / "cycle").symlink_to(self.library)
        self.assertEqual(scan_papers([self.library], active), [self.path])
        with patch("browser_paper.run_poppler") as parser:
            for path in [link / "outside.pdf", alias, Path("relative.pdf"),
                         self.library / "../other/outside.pdf"]:
                with self.subTest(path=path), self.assertRaises(PaperError):
                    scan_papers([path], active)
                with self.assertRaises(PaperError):
                    index_paper(path, active)
            with self.assertRaises(PaperError):
                scan_papers([link], active)
            parser.assert_not_called()

    def test_scan_limits_raise_instead_of_silently_importing_a_subset(self):
        nested = self.library / "sub"
        nested.mkdir()
        (nested / "another.pdf").touch()
        for limit, value in (("PAPER_DEPTH_LIMIT", 0), ("PAPER_ENTRY_LIMIT", 1),
                             ("PAPER_BATCH_LIMIT", 1)):
            with self.subTest(limit=limit), patch("paper_index." + limit, value):
                with self.assertRaises(PaperError):
                    scan_papers([self.library], active)

    def test_non_utf8_names_never_reach_the_ui_or_database(self):
        path = self.library / os.fsdecode(b"bad-\xff.pdf")
        path.touch()
        with self.assertRaises(PaperError):
            scan_papers([self.library], active)
        with self.assertRaises(PaperError):
            index_paper(path, active)

    def test_scan_and_index_honor_cancellation_before_and_between_batches(self):
        with patch("browser_paper.run_poppler", return_value=b"Pages: 2\n") as info:
            with self.assertRaisesRegex(PaperError, "取消"):
                scan_papers([self.library], lambda: True)
            with self.assertRaisesRegex(PaperError, "取消"):
                index_paper(self.path, lambda: True)
            info.assert_not_called()
            with patch("paper_index.PAPER_PAGE_BATCH", 1), \
                    patch("paper_index.run_poppler", return_value=b"text\f") as extract:
                with self.assertRaisesRegex(PaperError, "取消"):
                    index_paper(self.path, lambda: extract.called)
                self.assertEqual(extract.call_count, 1)

    def test_page_batches_keep_doi_and_blank_pages_in_place(self):
        with patch("browser_paper.run_poppler", return_value=b"Pages: 2\n") as info, \
                patch("paper_index.PAPER_PAGE_BATCH", 1), \
                patch("paper_index.run_poppler", side_effect=[
                    b"An article (https://doi.org/10.12345/A(x)).\n\n\f", b"\f",
                ]) as extract:
            paper = index_paper(self.path, active)
            info.assert_called_once()
            self.assertEqual(paper.doi, "10.12345/A(x)")
            self.assertEqual(paper.pages, ["An article (https://doi.org/10.12345/A(x)).", ""])
            self.assertEqual(paper.title, self.path.stem)
            self.assertEqual((paper.year, paper.author), ("", ""))
            self.assertEqual([call.args[2:6] for call in extract.call_args_list],
                             [("-f", "1", "-l", "1"), ("-f", "2", "-l", "2")])

    def test_replaced_folder_invalidates_results_even_if_original_file_is_intact(self):
        def replace(*args):
            self.library.rename(self.root / "old")
            self.library.mkdir()
            self.path.write_bytes(two_page_pdf())
            return b"page one\fpage two\f"

        with patch("browser_paper.run_poppler", return_value=b"Pages: 2\n"), \
                patch("paper_index.run_poppler", side_effect=replace):
            with self.assertRaisesRegex(PaperError, "变化"):
                index_paper(self.path, active)

    def test_malformed_boundaries_and_oversized_output_are_rejected(self):
        with patch("browser_paper.run_poppler", return_value=b"Pages: 1001\n"), \
                patch("paper_index.run_poppler") as extract:
            with self.assertRaisesRegex(PaperError, "1,000"):
                index_paper(self.path, active)
            extract.assert_not_called()
        with patch("browser_paper.run_poppler", return_value=b"Pages: 2\n"), \
                patch("paper_index.PAPER_TEXT_BYTES", 10):
            for data in [b"\f", b"a\fb", b"a\fb\fc\f", b"123456789\f\f"]:
                with self.subTest(data=data), patch("paper_index.run_poppler", return_value=data):
                    with self.assertRaises(PaperError):
                        index_paper(self.path, active)

    @unittest.skipUnless(
        hasattr(os, "memfd_create") and all(os.access("/usr/bin/" + name, os.X_OK)
            for name in ("bwrap", "prlimit", "pdfinfo", "pdftotext")),
        "Linux, bubblewrap, util-linux and Poppler required",
    )
    def test_offline_poppler_metadata_text_and_image_only_pages(self):
        title = "导航实验".encode("utf-16-be").hex().encode()
        info = (b"<< /Title <FEFF" + title + b"> /Author (Test Author) "
                b"/CreationDate (D:20260114124515Z) /Keywords (doi:10.1111/article.123) >>")
        pdf = two_page_pdf().replace(b"/Root 1 0 R >>", b"/Root 1 0 R /Info " + info + b" >>")
        self.path.write_bytes(pdf)
        paper = index_paper(self.path, active)
        self.assertEqual((paper.path, paper.digest), (self.path, hashlib.sha256(pdf).hexdigest()))
        self.assertEqual((paper.title, paper.author, paper.year, paper.doi),
                         ("导航实验", "Test Author", "2026", "10.1111/article.123"))
        self.assertEqual(paper.pages, ["First page", "Second page"])
        for label in (b"First page", b"Second page"):
            content = b"BT /F1 14 Tf 50 300 Td (" + label + b") Tj ET"
            image = b"BI /W 1 /H 1 /BPC 8 /CS /G ID \x80 EI"
            pdf = pdf.replace(content, image.ljust(len(content)))
        self.path.write_bytes(pdf)
        self.assertEqual(index_paper(self.path, active).pages, ["", ""])
