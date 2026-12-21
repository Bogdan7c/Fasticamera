"""Связь входов журнала с кадрами сцены: номер кадра в сцене и «разгон / полезная часть» (команда ``inputs --scene``).

Откуда что берётся (формат сцены — ``FORMAT.md`` в ``crates/raw-series``):
  * номер кадра в сцене — поле ``index`` строки индекса кадров ``main-*.frames.jsonl`` (0, 1, 2… без пропусков через все
    сегменты), кадр находится по полю ``sequence`` — номеру кадра камеры, тому же, что ``seq`` в журнале;
  * ключ без номера кадра ищется по метке сенсора (общая шкала всех камер). Кадра с такой меткой нет, но метка между
    кадрами сцены — место «между №A и №B», запись действует с №B (последний кадр уходящей камеры на смене объектива:
    рекордер уже пишет новую камеру). Метка раньше первого или позже последнего кадра — «до сцены» / «после сцены».
    То же правило у читателя входов порта (``crates/scene-inputs``, ``InputPlacement::BetweenFrames``);
  * граница разгона — ``series.json``: ``warm_up.ends`` (``state = reached`` и кадр ``frame.sequence``, с которого идёт
    полезная часть, либо ``state = not_reached`` — сцена кончилась раньше разгона). Нет манифеста или в нём нет разгона
    (серия версии 1, сцена без итога) — запасной источник: событие ``scene_warm_up_ended`` журнала сцены; нет и его — граница
    неизвестна, и инструмент так и говорит, а не угадывает.
"""

from __future__ import annotations

import json
from bisect import bisect_left
from dataclasses import dataclass
from pathlib import Path

from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_scene import EVENT_WARM_UP_ENDED, first_scene_event
from flight_recorder_scene_reconcile import MAIN_FRAMES_PATTERN, SceneReconcileError, read_scene_manifest

# Где кадр лежит относительно сцены и её разгона (значения поля ``part`` в отчёте).
PART_WARM_UP = "разгон"
PART_USEFUL = "полезная часть"
PART_BEFORE_SCENE = "до сцены"
PART_AFTER_SCENE = "после сцены"
PART_UNKNOWN = "граница разгона неизвестна"
PART_BETWEEN_FRAMES = "между кадрами"

# Откуда взята граница разгона (поле ``warm_up.source``).
SOURCE_MANIFEST = "series.json"
SOURCE_JOURNAL_EVENT = "событие scene_warm_up_ended журнала"
SOURCE_NONE = "нет"

WARM_UP_REACHED = "reached"
WARM_UP_NOT_REACHED = "not_reached"
MAIN_STREAM = "main"


@dataclass(frozen=True)
class WarmUpBoundary:
    """Граница разгона: с какого кадра идёт полезная часть. ``end_sequence is None`` при ``never_ended`` — сцена в разгоне вся."""

    end_sequence: int | None
    never_ended: bool
    source: str

    @property
    def known(self) -> bool:
        return self.end_sequence is not None or self.never_ended

    def to_json(self) -> dict:
        return {"end_sequence": self.end_sequence, "never_ended": self.never_ended, "source": self.source}


@dataclass(frozen=True)
class SceneFrameIndex:
    """Кадры основного потока сцены: номер в сцене по номеру кадра камеры и по времени сенсора, граница разгона."""

    index_by_sequence: dict[int, int]
    sequence_by_sensor_ns: dict[int, int]
    warm_up: WarmUpBoundary
    # Шкала сцены: ``(метка сенсора, номер кадра в сцене)`` по возрастанию метки — для ключей без номера кадра.
    timeline: tuple[tuple[int, int], ...] = ()

    @property
    def frame_count(self) -> int:
        return len(self.index_by_sequence)

    def sequence_of_sensor_ns(self, sensor_ns: int) -> int | None:
        """Номер кадра камеры по времени сенсора (у входа без ``seq``); ``None`` — такого кадра в сцене нет."""
        return self.sequence_by_sensor_ns.get(sensor_ns)

    def locate(self, sequence: int) -> dict:
        """Где кадр ``sequence`` в сцене: ``scene_index`` (``None`` — кадра в сцене нет) и ``part``."""
        sequences = self.index_by_sequence
        scene_index = sequences.get(sequence)
        if not sequences:
            return {"scene_index": None, "part": PART_UNKNOWN}
        if sequence < min(sequences):
            part = PART_BEFORE_SCENE
        elif sequence > max(sequences):
            part = PART_AFTER_SCENE
        else:
            part = self._part_of(sequence)
        return {"scene_index": scene_index, "part": part}

    def locate_by_time(self, sensor_ns: int) -> dict:
        """Место метки сенсора ``sensor_ns`` в сцене (ключ без номера кадра): кадр с этой меткой, «между №A и №B»
        (``between = [A, B]``, запись действует с №B), «до сцены» или «после сцены»."""
        sequence = self.sequence_by_sensor_ns.get(sensor_ns)
        if sequence is not None:
            return self.locate(sequence)
        if not self.timeline:
            return {"scene_index": None, "part": PART_UNKNOWN}
        position = bisect_left(self.timeline, sensor_ns, key=lambda item: item[0])  # кадры раньше метки лежат левее
        if position == 0:
            return {"scene_index": None, "part": PART_BEFORE_SCENE}
        if position == len(self.timeline):
            return {"scene_index": None, "part": PART_AFTER_SCENE}
        previous_index, next_index = self.timeline[position - 1][1], self.timeline[position][1]
        return {"scene_index": None, "part": PART_BETWEEN_FRAMES, "between": [previous_index, next_index]}

    def _part_of(self, sequence: int) -> str:
        boundary = self.warm_up
        if boundary.never_ended:
            return PART_WARM_UP
        if boundary.end_sequence is None:
            return PART_UNKNOWN
        return PART_USEFUL if sequence >= boundary.end_sequence else PART_WARM_UP


