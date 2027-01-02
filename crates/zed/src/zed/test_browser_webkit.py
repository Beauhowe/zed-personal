"""Browser checks without GTK, a display or network access."""

from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch
from urllib.parse import parse_qs, urlsplit

import browser_webkit as web
from browser_webkit import address_url, web_url


class AddressTests(unittest.TestCase):
    def test_web_addresses(self):
        for text, expected in (
            ("  https://example.org/  ", "https://example.org/"),
            ("http://example.org/paper.pdf", "http://example.org/paper.pdf"),
            ("example.org/docs/paper.pdf", "https://example.org/docs/paper.pdf"),
            ("example.org:8443/news", "https://example.org:8443/news"),
            ("localhost:8000/doc.pdf", "http://localhost:8000/doc.pdf"),
            ("127.0.0.1:8080", "http://127.0.0.1:8080"),
            ("[::1]:8000/path", "http://[::1]:8000/path"),
        ):
            with self.subTest(text=text):
                self.assertEqual(address_url(text), expected)

    def test_paper_view_requires_a_previously_granted_local_pdf(self):
        browser = web.Browser.__new__(web.Browser)
        browser.view = Mock()
        local = Path("/tmp/tests/a # 文档.pdf")
        browser.local_pdfs = {local.as_uri()}
        for uri in (None, "file:///tmp/other.pdf", "about:blank", "https://example.org/a.pdf"):
            browser.view.get_uri.return_value = uri
            self.assertIsNone(browser.pdf_path())
        browser.view.get_uri.return_value = local.as_uri() + "#page=2"
        self.assertEqual(browser.pdf_path(), local)

    def test_query_encoding(self):
        query = "论文 C++ & Rust"
        parts = urlsplit(address_url(query))
        self.assertEqual((parts.scheme, parts.hostname), ("https", "duckduckgo.com"))
        self.assertEqual(parse_qs(parts.query), {"q": [query]})

    def test_file_names_are_not_search_queries(self):
        for text in (
            "/tmp/example.pdf", "~/notes/a.pdf", "./draft", "folder/file.txt",
            "paper.PDF", "draft 1.pdf", "docs/paper.pdf", r"C:\papers\draft.pdf",
        ):
            with self.subTest(text=text):
                self.assertIsNone(address_url(text))

    def test_reject_unsupported_or_malformed_urls(self):
        for text in (
            "", "file:///tmp/paper.pdf", "javascript:1", "data:text/html,hello",
            "mailto:name@example.org", "ftp://example.org", "http://[bad",
            "https://name:password@example.org", "https://host:99999", "https://",
            "https://host/\nheader", "https://host/a b", "https://host\\path",
        ):
            with self.subTest(text=text):
                self.assertFalse(web_url(text))
                self.assertIsNone(address_url(text))


