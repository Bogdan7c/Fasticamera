"""Правила `[[clock_rules]]`: прямые чтения часов только там, где они разрешены поимённо (sim-09).

Модуль guardrail-а `check-crate-boundaries.py`. Владеет схемой правил, разбором Rust-исходников (что считать
нетестовым кодом) и подсчётом чтений часов.

Зачем счётчик `count`, а не только список файлов: в разрешённом файле иначе можно было бы добавить ещё одно чтение
незаметно. Разрешение, ставшее шире факта (мест меньше, файла нет), тоже нарушение: иначе в нём осталось бы место
для нового прямого чтения.

Что проверяется: `.rs`-файлы crate-а, кроме тестовых (каталоги tests/, benches/, examples/; файлы tests.rs,
*_tests.rs, *test_support*.rs; модули под `#[cfg(test)]`, в том числе подключённые через `#[path]`). Комментарии
и содержимое строковых литералов не считаются. `cfg(any(test, feature = …))` тестовым НЕ считается: такой код
может попасть в сборку приложения.

Ограничения: разбор не компилятор — переименование (`use Instant as X`) и чтение внутри макроса из другого
crate-а не видны; `.elapsed()` ловит и одноимённый метод не у часов (такое место вносится в allow).
Срок, отмеренный одним сном без чтения часов (`thread::sleep`, `recv_timeout`, `wait_timeout`), тоже не виден: за этим
следит ревью.
"""

from __future__ import annotations

import re
from dataclasses import dataclass
from pathlib import Path

ALLOW_KINDS = frozenset({"measure", "os_wait", "wall_date", "time_source"})
CLOCK_RULE_KEYS = frozenset({"id", "crates", "patterns", "reason", "allow"})
ALLOW_KEYS = frozenset({"crate", "file", "kind", "count", "reason"})

# Каталоги, целиком состоящие из тестового и вспомогательного кода.
NON_PRODUCT_DIRS = frozenset({"tests", "benches", "examples"})


class ClockRuleError(Exception):
    """Ошибка конфигурации правил часов или чтения исходника (код выхода 2)."""


@dataclass(frozen=True)
class ClockAllow:
    """Разрешение: ровно `count` чтений часов в файле."""

    crate_name: str
    file: str  # путь с «/» относительно каталога crate-а
    kind: str
    count: int
    reason: str


@dataclass(frozen=True)
class ClockRule:
    rule_id: str
    crate_names: tuple[str, ...]
    patterns: tuple[str, ...]  # обычные подстроки
    reason: str
    allows: tuple[ClockAllow, ...]


@dataclass(frozen=True)
class ClockRead:
    """Одно найденное чтение часов в нетестовом коде."""

    line_number: int
    pattern: str
    line_text: str


@dataclass(frozen=True)
class ClockViolation:
    rule: ClockRule
    crate_name: str
    file: str
    reads: tuple[ClockRead, ...]
    allow: ClockAllow | None  # None — файл не разрешён вовсе


# --------------------------------------------------------------------------
# Разбор правил
# --------------------------------------------------------------------------

def parse_clock_rules(raw_rules: object, crate_roles: dict[str, str]) -> tuple[ClockRule, ...]:
    if not isinstance(raw_rules, list):
        raise ClockRuleError("clock_rules должен быть массивом таблиц [[clock_rules]]")
    return tuple(_parse_rule(raw, index, crate_roles) for index, raw in enumerate(raw_rules))


def _require_keys(table: object, allowed: frozenset[str], where: str) -> dict:
    if not isinstance(table, dict):
        raise ClockRuleError(f"{where}: ожидается таблица")
    unknown = sorted(set(table) - allowed)
    if unknown:
        raise ClockRuleError(f"{where}: неизвестные ключи {unknown} (допустимы: {sorted(allowed)})")
    return table


def _require_string(table: dict, key: str, where: str) -> str:
    value = table.get(key)
    if not isinstance(value, str) or not value:
        raise ClockRuleError(f"{where}: нет непустого строкового поля {key}")
    return value


