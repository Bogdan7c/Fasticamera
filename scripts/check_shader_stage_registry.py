#!/usr/bin/env python3
"""Проверка реестра шейдерных стадий (журнал полёта, сессия 01a).

Реестр `scripts/shader_stage_registry.toml` обязан описывать КАЖДЫЙ входной шейдер
(`.comp`, `.frag`, `.vert` в `crates/*/shaders/` и `tools/**/shaders/`; `.glsl`-подключения не входят)
ровно одним статусом: `summary` (стадия отдаёт сводку), `copied` (решения копируются как есть в запись журнала),
`planned` (будет в сессии плана) или `excluded` (сводки не будет никогда, с причиной).

Что проверяется:
  * схема реестра (обязательные поля каждого статуса, известные слои и классы исключений);
  * каждый шейдер подходит РОВНО под одну запись (ноль — «стадия не внесена», два — «неоднозначно»);
  * каждый шаблон что-то находит (иначе реестр устарел);
  * у записи `summary` для каждого обычного файла есть близнец `<имя>_summary.<расширение>`,
    который (через `#include`, транзитивно) подключает `shader_summary.glsl`
    и определяет `SHADER_SUMMARY_BINDING`.

Близнецы отдельно в реестр не вносятся: они относятся к записи своего обычного файла.

Один проход шейдера может отдавать несколько записей журнала. Запись `summary` объявляет дополнительные стадии полем
`extra_stages` — список `{ summary_stage, layer, patterns }`: каждая такая стадия считается из тех же близнецов
(например, `video_tail` слоя `processing_zoom` объявляет `video_warp` слоя `stabilization` для вариантов хвоста с варпом).
Шаблоны дополнительной стадии обязаны найти хотя бы один файл и только файлы своей же записи.

Необязательное поле `source` дополнительной стадии говорит, ОТКУДА стадия берёт числа: `twin` (по умолчанию — из близнеца
со сводкой, по зонам шейдера) или `cpu_read` (итог стадии CPU читает целиком после fence и пишет в журнал сам, как есть:
например, плитки статистики автоматики `ae_tiles` у тех же вариантов переднего прохода, что дают сводку `front_levels`).
Стадия `cpu_read` близнеца не требует: он нужен записи (у неё свои файлы), а не этой стадии.

Запуск: `python3 scripts/check_shader_stage_registry.py [--repo КОРЕНЬ] [--list]`.
Код возврата: 0 — реестр согласован, 1 — есть проблемы.
"""

from __future__ import annotations

import argparse
import os
import re
import sys
import tomllib
from dataclasses import dataclass, field
from pathlib import Path

# Расширения входных шейдеров. `.glsl` сюда намеренно не входит: это подключаемые заголовки.
ENTRY_SHADER_SUFFIXES = (".comp", ".frag", ".vert")
# Суффикс имени близнеца со сводкой: `foo.comp` -> `foo_summary.comp`.
SUMMARY_TWIN_STEM_SUFFIX = "_summary"
# Заголовок механизма сводки, который обязан подключать близнец.
SUMMARY_HEADER_NAME = "shader_summary.glsl"
# Макрос привязки буфера сводки: его определение превращает обычный шейдер в вариант со сводкой.
SUMMARY_BINDING_MACRO = "SHADER_SUMMARY_BINDING"
# Каталоги с общими `.glsl`, где ищутся подключения помимо каталога самого шейдера
# (так же сборка шейдеров передаёт каталоги подключений компилятору).
SHARED_INCLUDE_DIRECTORIES = ("crates/gpu-vulkan/shaders", "crates/isp-vulkan/shaders")
# Каталоги, которые не обходим при поиске шейдеров (сборочный мусор и чужие деревья).
IGNORED_DIRECTORY_NAMES = frozenset({"target", "build", ".git", ".gradle", "node_modules", "__pycache__"})
# Сессия плана, в которой подключаются записи `summary` (для таблицы `--list`).
SUMMARY_SESSION_LABEL = "01a"

