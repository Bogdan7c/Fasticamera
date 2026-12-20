"""Большой файл, который качают по частям сразу несколько потоков: данные, карта принятого и докачка по карте.

Зачем части. Сцена — это восемь файлов кадров по 2 ГБ. Если отдать по файлу на поток, файлы кончаются вразнобой, и
конец сцены добирают один-два потока: замер 20.12.2026 — 40–47 МБ/с в начале и 29–33 МБ/с в хвосте при живом канале.
Части раздаются из общей очереди, поэтому все потоки заняты до последних секунд.

Что лежит на диске, пока файл не принят целиком:
  * ``<имя>.pieces.part`` — данные: файл сразу полной длины, непринятые места — дыры;
  * ``<имя>.pieces-map.part`` — карта: длина файла, размер части и сколько байтов принято В НАЧАЛЕ каждой части.

Инварианты:
  * карта никогда не обещает больше, чем записано: сначала байты ложатся в файл, потом растёт счётчик, потом карта;
  * имена отличаются от обычного ``<имя>.part``, у которого «принято» — это длина файла: дырявый файл полной длины
    под тем именем сошёл бы за скачанный. Переход между видами — только через ``open`` и ``collapse_to_prefix``.

Годен ли принятый файл, решает загрузчик (``ResumableFileDownloader``); сети этот модуль не знает.
"""

from __future__ import annotations

import json
import os
import threading
from collections.abc import Generator
from contextlib import contextmanager
from dataclasses import dataclass
from pathlib import Path

from raw_series_pull_common import ByteSink, PullError
from raw_series_pull_config import PARTIAL_SUFFIX

PIECES_DATA_SUFFIX = ".pieces" + PARTIAL_SUFFIX
PIECES_MAP_SUFFIX = ".pieces-map" + PARTIAL_SUFFIX
PIECES_MAP_VERSION = 1


@dataclass(frozen=True)
class PendingPiece:
    """Непринятый остаток одной части: номер части, место в файле и сколько байтов ещё нужно."""

    index: int
    offset: int
    length: int


