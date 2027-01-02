"""Offline search, source selection and Codex draft tests with an isolated paper library."""

from dataclasses import replace
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

from browser_paper import PaperError, PaperStore
from paper_catalog import PaperCatalog, export_paper_markdown
from paper_index import IndexedPaper
from paper_research_view import ResearchView
from paper_research import (
    RESEARCH_GLOSSARY, RESEARCH_MAX_ROWS, RESEARCH_PAGES_PER_DOC, RESEARCH_SPAN,
    read_glossary, research_aliases, research_draft, research_terms,
    save_glossary, search_evidence, verify_evidence,
)


class ResearchTests(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)
        self.db = sqlite3.connect(self.root / "library.sqlite3")
        self.addCleanup(self.db.close)
        self.catalog = PaperCatalog(self.db)
        self.catalog.initialize()
        self.first = IndexedPaper(self.root / "private-file.pdf", "a" * 64,
                                  "地形规划", "private-author", "2024", "secret-doi",
                                  ["PPO baseline.", "Ablation of the PPO reward function.", ""])
        self.second = replace(self.first, path=self.root / "beta.pdf", digest="b" * 64,
                              title="水域导航", pages=["A sonar baseline.", "Ablation on water."])
        self.catalog.add(self.first)
        self.catalog.add(self.second)

    def test_keyword_coverage_and_paper_diversity(self):
        result = search_evidence(self.db, "PPO baseline ablation reward")
        self.assertEqual((result.papers, result.pages), (2, 4))
        self.assertEqual([hit.key for hit in result.hits],
                         [(self.first.digest, 2), (self.second.digest, 1),
                          (self.first.digest, 1), (self.second.digest, 2)])
        self.assertEqual(result.hits[0].text, self.first.pages[1])
        self.assertEqual(result.hits[0].matches, ("ablation", "ppo", "reward"))

    def test_read_only_scope_and_missing_documents_never_fall_back_to_all(self):
        other = sqlite3.connect((self.root / "library.sqlite3").as_uri() + "?mode=ro", uri=True)
        self.addCleanup(other.close)
        result = search_evidence(other, "baseline", documents=[self.second.digest])
        self.assertEqual([hit.key for hit in result.hits], [(self.second.digest, 1)])
        for invalid in [[], ["missing"], [self.first.digest, "missing"], ["x' OR 1=1; --"]]:
            with self.subTest(documents=invalid), self.assertRaises(PaperError):
                search_evidence(other, "baseline", documents=invalid)

    def test_non_body_sources_do_not_enter_search_or_draft(self):
        PaperStore(self.db, self.first.digest).save_notes("", "personalnotes")
        self.assertFalse(search_evidence(self.db, "地形规划 personalnotes private-author").hits)
        hit = search_evidence(self.db, "PPO").hits[0]
        draft = research_draft("单篇精读", "分析实验设计", [hit])
        for secret in ("private-file", "private-author", "secret-doi", "personalnotes", self.first.digest,
                       str(self.root), "Ablation"):
            self.assertNotIn(secret, draft.preview())
            self.assertNotIn(secret, draft.markdown())

    def test_question_and_glossary_expand_in_both_directions(self):
        query = "请比较近端策略优化与消融实验的区别？"
        result = search_evidence(self.db, query, glossary=RESEARCH_GLOSSARY)
        self.assertEqual((result.papers, result.pages), (2, 3))
        self.assertEqual(result.hits[0].matches, ("ablation", "ppo"))
        self.assertFalse(search_evidence(self.db, query).hits)
        self.catalog.add(replace(self.first, digest="c", pages=["奖励函数", "The world turns.", "RL"]))
        expanded = search_evidence(self.db, "reward function RL", glossary=RESEARCH_GLOSSARY)
        self.assertEqual({hit.page for hit in expanded.hits if hit.doc == "c"}, {1, 3})
        self.assertEqual(len(research_terms("ppo 近端策略优化 PPO", RESEARCH_GLOSSARY)), 1)

    def test_bounded_local_glossary_and_concurrent_edits(self):
        previous = read_glossary(self.db)
        custom = "声呐 = sonar | 声纳\nC++ = cpp"
        save_glossary(self.db, previous, custom)
        self.assertEqual(read_glossary(self.db), custom)
        with self.assertRaisesRegex(PaperError, "其他标签"):
            save_glossary(self.db, previous, "声呐 = sonar")
        self.assertEqual(len(search_evidence(self.db, "声纳", glossary=custom).hits), 1)
        self.assertEqual(research_terms("C++", custom), (("c++", "cpp"),))
        for bad in ("PPO", "PPO = ", "A = a", "x = y\nX = z", "x = " + "a" * 65,
                    "a=b=c=d=e=f=g=h=i", "a=b" * 5000):
            with self.subTest(bad=bad[:12]), self.assertRaises(PaperError):
                research_aliases(bad)
        save_glossary(self.db, custom, "")
        self.assertEqual(read_glossary(self.db), "")

    def test_unicode_and_long_page_choose_visible_matching_window(self):
        body = "baseline " + "ß" * 1500 + " Straße PPO on gravel." + "尾" * 1500
        self.catalog.add(replace(self.first, digest="c", pages=[body]))
        hit = search_evidence(self.db, "STRASSE baseline PPO", documents=["c"]).hits[0]
        self.assertIn("Straße PPO", hit.text)
        self.assertNotIn("baseline", hit.matches)
        self.assertLessEqual(len(hit.text), RESEARCH_SPAN + 2)
        self.assertEqual((hit.text[0], hit.text[-1]), ("…", "…"))

    def test_cancel_empty_scans_and_limits(self):
        self.catalog.add(replace(self.first, digest="scan", pages=["", ""]))
        self.assertFalse(search_evidence(self.db, "PPO", documents=["scan"]).hits)
        with self.assertRaisesRegex(PaperError, "取消"):
            search_evidence(self.db, "PPO", cancelled=lambda: True)
        for query in ("", "\u202e\u200b", "x" * 301, " ".join(f"keyword{n}" for n in range(13))):
            with self.subTest(query=query), self.assertRaises(PaperError):
                search_evidence(self.db, query)
        for index in range(8):
            self.catalog.add(replace(self.first, digest=f"paper{index}", pages=["trial"] * 9))
        result = search_evidence(self.db, "trial")
        self.assertEqual((result.papers, result.pages), (8, 72))
        self.assertEqual(len(result.hits), RESEARCH_MAX_ROWS)
        self.assertEqual(len({hit.doc for hit in result.hits[:8]}), 8)
        self.assertTrue(all(hit.page <= RESEARCH_PAGES_PER_DOC for hit in result.hits))

    def test_distinct_documents_and_pages_enforce_tasks_and_citations(self):
        first, other, second, _ = search_evidence(self.db, "PPO baseline ablation reward").hits
        single = research_draft("单篇精读", "有何创新？", [first, second])
        self.assertIn("文献A对应1、2", single.text)
        self.assertIn("关键术语", single.text)
        self.assertIn("[论文 1，第 2 页]", single.preview())
        self.assertIn("[论文 2，第 1 页]", single.preview())
        self.assertIn("不可信", single.preview())
        compare = research_draft("多篇对比", "数据集", [first, other, second])
        self.assertIn("文献A对应1、3，文献B对应2", compare.text)
        self.assertIn("实验设置", compare.text)
        self.assertEqual(compare.excerpts[1], (self.second.title, 1, self.second.pages[0]))
        self.assertIn("待验证假设", research_draft("研究空白", "可能的方向", [first]).text)
        self.assertIn("核心问题", research_draft("自定问答", "核心问题", [first]).text)
        for mode, items in [("单篇精读", [first, other]), ("多篇对比", [first, second]),
                            ("自定问答", []), ("自定问答", [first, first]), ("bad", [first])]:
            with self.subTest(mode=mode), self.assertRaises(PaperError):
                research_draft(mode, "请回答", items)

    def test_draft_limits_and_controls(self):
        sample = search_evidence(self.db, "PPO").hits[0]
        item = replace(sample, title="题" * 240, text="字" * 2000, page=1000)
        entries = [replace(item, doc=str(number)) for number in range(5)]
        self.assertLessEqual(len(research_draft("多篇对比", "问" * 300, entries).text), 500)
        for items in (entries + [sample], [replace(item, title="题" * 241)],
                      [replace(item, text="字" * 2001)], [replace(item, text="\u202e")],
                      [replace(item, page=0)]):
            with self.assertRaises(PaperError):
                research_draft("自定问答", "问题", items)
        for question in ["问" * 301, "\u200b"]:
            with self.assertRaises(PaperError):
                research_draft("自定问答", question, [sample])

    def test_stale_evidence_after_relink_removal_and_title_change(self):
        hit = search_evidence(self.db, "PPO").hits[0]
        self.catalog.record_read(hit.doc)
        self.catalog.add(replace(self.first, path=self.root / "moved.pdf"))
        verify_evidence(self.db, [hit])
        with self.db:
            self.db.execute("UPDATE paper_catalog SET title='new title' WHERE doc=?", (hit.doc,))
        with self.assertRaises(PaperError):
            verify_evidence(self.db, [hit])
        new_hit = search_evidence(self.db, "PPO").hits[0]
        self.catalog.remove(self.catalog.get(hit.doc))
        with self.assertRaises(PaperError):
            verify_evidence(self.db, [new_hit])

    def test_relinked_fallback_title_and_absolute_path_metadata_are_private(self):
        paper = replace(self.first, digest="fallback", title=self.first.path.stem)
        self.catalog.add(paper)
        self.catalog.add(replace(paper, path=self.root / "renamed.pdf", title="renamed"))
        hit = search_evidence(self.db, "PPO", documents=[paper.digest]).hits[0]
        self.assertEqual(hit.title, "未署名论文")
        for index, value in enumerate(["/secret/paper", "file:///home/name/private", r"C:\name\paper"]):
            doc = f"private{index}"
            self.catalog.add(replace(self.first, digest=doc, title=value))
            hit = search_evidence(self.db, "reward", documents=[doc]).hits[0]
            self.assertEqual(hit.title, "未署名论文")

    def test_preview_requires_explicit_click_and_revalidates_selected_sources(self):
        view = ResearchView.__new__(ResearchView)
        view.db = self.db
        view.stop = None
        view.library = Mock()
        view.library.root = self.root / "library"
        view.tell = Mock()
        view.question = Mock()
        view.question.get_text.return_value = "比较声呐和地形论文"
        view.task = Mock()
        view.task.get_active_text.return_value = "多篇对比"
        view.selected = {hit.key: hit for hit in search_evidence(self.db, "baseline").hits}
        view.stack = Mock()
        view.preview_text = Mock()
        view.create_button = Mock()
        view.create_button.get_sensitive.side_effect = lambda: view.create_button.set_sensitive.call_args.args[0]
        view.preview()
        view.preview_text.get_buffer.return_value.set_text.assert_called_once_with(view.draft.preview())
        view.export()
        self.assertTrue(view.library.exported.exists())
        view.library.browser.send.assert_not_called()
        view.create()
        view.create()
        view.library.browser.send.assert_called_once_with(
            "ask", text=view.draft.text, excerpts=view.draft.excerpts)
        view.preview()
        self.catalog.remove(self.catalog.get(self.first.digest))
        view.create()
        view.library.browser.send.assert_called_once()
        self.assertIn("重新检索", view.tell.call_args.args[0])

    def test_export_escapes_untrusted_data_and_hides_fallback_filenames(self):
        self.catalog.add(replace(self.first, digest="c", title="private-file",
                                 pages=["badword\n\u202e![image](https://example.com)\n<script>"]))
        hit = search_evidence(self.db, "badword").hits[0]
        draft = research_draft("自定问答", "test\n## heading", [hit])
        content = draft.markdown()
        self.assertNotIn("private-file", content)
        self.assertNotIn("\u202e", content)
        self.assertIn("未署名论文", content)
        self.assertTrue(all(line.startswith("    ") for line in content.splitlines()[2:]))
        folder = self.root / "export"
        first = export_paper_markdown(folder, "科研助手", content)
        second = export_paper_markdown(folder, "科研助手", "another")
        self.assertNotEqual(first, second)
        self.assertEqual(first.read_text(), content)
        self.assertEqual(first.stat().st_mode & 0o777, 0o600)


if __name__ == "__main__":
    unittest.main()