STATUS_SUMMARY = "summary"
STATUS_COPIED = "copied"
STATUS_PLANNED = "planned"
STATUS_EXCLUDED = "excluded"
# Обязательные поля для каждого статуса (кроме общих `name`, `status`, `patterns`).
REQUIRED_FIELDS_BY_STATUS = {
    STATUS_SUMMARY: ("layer", "summary_stage"),
    STATUS_COPIED: ("layer", "journal_record"),
    STATUS_PLANNED: ("layer", "session", "reason"),
    STATUS_EXCLUDED: ("class", "reason"),
}
COMMON_FIELDS = ("name", "status", "patterns")
# Поле `extra_stages` есть только у записей `summary` (необязательное).
EXTRA_STAGES_FIELD = "extra_stages"
EXTRA_STAGE_FIELDS = ("summary_stage", "layer", "patterns")
# Необязательное поле дополнительной стадии: откуда она берёт числа.
EXTRA_STAGE_SOURCE_FIELD = "source"
EXTRA_STAGE_SOURCE_TWIN = "twin"
EXTRA_STAGE_SOURCE_CPU_READ = "cpu_read"
EXTRA_STAGE_SOURCES = (EXTRA_STAGE_SOURCE_TWIN, EXTRA_STAGE_SOURCE_CPU_READ)
ALL_KNOWN_FIELDS = (
    frozenset(COMMON_FIELDS)
    | {field_name for fields in REQUIRED_FIELDS_BY_STATUS.values() for field_name in fields}
    | {EXTRA_STAGES_FIELD}
)

INCLUDE_DIRECTIVE = re.compile(r'^\s*#\s*include\s*["<]([^">]+)[">]', re.MULTILINE)
BINDING_DEFINE = re.compile(rf"^\s*#\s*define\s+{SUMMARY_BINDING_MACRO}\b", re.MULTILINE)
BLOCK_COMMENT = re.compile(r"/\*.*?\*/", re.DOTALL)
LINE_COMMENT = re.compile(r"//[^\n]*")


@dataclass(frozen=True)
class ExtraStage:
    """Дополнительная стадия журнала, которую отдаёт тот же проход шейдера (`extra_stages` записи `summary`)."""

    summary_stage: str
    layer: str
    patterns: tuple[str, ...]
    # `twin` — числа по зонам из близнеца шейдера; `cpu_read` — итог стадии CPU читает целиком и пишет сам.
    source: str = EXTRA_STAGE_SOURCE_TWIN


@dataclass(frozen=True)
class RegistryEntry:
    """Одна запись `[[entry]]` реестра после разбора."""

    name: str
    status: str
    patterns: tuple[str, ...]
    layer: str | None = None
    summary_stage: str | None = None
    session: str | None = None
    journal_record: str | None = None
    exclusion_class: str | None = None
    reason: str | None = None
    extra_stages: tuple[ExtraStage, ...] = ()


@dataclass(frozen=True)
class Registry:
    """Разобранный реестр: допустимые слои и классы плюс записи."""

    layers: frozenset[str]
    exclusion_classes: frozenset[str]
    entries: tuple[RegistryEntry, ...]


@dataclass
class CheckReport:
    """Итог проверки: проблемы и раскладка файлов по записям (для `--list`)."""

    problems: list[str] = field(default_factory=list)
    # Все файлы записи: обычные и близнецы со сводкой.
    files_by_entry: dict[str, list[str]] = field(default_factory=dict)
    # Только обычные файлы записи (не близнецы): для них проверяется наличие близнеца.
    plain_files_by_entry: dict[str, list[str]] = field(default_factory=dict)
    # Обычные файлы дополнительных стадий: ключ `<запись>/<стадия журнала>`.
    extra_stage_files: dict[str, list[str]] = field(default_factory=dict)


# ---------------------------------------------------------------------------------------------------
# Шаблоны путей
# ---------------------------------------------------------------------------------------------------

def expand_braces(pattern: str) -> list[str]:
    """Раскрывает `{a,b}` (вложенность допустима, пустой вариант `{,x}` — тоже)."""
    open_index = pattern.find("{")
    if open_index == -1:
        return [pattern]
    depth = 0
    alternatives: list[str] = []
    alternative_start = open_index + 1
    for index in range(open_index, len(pattern)):
        symbol = pattern[index]
        if symbol == "{":
            depth += 1
        elif symbol == "}":
            depth -= 1
            if depth == 0:
                alternatives.append(pattern[alternative_start:index])
                prefix, suffix = pattern[:open_index], pattern[index + 1:]
                expanded: list[str] = []
                for alternative in alternatives:
                    expanded.extend(expand_braces(prefix + alternative + suffix))
                return expanded
        elif symbol == "," and depth == 1:
            alternatives.append(pattern[alternative_start:index])
            alternative_start = index + 1
    raise ValueError(f"незакрытая скобка `{{` в шаблоне {pattern!r}")


