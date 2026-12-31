"""Download policy and destination tests, independent of GTK and WebKit."""

from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch
from urllib.parse import unquote, urlsplit

import browser_downloads as module
from browser_webkit import web_url


class DownloadTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name) / "下载"
        glib = Mock()
        glib.get_user_special_dir.return_value = str(self.folder)
        webkit = Mock()
        webkit.get_major_version.return_value = 2
        webkit.get_minor_version.return_value = 40
        globals_patch = patch.multiple(module, create=True, web_url=web_url, GLib=glib, WebKit2=webkit)
        globals_patch.start()
        self.addCleanup(globals_patch.stop)
        self.downloads = module.Downloads.__new__(module.Downloads)
        self.downloads.active = self.downloads.target = self.downloads.staging = None
        self.downloads.closed = False
        for name in ("browser", "bar", "label", "save", "stop"):
            setattr(self.downloads, name, Mock())
        self.addCleanup(self.downloads.close)
        self.download = Mock()
        self.download.get_request().get_uri.return_value = "https://example.org/file"
        self.response = self.download.get_response()
        self.response.get_uri.return_value = "https://example.org/file"
        self.response.get_status_code.return_value = 200
        self.response.get_content_length.return_value = 3

    def test_safe_single_component_names_and_collisions(self):
        for suggestion in ("", None, "..", "../../.login", " .-._\u202eexe", "\u3000.hidden",
                           "first\nsecond", r"C:\Temp\..\note.txt", "字" * 100 + ".pdf"):
            with self.subTest(suggestion=suggestion):
                path = module.download_path(self.folder, suggestion)
                self.assertEqual(path.parent, self.folder)
                self.assertFalse(path.name.startswith((".", "-")))
                self.assertNotRegex(path.name, r"[\n\\\u202e]")
                self.assertLessEqual(len(path.name.encode()), 200)
        self.assertTrue(module.download_name("字" * 100 + ".pdf").endswith(".pdf"))
        self.folder.mkdir()
        (self.folder / "论文.pdf").touch()
        (self.folder / "论文 (1).pdf").symlink_to(self.folder / "missing")
        self.assertEqual(module.download_path(self.folder, "论文.pdf").name, "论文 (2).pdf")

    def test_only_web_attachments_and_unsupported_mime_trigger_downloads(self):
        for url, disposition, supported, expected in (
            ("file:///tmp/doc.pdf", "attachment", False, False),
            ("https://example.org/", "inline", True, False),
            ("https://example.org/", " AtTaChMeNt ; filename=x", True, True),
            ("https://example.org/", None, False, True),
        ):
            with self.subTest(url=url, disposition=disposition):
                decision = Mock()
                decision.get_response.return_value = self.response
                decision.is_mime_type_supported.return_value = supported
                self.response.get_uri.return_value = url
                self.response.get_http_headers().get_one.return_value = disposition
                self.assertEqual(self.downloads.response(decision), expected)
                self.assertEqual(decision.download.called, expected)
        decision = Mock()
        decision.get_response.return_value = self.response
        decision.is_mime_type_supported.return_value = False
        decision.is_main_frame_main_resource.return_value = False
        self.assertTrue(self.downloads.response(decision))
        decision.ignore.assert_called_once()
        decision.download.assert_not_called()

    def test_wait_for_confirmation_and_reject_concurrent_request(self):
        self.downloads.started(self.download)
        self.assertTrue(self.downloads.decide(self.download, "sample.txt"))
        second = Mock()
        self.downloads.started(second)
        second.cancel.assert_called_once()
        self.assertEqual(self.downloads.active, self.download)
        self.download.set_destination.assert_not_called()
        self.downloads.cancel()
        self.download.cancel.assert_called_once()
        self.downloads.finished(self.download)
        self.assertFalse(self.folder.exists())

    def test_unsafe_response_is_cancelled(self):
        for url in ("file:///tmp/doc.pdf", "data:text/plain,test", "https://u:p@example.org/"):
            with self.subTest(url=url):
                self.downloads.started(self.download)
                self.response.get_uri.return_value = url
                self.assertTrue(self.downloads.decide(self.download, "sample.txt"))
                self.download.cancel.assert_called_once()
                self.download.reset_mock()
        self.assertFalse(self.folder.exists())

    def start_transfer(self):
        self.downloads.started(self.download)
        self.downloads.decide(self.download, "sample.txt")
        self.downloads.accept()
        self.download.set_allow_overwrite.assert_called_once_with(False)
        path = Path(unquote(urlsplit(self.download.set_destination.call_args.args[0]).path))
        self.assertEqual(path.parent.parent, self.folder)
        path.write_bytes(b"abc")
        self.assertFalse((self.folder / "sample.txt").exists())

    def test_finished_publishes_only_a_complete_file(self):
        self.start_transfer()
        self.downloads.finished(self.download)
        target = self.folder / "sample.txt"
        self.assertEqual(list(self.folder.iterdir()), [target])
        self.assertEqual(target.read_bytes(), b"abc")

    def test_no_overwrite_when_another_writer_wins(self):
        self.start_transfer()
        target = self.folder / "sample.txt"
        target.write_bytes(b"existing")
        self.downloads.finished(self.download)
        self.assertEqual(target.read_bytes(), b"existing")
        self.assertEqual(list(self.folder.iterdir()), [target])
        self.downloads.browser.message.assert_called_once()

    def test_close_discards_partial_file(self):
        self.start_transfer()
        self.downloads.close()
        self.download.cancel.assert_called_once()
        self.downloads.finished(self.download)
        self.assertEqual(list(self.folder.iterdir()), [])

    def test_failure_followed_by_finished_does_not_publish(self):
        self.start_transfer()
        self.downloads.failed(self.download, None)
        self.downloads.finished(self.download)
        self.assertEqual(list(self.folder.iterdir()), [])
        self.downloads.browser.message.assert_called_once()
