"""Local PDF discovery and extraction for the paper library."""

from contextlib import contextmanager
from dataclasses import dataclass
import os
from pathlib import Path
import re
import stat

if __name__ != "__main__":
    from browser_paper import PaperError, PaperFile, open_paper, run_poppler


PAPER_BATCH_LIMIT = 200
PAPER_ENTRY_LIMIT = 20_000
PAPER_DEPTH_LIMIT = 64
PAPER_PAGE_LIMIT = 1_000
PAPER_TEXT_BYTES = 8 * 1024 * 1024
PAPER_PAGE_BATCH = 64


@dataclass(frozen=True)
class IndexedPaper:
    path: Path
    digest: str
    title: str
    author: str
    year: str
    doi: str
    pages: list[str]


def _index_checkpoint(cancelled):
    if cancelled():
        raise PaperError("已取消论文导入。")


@contextmanager
def _paper_parent(path):
    if not path.is_absolute() or ".." in path.parts:
        raise PaperError("请选择有效的本地绝对路径。")
    str(path).encode("utf-8")
    # O_NOFOLLOW only protects the last component. Pin every ancestor while
    # descending so a renamed folder cannot redirect a scan via a symlink.
    flags = os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW
    directory = os.open("/", flags)
    try:
        for name in path.parts[1:-1]:
            child = os.open(name, flags, dir_fd=directory)
            os.close(directory)
            directory = child
        yield directory
    finally:
        os.close(directory)


def scan_papers(paths, cancelled):
    files = {}
    directories = set()
    entries = 0

    def visit(parent, path, depth):
        nonlocal entries
        _index_checkpoint(cancelled)
        name = path.name or "."
        info = os.stat(name, dir_fd=parent, follow_symlinks=False)
        key = (info.st_dev, info.st_ino)
        if stat.S_ISREG(info.st_mode) and path.suffix.lower() == ".pdf":
            # Linux directory entries can contain bytes that GTK and SQLite
            # cannot encode. Reject such a path before it reaches the UI.
            str(path).encode("utf-8")
            files.setdefault(key, path)
            if len(files) > PAPER_BATCH_LIMIT:
                raise PaperError(f"单次最多导入 {PAPER_BATCH_LIMIT} 个 PDF，请分批选择。")
            return
        if not stat.S_ISDIR(info.st_mode):
            if depth == 0:
                raise PaperError("请直接选择 PDF 或文件夹，不支持符号链接。")
            return
        if key in directories:
            return
        if depth > PAPER_DEPTH_LIMIT:
            raise PaperError(f"目录层级超过 {PAPER_DEPTH_LIMIT} 层，请选择更小的文件夹。")
        directories.add(key)
        folder = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
        try:
            if not os.path.samestat(info, os.fstat(folder)):
                raise PaperError("扫描期间目录已变化，请重试。")
            with os.scandir(folder) as children:
                for entry in children:
                    _index_checkpoint(cancelled)
                    entries += 1
                    if entries > PAPER_ENTRY_LIMIT:
                        raise PaperError(f"扫描超过 {PAPER_ENTRY_LIMIT:,} 个目录项，请分批选择。")
                    if entry.is_dir(follow_symlinks=False) or entry.name.lower().endswith(".pdf"):
                        visit(folder, path / entry.name, depth + 1)
        finally:
            os.close(folder)

    try:
        _index_checkpoint(cancelled)
        for path in paths:
            with _paper_parent(path) as parent:
                visit(parent, path, 0)
        return sorted(files.values())
    except (OSError, ValueError) as error:
        raise PaperError("扫描失败，请检查目录或文件是否已移动、可读且路径不含符号链接。") from error


def _indexed_metadata(info, path, first_page):
    if len(info) > 1024 * 1024:
        raise PaperError("PDF 元数据超过 1 MiB。")
    fields = {}
    for line in info.decode("utf-8", errors="replace").splitlines():
        key, _, value = line.partition(":")
        if key in {"Title", "Author", "CreationDate", "Subject", "Keywords"}:
            fields[key] = " ".join(value.replace("\x00", "").split())[:512]
    title = fields.get("Title") or " ".join(path.stem.split())
    year = re.match(r"[12][0-9]{3}\b", fields.get("CreationDate", ""))
    source = "\n".join([*fields.values(), first_page[:16_384]])
    match = re.search(r"(?<![\w.])10\.[0-9]{4,9}/[-._;()/:a-zA-Z0-9]{1,240}", source)
    doi = match[0].rstrip(".,;:") if match else ""
    while doi.endswith(")") and doi.count(")") > doi.count("("):
        doi = doi[:-1]
    return title, fields.get("Author", ""), year[0] if year else "", doi


def _indexed_pages(document, cancelled):
    if document.count > PAPER_PAGE_LIMIT:
        raise PaperError(f"单篇论文最多索引 {PAPER_PAGE_LIMIT:,} 页。")
    pages = []
    remaining = PAPER_TEXT_BYTES
    with open_paper(document.path) as stream:
        for first in range(1, document.count + 1, PAPER_PAGE_BATCH):
            _index_checkpoint(cancelled)
            last = min(first + PAPER_PAGE_BATCH - 1, document.count)
            document.check(stream)
            data = run_poppler(stream, "pdftotext", "-f", str(first), "-l", str(last),
                               "-cropbox", "-enc", "UTF-8", "-", "-")
            document.check(stream)
            _index_checkpoint(cancelled)
            remaining -= len(data)
            if remaining < 0:
                raise PaperError("单篇论文的提取文本超过 8 MiB。")
            # Poppler terminates every page, including image-only pages, with
            # a form feed. Refuse ambiguous boundaries instead of shifting hits.
            if data.count(b"\f") != last - first + 1 or not data.endswith(b"\f"):
                raise PaperError("无法确定 PDF 的文本分页。")
            for raw in data[:-1].split(b"\f"):
                text = raw.decode("utf-8", errors="replace").replace("\x00", "")
                pages.append(" ".join(text.split()))
    return pages


def index_paper(path, cancelled):
    _index_checkpoint(cancelled)
    try:
        with _paper_parent(path) as parent:
            anchored = Path("/proc/self/fd") / str(parent) / path.name
            document = PaperFile(anchored)
            pages = _indexed_pages(document, cancelled)
            metadata = _indexed_metadata(document.info, path, pages[0])
        # The path may now point at a different file than the one we parsed.
        with _paper_parent(path) as parent:
            with open_paper(Path("/proc/self/fd") / str(parent) / path.name) as stream:
                document.check(stream)
        _index_checkpoint(cancelled)
        return IndexedPaper(path, document.digest, *metadata, pages)
    except (OSError, ValueError) as error:
        raise PaperError("无法索引该 PDF。请检查文件是否可读、未被移动且路径不含符号链接。") from error
