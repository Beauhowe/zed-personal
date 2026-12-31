"""Address-bar checks run without GTK, a display or network access."""

import unittest
from urllib.parse import parse_qs, urlsplit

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
