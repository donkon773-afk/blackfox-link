"""BFCode plugin bf-deps: повторы и устаревшие версии по lock-файлам. Сеть не нужна, файлы не меняются."""
import json
import os
import re
import sys
from collections import defaultdict

SHOW = 25
SKIP = {".git", "node_modules", "target", ".venv", "venv", "dist", "build", "__pycache__"}
FILES = ("Cargo.lock", "package-lock.json", "uv.lock", "poetry.lock", "requirements.txt")


class Fail(Exception):
    pass


def project_dir(rel):
    root = os.path.realpath(os.environ.get("BFCODE_WORK_DIR") or os.getcwd())
    full = os.path.realpath(os.path.join(root, rel or "."))
    try:
        inside = os.path.normcase(os.path.commonpath([root, full])) == os.path.normcase(root)
    except ValueError:  # другой диск
        inside = False
    if not inside:
        raise Fail(f"Путь вне папки проекта: {rel}")
    if not os.path.isdir(full):
        raise Fail(f"Нет папки: {rel}")
    return root, full


def find_locks(start):
    """Lock-файлы не глубже трёх папок: проект часто состоит из нескольких частей."""
    out = []
    for path, dirs, files in os.walk(start):
        depth = os.path.relpath(path, start).count(os.sep) + (path != start)
        dirs[:] = sorted(d for d in dirs if d not in SKIP and not d.startswith(".") and depth < 3)
        out += [os.path.join(path, f) for f in FILES if f in files]
    return out[:20]


def version(v):
    """Числа версии для сравнения; None — предварительная или непонятная."""
    m = re.fullmatch(r"v?(\d+)\.(\d+)\.(\d+)(?:\+.*)?", v)
    return tuple(int(x) for x in m.groups()) if m else None


def same_line(a, b):
    """Совместимы ли версии: первое ненулевое число одинаковое."""
    for x, y in zip(a, b):
        if x != y:
            return False
        if x:
            return True
    return True


def toml_packages(text):
    """Блоки [[package]] из lock-файла: он пишется программой, поэтому хватает простого разбора."""
    for block in re.split(r"(?m)^\[\[package\]\]\s*$", text)[1:]:
        block = re.split(r"(?m)^\[", block)[0]
        fields = dict(re.findall(r'(?m)^(name|version|source) = "([^"]*)"', block))
        deps = re.search(r"(?ms)^dependencies = \[(.*?)^\]", block)
        # "крейт" или "крейт версия"
        names = re.findall(r'(?m)^\s*"([^" ]+)', deps[1]) if deps else []
        yield fields.get("name"), fields.get("version"), fields.get("source"), names


def duplicates(pairs):
    seen = defaultdict(set)
    for name, ver in pairs:
        if name and ver:
            seen[name].add(ver)
    return {n: sorted(v, key=lambda x: (version(x) or (0, 0, 0), x)) for n, v in seen.items() if len(v) > 1}


def show(title, lines):
    print(f"{title}: {len(lines)}")
    for line in lines[:SHOW]:
        print(f"  {line}")
    if len(lines) > SHOW:
        print(f"  … ещё {len(lines) - SHOW}")


def cargo_index(name):
    """Последняя обычная версия крейта в локальном кэше индекса cargo."""
    home = os.environ.get("CARGO_HOME") or os.path.join(os.path.expanduser("~"), ".cargo")
    base = os.path.join(home, "registry", "index")
    low = name.lower()
    parts = {1: ["1"], 2: ["2"], 3: ["3", low[:1]]}.get(len(low), [low[:2], low[2:4]])
    best = None
    for reg in os.listdir(base) if os.path.isdir(base) else []:
        try:
            with open(os.path.join(base, reg, ".cache", *parts, low), "rb") as f:
                raw = f.read()
        except OSError:
            continue
        for piece in raw.split(b"\0"):
            if piece.startswith(b"{"):
                try:
                    e = json.loads(piece)
                except ValueError:
                    continue
                v = version(e.get("vers", ""))
                if v and not e.get("yanked") and (best is None or v > best):
                    best = v
    return best