class SessionTests(unittest.TestCase):
    def setUp(self):
        browser = self.browser = web.Browser.__new__(web.Browser)
        browser.host = Mock()
        browser.closed = False
        browser._paper = browser.pending_reader = browser.catalog = None
        browser.local_pdfs = set()
        browser.last_location = {"kind": "start"}
        browser.view, browser.send = Mock(), Mock()
        browser.view.get_uri.return_value = "about:blank"

    def test_background_preview_does_not_intercept_source_keystrokes(self):
        browser = self.browser
        browser.child = Mock()
        browser.focus = Mock()
        browser.child.attach.return_value = True
        browser.command("show", focus=False, parent=42)
        browser.child.attach.assert_called_once_with(parent=42)
        browser.child.focus_x11.assert_called_once_with(False)
        browser.focus.assert_not_called()
        browser.command("show", focus=True, parent=42)
        browser.focus.assert_called_once_with()

    def test_rebuild_renews_only_the_original_pdf_grant(self):
        browser = self.browser
        browser.leave_paper = Mock(return_value=True)
        browser.message = Mock()
        with TemporaryDirectory() as temp:
            path = Path(temp).resolve() / "论文 方法.pdf"
            path.write_bytes(b"%PDF-1.7")
            browser.view.get_uri.return_value = path.as_uri()
            browser.command("refresh_pdf")
            browser.view.reload_bypass_cache.assert_not_called()
            browser.local_pdfs.add(path.as_uri())
            browser.command("refresh_pdf")
            browser.view.reload_bypass_cache.assert_called_once_with()
            self.assertEqual(browser.pdf_uri, path.as_uri())
            other = path.rename(path.with_name("other.pdf"))
            path.symlink_to(other)
            browser.command("refresh_pdf")
            self.assertIsNone(browser.pdf_uri)
            browser.view.reload_bypass_cache.assert_called_once_with()

    def test_web_location_omits_query_fragment_and_title(self):
        browser = self.browser
        browser.view.get_uri.return_value = "https://example.org/news?q=hidden#secret"
        browser.publish_location()
        browser.publish_location()
        browser.send.assert_called_once_with("location", location={
            "kind": "web", "url": "https://example.org/news",
        })
        for url in ("https://example.org/news?access_token=hidden", "file:///tmp/not-granted.pdf",
                    "https://person:password@example.org", "data:text/html,hidden"):
            browser.view.get_uri.return_value = url
            browser.publish_location()
            self.assertEqual(browser.last_location, {"kind": "start"})
        self.assertEqual(browser.send.call_count, 2)

    def test_reader_receives_committed_page_and_returns_to_library(self):
        browser = self.browser
        browser.catalog = Mock(active=True)
        path = Path("/tmp/Figure #一.pdf")
        desk = Mock(path=path, page=0, start_page=3)
        browser.paper = desk
        self.assertEqual(browser.last_location, dict(kind="pdf", path=str(path), page=3, reader=True))
        desk.page = 4
        desk.number.connect.call_args.args[1](desk.number)
        self.assertEqual(browser.last_location["page"], 4)
        browser.paper = None
        self.assertEqual(browser.last_location, {"kind": "library"})
        browser.catalog.active = False
        browser.view.get_uri.return_value = path.as_uri()
        browser.local_pdfs.add(path.as_uri())
        browser.publish_location()
        self.assertEqual(browser.last_location, dict(kind="pdf", path=str(path), page=None, reader=False))

    def test_restore_rechecks_file_contents_and_defers_reader_until_navigation(self):
        browser = self.browser
        browser.navigate, browser.message = Mock(), Mock()
        with TemporaryDirectory() as temp:
            path = Path(temp).resolve() / "Figure #一.pdf"
            location = dict(kind="pdf", path=str(path), page=2, reader=True)
            path.write_bytes(b"not pdf")
            browser.command("restore", location=location)
            browser.navigate.assert_not_called()
            browser.send.assert_called_once_with("location", location={"kind": "start"})
            path.write_bytes(b"%PDF-1.7")
            browser.command("restore", location=location)
            browser.navigate.assert_called_once_with(path.as_uri())
            self.assertEqual(browser.pending_reader, (path.as_uri(), 2))
            browser.view.get_uri.return_value = path.as_uri()
            browser.local_pdfs.add(path.as_uri())
            browser.publish_location()
            self.assertEqual(browser.send.call_count, 1)

    def test_temporary_profile_neither_publishes_nor_restores(self):
        browser = self.browser
        browser.host.root = None
        browser.navigate = Mock()
        browser.view.get_uri.return_value = "https://example.org/news"
        browser.publish_location()
        browser.command("restore", location={"kind": "web", "url": "https://example.org/news"})
        browser.send.assert_not_called()
        browser.navigate.assert_not_called()

    def test_mode_and_server_keys_take_precedence_in_the_paper_library(self):
        browser = self.browser
        browser.child, browser.catalog = Mock(), Mock(active=True)
        gdk = Mock(KEY_o=111, KEY_v=118, keyval_to_lower=lambda key: key)
        gdk.ModifierType = Mock(CONTROL_MASK=1, MOD1_MASK=2, SHIFT_MASK=4)
        with patch.object(web, "Gdk", gdk, create=True):
            for key, action in ((111, "switch_mode"), (118, "open_servers")):
                self.assertTrue(browser.key(None, Mock(keyval=key, state=3)))
                browser.child.focus_x11.assert_called_with(False)
                browser.send.assert_called_with(action)
        browser.catalog.key.assert_not_called()