def compile_path_pattern(pattern: str) -> re.Pattern[str]:
    """Один шаблон без скобок -> регулярка: `**` любая вложенность, `*` внутри каталога, `?` один символ."""
    regex_parts: list[str] = []
    index = 0
    while index < len(pattern):
        if pattern.startswith("**/", index):
            regex_parts.append("(?:.*/)?")  # `**/` — ноль или больше каталогов
            index += 3
        elif pattern.startswith("**", index):
            regex_parts.append(".*")
            index += 2
        elif pattern[index] == "*":
            regex_parts.append("[^/]*")
            index += 1
        elif pattern[index] == "?":
            regex_parts.append("[^/]")
            index += 1
        else:
            regex_parts.append(re.escape(pattern[index]))
            index += 1
    return re.compile("".join(regex_parts))


def pattern_matches(pattern: str, relative_path: str) -> bool:
    """Подходит ли путь (от корня репозитория, через `/`) под шаблон со скобками."""
    return any(compile_path_pattern(variant).fullmatch(relative_path) for variant in expand_braces(pattern))


# ---------------------------------------------------------------------------------------------------
# Реестр
# ---------------------------------------------------------------------------------------------------

def load_registry(registry_path: Path) -> tuple[Registry | None, list[str]]:
    """Читает и проверяет схему реестра. Возвращает (реестр, проблемы); при поломке файла реестра нет."""
    try:
        with registry_path.open("rb") as registry_file:
            raw_registry = tomllib.load(registry_file)
    except FileNotFoundError:
        return None, [f"реестр не найден: {registry_path}"]
    except tomllib.TOMLDecodeError as error:
        return None, [f"реестр {registry_path} не разобрать как TOML: {error}"]

    problems: list[str] = []
    meta = raw_registry.get("meta", {})
    layers = frozenset(meta.get("layers", []))
    exclusion_classes = frozenset(meta.get("exclusion_classes", []))
    if not layers:
        problems.append("[meta] layers: список слоёв пуст или не задан")
    if not exclusion_classes:
        problems.append("[meta] exclusion_classes: список классов исключений пуст или не задан")

    entries: list[RegistryEntry] = []
    seen_names: set[str] = set()
    for position, raw_entry in enumerate(raw_registry.get("entry", []), start=1):
        entry, entry_problems = parse_entry(raw_entry, position, layers, exclusion_classes)
        problems.extend(entry_problems)
        if entry is None:
            continue
        if entry.name in seen_names:
            problems.append(f"запись `{entry.name}`: имя записи повторяется")
        seen_names.add(entry.name)
        entries.append(entry)
    if not entries:
        problems.append("реестр не содержит ни одной записи [[entry]]")
    problems.extend(check_unique_journal_stages(entries))
    return Registry(layers, exclusion_classes, tuple(entries)), problems


def check_unique_journal_stages(entries: list[RegistryEntry]) -> list[str]:
    """Стадия журнала (`summary_stage`, в том числе дополнительная) принадлежит ровно одной записи."""
    owners: dict[str, str] = {}
    problems: list[str] = []
    for entry in entries:
        if entry.status != STATUS_SUMMARY:
            continue
        stage_names = [entry.summary_stage] + [stage.summary_stage for stage in entry.extra_stages]
        for stage_name in stage_names:
            previous_owner = owners.setdefault(stage_name, entry.name)
            if previous_owner != entry.name:
                problems.append(
                    f"стадия журнала {stage_name!r} объявлена и записью `{previous_owner}`, и записью `{entry.name}`"
                )
    return problems


