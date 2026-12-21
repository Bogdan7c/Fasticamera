"""Перечень видов записей-входов журнала (sim-05, E133): единственный источник правды — ``flight_recorder_input_kinds.json``.

Вход — то, что пришло в приложение снаружи: человек, железо, окружение, время доставки датчиков. Решения алгоритмов входами
не считаются. Перечень порождает и сверяет с ``InputKind::ALL`` Rust-тест ``crates/frame-journal/tests/input_kinds_json.rs``;
здесь второго списка нет — файл читается как есть. Вид входа назван парой ``(k, подвид)``: подвид — значение поля ``action``
у ``k = "action"`` и поля ``event`` у ``k = "event"``, у прочих видов подвида нет.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from functools import cache
from pathlib import Path

KINDS_PATH = Path(__file__).with_name("flight_recorder_input_kinds.json")

# Какое поле записи несёт подвид, если ``k`` — ключ вида с подвидом.
SUBKIND_FIELD_BY_KIND = {"action": "action", "event": "event"}


class InputKindsError(ValueError):
    """Файл перечня входов не читается или имеет неожиданную форму (код выхода 2 — как у нечитаемого журнала)."""


@dataclass(frozen=True, order=True)
class InputKindName:
    """Имя вида входа: поле ``k`` и подвид (``None`` — подвида нет)."""

    kind: str
    subkind: str | None = None

    @property
    def text(self) -> str:
        """Читаемое имя: ``action/record_start`` или ``camera_frame``."""
        return self.kind if self.subkind is None else f"{self.kind}/{self.subkind}"


@cache
def input_kinds() -> frozenset[InputKindName]:
    """Перечень входов из файла по умолчанию (читается один раз и только когда нужен: порча файла не ломает прочие команды)."""
    return load_input_kinds()


def load_input_kinds(path: Path = KINDS_PATH) -> frozenset[InputKindName]:
    """Читает перечень входов из JSON; порча файла — ``InputKindsError`` с названием причины."""
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise InputKindsError(f"перечень входов {path} не читается: {error}") from error
    except json.JSONDecodeError as error:
        raise InputKindsError(f"перечень входов {path} не JSON: {error}") from error
    entries = document.get("kinds") if isinstance(document, dict) else None
    if not isinstance(entries, list) or not entries:
        raise InputKindsError(f"в перечне входов {path} нет непустого списка kinds")
    names: set[InputKindName] = set()
    for entry in entries:
        kind = entry.get("k") if isinstance(entry, dict) else None
        subkind = entry.get("sub") if isinstance(entry, dict) else None
        if not isinstance(kind, str) or not (subkind is None or isinstance(subkind, str)):
            raise InputKindsError(f"в перечне входов {path} неверная строка: {entry!r}")
        names.add(InputKindName(kind, subkind))
    return frozenset(names)


def input_kind_of(record: dict, known: frozenset[InputKindName] | None = None) -> InputKindName | None:
    """Вид входа строки журнала или ``None``, если строка не вход.

    Тело строки не разбирается: смотрятся только ``k`` и (у действий и событий) поле подвида — как у читателя входов на
    стороне Rust (E133).
    """
    kind = record.get("k")
    if not isinstance(kind, str):
        return None
    subkind_field = SUBKIND_FIELD_BY_KIND.get(kind)
    subkind = record.get(subkind_field) if subkind_field is not None else None
    if subkind_field is not None and not isinstance(subkind, str):
        return None
    name = InputKindName(kind, subkind)
    return name if name in (input_kinds() if known is None else known) else None