@dataclass
class _PieceMap:
    """Карта принятого. ``received[i]`` — сколько байтов подряд принято с начала части ``i``."""

    size: int
    piece_bytes: int
    received: list[int]

    @classmethod
    def empty(cls, size: int, piece_bytes: int) -> _PieceMap:
        return cls(size, piece_bytes, [0] * -(-size // piece_bytes))

    @classmethod
    def with_prefix(cls, size: int, piece_bytes: int, prefix_bytes: int) -> _PieceMap:
        """Карта файла, у которого принято начало длиной ``prefix_bytes`` (так выглядит обычная недокачка)."""
        piece_map = cls.empty(size, piece_bytes)
        for index in range(len(piece_map.received)):
            piece_map.received[index] = max(0, min(prefix_bytes - index * piece_bytes, piece_map.length_of(index)))
        return piece_map

    @classmethod
    def read(cls, map_path: Path, expected_size: int) -> _PieceMap | None:
        """Карта с диска; ``None`` — её нет, она испорчена или от файла другой длины (тогда качаем с нуля)."""
        try:
            raw = json.loads(map_path.read_text(encoding="utf-8"))
            if raw["version"] != PIECES_MAP_VERSION:
                return None
            piece_map = cls(int(raw["size"]), int(raw["piece_bytes"]), [int(count) for count in raw["received"]])
        except (OSError, ValueError, KeyError, TypeError):
            return None
        return piece_map if piece_map.size == expected_size and piece_map._is_consistent() else None

    def _is_consistent(self) -> bool:
        if self.size <= 0 or self.piece_bytes <= 0 or len(self.received) != -(-self.size // self.piece_bytes):
            return False
        return all(0 <= count <= self.length_of(index) for index, count in enumerate(self.received))

    def length_of(self, index: int) -> int:
        """Длина части: у всех одинаковая, кроме последней."""
        return min(self.piece_bytes, self.size - index * self.piece_bytes)

    def contiguous_prefix(self) -> int:
        """Сколько байтов принято подряд с начала файла, до первой дыры."""
        prefix = 0
        for index, count in enumerate(self.received):
            prefix += count
            if count < self.length_of(index):
                break
        return prefix

    def to_json(self) -> str:
        return json.dumps(
            {
                "version": PIECES_MAP_VERSION,
                "size": self.size,
                "piece_bytes": self.piece_bytes,
                "received": self.received,
            }
        )


class PiecedFile:
    """Файл, который принимают по частям. Разные части можно писать из разных потоков одновременно."""

    def __init__(self, directory: Path, name: str, piece_map: _PieceMap) -> None:
        self.name = name
        self.data_path = directory / (name + PIECES_DATA_SUFFIX)
        self._map_path = directory / (name + PIECES_MAP_SUFFIX)
        self._map = piece_map
        self._lock = threading.Lock()  # защищает счётчики карты и её запись на диск

    @classmethod
    def open(cls, directory: Path, name: str, size: int, piece_bytes: int) -> PiecedFile:
        """Продолжает прежнюю загрузку или начинает новую.

        Обычная недокачка ``<имя>.part`` (её оставляют способы через adb и прежние версии) становится принятым началом:
        из двух видов берётся тот, где принято больше. Размер части берётся из найденной карты, а не из настроек.
        """
        data_path = directory / (name + PIECES_DATA_SUFFIX)
        plain_part = directory / (name + PARTIAL_SUFFIX)
        piece_map = _PieceMap.read(directory / (name + PIECES_MAP_SUFFIX), size) if data_path.is_file() else None
        pieces_received = sum(piece_map.received) if piece_map else 0
        plain_received = plain_part.stat().st_size if plain_part.is_file() else 0
        if pieces_received < plain_received <= size:
            os.replace(plain_part, data_path)
            piece_map = _PieceMap.with_prefix(size, piece_bytes, plain_received)
        else:
            plain_part.unlink(missing_ok=True)
        if piece_map is None:
            data_path.write_bytes(b"")
            piece_map = _PieceMap.empty(size, piece_bytes)
        os.truncate(data_path, size)  # непринятое — дыры, места на диске они не занимают
        pieced = cls(directory, name, piece_map)
        pieced.save()
        return pieced

    @property
    def size(self) -> int:
        return self._map.size

    @property
    def received_bytes(self) -> int:
        with self._lock:
            return sum(self._map.received)

    def pending(self) -> list[PendingPiece]:
        """Что осталось принять, по порядку места в файле. Часть, принятая наполовину, отдаётся только остатком."""
        with self._lock:
            return [
                PendingPiece(index, index * self._map.piece_bytes + count, self._map.length_of(index) - count)
                for index, count in enumerate(self._map.received)
                if count < self._map.length_of(index)
            ]

    @contextmanager
    def writer(self, piece: PendingPiece) -> Generator[ByteSink, None, None]:
        """Приёмник байтов одной части. Часть пишет ровно один поток; карта сохраняется при любом выходе."""
        descriptor = os.open(self.data_path, os.O_WRONLY)

        def write_chunk(chunk: bytes) -> None:
            with self._lock:
                already = self._map.received[piece.index]
            if already + len(chunk) > self._map.length_of(piece.index):
                raise PullError(f"{self.name}: телефон прислал больше байтов, чем просили")
            _write_fully(descriptor, chunk, piece.index * self._map.piece_bytes + already)
            with self._lock:  # только теперь байты обещаны картой
                self._map.received[piece.index] = already + len(chunk)

        try:
            yield write_chunk
        finally:
            os.close(descriptor)
            self.save()

    def save(self) -> None:
        """Карта на диск целиком или никак: запись рядом и замена, чтобы обрыв не оставил полкарты."""
        with self._lock:
            fresh = self._map_path.with_name(self.name + ".pieces-map-new" + PARTIAL_SUFFIX)
            fresh.write_text(self._map.to_json(), encoding="utf-8")
            os.replace(fresh, self._map_path)

    def forget_map(self) -> None:
        """Файл принят и занял своё место (или стёрт как негодный): карта больше не нужна."""
        self._map_path.unlink(missing_ok=True)


def _write_fully(descriptor: int, chunk: bytes, offset: int) -> None:
    """``pwrite`` вправе записать меньше, чем просили: дописываем остаток."""
    remaining = memoryview(chunk)
    while remaining:
        written = os.pwrite(descriptor, remaining, offset)
        remaining = remaining[written:]
        offset += written


def received_in_pieces(directory: Path, name: str, size: int) -> int:
    """Сколько байтов файла уже принято по частям (0 — по частям его не качали). Ничего не меняет."""
    if not (directory / (name + PIECES_DATA_SUFFIX)).is_file():
        return 0
    piece_map = _PieceMap.read(directory / (name + PIECES_MAP_SUFFIX), size)
    return sum(piece_map.received) if piece_map else 0


def collapse_to_prefix(directory: Path, name: str, size: int) -> None:
    """Превращает загрузку по частям в обычную недокачку ``<имя>.part``: для способов, которые умеют только подряд.

    Остаётся принятое начало файла до первой дыры; куски за дырой такой способ использовать не может. Если обычная
    недокачка уже есть и она длиннее, остаётся она.
    """
    data_path = directory / (name + PIECES_DATA_SUFFIX)
    map_path = directory / (name + PIECES_MAP_SUFFIX)
    plain_part = directory / (name + PARTIAL_SUFFIX)
    if data_path.is_file():
        piece_map = _PieceMap.read(map_path, size)
        prefix = piece_map.contiguous_prefix() if piece_map else 0
        plain_received = plain_part.stat().st_size if plain_part.is_file() else 0
        if prefix > plain_received:
            os.truncate(data_path, prefix)
            os.replace(data_path, plain_part)
        else:
            data_path.unlink()
    map_path.unlink(missing_ok=True)
