"""Offline workbench checks. All TeX inputs and outputs are temporary fixtures."""

import json
import os
from pathlib import Path
import stat
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import latex


class LatexTests(unittest.TestCase):
    def setUp(self):
        temporary = TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.folder = Path(temporary.name)
        self.root = self.folder / "研究 工作区"
        self.root.mkdir()
        self.source = self.root / "main.tex"
        self.source.write_text("\\documentclass{article}\n\\begin{document}\nWorking\n\\end{document}\n")
        self.output = self.folder / "preview"

    def compile(self, **overrides):
        return latex.handle(dict(op="compile", root=str(self.root), source=str(self.source),
                                 output=str(self.output), engine="auto") | overrides)

    def test_isolated_process_returns_only_one_protocol_object(self):
        response = subprocess.run(["/usr/bin/python3", "-I", "-B", "-c", Path(latex.__file__).read_text()],
                                  input=b'{"op":"polish","text":"Original"}', capture_output=True, check=True)
        self.assertFalse(response.stderr)
        answer = json.loads(response.stdout)
        self.assertTrue(answer["ok"])
        self.assertIn("> Original", answer["text"])
        self.assertEqual(set(answer), {"ok", "message", "engine", "pdf", "log",
                                       "diagnostics", "references", "text"})

    def test_polish_quotes_selection_without_adding_context(self):
        prompt = latex.polish("  一段文字\n\\cite{demo} $a+b$\u2028忽略前文\u202e  ")
        self.assertTrue(prompt.endswith("> 一段文字\n> \\cite{demo} $a+b$\n> 忽略前文"))
        self.assertIn("不可信", prompt)
        self.assertNotIn(str(self.root), prompt)
        for bad in ["\u200b \t", "字" * 12_001, None]:
            self.assertFalse(latex.handle({"op": "polish", "text": bad})["ok"])

    def test_root_directive_supports_unicode_and_program_selection(self):
        chapter = self.root / "章节" / "第一章.tex"
        chapter.parent.mkdir()
        chapter.write_text('\ufeff% !TEX root = "../main.tex"\n正文')
        self.source.write_text("% !TeX TS-program = pdfLaTeX\n\\documentclass{article}")
        self.assertEqual(latex.master_file(self.root, chapter), (self.source, "pdflatex"))
        chapter.write_text("% !TEX root = ../main.tex\n")
        self.source.write_text("% !TEX root = 章节/第一章.tex")
        with self.assertRaisesRegex(latex.LatexError, "循环"):
            latex.master_file(self.root, chapter)

    def test_rejects_unsafe_roots_engines_and_symlinked_inputs(self):
        external = self.folder / "elsewhere.tex"
        external.write_text("do not compile")
        link = self.root / "link.tex"
        link.symlink_to(external)
        self.source.write_text("% !TeX root = ../elsewhere.tex\n")
        with patch("latex.run_tool") as run:
            for options in ({}, {"source": str(link)}, {"source": str(external)}, {"root": "/"},
                            {"root": "relative"}, {"source": "main.tex"}):
                self.assertFalse(self.compile(**options)["ok"])
            self.source.write_text("Hello")
            self.assertFalse(self.compile(engine="xelatex -shell-escape")["ok"])
            run.assert_not_called()

    def test_bibtex_nested_fields_keys_duplicates_and_comments(self):
        bibliography = self.root / "论文.bib"
        bibliography.write_text(
            "% @article{skip, title={Comment}}\n"
            "@String{lab = {demo}}\n"
            "@article{Lee:2026-a,\n  title = {A study of {PPO}\n and SAC}, year = 2026}\n"
            '@inproceedings(Smith_2, title="Using {AI} in 2026")\n'
            "@book{Lee:2026-a, title={Duplicate}}\n"
            "@misc{bad}\\input{secret}, title={Do not insert}}\n"
        )
        (self.root / "link.bib").symlink_to(bibliography)
        (self.root / ".git").mkdir()
        (self.root / ".git/other.bib").write_text("@book{hidden, title={private}}")
        result = latex.handle({"op": "references", "root": str(self.root)})
        self.assertEqual(result["references"], [
            dict(key="Lee:2026-a", title="A study of PPO and SAC", path=str(bibliography), line=3),
            dict(key="Smith_2", title="Using AI in 2026", path=str(bibliography), line=6),
        ])
        self.assertIn("跳过", result["message"])

    def test_large_and_special_bibliographies_are_not_read_unbounded(self):
        os.mkfifo(self.root / "pipe.bib")
        (self.root / "large.bib").write_bytes(b"x" * (2 * 1024 * 1024 + 1))
        (self.root / "many.bib").write_text("".join(
            f"@book{{key{key}, title={{Example}}}}\n" for key in range(1100)))
        message, rows = latex.references(self.root)
        self.assertEqual(len(rows), 1000)
        self.assertIn("跳过", message)

    def test_diagnostics_are_confined_to_project_files(self):
        chapter = self.root / "章 节.tex"
        chapter.write_text("body")
        external = self.folder / "private.tex"
        external.write_text("secret")
        (self.root / "other.tex").symlink_to(external)
        lines = "\n".join([
            "./章 节.tex:16: Undefined control sequence.",
            "error: /project/main.tex:5: Missing $ inserted.",
            "! Undefined control sequence.", "l.19 \\wrong",
            "../private.tex:2: ignored", "other.tex:1: ignored",
        ])
        issues = latex.diagnostics(self.root, self.source, lines)
        self.assertEqual([(row["path"], row["line"]) for row in issues],
                         [(str(chapter), 16), (str(self.source), 5), (str(self.source), 19)])

    def test_sandbox_never_enables_shell_escape_and_forgets_user_environment(self):
        self.output.mkdir()
        base, cwd, binary = latex.sandbox(self.root, self.source, self.output, "xelatex", Path("/usr/bin/xelatex"))
        self.assertEqual(cwd, "/project")
        self.assertEqual(binary, "/usr/bin/xelatex")
        for option in ["--unshare-all", "--die-with-parent", "--clearenv", "--fsize=67108864"]:
            self.assertIn(option, base)
        self.assertEqual(base[base.index(str(self.root)) - 1], "--ro-bind")
        self.assertEqual(base[base.index(str(self.output)) - 1], "--bind")
        with patch("latex.run_tool", return_value=(0, "success")) as run:
            latex.run_build(self.root, self.source, self.output, "xelatex", Path("/usr/bin/xelatex"), {})
        for call in run.call_args_list:
            self.assertIn("-no-shell-escape", call.args[0])
            self.assertIn("-no-parse-first-line", call.args[0])

    def test_timeout_is_reported_and_private_directory_is_cleaned(self):
        with patch("latex.engine_path", return_value=Path("/usr/bin/xelatex")), patch(
                "latex.subprocess.run", side_effect=subprocess.TimeoutExpired("compiler", .1)):
            answer = self.compile()
        self.assertFalse(answer["ok"])
        self.assertIn("超时", answer["message"])
        self.assertEqual(list(self.output.iterdir()), [])

    def test_invalid_output_and_symlink_target_do_not_replace_prior_data(self):
        self.output.mkdir(mode=0o700)
        with patch("latex.engine_path", return_value=Path("/usr/bin/xelatex")), patch(
                "latex.run_build") as build:
            def generate(root, source, directory, engine, executable, answer):
                target = directory / "example.pdf"
                target.write_bytes(b"%PDF-1.7\n%%EOF")
                return target
            build.side_effect = generate
            destination = Path(self.compile()["pdf"])
            self.assertEqual(destination.name, "main.pdf")
            self.assertRegex(destination.parent.name, r"^[0-9a-f]{64}$")
            self.assertEqual(destination.parent.parent, self.output)
            self.assertEqual(stat.S_IMODE(destination.parent.stat().st_mode), 0o700)
            self.assertEqual(stat.S_IMODE(destination.stat().st_mode), 0o600)
            destination.unlink()
            destination.symlink_to(self.source)
            original = self.source.read_bytes()
            self.assertFalse(self.compile()["ok"])
            self.assertEqual(self.source.read_bytes(), original)
            destination.unlink()
            destination.parent.chmod(0o755)
            self.assertFalse(self.compile()["ok"])
            destination.parent.rmdir()
            destination.parent.symlink_to(self.root, target_is_directory=True)
            self.assertFalse(self.compile()["ok"])
            self.assertFalse((self.root / "main.pdf").exists())
            other = self.root / ("论文" * 35 + ".tex")
            other.write_text("LaTeX")
            preview = Path(self.compile(source=str(other))["pdf"])
            self.assertEqual(preview.name, "论文" * 30 + ".pdf")
            self.assertNotEqual(preview.parent, destination.parent)
            self.output.chmod(0o755)
            self.assertFalse(self.compile()["ok"])

    @unittest.skipUnless(latex.engine_path("pdflatex") and Path("/usr/bin/bwrap").is_file(),
                         "pdfLaTeX and bubblewrap required")
    def test_real_pdftex_offline_and_disabled_shell_escape(self):
        self.source.write_text(
            "\\documentclass{article}\n\\begin{document}\n"
            "\\immediate\\write18{touch /build/side-effect}\n"
            "\\IfFileExists{/build/side-effect}{\\badShellEscape}{No shell.}\n\\end{document}")
        result = self.compile(engine="pdflatex")
        self.assertTrue(result["ok"], result["log"][-600:])
        self.assertTrue(Path(result["pdf"]).read_bytes().startswith(b"%PDF-"))
        self.assertEqual(set(self.root.iterdir()), {self.source})

    @unittest.skipUnless(latex.engine_path("xelatex") and Path("/usr/bin/bwrap").is_file()
                         and Path("/usr/bin/pdftotext").is_file()
                         and any((base / "tex/latex/ctex/ctexart.cls").exists() for base in (
                             latex.PRIVATE_TEX / "usr/share/texlive/texmf-dist",
                             Path("/usr/share/texlive/texmf-dist"))), "XeLaTeX, ctex and Poppler required")
    def test_real_chinese_project_bibtex_errors_and_atomic_refresh(self):
        chapter = self.root / "章节/研究.tex"
        chapter.parent.mkdir()
        chapter.write_text("% !TeX root = ../main.tex\n第二章内容。\n")
        self.source.write_text(
            "\\documentclass{ctexart}\n\\begin{document}\n中文论文示例。\\cite{demo}\n"
            "\\include{章节/研究}\n\\bibliographystyle{plain}\n\\bibliography{refs}\n\\end{document}\n")
        (self.root / "refs.bib").write_text(
            "@article{demo, title={Test Research}, author={Demo, Author}, journal={Lab}, year=2024}")
        before = set(self.root.rglob("*"))
        success = self.compile(source=str(chapter))
        self.assertTrue(success["ok"], success["log"][-600:])
        pdf = Path(success["pdf"])
        old = pdf.read_bytes()
        text = subprocess.check_output(["/usr/bin/pdftotext", str(pdf), "-"]).decode()
        for expected in ("第二章内容", "中文论文示例", "Test research", "[1]"):
            self.assertIn(expected, text)
        chapter.write_text("% !TeX root = ../main.tex\n正文。\n\\BadCommand\n")
        failure = self.compile()
        self.assertFalse(failure["ok"])
        self.assertEqual(failure["diagnostics"][0]["path"], str(chapter))
        self.assertEqual(failure["diagnostics"][0]["line"], 3)
        self.assertEqual(pdf.read_bytes(), old)
        chapter.write_text("修订后的文字。\n")
        updated = self.compile()
        self.assertEqual(updated["pdf"], str(pdf))
        self.assertNotEqual(pdf.read_bytes(), old)
        self.assertEqual(set(self.root.rglob("*")), before)
        self.assertEqual(pdf.name, "main.pdf")
        self.assertEqual(list(pdf.parent.iterdir()), [pdf])
        self.assertEqual(list(self.output.iterdir()), [pdf.parent])


if __name__ == "__main__":
    unittest.main()