def _require_strings(table: dict, key: str, where: str) -> tuple[str, ...]:
    value = table.get(key)
    if (not isinstance(value, list) or not value
            or not all(isinstance(item, str) and item for item in value)):
        raise ClockRuleError(f"{where}: {key} должен быть непустым списком непустых строк")
    return tuple(value)


def _parse_rule(raw_rule: object, index: int, crate_roles: dict[str, str]) -> ClockRule:
    where = f"[[clock_rules]] #{index + 1}"
    table = _require_keys(raw_rule, CLOCK_RULE_KEYS, where)
    rule_id = _require_string(table, "id", where)
    where = f"правило часов {rule_id!r}"
    reason = _require_string(table, "reason", where)
    crate_names = _require_strings(table, "crates", where)
    for crate_name in crate_names:
        if crate_name not in crate_roles:
            raise ClockRuleError(f"{where}: crate {crate_name!r} не описан в [crates]")
    patterns = _require_strings(table, "patterns", where)
    raw_allows = table.get("allow", [])
    if not isinstance(raw_allows, list):
        raise ClockRuleError(f"{where}: allow должен быть массивом таблиц [[clock_rules.allow]]")
    allows: dict[tuple[str, str], ClockAllow] = {}
    for allow_index, raw_allow in enumerate(raw_allows):
        allow = _parse_allow(raw_allow, f"{where}, allow #{allow_index + 1}", crate_names)
        if (allow.crate_name, allow.file) in allows:
            raise ClockRuleError(f"{where}: два разрешения на {allow.crate_name}/{allow.file}")
        allows[(allow.crate_name, allow.file)] = allow
    return ClockRule(rule_id, crate_names, patterns, reason, tuple(allows.values()))


def _parse_allow(raw_allow: object, where: str, rule_crates: tuple[str, ...]) -> ClockAllow:
    table = _require_keys(raw_allow, ALLOW_KEYS, where)
    crate_name = _require_string(table, "crate", where)
    if crate_name not in rule_crates:
        raise ClockRuleError(f"{where}: crate {crate_name!r} не входит в crates правила")
    file = _require_string(table, "file", where)
    if file.startswith("/") or ".." in Path(file).parts or "\\" in file:
        raise ClockRuleError(f"{where}: путь {file!r} должен быть относительным (с «/») и без «..»")
    kind = _require_string(table, "kind", where)
    if kind not in ALLOW_KINDS:
        raise ClockRuleError(f"{where}: неизвестный kind {kind!r} (допустимы: {sorted(ALLOW_KINDS)})")
    count = table.get("count")
    # bool — подкласс int, поэтому отсекается отдельно.
    if not isinstance(count, int) or isinstance(count, bool) or count <= 0:
        raise ClockRuleError(f"{where}: count должен быть целым числом больше 0")
    return ClockAllow(crate_name, file, kind, count, _require_string(table, "reason", where))


# --------------------------------------------------------------------------
# Разбор Rust-исходника
# --------------------------------------------------------------------------

# Порядок альтернатив важен: сырые строки раньше обычных, символьный литерал отличается от времени жизни
# закрывающим апострофом.
_NOT_CODE = re.compile(
    r"""(?P<line>//[^\n]*)
      | (?P<block>/\*)
      | (?<![A-Za-z0-9_])(?:[bc]?r(?P<hashes>\#*)"(?P<raw>.*?)"(?P=hashes))
      | "(?P<string>(?:\\.|[^"\\])*)"
      | '(?P<char>\\.[^'\n]*|[^'\\\n])'
    """,
    re.VERBOSE | re.DOTALL,
)
_BLOCK_EDGE = re.compile(r"/\*|\*/")


def _blank(text: str) -> str:
    return re.sub(r"[^\n]", " ", text)


