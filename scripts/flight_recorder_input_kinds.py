"""Перечень видов записей-входов журнала (sim-05, E133): единственный источник правды — ``flight_recorder_input_kinds.json``.

Вход — то, что пришло в приложение снаружи: человек, железо, окружение, время доставки датчиков. Решения алгоритмов входами
не считаются. Перечень порождает и сверяет с ``InputKind::ALL`` Rust-тест ``crates/frame-journal/tests/input_kinds_json.rs``;
здесь второго списка нет — файл читается как есть. Вид входа назван парой ``(k, подвид)``: подвид — значение поля ``action``
у ``k = "action"`` и поля ``event`` у ``k = "event"``, у прочих видов подвида нет. Если входом является лишь часть событий
подвида, в имени есть ещё причина — поле ``reason`` записи (``frame_lost`` с ``queue_overflow``) и поле, которого в записи
входа быть не должно (``without``: ``place`` у потери не в очереди камеры).
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from functools import cache
from pathlib import Path

KINDS_PATH = Path(__file__).with_name("flight_recorder_input_kinds.json")

# Какое поле записи несёт подвид, если ``k`` — ключ вида с подвидом.
SUBKIND_FIELD_BY_KIND = {"action": "action", "event": "event"}


class InputKindsError(ValueError):
    """Файл перечня входов не читается или имеет неожиданную форму (код выхода 2 — как у нечитаемого журнала)."""


@dataclass(frozen=True, order=True)
class InputKindName:
    """Имя вида входа: поле ``k``, подвид (``None`` — подвида нет) и причина, если она входит в имя."""

    kind: str
    subkind: str | None = None
    reason: str | None = None
    # Поле, с которым та же строка уже не вход. На тождество вида не влияет: это условие опознания, а не имя.
    without: str | None = field(default=None, compare=False)

    @property
    def text(self) -> str:
        """Читаемое имя: ``action/record_start``, ``camera_frame`` или ``event/frame_lost/queue_overflow``."""
        return "/".join(part for part in (self.kind, self.subkind, self.reason) if part is not None)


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
        reason = entry.get("reason") if isinstance(entry, dict) else None
        without = entry.get("without") if isinstance(entry, dict) else None
        if not isinstance(kind, str) or not all(part is None or isinstance(part, str) for part in (subkind, reason, without)):
            raise InputKindsError(f"в перечне входов {path} неверная строка: {entry!r}")
        names.add(InputKindName(kind, subkind, reason, without))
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
    kinds = input_kinds() if known is None else known
    reason = record.get("reason")
    wanted = {InputKindName(kind, subkind)}
    if isinstance(reason, str):
        wanted.add(InputKindName(kind, subkind, reason))
    name = next((candidate for candidate in kinds if candidate in wanted), None)
    if name is None or (name.without is not None and name.without in record):
        return None
    return name