class LibraryTests(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.parent = Path(temp.name) / "zed-personal"
        self.parent.mkdir()
        self.root = web.profile_path(self.parent)
        self.library = web.Library(self.root)
        self.addCleanup(self.library.db.close)
        self.url = "https://example.org/研究?id=42"

    def test_requires_private_personal_directory(self):
        self.assertEqual(self.root.stat().st_mode & 0o777, 0o700)
        self.assertIsNone(web.profile_path(self.parent.with_name("zed")))
        self.assertIsNone(web.profile_path("zed-personal"))
        self.root.chmod(0o755)
        with self.assertRaises(ValueError):
            web.profile_path(self.parent)
        self.root.chmod(0o700)
        (self.root / "cookies.sqlite3").symlink_to(self.parent / "shared")
        with self.assertRaises(ValueError):
            web.profile_path(self.parent)

    def test_bookmarks_and_history_are_independent_after_restart(self):
        bookmark = self.url + "#abstract"
        self.assertTrue(self.library.toggle(bookmark, "Résumé 论文"))
        self.library.visit(bookmark, "另一标题")
        self.library.db.close()
        reopened = web.Library(self.root)
        self.addCleanup(reopened.db.close)
        self.assertTrue(reopened.bookmarked(bookmark))
        self.assertEqual(reopened.rows(False, "  RÉSUMÉ ", 0)[0][:2], (bookmark, "Résumé 论文"))
        self.assertEqual(reopened.rows(True, "标题", 0)[0][0], self.url)
        self.assertEqual(reopened.rows(True, "研究", 0)[0][0], self.url)
        reopened.clear_history()
        self.assertFalse(reopened.rows(True, "", 0))
        self.assertFalse(reopened.toggle(bookmark, "Résumé"))
        self.assertFalse(reopened.bookmarked(bookmark))

    def test_history_excludes_local_documents_and_sensitive_callbacks(self):
        for url in ("file:///tmp/Paper.pdf", "about:blank", "https://a:b@example.org/",
                    "data:text/html,hidden", "javascript:alert(1)", self.url + "x" * 8200):
            self.assertIsNone(self.library.visit(url, "private"))
            with self.assertRaises(ValueError):
                self.library.toggle(url, "private")
        for key in ("code", "ACCESS_TOKEN", "%74oken", "api_key", "X-Amz-Signature"):
            self.assertIsNone(self.library.visit(f"{self.url}&{key}=secret", "private"))
        self.assertFalse(self.library.rows(True, "", 0))
        self.assertEqual(web.history_url(self.url + "#access_token=abc"), self.url)

    def test_paper_tab_name_cannot_replace_the_hidden_website_title(self):
        browser = web.Browser.__new__(web.Browser)
        browser.view = Mock()
        browser.view.get_uri.return_value = self.url
        browser.view.get_title.return_value = "Website"
        browser.host = Mock()
        browser.host.library = self.library
        browser.send = Mock()
        browser.last_title = None
        browser.visit = self.library.visit(self.url, "Initial")
        browser.catalog = Mock(active=True, tab_title="Private paper")
        browser.closed = False
        browser._paper = browser.pending_reader = None
        browser.last_location = {"kind": "start"}
        browser.title()
        browser.send.assert_any_call("location", location={"kind": "library"})
        browser.send.assert_called_with("title", title="Private paper")
        self.assertEqual(self.library.rows(True, "", 0)[0][:2], (self.url, "Website"))

    def test_late_title_never_recreates_or_replaces_history(self):
        with patch.object(web.time, "time_ns", side_effect=[22, 32]):
            old = self.library.visit(self.url, "example.org")
            self.assertTrue(self.library.update_title(old, "论文 A"))
            self.assertEqual(len(self.library.rows(True, "论文", 0)), 1)
            latest = self.library.visit(self.url, "论文 B")
        self.assertFalse(self.library.update_title(old, "迟到的 A"))
        self.assertEqual(self.library.rows(True, "", 0), [(self.url, "论文 B", 32)])
        self.library.remove(True, self.url)
        self.assertFalse(self.library.update_title(latest, "迟到的 B"))
        self.assertFalse(self.library.rows(True, "", 0))

    def test_recent_unique_pages_and_literal_search(self):
        with patch.object(web, "HISTORY_LIMIT", 3), patch.object(web.time, "time_ns", side_effect=range(5)):
            for name in ("first", "second", "third", "second", "fourth"):
                self.library.visit(f"https://example.org/{name}", name + " 100%_")
        self.assertEqual([r[1] for r in self.library.rows(True, "%_", 0)],
                         ["fourth 100%_", "second 100%_", "third 100%_"])
        self.assertFalse(self.library.rows(True, "first", 0))
        self.assertFalse(self.library.rows(True, "' OR 1=1 --", 0))
        self.assertEqual(len(self.library.rows(True, "", 2)), 1)


class SelectionTests(unittest.TestCase):
    def setUp(self):
        self.browser = web.Browser.__new__(web.Browser)
        self.browser.closed = False
        self.browser.navigation = 1
        self.browser.window = Mock()
        self.browser.message = Mock()
        self.browser.send = Mock()
        self.view = Mock()
        self.url = "https://example.org/work?code=private#hidden"
        self.view.get_uri.return_value = self.url

    def selected(self, text, navigation=1):
        self.view.evaluate_javascript_finish.return_value.to_string.return_value = text
        self.browser.selected(self.view, None, (self.url, navigation))

    def test_only_selection_and_source_path_cross_the_bridge(self):
        self.selected("  选中这段话  ")
        self.browser.send.assert_called_once_with("ask", text="选中这段话",
                                                 source="https://example.org/work")

    def test_empty_oversize_stale_and_hidden_selections_are_ignored(self):
        self.selected(" ")
        self.selected("字" * 12001)
        self.selected("old page", 2)
        self.browser.window.get_visible.return_value = False
        self.selected("hidden")
        self.browser.send.assert_not_called()