def parse_entry(
    raw_entry: dict, position: int, layers: frozenset[str], exclusion_classes: frozenset[str]
) -> tuple[RegistryEntry | None, list[str]]:
    """Проверяет одну запись по схеме её статуса."""
    label = raw_entry.get("name") or f"№{position}"
    problems: list[str] = []
    for field_name in COMMON_FIELDS:
        if field_name not in raw_entry:
            problems.append(f"запись `{label}`: нет обязательного поля `{field_name}`")
    status = raw_entry.get("status")
    if status not in REQUIRED_FIELDS_BY_STATUS:
        if "status" in raw_entry:
            problems.append(
                f"запись `{label}`: неизвестный статус {status!r}, допустимо: {', '.join(REQUIRED_FIELDS_BY_STATUS)}"
            )
        return None, problems
    for field_name in REQUIRED_FIELDS_BY_STATUS[status]:
        if not raw_entry.get(field_name):
            problems.append(f"запись `{label}` (status={status}): нет обязательного поля `{field_name}`")
    for field_name in raw_entry:
        if field_name not in ALL_KNOWN_FIELDS:
            problems.append(f"запись `{label}`: неизвестное поле `{field_name}` (опечатка?)")
    layer = raw_entry.get("layer")
    if layer is not None and layer not in layers:
        problems.append(f"запись `{label}`: слой {layer!r} не объявлен в [meta] layers")
    exclusion_class = raw_entry.get("class")
    if exclusion_class is not None and exclusion_class not in exclusion_classes:
        problems.append(f"запись `{label}`: класс {exclusion_class!r} не объявлен в [meta] exclusion_classes")
    patterns = raw_entry.get("patterns")
    if not isinstance(patterns, list) or not patterns or not all(isinstance(item, str) for item in patterns):
        problems.append(f"запись `{label}`: `patterns` должен быть непустым списком строк")
        return None, problems
    for pattern in patterns:
        try:
            expand_braces(pattern)
        except ValueError as error:
            problems.append(f"запись `{label}`: {error}")
    extra_stages, extra_problems = parse_extra_stages(raw_entry, label, status, layers)
    problems.extend(extra_problems)
    if problems:
        return None, problems
    return RegistryEntry(
        name=raw_entry["name"],
        status=status,
        patterns=tuple(patterns),
        layer=layer,
        summary_stage=raw_entry.get("summary_stage"),
        session=raw_entry.get("session"),
        journal_record=raw_entry.get("journal_record"),
        exclusion_class=exclusion_class,
        reason=raw_entry.get("reason"),
        extra_stages=extra_stages,
    ), []


def parse_extra_stages(
    raw_entry: dict, label: str, status: str, layers: frozenset[str]
) -> tuple[tuple[ExtraStage, ...], list[str]]:
    """Разбирает `extra_stages` записи: только у `summary`, у каждой стадии свои имя, слой и шаблоны."""
    if EXTRA_STAGES_FIELD not in raw_entry:
        return (), []
    problems: list[str] = []
    if status != STATUS_SUMMARY:
        return (), [f"запись `{label}`: `{EXTRA_STAGES_FIELD}` допустимо только у записей со статусом `summary`"]
    raw_stages = raw_entry[EXTRA_STAGES_FIELD]
    if not isinstance(raw_stages, list) or not raw_stages or not all(isinstance(item, dict) for item in raw_stages):
        return (), [f"запись `{label}`: `{EXTRA_STAGES_FIELD}` должен быть непустым списком таблиц"]
    stages: list[ExtraStage] = []
    seen_stage_names = {raw_entry.get("summary_stage")}
    for position, raw_stage in enumerate(raw_stages, start=1):
        stage_label = f"запись `{label}`, extra_stages №{position}"
        for field_name in raw_stage:
            if field_name not in EXTRA_STAGE_FIELDS and field_name != EXTRA_STAGE_SOURCE_FIELD:
                problems.append(f"{stage_label}: неизвестное поле `{field_name}` (опечатка?)")
        for field_name in EXTRA_STAGE_FIELDS:
            if not raw_stage.get(field_name):
                problems.append(f"{stage_label}: нет обязательного поля `{field_name}`")
        source = raw_stage.get(EXTRA_STAGE_SOURCE_FIELD, EXTRA_STAGE_SOURCE_TWIN)
        if source not in EXTRA_STAGE_SOURCES:
            problems.append(
                f"{stage_label}: неизвестный источник `{EXTRA_STAGE_SOURCE_FIELD}` {source!r}, "
                f"допустимо: {', '.join(EXTRA_STAGE_SOURCES)}"
            )
        stage_name = raw_stage.get("summary_stage")
        if stage_name in seen_stage_names:
            problems.append(f"{stage_label}: стадия журнала {stage_name!r} повторяется внутри записи")
        seen_stage_names.add(stage_name)
        layer = raw_stage.get("layer")
        if layer is not None and layer not in layers:
            problems.append(f"{stage_label}: слой {layer!r} не объявлен в [meta] layers")
        patterns = raw_stage.get("patterns")
        if not isinstance(patterns, list) or not patterns or not all(isinstance(item, str) for item in patterns):
            problems.append(f"{stage_label}: `patterns` должен быть непустым списком строк")
            continue
        for pattern in patterns:
            try:
                expand_braces(pattern)
            except ValueError as error:
                problems.append(f"{stage_label}: {error}")
        if not problems:
            stages.append(ExtraStage(summary_stage=stage_name, layer=layer, patterns=tuple(patterns), source=source))
    return tuple(stages), problems


