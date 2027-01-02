"""SQLite catalogue of explicitly imported PDFs, sharing the reader's document IDs."""

from dataclasses import dataclass
from pathlib import Path
import os
import re
import sqlite3
import time

if __name__ != "__main__":
    from browser_paper import PaperError, PaperStore


READING_STATES = ("未读", "在读", "已读")
CATALOG_PAGE_SIZE = 24


@dataclass(frozen=True)
class PaperRecord:
    doc: str
    path: str
    title: str
    author: str
    year: str
    doi: str
    pages: int
    category: str
    tags: str
    starred: int
    status: str
    accessed: int
    modified: int
    page: int
    marks: int
    has_notes: int


@dataclass(frozen=True)
class PaperHit:
    record: PaperRecord
    source: str = ""
    page: int = 0
    snippet: str = ""


def paper_fragment(text, term, limit):
    text = " ".join(text.split())
    term = " ".join(term.split())
    if len(text) <= limit:
        return text
    pos = text.casefold().find(term.casefold()) if term else 0
    # A Unicode case fold can expand characters (e.g. ß → ss).
    if pos > 0 and len(text.casefold()) != len(text):
        consumed = 0
        for offset, char in enumerate(text):
            if consumed >= pos:
                pos = offset
                break
            consumed += len(char.casefold())
    start = min(len(text) - limit, max(0, pos - limit // 4))
    return ("…" if start else "") + text[start:start + limit] + ("…" if start + limit < len(text) else "")


class PaperCatalog:
    fields = ("c.doc,c.path,c.title,c.author,c.year,c.doi,c.pages,c.category,c.tags,c.starred,"
              "c.status,c.accessed,c.modified,coalesce(n.page,1),"
              "(SELECT count(*) FROM paper_marks m WHERE m.doc=c.doc),coalesce(n.body!='',0)")
    source = " FROM paper_catalog c LEFT JOIN paper_notes n ON n.doc=c.doc "

    def __init__(self, db):
        self.db = db

    def initialize(self):
        PaperStore.ensure_schema(self.db)
        self.db.execute("""CREATE TABLE IF NOT EXISTS paper_catalog (
            doc TEXT PRIMARY KEY, path TEXT NOT NULL, title TEXT NOT NULL, author TEXT NOT NULL,
            year TEXT NOT NULL, doi TEXT NOT NULL, pages INTEGER NOT NULL,
            category TEXT NOT NULL DEFAULT '', tags TEXT NOT NULL DEFAULT '',
            starred INTEGER NOT NULL DEFAULT 0, status TEXT NOT NULL DEFAULT '未读',
            accessed INTEGER NOT NULL DEFAULT 0, modified INTEGER NOT NULL)""")
        self.db.execute("""CREATE TABLE IF NOT EXISTS paper_pages (
            doc TEXT NOT NULL, page INTEGER NOT NULL, body TEXT NOT NULL,
            PRIMARY KEY(doc,page)) WITHOUT ROWID""")
        self.db.execute("""CREATE TABLE IF NOT EXISTS paper_glossary (
            id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL)""")

    def add(self, paper):
        # Reimporting a moved copy relinks it without overwriting manual edits.
        with self.db:
            inserted = self.db.execute(
                """INSERT INTO paper_catalog(doc,path,title,author,year,doi,pages,modified,status)
                   VALUES(?,?,?,?,?,?,?,?,CASE WHEN EXISTS(SELECT 1 FROM paper_notes WHERE doc=?)
                   THEN '在读' ELSE '未读' END) ON CONFLICT(doc) DO NOTHING""",
                (paper.digest, str(paper.path), paper.title, paper.author, paper.year, paper.doi,
                 len(paper.pages), time.time_ns(), paper.digest),
            ).rowcount
            if not inserted:
                path, title = self.db.execute("SELECT path,title FROM paper_catalog WHERE doc=?",
                                              (paper.digest,)).fetchone()
                # An inferred title must not turn into shareable metadata after a rename.
                if (title == " ".join(Path(path).stem.split())
                        and paper.title == " ".join(paper.path.stem.split())):
                    title = paper.title
                self.db.execute("UPDATE paper_catalog SET path=?,title=?,modified=? WHERE doc=? AND path!=?",
                                (str(paper.path), title, time.time_ns(), paper.digest, str(paper.path)))
                return False
            self.db.executemany("INSERT INTO paper_pages(doc,page,body) VALUES(?,?,?)",
                                ((paper.digest, i, page) for i, page in enumerate(paper.pages, 1)))
            return True

    def get(self, doc):
        row = self.db.execute("SELECT " + self.fields + self.source + "WHERE c.doc=?", (doc,)).fetchone()
        if not row:
            raise PaperError("论文已移出库，请刷新。")
        return PaperRecord(*row)

    def record_read(self, doc):
        with self.db:
            now = time.time_ns()
            self.db.execute("""UPDATE paper_catalog SET accessed=?,
                modified=CASE WHEN status='未读' THEN ? ELSE modified END,
                status=CASE WHEN status='未读' THEN '在读' ELSE status END WHERE doc=?""",
                            (now, now, doc))

    def update(self, record, *, title, author, year, doi, category, tags, starred, status):
        values = [" ".join(value.split()) for value in (title, author, year, doi, category, tags)]
        title, author, year, doi, category, tags = values
        if not title or len(title) > 512 or len(author) > 512 or len(doi) > 256:
            raise PaperError("标题不能为空，标题和作者各限 512 字符，DOI 限 256 字符。")
        if year and not re.fullmatch("[0-9]{4}", year):
            raise PaperError("年份须为四位数字，也可以留空。")
        if status not in READING_STATES or len(category) > 80 or len(tags) > 256:
            raise PaperError("请检查阅读状态，分类限 80 字符，标签限 256 字符。")
        labels = dict.fromkeys(tag.strip() for tag in re.split("[,，]", tags) if tag.strip())
        with self.db:
            if not self.db.execute("""UPDATE paper_catalog
                SET title=?,author=?,year=?,doi=?,category=?,tags=?,starred=?,status=?,modified=?
                WHERE doc=? AND modified=?""",
                (title, author, year, doi, category, ",".join(labels), int(starred), status,
                 time.time_ns(), record.doc, record.modified)).rowcount:
                raise PaperError("论文已被其他标签修改或移除。请复制修改并重新读取。")

    def remove(self, record):
        # Notes and highlights belong to the reader, even when no longer indexed.
        with self.db:
            if not self.db.execute("DELETE FROM paper_catalog WHERE doc=? AND modified=?",
                                   (record.doc, record.modified)).rowcount:
                raise PaperError("论文已变化，请刷新后再移出。")
            self.db.execute("DELETE FROM paper_pages WHERE doc=?", (record.doc,))

    def _hit(self, record, term, annotated_only, cancelled):
        if annotated_only and not (record.has_notes or record.marks):
            return None
        if not term:
            return PaperHit(record)
        if not annotated_only:
            for page, body in self.db.execute("SELECT page,body FROM paper_pages WHERE doc=? ORDER BY page",
                                              (record.doc,)):
                if cancelled():
                    raise PaperError("搜索已取消。")
                if term in body.casefold():
                    return PaperHit(record, "正文", page, paper_fragment(body, term, 130))
        store = PaperStore(self.db, record.doc, initialize=False)
        if record.marks:
            for mark in store.marks():
                for name, body in (("批注", mark.note), ("高亮", mark.quote)):
                    if term in " ".join(body.split()).casefold():
                        return PaperHit(record, name, mark.page, paper_fragment(body, term, 130))
        if record.has_notes:
            notes, _ = store.state()
            if term in " ".join(notes.split()).casefold():
                return PaperHit(record, "笔记", 0, paper_fragment(notes, term, 130))
        for value in (record.title, record.author, record.year, record.doi, record.tags,
                      record.category, Path(record.path).name):
            if term in value.casefold():
                return PaperHit(record, "信息", 0, value)
        return None

    def search(self, query="", *, status="", category="", starred=False, annotated=False,
               offset=0, cancelled=lambda: False):
        term = " ".join(query.split()).casefold()
        rows = self.db.execute("SELECT " + self.fields + self.source +
            """WHERE (?='' OR c.status=?) AND (?='' OR c.category=?) AND (?=0 OR c.starred=1)
               ORDER BY c.accessed DESC,c.modified DESC,c.doc""",
            (status, status, category, category, int(starred)))
        hits = []
        count = 0
        # Release the metadata cursor before scanning potentially large page
        # bodies, so that the reader can still save notes while we search.
        for row in rows.fetchall():
            if cancelled():
                raise PaperError("搜索已取消。")
            hit = self._hit(PaperRecord(*row), term, annotated, cancelled)
            if hit:
                if offset <= count < offset + CATALOG_PAGE_SIZE:
                    hits.append(hit)
                count += 1
        if cancelled():
            raise PaperError("搜索已取消。")
        return count, hits

    def excerpt(self, doc, page, query=""):
        record = self.get(doc)
        row = self.db.execute("""SELECT page,body FROM paper_pages WHERE doc=? AND body!=''
            ORDER BY page=? DESC, page LIMIT 1""", (doc, page)).fetchone()
        if not row:
            raise PaperError("所选论文缺少正文，请先做 OCR 并重新导入。")
        return paper_public_title(record.title, record.path), row[0], paper_fragment(row[1], query, 1998)


def paper_public_title(title, path):
    if (title in {" ".join(Path(path).stem.split()), " ".join(Path(path).name.split())}
            or re.match(r"(?i)(?:/|~/|file:|[a-z]:[\\/]|\\\\)", title.lstrip())):
        return "未署名论文"
    return title[:240]


def paper_markdown(record, notes, marks):
    def literal(text):
        # PDF text is untrusted. A code block prevents embedded HTML, images,
        # links and fence delimiters from being activated by a Markdown viewer.
        return "\n".join("    " + line for line in text.splitlines())

    def heading(text):
        return re.sub(r"([^\w\s])", r"\\\1", " ".join(text.split()))

    lines = ["# " + heading(record.title), ""]
    for name, value in (("作者", record.author), ("年份", record.year), ("DOI", record.doi),
                        ("分类", record.category), ("标签", record.tags), ("阅读状态", record.status)):
        if value:
            lines.append(f"- {name}　{heading(value)}")
    lines.extend(["", "## 论文笔记", "", literal(notes) if notes else "暂无笔记", "",
                  "## 高亮与批注", ""])
    if not marks:
        lines.append("暂无标记")
    for mark in marks:
        lines.extend([f"### 第 {mark.page} 页", "", literal(mark.quote), ""])
        if mark.note:
            lines.extend(["批注", "", literal(mark.note), ""])
    return "\n".join(lines).rstrip() + "\n"


def export_paper(folder, record, notes, marks):
    return export_paper_markdown(folder, record.title, paper_markdown(record, notes, marks))


def export_paper_markdown(folder, name_hint, content):
    folder.mkdir(mode=0o700, exist_ok=True)
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    directory = os.open(folder, flags)
    try:
        info = os.fstat(directory)
        if info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise PaperError("导出目录必须是当前用户独享的目录。")
        title = re.sub(r"[^\w -]", "_", name_hint).strip()[:52] or "paper"
        for number in range(1000):
            name = f"{title}{' (' + str(number) + ')' if number else ''}.md"
            try:
                fd = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW,
                             0o600, dir_fd=directory)
            except FileExistsError:
                continue
            try:
                with os.fdopen(fd, "w", encoding="utf-8") as target:
                    target.write(content)
            except OSError:
                os.unlink(name, dir_fd=directory)
                raise
            return folder / name
        raise PaperError("同名导出过多，请先整理导出目录。")
    finally:
        os.close(directory)