def read_scene_frame_index(journal: Journal, scene_directory: Path) -> SceneFrameIndex:
    """Читает индексы кадров и границу разгона. Нет индексов — ``SceneReconcileError`` (код выхода 2, как у ``scene-reconcile``)."""
    index_files = sorted(scene_directory.glob(MAIN_FRAMES_PATTERN))
    if not index_files:
        raise SceneReconcileError(f"в {scene_directory} нет индекса кадров ({MAIN_FRAMES_PATTERN}): это каталог сцены?")
    index_by_sequence: dict[int, int] = {}
    sequence_by_sensor_ns: dict[int, int] = {}
    timeline: list[tuple[int, int]] = []
    for index_file in index_files:
        try:
            text = index_file.read_text(encoding="utf-8")
        except OSError as error:
            raise SceneReconcileError(f"{index_file} не читается: {error}") from error
        for line in text.split("\n"):
            row = _parse_row(line)
            if row is None:
                continue  # нечитаемые строки индекса — дело ``scene-reconcile``; здесь важны только читаемые кадры
            sequence, scene_index, sensor_ns = row
            index_by_sequence.setdefault(sequence, scene_index)
            if sensor_ns is not None:
                sequence_by_sensor_ns.setdefault(sensor_ns, sequence)
                timeline.append((sensor_ns, scene_index))
    timeline.sort()
    return SceneFrameIndex(index_by_sequence, sequence_by_sensor_ns, _warm_up_boundary(journal, scene_directory), tuple(timeline))


def _parse_row(line: str) -> tuple[int, int, int | None] | None:
    """``(sequence, index, sensor_timestamp)`` строки индекса; нет номера кадра или номера в сцене — ``None``."""
    if not line.strip():
        return None
    try:
        row = json.loads(line)
    except json.JSONDecodeError:
        return None
    if not isinstance(row, dict):
        return None
    sequence, scene_index = int_field(row, "sequence"), int_field(row, "index")
    if sequence is None or scene_index is None:
        return None
    return sequence, scene_index, int_field(row, "sensor_timestamp")


def _warm_up_boundary(journal: Journal, scene_directory: Path) -> WarmUpBoundary:
    """Граница разгона: кадр из ``series.json``, затем событие журнала сцены, затем «разгон не кончился»; иначе неизвестна.

    «Не кончился» из манифеста доверия не заслуживает, если журнал помнит конец разгона: у сцены без итога манифест остаётся
    начальным (в нём разгон ещё «не достигнут»), а событие ``scene_warm_up_ended`` уже записано.
    """
    manifest = read_scene_manifest(scene_directory)
    warm_up = manifest.get("warm_up") if isinstance(manifest, dict) else None
    ends = warm_up.get("ends") if isinstance(warm_up, dict) else None
    state = str_field(ends, "state") if isinstance(ends, dict) else None
    frame = ends.get("frame") if isinstance(ends, dict) else None
    if state == WARM_UP_REACHED and isinstance(frame, dict) and str_field(frame, "stream") in (None, MAIN_STREAM):
        end_sequence = int_field(frame, "sequence")
        if end_sequence is not None:
            return WarmUpBoundary(end_sequence, False, SOURCE_MANIFEST)
    event = first_scene_event(journal, EVENT_WARM_UP_ENDED)
    event_sequence = None if event is None else int_field(event, "seq")
    if event_sequence is not None:
        return WarmUpBoundary(event_sequence, False, SOURCE_JOURNAL_EVENT)
    if state == WARM_UP_NOT_REACHED:
        return WarmUpBoundary(None, True, SOURCE_MANIFEST)
    return WarmUpBoundary(None, False, SOURCE_NONE)