def _block_comment_end(text: str, body_start: int) -> int:
    """Конец блочного комментария; в Rust они вкладываются. Незакрытый тянется до конца файла."""
    depth = 1
    for edge in _BLOCK_EDGE.finditer(text, body_start):
        depth += 1 if edge.group() == "/*" else -1
        if depth == 0:
            return edge.end()
    return len(text)


def mask_non_code(text: str) -> str:
    """Заменяет комментарии и содержимое литералов пробелами; длина и номера строк сохраняются."""
    pieces: list[str] = []
    position = 0
    while match := _NOT_CODE.search(text, position):
        if match.lastgroup == "block":
            start, end = match.start(), _block_comment_end(text, match.end())
            resume = end
        elif match.lastgroup == "line":
            start, end = match.span()
            resume = end
        else:
            # У литерала гасится только содержимое: кавычки остаются, чтобы код не склеивался.
            start, end = match.span(match.lastgroup)
            resume = match.end()
        pieces += (text[position:start], _blank(text[start:end]), text[end:resume])
        position = resume
    pieces.append(text[position:])
    return "".join(pieces)


@dataclass(frozen=True)
class ModuleDeclaration:
    """`mod имя;` — подключение другого файла."""

    name: str
    path_attribute: str | None
    inline_parents: tuple[str, ...]
    test_only: bool


@dataclass(frozen=True)
class ParsedSource:
    code: str  # текст без комментариев и литералов
    test_spans: tuple[tuple[int, int], ...]  # участки `#[cfg(test)] mod … { … }`
    declarations: tuple[ModuleDeclaration, ...]
    whole_file_is_test: bool


_ITEM_TOKEN = re.compile(
    r"(?P<attr>\#!?\[)"
    r"|(?P<vis>\bpub\b(?:\s*\([^)]*\))?)"
    r"|(?P<mod>\bmod\s+(?:r\#)?(?P<name>\w+)\s*(?P<opener>[;{]))"
    r"|(?P<open>\{)|(?P<close>\})|(?P<other>\S)"
)
_PATH_ATTRIBUTE = re.compile(r'^\s*path\s*=\s*"([^"]*)"\s*$')


def _requires_test(predicate: str) -> bool:
    """Истинно ли условие cfg только в тестовой сборке: `test` или `all(…, test, …)`."""
    predicate = predicate.strip()
    if predicate == "test":
        return True
    inner = re.fullmatch(r"all\s*\((.*)\)", predicate, re.DOTALL)
    if not inner:
        return False
    depth, part_start, parts = 0, 0, []
    body = inner.group(1)
    for index, char in enumerate(body):
        depth += {"(": 1, ")": -1}.get(char, 0)
        if char == "," and depth == 0:
            parts.append(body[part_start:index])
            part_start = index + 1
    parts.append(body[part_start:])
    return any(_requires_test(part) for part in parts)


def _is_test_attribute(attribute: str) -> bool:
    condition = re.fullmatch(r"\s*cfg\s*\((.*)\)\s*", attribute, re.DOTALL)
    return condition is not None and _requires_test(condition.group(1))


def _attribute_end(code: str, body_start: int) -> int:
    """Позиция закрывающей `]` атрибута (в `code` строки уже погашены, скобки в них не мешают)."""
    depth = 1
    for index in range(body_start, len(code)):
        depth += {"[": 1, "]": -1}.get(code[index], 0)
        if depth == 0:
            return index
    return len(code)