# ---------------------------------------------------------------------------------------------------
# Файлы на диске
# ---------------------------------------------------------------------------------------------------

def discover_shader_files(repo_root: Path) -> list[str]:
    """Все входные шейдеры под `crates/*/shaders/` и `tools/**/shaders/` (пути от корня, через `/`)."""
    found: list[str] = []
    for tree_name in ("crates", "tools"):
        tree_root = repo_root / tree_name
        if not tree_root.is_dir():
            continue
        for directory, subdirectories, file_names in os.walk(tree_root):
            subdirectories[:] = [name for name in subdirectories if name not in IGNORED_DIRECTORY_NAMES]
            directory_path = Path(directory)
            relative_directory = directory_path.relative_to(repo_root)
            if "shaders" not in relative_directory.parts[1:]:
                continue
            if tree_name == "crates" and relative_directory.parts[2:3] != ("shaders",):
                continue  # в crates шейдеры лежат ровно в `crates/<crate>/shaders/`
            for file_name in file_names:
                if file_name.endswith(ENTRY_SHADER_SUFFIXES):
                    found.append((relative_directory / file_name).as_posix())
    return sorted(found)


def twin_path_of(plain_path: str) -> str:
    """Путь близнеца со сводкой для обычного файла: `a/b.comp` -> `a/b_summary.comp`."""
    path = Path(plain_path)
    return (path.parent / f"{path.stem}{SUMMARY_TWIN_STEM_SUFFIX}{path.suffix}").as_posix()


def plain_path_of_twin(path_text: str) -> str | None:
    """Если файл по имени — близнец (`*_summary.*`), даёт путь обычного файла, иначе None."""
    path = Path(path_text)
    if not path.stem.endswith(SUMMARY_TWIN_STEM_SUFFIX):
        return None
    plain_stem = path.stem[: -len(SUMMARY_TWIN_STEM_SUFFIX)]
    return (path.parent / f"{plain_stem}{path.suffix}").as_posix()


def strip_comments(source_text: str) -> str:
    """Убирает комментарии, чтобы закомментированный `#include`/`#define` не засчитывался."""
    return LINE_COMMENT.sub("", BLOCK_COMMENT.sub("", source_text))


def collect_include_closure(
    repo_root: Path, start_path: str
) -> tuple[dict[str, str], list[str]]:
    """Обходит `#include` транзитивно. Возвращает ({путь файла: очищенный текст}, ненайденные подключения).

    Подключение ищется в каталоге подключающего файла, в каталоге исходного шейдера и в общих
    каталогах `SHARED_INCLUDE_DIRECTORIES`.
    """
    start_directory = (repo_root / start_path).parent
    visited_texts: dict[str, str] = {}
    unresolved: list[str] = []
    pending = [start_path]
    while pending:
        current_path = pending.pop()
        if current_path in visited_texts:
            continue
        source_text = strip_comments((repo_root / current_path).read_text(encoding="utf-8", errors="replace"))
        visited_texts[current_path] = source_text
        current_directory = (repo_root / current_path).parent
        search_directories = [current_directory, start_directory] + [
            repo_root / shared for shared in SHARED_INCLUDE_DIRECTORIES
        ]
        for include_name in INCLUDE_DIRECTIVE.findall(source_text):
            resolved = next(
                (directory / include_name for directory in search_directories if (directory / include_name).is_file()),
                None,
            )
            if resolved is None:
                unresolved.append(f"{include_name} (из {current_path})")
            else:
                pending.append(resolved.relative_to(repo_root).as_posix())
    return visited_texts, unresolved


