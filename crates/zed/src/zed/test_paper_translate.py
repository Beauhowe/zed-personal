"""Run without installing native inference libraries or downloading weights."""

import json
import os
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock

import paper_translate as worker


class TranslationTests(unittest.TestCase):
    def test_sentence_boundaries_keep_abbreviations_decimals_and_captions(self):
        paragraph = ("Fig. 2. Performance in Fig. 1 improved by 3.5%. "
                     "Smith et al. compare scores (e.g. 0.5).\nHow? Yes!")
        self.assertEqual(list(worker.sentences(paragraph)), [
            "Fig. 2. Performance in Fig. 1 improved by 3.5%.",
            "Smith et al. compare scores (e.g. 0.5).", "How?", "Yes!",
        ])
        self.assertEqual(list(worker.sentences("See Figure 1. Continue.")),
                         ["See Figure 1.", "Continue."])

    def test_input_is_bounded_and_requires_an_array_of_strings(self):
        self.assertEqual(worker.paragraphs('["论文", ""]'.encode()), ["论文", ""])
        page = ["x" * worker.MAX_PAGE]
        self.assertEqual(worker.paragraphs(json.dumps(page).encode()), page)
        for value in [None, "message", ["part", 123], page + ["!"]]:
            with self.subTest(value_type=type(value)), self.assertRaises(ValueError):
                worker.paragraphs(json.dumps(value).encode())
        with self.assertRaises(ValueError):
            worker.paragraphs(b" " * worker.MAX_BYTES + b"[]")

    def test_long_input_never_loses_a_word_or_an_unspaced_tail(self):
        tokenizer = Mock()
        tokenizer.encode.side_effect = lambda text, out_type: list(text)
        for sentence in ("Title " + "data " * 700 + "tail", "X" * worker.MAX_PAGE):
            fragments = list(worker.chunks(sentence, tokenizer))
            self.assertTrue(all(0 < len(tokens) <= worker.MAX_TOKENS for _, tokens in fragments))
            joined = "".join(text for text, _ in fragments)
            self.assertEqual(joined.replace(" ", ""), sentence.replace(" ", ""))

    def test_order_repeats_and_target_only_sentencepiece_tokens(self):
        tokenizer, translator = Mock(), Mock()
        tokenizer.encode.side_effect = lambda text, out_type: [text]
        translator.translate_batch.return_value = [
            SimpleNamespace(hypotheses=[["▁我们", "测试", "。"]]),
            SimpleNamespace(hypotheses=[["▁结果", "。"]]),
        ]
        values = ["We test. Results.", "", "We test.", "x = 3.14", "https://example.org/", "中文"]
        output = worker.translate(values, tokenizer, translator)
        self.assertEqual(output, ["我们测试。 结果。", "", "我们测试。", *values[3:]])
        self.assertEqual(translator.translate_batch.call_args.args[0], [["We test."], ["Results."]])

    def test_caps_headings_do_not_change_short_acronyms(self):
        tokenizer, translator = Mock(), Mock()
        tokenizer.encode.side_effect = lambda text, out_type: [text]
        translator.translate_batch.return_value = [
            SimpleNamespace(hypotheses=[["摘要"]]),
            SimpleNamespace(hypotheses=[["GPU", " 结果"]]),
        ]
        self.assertEqual(worker.translate(["ABSTRACT", "GPU RESULTS"], tokenizer, translator),
                         ["摘要", "GPU 结果"])
        self.assertEqual(translator.translate_batch.call_args.args[0], [["Abstract"], ["GPU results"]])

    def test_worker_rejects_malformed_input_without_logging_it(self):
        with tempfile.TemporaryDirectory() as root:
            result = subprocess.run(
                [sys.executable, "-I", "-B", "-c", Path(worker.__file__).read_text(), root],
                input=b'["private-test", false]', capture_output=True, timeout=5,
            )
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse(result.stdout)
        self.assertTrue(result.stderr)
        self.assertNotIn(b"private-test", result.stderr)

    def test_setup_rejects_unverified_archives_before_extraction(self):
        setup = Path(__file__).resolve().parents[4] / "script/setup-paper-translator"
        installer = runpy.run_path(os.fspath(setup))
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / "test.argosmodel"
            source.write_bytes(b"corrupt")
            with self.assertRaisesRegex(ValueError, "SHA-256"):
                installer["install_model"](root, source)
            self.assertEqual(list(root.iterdir()), [source])