def parse_source(text: str) -> ParsedSource:
    code = mask_non_code(text)
    test_spans: list[tuple[int, int]] = []
    declarations: list[ModuleDeclaration] = []
    whole_file_is_test = False
    pending: list[str] = []  # атрибуты перед очередным элементом
    # Открытые скобки: (имя inline-модуля или None, начало тестового участка или None).
    stack: list[tuple[str | None, int | None]] = []
    position = 0
    while match := _ITEM_TOKEN.search(code, position):
        position = match.end()
        kind = match.lastgroup
        if kind == "attr":
            end = _attribute_end(code, match.end())
            attribute = text[match.end():end]  # из оригинала: путь в #[path] — строка
            position = end + 1
            if match.group() == "#![":
                whole_file_is_test |= not stack and _is_test_attribute(attribute)
            else:
                pending.append(attribute)
            continue
        if kind == "vis":
            continue
        if kind == "mod":
            is_test = any(_is_test_attribute(attribute) for attribute in pending)
            if match.group("opener") == ";":
                paths = [found.group(1) for found in map(_PATH_ATTRIBUTE.match, pending) if found]
                inside_test = any(start is not None for _, start in stack)
                declarations.append(ModuleDeclaration(
                    match.group("name"), paths[0] if paths else None,
                    tuple(name for name, _ in stack if name is not None), is_test or inside_test))
            else:
                stack.append((match.group("name"), match.start() if is_test else None))
        elif kind == "open":
            stack.append((None, None))
        elif kind == "close" and stack:
            _, test_start = stack.pop()
            if test_start is not None:
                test_spans.append((test_start, match.end()))
        pending = []
    return ParsedSource(code, tuple(test_spans), tuple(declarations), whole_file_is_test)


def _declared_file(declaring_file: Path, declaration: ModuleDeclaration) -> Path | None:
    """Файл, подключаемый объявлением, по правилам Rust Reference (modules, атрибут path)."""
    is_mod_rs = (declaring_file.name in ("mod.rs", "lib.rs", "main.rs")
                 or declaring_file.parent.name == "bin")
    module_dir = declaring_file.parent if is_mod_rs else declaring_file.parent / declaring_file.stem
    if declaration.path_attribute is not None:
        base = (declaring_file.parent if not declaration.inline_parents
                else module_dir.joinpath(*declaration.inline_parents))
        candidates = [base / declaration.path_attribute]
    else:
        base = module_dir.joinpath(*declaration.inline_parents)
        candidates = [base / f"{declaration.name}.rs", base / declaration.name / "mod.rs"]
    return next((candidate.resolve() for candidate in candidates if candidate.is_file()), None)


def _test_only_files(sources: dict[Path, ParsedSource]) -> set[Path]:
    """Файлы, которые входят в сборку только под `cfg(test)` (с учётом вложенных подключений)."""
    declared_by: dict[Path, list[tuple[Path, bool]]] = {}
    for path, source in sources.items():
        for declaration in source.declarations:
            target = _declared_file(path, declaration)
            if target is not None:
                declared_by.setdefault(target, []).append((path, declaration.test_only))
    test_only = {path for path, source in sources.items() if source.whole_file_is_test}
    changed = True
    while changed:
        changed = False
        for target, parents in declared_by.items():
            # Хотя бы одно нетестовое подключение оставляет файл в продуктовой сборке.
            if target not in test_only and all(flag or parent in test_only for parent, flag in parents):
                test_only.add(target)
                changed = True
    return test_only


def _is_test_path(relative: Path) -> bool:
    name = relative.name
    return (bool(NON_PRODUCT_DIRS & set(relative.parts[:-1])) or name == "tests.rs"
            or name.endswith("_tests.rs") or "test_support" in name)


def read_crate_sources(crate_dir: Path) -> dict[str, ParsedSource]:
    """Нетестовые файлы crate-а: относительный путь → разобранный исходник."""
    crate_dir = crate_dir.resolve()
    sources: dict[Path, ParsedSource] = {}
    for path in sorted(crate_dir.rglob("*.rs")):
        if path.relative_to(crate_dir).parts[0] == "target":
            continue
        try:
            sources[path.resolve()] = parse_source(path.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError) as error:
            raise ClockRuleError(f"не удалось прочитать {path}: {error}") from error
    test_only = _test_only_files(sources)
    return {
        path.relative_to(crate_dir).as_posix(): source
        for path, source in sources.items()
        if path not in test_only and not _is_test_path(path.relative_to(crate_dir))
    }