# ---------------------------------------------------------------------------------------------------
# Сама проверка
# ---------------------------------------------------------------------------------------------------

def entries_matching_file(registry: Registry, file_path: str) -> list[tuple[RegistryEntry, bool]]:
    """Записи, под которые подходит файл, с признаком «это близнец».

    Файл подходит записи напрямую по шаблону (`False`) либо как близнец обычного файла записи `summary` (`True`).
    """
    plain_path = plain_path_of_twin(file_path)
    matching: list[tuple[RegistryEntry, bool]] = []
    for entry in registry.entries:
        if any(pattern_matches(pattern, file_path) for pattern in entry.patterns):
            matching.append((entry, False))
        elif (
            entry.status == STATUS_SUMMARY
            and plain_path is not None
            and any(pattern_matches(pattern, plain_path) for pattern in entry.patterns)
        ):
            matching.append((entry, True))
    return matching


def check_summary_twin(repo_root: Path, plain_path: str, entry: RegistryEntry) -> list[str]:
    """Проверяет, что у обычного файла записи `summary` есть настоящий близнец со сводкой."""
    twin_path = twin_path_of(plain_path)
    if not (repo_root / twin_path).is_file():
        return [
            f"{plain_path}: запись `{entry.name}` (summary) требует близнеца `{twin_path}`, а его нет"
        ]
    included_texts, unresolved = collect_include_closure(repo_root, twin_path)
    problems = [f"{twin_path}: не найдено подключение {item}" for item in unresolved]
    included_header_names = {Path(path).name for path in included_texts}
    if SUMMARY_HEADER_NAME not in included_header_names:
        problems.append(f"{twin_path}: близнец не подключает `{SUMMARY_HEADER_NAME}` (даже через другие #include)")
    if not any(BINDING_DEFINE.search(text) for text in included_texts.values()):
        problems.append(f"{twin_path}: близнец не определяет `{SUMMARY_BINDING_MACRO}`")
    return problems


def check_registry(repo_root: Path, registry_path: Path) -> CheckReport:
    """Полная проверка реестра против шейдеров на диске."""
    report = CheckReport()
    registry, schema_problems = load_registry(registry_path)
    report.problems.extend(schema_problems)
    if registry is None or schema_problems:
        return report  # со сломанной схемой сверять файлы бессмысленно

    shader_files = discover_shader_files(repo_root)
    report.files_by_entry = {entry.name: [] for entry in registry.entries}
    report.plain_files_by_entry = {entry.name: [] for entry in registry.entries}

    for file_path in shader_files:
        matching = entries_matching_file(registry, file_path)
        if not matching:
            report.problems.append(
                f"unregistered shader stage: {file_path} — add it to scripts/shader_stage_registry.toml "
                f"with summary/copied/planned/excluded (шейдерная стадия не внесена в реестр)"
            )
        elif len(matching) > 1:
            names = ", ".join(f"`{entry.name}`" for entry, _ in matching)
            report.problems.append(f"{file_path}: ambiguous — файл подходит под несколько записей: {names}")
        else:
            entry, is_twin = matching[0]
            report.files_by_entry[entry.name].append(file_path)
            if not is_twin:
                report.plain_files_by_entry[entry.name].append(file_path)

    for entry in registry.entries:
        for pattern in entry.patterns:
            if not any(pattern_matches(pattern, file_path) for file_path in shader_files):
                report.problems.append(
                    f"stale pattern: запись `{entry.name}`, шаблон {pattern!r} не нашёл ни одного шейдера "
                    f"(реестр устарел: файл удалён или переименован)"
                )

    for entry in registry.entries:
        if entry.status != STATUS_SUMMARY:
            continue
        for plain_path in report.plain_files_by_entry[entry.name]:
            report.problems.extend(check_summary_twin(repo_root, plain_path, entry))
        report.problems.extend(check_extra_stages(entry, report, shader_files))
    return report


