"""Сборка длинного результата сценария из строк ``FASTICAMERA_RESULT_PART`` (протокол частей).

Зачем: запись logcat ограничена ~4000 байт, и длинный отчёт приложение отдаёт несколькими
строками (контракт с ``crates/fasticamera-app/src/result_parts.rs``). Этот модуль — вторая
половина транспорта: собирает части обратно в исходный JSON, а дальше ``smoke_wait`` ведёт себя
как с однострочным результатом (проверяльщики отчётов получают один словарь).

Формат строки::

    FASTICAMERA_RESULT_PART {"id":"1a2b3c4d","i":0,"n":3,"len":9100,"d":"<фрагмент JSON>"}

* ``id`` — CRC-32 (IEEE, 8 hex-цифр) полного JSON: имя группы и контрольная сумма сразу;
* ``i``/``n`` — номер части с нуля и число частей; ключ части — ``(id, i)``;
* ``len`` — полная длина JSON в байтах UTF-8;
* ``d`` — фрагмент как JSON-строка (пробелы на краях строки logcat ничего не ломают).

Строки приходят вперемешку с чужими, с дублями (эхо результата, решение 58), не по порядку, и
части одной группы из разных копий дополняют друг друга: потерянную в одной копии часть
восполняет следующая. Результат — первая полностью собранная и проверенная группа.

Явные провалы (каждый — отдельное понятное сообщение):

* часть не JSON или с неверными полями — ``ResultPartsError``;
* части одной группы противоречат друг другу — ``ResultPartsError``;
* длина или контрольная сумма не сошлись — ``ResultPartsError``;
* группа так и не собралась к концу потока — ``ResultPartsCollector.incomplete_report()``.
"""

from __future__ import annotations

import json
import zlib
from dataclasses import dataclass, field

PART_MARKER = "FASTICAMERA_RESULT_PART "
"""Префикс строки части; контракт с ``result_parts.rs``. Не содержит ``FASTICAMERA_RESULT `` (с пробелом)."""

MAX_PART_COUNT = 4096
"""Разумный потолок ``n``: издатель делит не больше 32 КиБ по ~4 КиБ (≈ 9 частей). Больше — битая строка,
а не повод выделять память под тысячи ячеек."""


class ResultPartsError(Exception):
    """Явный провал сборки: сообщение идёт в вердикт как есть."""


@dataclass
class _PartGroup:
    """Части одной группы (``id``): то, что уже дошло, и то, что группа о себе заявила."""

    group_id: str
    part_count: int
    json_bytes: int
    fragments: dict[int, str] = field(default_factory=dict)

    def accept(self, part_index: int, part_count: int, json_bytes: int, fragment: str) -> None:
        """Добавить часть; дубль той же части с тем же текстом безвреден, любое расхождение — провал."""
        if part_count != self.part_count or json_bytes != self.json_bytes:
            raise ResultPartsError(
                f"части результата {self.group_id} противоречат друг другу: "
                f"n={part_count}/len={json_bytes}, а раньше n={self.part_count}/len={self.json_bytes}"
            )
        known = self.fragments.get(part_index)
        if known is not None and known != fragment:
            raise ResultPartsError(f"часть {part_index} результата {self.group_id} пришла с разным текстом")
        self.fragments[part_index] = fragment

    def is_complete(self) -> bool:
        return len(self.fragments) == self.part_count

    def missing_indexes(self) -> list[int]:
        return [index for index in range(self.part_count) if index not in self.fragments]

    def assemble(self) -> str:
        """Склеивает фрагменты и проверяет длину и контрольную сумму."""
        assembled = "".join(self.fragments[index] for index in range(self.part_count))
        assembled_bytes = assembled.encode("utf-8")
        if len(assembled_bytes) != self.json_bytes:
            raise ResultPartsError(
                f"результат {self.group_id}: длина не сошлась, собрано {len(assembled_bytes)} байт, "
                f"ожидалось {self.json_bytes}"
            )
        checksum = f"{zlib.crc32(assembled_bytes):08x}"
        if checksum != self.group_id:
            raise ResultPartsError(f"результат {self.group_id}: контрольная сумма не сошлась (получилась {checksum})")
        return assembled


def extract_part_payload(line: str) -> str | None:
    """Тело части из строки logcat с маркером части или ``None``."""
    marker_position = line.find(PART_MARKER)
    if marker_position < 0:
        return None
    return line[marker_position + len(PART_MARKER) :].strip()


class ResultPartsCollector:
    """Копит части из потока строк; владелец состояния — один вызов ожидания результата."""

    def __init__(self) -> None:
        self._groups: dict[str, _PartGroup] = {}
        self._finished_ids: set[str] = set()

    def feed(self, line: str) -> str | None:
        """Принять строку logcat. Вернуть собранный JSON, когда группа готова, иначе ``None``.

        Чужие строки (без маркера части) игнорируются. Строка с маркером, но битая — ``ResultPartsError``.
        """
        payload = extract_part_payload(line)
        if payload is None:
            return None
        group_id, part_index, part_count, json_bytes, fragment = _parse_part(payload)
        if group_id in self._finished_ids:
            # Эхо уже собранной группы (чужого сценария — нашу ожидание уже вернуло): не собираем заново.
            return None
        group = self._groups.get(group_id)
        if group is None:
            group = _PartGroup(group_id, part_count, json_bytes)
            self._groups[group_id] = group
        group.accept(part_index, part_count, json_bytes, fragment)
        if not group.is_complete():
            return None
        assembled = group.assemble()
        del self._groups[group_id]
        self._finished_ids.add(group_id)
        return assembled

    def incomplete_report(self) -> str | None:
        """Описание недособранных групп для вердикта «нет результата» или ``None``, если таких нет."""
        if not self._groups:
            return None
        descriptions = []
        for group in self._groups.values():
            missing = ", ".join(str(index) for index in group.missing_indexes())
            descriptions.append(
                f"результат {group.group_id}: не хватает части {missing} из {group.part_count} "
                f"(пришло {len(group.fragments)})"
            )
        return "; ".join(descriptions)


def _parse_part(payload: str) -> tuple[str, int, int, int, str]:
    """Разбирает тело части; любое отклонение от формата — ``ResultPartsError`` с кусочком строки."""
    try:
        record = json.loads(payload)
    except json.JSONDecodeError as error:
        raise ResultPartsError(f"часть результата не JSON ({error}): {payload[:200]}") from error
    if not isinstance(record, dict):
        raise ResultPartsError(f"часть результата не объект JSON: {payload[:200]}")
    group_id = record.get("id")
    fragment = record.get("d")
    numbers = [record.get(name) for name in ("i", "n", "len")]
    if not isinstance(group_id, str) or not isinstance(fragment, str):
        raise ResultPartsError(f"в части результата нет строковых id и d: {payload[:200]}")
    # bool — подкласс int, но «n=true» — не число частей.
    if any(isinstance(number, bool) or not isinstance(number, int) for number in numbers):
        raise ResultPartsError(f"в части результата нет целых i, n, len: {payload[:200]}")
    part_index, part_count, json_bytes = numbers
    if not 1 <= part_count <= MAX_PART_COUNT or not 0 <= part_index < part_count or json_bytes < 0:
        raise ResultPartsError(
            f"часть результата {group_id} с невозможными числами: i={part_index}, n={part_count}, len={json_bytes}"
        )
    return group_id, part_index, part_count, json_bytes, fragment