def find_reads(source: ParsedSource, patterns: tuple[str, ...]) -> tuple[ClockRead, ...]:
    """Чтения часов по порядку; пересекающиеся совпадения двух шаблонов — одно чтение."""
    matches = sorted(
        (found.start(), found.end(), pattern)
        for pattern in patterns
        for found in re.finditer(re.escape(pattern), source.code))
    reads: list[ClockRead] = []
    covered_until = 0
    lines = source.code.splitlines()
    for start, end, pattern in matches:
        if start < covered_until or any(low <= start < high for low, high in source.test_spans):
            continue
        covered_until = end
        line_number = source.code.count("\n", 0, start) + 1
        reads.append(ClockRead(line_number, pattern, lines[line_number - 1].strip()))
    return tuple(reads)


# --------------------------------------------------------------------------
# Проверка, опись и сообщения
# --------------------------------------------------------------------------

def scan_rule(rule: ClockRule, crate_dirs: dict[str, Path]) -> dict[tuple[str, str], tuple[ClockRead, ...]]:
    """(crate, файл) → чтения. Crate, которого ещё нет в workspace, пропускается."""
    found: dict[tuple[str, str], tuple[ClockRead, ...]] = {}
    for crate_name in rule.crate_names:
        if crate_name not in crate_dirs:
            continue
        for relative_path, source in read_crate_sources(crate_dirs[crate_name]).items():
            reads = find_reads(source, rule.patterns)
            if reads:
                found[(crate_name, relative_path)] = reads
    return found


def find_clock_violations(rules: tuple[ClockRule, ...],
                          crate_dirs: dict[str, Path]) -> list[ClockViolation]:
    violations: list[ClockViolation] = []
    for rule in rules:
        found = scan_rule(rule, crate_dirs)
        allows = {(allow.crate_name, allow.file): allow
                  for allow in rule.allows if allow.crate_name in crate_dirs}
        for key in sorted(set(found) | set(allows)):
            reads, allow = found.get(key, ()), allows.get(key)
            if allow is None or len(reads) != allow.count:
                violations.append(ClockViolation(rule, key[0], key[1], reads, allow))
    return violations


def format_clock_violation(violation: ClockViolation) -> str:
    rule, allow = violation.rule, violation.allow
    place = f"{violation.crate_name}/{violation.file}"
    lines = ", ".join(f"{place}:{read.line_number} «{read.line_text}»" for read in violation.reads)
    if allow is None:
        return (f"{place}: прямое чтение часов запрещено правилом {rule.rule_id} "
                f"({rule.reason}): {lines}")
    if len(violation.reads) > allow.count:
        return (f"{place}: чтений часов {len(violation.reads)}, разрешено {allow.count} "
                f"правилом {rule.rule_id} ({rule.reason}): {lines}")
    return (f"{place}: устаревшее разрешение правила {rule.rule_id}: разрешено {allow.count}, "
            f"найдено {len(violation.reads)} (файла нет, он тестовый или чтения убраны)")


def format_clock_inventory(rules: tuple[ClockRule, ...], crate_dirs: dict[str, Path]) -> str:
    """Опись всех чтений (без учёта allow) для заполнения toml."""
    output: list[str] = []
    for rule in rules:
        found = scan_rule(rule, crate_dirs)
        output.append(f"# правило {rule.rule_id}: crate | файл | шаблоны | строки | count")
        totals: dict[str, int] = {}
        for (crate_name, relative_path), reads in sorted(found.items()):
            totals[crate_name] = totals.get(crate_name, 0) + len(reads)
            patterns = ", ".join(sorted({read.pattern for read in reads}))
            line_numbers = ",".join(str(read.line_number) for read in reads)
            output.append(f"{crate_name} | {relative_path} | {patterns} | {line_numbers} | {len(reads)}")
        for crate_name, total in sorted(totals.items()):
            files = sum(1 for key in found if key[0] == crate_name)
            output.append(f"# итого {crate_name}: мест {total}, файлов {files}")
        output.append(f"# всего мест: {sum(totals.values())}, файлов: {len(found)}")
    return "\n".join(output)