def check_extra_stages(entry: RegistryEntry, report: CheckReport, shader_files: list[str]) -> list[str]:
    """Дополнительные стадии записи: шаблоны находят файлы, и только обычные файлы своей же записи."""
    problems: list[str] = []
    entry_plain_files = set(report.plain_files_by_entry[entry.name])
    for stage in entry.extra_stages:
        stage_files = [
            file_path
            for file_path in shader_files
            if any(pattern_matches(pattern, file_path) for pattern in stage.patterns)
        ]
        report.extra_stage_files[f"{entry.name}/{stage.summary_stage}"] = stage_files
        if not stage_files:
            problems.append(
                f"stale pattern: запись `{entry.name}`, стадия `{stage.summary_stage}` не нашла ни одного шейдера "
                f"(шаблоны {list(stage.patterns)!r}; реестр устарел)"
            )
        for file_path in stage_files:
            if file_path not in entry_plain_files:
                problems.append(
                    f"{file_path}: дополнительная стадия `{stage.summary_stage}` записи `{entry.name}` захватила файл, "
                    f"который не относится к самой записи (стадия считается из близнеца той же записи)"
                )
    return problems


# ---------------------------------------------------------------------------------------------------
# Вывод
# ---------------------------------------------------------------------------------------------------

def format_stage_table(registry: Registry, report: CheckReport) -> str:
    """Таблица «стадия → слой → статус → сессия/причина → число файлов» для отчёта сессии."""
    rows = [("стадия", "слой", "статус", "сессия / причина", "файлов")]  # заголовок таблицы
    for entry in registry.entries:
        files = report.files_by_entry.get(entry.name, [])
        if entry.status == STATUS_SUMMARY:
            detail = f"{entry.session or SUMMARY_SESSION_LABEL}; стадия журнала `{entry.summary_stage}`"
        elif entry.status == STATUS_COPIED:
            detail = f"копия как есть в запись журнала `{entry.journal_record}`"
        elif entry.status == STATUS_PLANNED:
            detail = f"{entry.session}; {entry.reason}"
        else:
            detail = f"[{entry.exclusion_class}] {entry.reason}"
        rows.append((entry.name, entry.layer or "-", entry.status, detail, str(len(files))))
        for stage in entry.extra_stages:
            stage_files = report.extra_stage_files.get(f"{entry.name}/{stage.summary_stage}", [])
            if stage.source == EXTRA_STAGE_SOURCE_CPU_READ:
                stage_status = STATUS_COPIED
                stage_detail = (
                    f"стадия журнала `{stage.summary_stage}`: итог стадии CPU читает целиком и пишет сам (как есть)"
                )
            else:
                stage_status = entry.status
                stage_detail = f"{SUMMARY_SESSION_LABEL}+; стадия журнала `{stage.summary_stage}` из тех же близнецов"
            rows.append(
                (
                    f"{entry.name}/{stage.summary_stage}",
                    stage.layer,
                    stage_status,
                    stage_detail,
                    str(len(stage_files)),
                )
            )
    name_width = max(len(row[0]) for row in rows)
    layer_width = max(len(row[1]) for row in rows)
    status_width = max(len(row[2]) for row in rows)
    return "\n".join(
        f"{name:<{name_width}} | {layer:<{layer_width}} | {status:<{status_width}} | {files:>6} | {detail}"
        for name, layer, status, detail, files in rows
    )


def parse_arguments(argv: list[str]) -> argparse.Namespace:
    default_repo = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description="Проверка реестра шейдерных стадий для сводки шейдера")
    parser.add_argument("--repo", type=Path, default=default_repo, help="корень репозитория")
    parser.add_argument("--registry", type=Path, default=None, help="файл реестра (по умолчанию scripts/shader_stage_registry.toml)")
    parser.add_argument("--list", action="store_true", help="напечатать таблицу стадий")
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    arguments = parse_arguments(sys.argv[1:] if argv is None else argv)
    repo_root = arguments.repo.resolve()
    registry_path = arguments.registry or repo_root / "scripts" / "shader_stage_registry.toml"
    report = check_registry(repo_root, registry_path)
    if arguments.list:
        registry, _ = load_registry(registry_path)
        if registry is not None:
            print(format_stage_table(registry, report))
    if report.problems:
        for problem in report.problems:
            print(f"ОШИБКА: {problem}", file=sys.stderr)
        print(f"реестр шейдерных стадий: проблем {len(report.problems)}", file=sys.stderr)
        return 1
    total_files = sum(len(files) for files in report.files_by_entry.values())
    print(f"реестр шейдерных стадий согласован: шейдеров {total_files}, проблем 0")
    return 0


if __name__ == "__main__":
    sys.exit(main())
