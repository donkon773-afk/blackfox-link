"""BFCode plugin bf-sqlite: схема и запросы SELECT. База открывается только для чтения."""
import json
import os
import sqlite3
import sys
import time
import urllib.parse

CELL = 120
SECONDS = 15
# То же, что закрыто для самого BFCode (см. $Closed в _prelude.ps1)
CLOSED = {".git", ".hg", ".svn", ".venv", "venv", "node_modules", "__pycache__", "target", ".ssh", ".aws", ".gnupg",
          "id_rsa", "id_ed25519", "credentials.json"}


class Fail(Exception):
    pass


def args():
    try:
        a = json.loads(os.environ.get("BFCODE_ARGS") or "{}")
    except ValueError:
        a = {}
    return a if isinstance(a, dict) else {}


def project_file(rel):
    root = os.path.realpath(os.environ.get("BFCODE_WORK_DIR") or os.getcwd())
    full = os.path.realpath(os.path.join(root, rel))
    try:
        inside = os.path.normcase(os.path.commonpath([root, full])) == os.path.normcase(root)
    except ValueError:  # другой диск
        inside = False
    if not inside:
        raise Fail(f"Путь вне папки проекта: {rel}")
    # имена берутся из настоящего пути: короткие (ENV~1) и ссылки уже раскрыты
    for name in os.path.relpath(full, root).lower().replace("\\", "/").split("/"):
        if name in CLOSED or name.startswith(".env") or name.endswith((".pem", ".key", ".pfx", ".p12")) or ":" in name:
            raise Fail(f"Путь закрыт для плагинов: {rel}")
    if not os.path.isfile(full):
        raise Fail(f"Нет файла: {rel}")
    return full


def allow(action, arg1, arg2, _db, _trigger):
    """Разрешает только чтение. ATTACH открыл бы любой другой файл на диске."""
    if action in (sqlite3.SQLITE_SELECT, sqlite3.SQLITE_READ, sqlite3.SQLITE_RECURSIVE):
        return sqlite3.SQLITE_OK
    if action == sqlite3.SQLITE_FUNCTION:
        return sqlite3.SQLITE_DENY if arg2 == "load_extension" else sqlite3.SQLITE_OK
    if action == sqlite3.SQLITE_PRAGMA:
        names = ("table_info", "table_xinfo", "index_list", "index_info", "foreign_key_list", "table_list")
        return sqlite3.SQLITE_OK if arg1 in names else sqlite3.SQLITE_DENY
    return sqlite3.SQLITE_DENY


def connect(path):
    with open(path, "rb") as f:
        head = f.read(20)
    if not head.startswith(b"SQLite format 3\x00"):
        raise Fail("Это не база SQLite (или она зашифрована)")
    # Базе в режиме WAL нужен соседний файл -shm: чтобы ничего не создавать рядом с чужой базой,
    # без журнала -wal она открывается как неизменяемая
    wal = head[18] == 2
    live = os.path.exists(path + "-wal")
    mode = "immutable=1" if wal and not live else "mode=ro"
    uri = "file:" + urllib.parse.quote(path.replace("\\", "/")) + "?" + mode
    if os.name == "nt":
        uri = uri.replace("file:", "file:/", 1)
    db = sqlite3.connect(uri, uri=True, timeout=3)
    db.text_factory = lambda b: b.decode("utf-8", "replace")
    db.execute("PRAGMA query_only=1")
    db.set_authorizer(allow)
    return db


def limit_time(db, seconds):
    end = time.monotonic() + seconds
    db.set_progress_handler(lambda: time.monotonic() > end, 20000)


def cell(v):
    if v is None:
        return "NULL"
    if isinstance(v, bytes):
        return f"<{len(v)} байт>"
    s = " ".join(str(v).split())
    return s if len(s) <= CELL else s[:CELL] + "…"


def quote(name):
    return '"' + name.replace('"', '""') + '"'


def schema(db):
    objects = db.execute(
        "SELECT type, name, tbl_name FROM sqlite_master WHERE name NOT LIKE 'sqlite_%' ORDER BY type DESC, name"
    ).fetchall()
    tables = [(t, n) for t, n, _ in objects if t in ("table", "view")]
    print(f"Таблиц: {sum(t == 'table' for t, _ in tables)}, представлений: {sum(t == 'view' for t, _ in tables)}")
    end = time.monotonic() + SECONDS
    for kind, name in tables:
        rows = ""
        if kind == "table":
            limit_time(db, min(2.0, max(0.05, end - time.monotonic())))
            try:
                rows = f" — строк {db.execute(f'SELECT count(*) FROM {quote(name)}').fetchone()[0]}"
            except sqlite3.OperationalError:
                rows = " — строк много (не считал)"
            limit_time(db, SECONDS)
        print(f"\n{name}{' (представление)' if kind == 'view' else ''}{rows}")
        try:
            columns = db.execute(f"PRAGMA table_info({quote(name)})").fetchall()
        except sqlite3.Error as e:
            print(f"  (не читается: {e})")
            continue
        for _, col, typ, notnull, default, pk in columns:
            marks = [typ or "без типа"]
            if pk:
                marks.append("ключ")
            if notnull:
                marks.append("NOT NULL")
            if default is not None:
                marks.append(f"по умолчанию {cell(default)}")
            print(f"  {col}: {', '.join(marks)}")
        for fk in db.execute(f"PRAGMA foreign_key_list({quote(name)})").fetchall():
            print(f"  {fk[3]} -> {fk[2]}.{fk[4] or 'ключ'}")
        for ix in db.execute(f"PRAGMA index_list({quote(name)})").fetchall():
            cols = [r[2] or "выражение" for r in db.execute(f"PRAGMA index_info({quote(ix[1])})").fetchall()]
            print(f"  индекс{' уникальный' if ix[2] else ''} ({', '.join(cols)})")


def query(db, sql, limit):
    limit_time(db, SECONDS)
    try:
        cur = db.execute(sql)
    except sqlite3.Warning:  # до Python 3.12 несколько команд — это Warning
        raise Fail("Нужен один запрос, без второй команды после «;»")
    if cur.description is None:
        raise Fail("Нужен запрос, который возвращает строки: SELECT, WITH или EXPLAIN QUERY PLAN")
    print(" | ".join(d[0] for d in cur.description))
    n = 0
    for row in cur:
        if n == limit:
            print(f"… показаны первые {limit} строк")
            return
        print(" | ".join(cell(v) for v in row))
        n += 1
    print(f"Строк: {n}")


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    a = args()
    tool = os.environ.get("BFCODE_TOOL")
    try:
        db = connect(project_file(str(a.get("path", ""))))
        try:
            if tool == "sql_schema":
                schema(db)
            elif tool == "sql_query":
                try:
                    limit = int(a.get("limit") or 50)
                except ValueError:
                    raise Fail("limit — это число строк")
                query(db, str(a.get("sql", "")), max(1, min(500, limit)))
            else:
                raise Fail(f"Неизвестный инструмент: {tool}")
        finally:
            db.close()
    except Fail as e:
        print(f"Ошибка: {e}")
        return 1
    except sqlite3.Error as e:
        text = str(e)
        if any(w in text for w in ("not authorized", "authorization denied", "prohibited", "readonly")):
            text = "разрешено только чтение этой базы (SELECT, WITH, EXPLAIN QUERY PLAN)"
        elif "interrupted" in text:
            text = f"запрос дольше {SECONDS} с остановлен: добавьте условие или LIMIT"
        elif "one statement" in text:
            text = "нужен один запрос, без второй команды после «;»"
        print(f"Ошибка: {text}")
        return 1
    return 0


sys.exit(main())