def check_cargo(text):
    packages = list(toml_packages(text))
    dup = duplicates((n, v) for n, v, _, _ in packages)
    print(f"Крейтов: {len(packages)}")
    show("Несколько версий одного крейта", [f"{n}: {', '.join(v)}" for n, v in sorted(dup.items())])
    # Прямые зависимости: их версии выбирает сам проект
    direct = {d for _, _, source, deps in packages if source is None for d in deps}
    safe, major, known = [], [], 0
    for name, ver, source, _ in packages:
        have = version(ver or "")
        if name not in direct or not source or not have:
            continue
        best = cargo_index(name)
        if not best:
            continue
        known += 1
        if best > have:
            (safe if same_line(have, best) else major).append(f"{name}: {ver} -> {'.'.join(map(str, best))}")
    if not known:
        print("Свежие версии неизвестны: локальный индекс cargo пуст.")
        return
    show("Можно обновить без смены старшей версии", sorted(set(safe)))
    show("Есть новая старшая версия (возможны правки кода)", sorted(set(major)))
    print("Новые версии взяты из локального индекса cargo: он мог устареть.")


def check_npm(text):
    packages = json.loads(text).get("packages")
    if packages is None:
        print("Старый вид package-lock.json (до версии 2): не разбирается.")
        return
    pairs = [(p.rsplit("node_modules/", 1)[1], d.get("version")) for p, d in packages.items() if "node_modules/" in p]
    print(f"Пакетов: {len(pairs)}")
    show("Несколько версий одного пакета", [f"{n}: {', '.join(v)}" for n, v in sorted(duplicates(pairs).items())])
    old = sorted({p.rsplit("node_modules/", 1)[1] for p, d in packages.items() if "node_modules/" in p and d.get("deprecated")})
    show("Помечены авторами как устаревшие", old)


def check_python_lock(text):
    packages = list(toml_packages(text))
    print(f"Пакетов: {len(packages)}")
    dup = duplicates((n, v) for n, v, _, _ in packages)
    show("Несколько версий одного пакета", [f"{n}: {', '.join(v)}" for n, v in sorted(dup.items())])


def check_requirements(text):
    seen, loose = defaultdict(list), []
    for i, line in enumerate(text.splitlines(), 1):
        line = re.split(r"(?:^|\s)#", line)[0].strip()
        m = re.match(r"([A-Za-z0-9][A-Za-z0-9._-]*)(?:\[[^\]]*\])?\s*(.*)", line)
        if not line or line.startswith("-") or not m:
            continue
        name = re.sub(r"[-_.]+", "-", m[1]).lower()
        seen[name].append((i, m[2]))
        if "==" not in m[2] and "@" not in m[2]:
            loose.append(f"строка {i}: {line}")
    print(f"Пакетов: {len(seen)}")
    show("Указаны несколько раз", [f"{n}: строки {', '.join(str(i) for i, _ in v)}" for n, v in sorted(seen.items()) if len(v) > 1])
    show("Версия не закреплена (==)", loose)


CHECKS = {
    "Cargo.lock": check_cargo,
    "package-lock.json": check_npm,
    "uv.lock": check_python_lock,
    "poetry.lock": check_python_lock,
    "requirements.txt": check_requirements,
}


def main():
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    try:
        a = json.loads(os.environ.get("BFCODE_ARGS") or "{}")
        if os.environ.get("BFCODE_TOOL") != "deps_check":
            raise Fail(f"Неизвестный инструмент: {os.environ.get('BFCODE_TOOL')}")
        root, start = project_dir(str(a.get("path") or "."))
    except (Fail, ValueError) as e:
        print(f"Ошибка: {e}")
        return 1
    locks = find_locks(start)
    if not locks:
        print("Lock-файлов нет: ищу " + ", ".join(FILES) + ".")
        return 0
    for i, path in enumerate(locks):
        print(("\n" if i else "") + "== " + os.path.relpath(path, root).replace("\\", "/"))
        try:
            with open(path, encoding="utf-8-sig") as f:
                CHECKS[os.path.basename(path)](f.read())
        except (OSError, ValueError, AttributeError) as e:
            print(f"Не читается: {e}")
    if any(os.path.basename(p) != "Cargo.lock" for p in locks):
        print("\nНовые версии пакетов npm и Python без сети не узнать.")
    return 0


sys.exit(main())
