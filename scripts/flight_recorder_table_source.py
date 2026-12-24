"""Вход команды ``table``: журнал ``*.jsonl`` или папка прогона симулятора.

Папка прогона — это не только журнал приложения (``run.journal.jsonl``), но и то, что знает только симулятор:

    ``replay.jsonl``      какой кадр материала (записанной сцены) подан и когда: связь «номер кадра материала ↔ кадр
                          журнала» по метке ``pc_ns`` = ``sensor_ns`` кадра камеры. Номер — ``index`` основного потока, тот же,
                          что в ``play --frames``;
    ``video-sums.jsonl``  контрольные суммы картинок, отданных кодеру, по метке ``pts_ns``;
    ``summary.json``      чем кончился прогон (например, что не остановилось).

Порядок записей журнала — по сквозному номеру ``n`` (схема 3), а не по строкам файла. Отсутствие любого из дополнительных
файлов не ошибка: колонки останутся пустыми, а причина называется в примечаниях. Модуль только читает.
"""

from __future__ import annotations

import json
from dataclasses import dataclass, field
from pathlib import Path

from flight_recorder_log import Journal, JournalUnreadable, int_field, str_field, read_journal

RUN_JOURNAL = "run.journal.jsonl"
REPLAY_JOURNAL = "replay.jsonl"
VIDEO_SUMS = "video-sums.jsonl"
RUN_SUMMARY = "summary.json"
PRIMARY_ROLE = "primary"
DELIVERED_OUTCOME = "delivered"


@dataclass(frozen=True)
class MaterialRef:
    """Какой кадр записанного материала стоит за кадром журнала."""

    index: int
    lap: int | None
    scene: str | None
    scene_stream: str | None


@dataclass
class TableInput:
    """Прочитанный вход: журнал и (у папки прогона) сведения симулятора. ``None`` — такого источника нет."""

    journal: Journal
    run_directory: Path | None = None
    material: dict[int, MaterialRef] | None = None  # sensor_ns кадра журнала -> кадр материала
    video_sums: dict[int, int] | None = None  # pts_ns -> сумма картинки, отданной кодеру
    notes: list[str] = field(default_factory=list)


def read_table_input(path: Path) -> TableInput:
    """Читает журнал (файл) или папку прогона (каталог с ``run.journal.jsonl``)."""
    path = path.expanduser()
    if not path.is_dir():
        source = TableInput(journal=read_journal(path))
        source.notes.append("номер кадра материала известен только из папки прогона симулятора (replay.jsonl): колонка frame пуста")
        _order_by_ordinal(source.journal)
        return source
    journal_path = path / RUN_JOURNAL
    if not journal_path.is_file():
        raise JournalUnreadable(f"в папке {path} нет {RUN_JOURNAL}: это не папка прогона симулятора")
    source = TableInput(journal=read_journal(journal_path), run_directory=path)
    _order_by_ordinal(source.journal)
    _read_replay(source, path / REPLAY_JOURNAL)
    _read_video_sums(source, path / VIDEO_SUMS)
    _read_run_summary(source, path / RUN_SUMMARY)
    return source


def _order_by_ordinal(journal: Journal) -> None:
    """Записи по сквозному номеру ``n``; старые схемы без номера (или запись без него) — порядок файла."""
    if journal.has_ordinals_and_inputs and all(int_field(record, "n") is not None for record in journal.records):
        journal.records.sort(key=lambda record: record["n"])


def _json_lines(source: TableInput, path: Path) -> list[dict] | None:
    """Объекты файла JSON Lines; файла нет — ``None`` (с примечанием), нечитаемые строки считаются, а не прячутся."""
    if not path.is_file():
        source.notes.append(f"в папке прогона нет {path.name}")
        return None
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError as error:
        raise JournalUnreadable(f"{path} не читается: {error}") from error
    objects: list[dict] = []
    broken = 0
    for line in text.split("\n"):
        if not line.strip():
            continue
        try:
            parsed = json.loads(line)
        except json.JSONDecodeError:
            broken += 1
            continue
        if isinstance(parsed, dict):
            objects.append(parsed)
        else:
            broken += 1
    if broken:
        source.notes.append(f"{path.name}: нечитаемых строк {broken}, пропущены")
    return objects


def _read_replay(source: TableInput, path: Path) -> None:
    records = _json_lines(source, path)
    if records is None:
        source.notes.append("колонка frame (номер кадра материала) пуста: без replay.jsonl связи нет")
        return
    material: dict[int, MaterialRef] = {}
    undelivered = 0
    for record in records:
        if record.get("kind") != "frame" or record.get("role") != PRIMARY_ROLE:
            continue
        if record.get("outcome") != DELIVERED_OUTCOME:
            undelivered += 1
            continue
        sensor_ns, index = int_field(record, "pc_ns"), int_field(record, "index")
        if sensor_ns is not None and index is not None:
            material[sensor_ns] = MaterialRef(index, int_field(record, "lap"), str_field(record, "scene"), str_field(record, "scene_stream"))
    source.material = material
    repeated = len(material) - len({(ref.scene, ref.scene_stream, ref.lap, ref.index) for ref in material.values()})
    if repeated:
        source.notes.append(f"повторных подач одного кадра материала: {repeated} (например стоп-кадр до начала прогона): строк с одним frame несколько")
    if undelivered:
        source.notes.append(f"кадров материала, поданных не полностью (outcome не delivered): {undelivered}; в таблице их нет")
    lists = {(ref.scene, ref.scene_stream, ref.lap) for ref in material.values()}
    if len(lists) > 1:
        source.notes.append(f"номера кадров материала повторяются: в прогоне {len(lists)} списков (сцена, поток, круг); --frames берёт номер из всех")


def _read_video_sums(source: TableInput, path: Path) -> None:
    records = _json_lines(source, path)
    if records is None:
        return
    source.video_sums = {
        pts: total
        for record in records
        if (pts := int_field(record, "pts_ns")) is not None and (total := int_field(record, "sum")) is not None
    }


def _read_run_summary(source: TableInput, path: Path) -> None:
    if not path.is_file():
        source.notes.append(f"в папке прогона нет {path.name}: прогон мог не закончиться штатно")
        return
    try:
        summary = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as error:
        source.notes.append(f"{path.name} не читается ({error}): итоги прогона неизвестны")
        return
    problems = summary.get("stop_problems") if isinstance(summary, dict) else None
    if problems:
        source.notes.append(f"прогон кончился с проблемами остановки: {problems}")
