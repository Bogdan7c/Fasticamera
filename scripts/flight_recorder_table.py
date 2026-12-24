"""Команда ``table``: одна таблица «строка = кадр» и итоги по отрезку для журнала или папки прогона симулятора.

    table <журнал.jsonl | папка прогона> [--frames A..B | --seq A..B | --time ОТ..ДО] [--columns СПИСОК] [--limit N]
          [--csv ФАЙЛ] [--json ФАЙЛ]

Числа систем берутся из тех же разборов, что и у команд ``exposure``/``white``/``focus``/``denoise``/``stab``/``time``
(``frame_row``, ``white_row``, ``focus_row``, индексы шумодава и стабилизатора, ``build_frame_speeds``); описание колонок —
``flight_recorder_table_columns``. Здесь только сборка строк, судьба кадра, выбор отрезка и итоги.

Правила:
  * строки — кадры камеры вне предыстории и потерянные кадры без ``camera_frame``; порядок по метке сенсора;
  * нет значения — ``None`` (пусто), никогда не ноль; у итога названо число пропусков;
  * выключенный слой или отсутствие записей называется в примечаниях;
  * пустой отрезок и неизвестная колонка — ошибка, а не пустая таблица.
"""

from __future__ import annotations

import statistics
from collections.abc import Callable
from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_denoise import DenoiseIndex, frame_key, layer_enabled, sub
from flight_recorder_denoise_join import history_of
from flight_recorder_denoise_zones import derived_frame_values
from flight_recorder_exposure import ThreeAIndex
from flight_recorder_exposure_report import counts, frame_row
from flight_recorder_focus import focus_row
from flight_recorder_frame_fate import FateIndex, required_windows
from flight_recorder_log import int_field, str_field
from flight_recorder_lost import LostFrame, collect_lost_frames
from flight_recorder_speed import SpeedIndex
from flight_recorder_speed_frames import build_frame_speeds, percentile
from flight_recorder_stab import StabIndex
from flight_recorder_stab_report import OutputFrame, aggregate_rows
from flight_recorder_table_columns import ROW_GROUP, ColumnKind, ColumnSpec
from flight_recorder_table_source import MaterialRef, TableInput
from flight_recorder_timeline import Timeline
from flight_recorder_white import StateJoin, white_row

NANOSECONDS_PER_SECOND = 1e9
NANOSECONDS_PER_MILLISECOND = 1e6
MICROSECONDS_PER_SECOND = 1e6

FATE_WRITTEN = "записан"
FATE_SENT = "отдан кодеру"
FATE_LOST = "потерян"
FATE_DISCARDED = "выброшен"
FATE_SKIPPED = "пропущен"
FATE_NOT_WRITTEN = "не записан"
FATE_NO_STEP = "без шага"


class TableProblem(Exception):
    """Таблицу построить нельзя: пустой отрезок или выбор, которого этот вход не поддерживает (код выхода 1)."""


@dataclass(frozen=True)
class RangeSelection:
    """Отрезок: ровно один из трёх (или ни одного — весь журнал). Границы номеров включительные, времени — ``[от, до)``."""

    frames: tuple[int, int] | None = None
    seq: tuple[int, int] | None = None
    time_s: tuple[float, float] | None = None

    def describe(self) -> str:
        if self.frames is not None:
            return f"кадры материала {self.frames[0]}..{self.frames[1]}"
        if self.seq is not None:
            return f"кадры камеры seq {self.seq[0]}..{self.seq[1]}"
        if self.time_s is not None:
            return f"время {self.time_s[0]:g}..{self.time_s[1]:g} с от первого кадра"
        return "весь журнал"


@dataclass(frozen=True)
class FrameKey:
    """Какой кадр описывает строка. У потери без ``camera_frame`` записи камеры нет."""

    seq: int | None
    sensor_ns: int | None
    camera: dict | None
    lost: LostFrame | None
    material: MaterialRef | None


Provider = Callable[[FrameKey], dict]


class _Fates:
    """Судьба кадра: потери и выбросы, затем что случилось с ним после шага видео."""

    def __init__(self, source: TableInput, timeline: Timeline) -> None:
        journal = source.journal
        self.timeline = timeline
        self.index = FateIndex(journal)
        self.windows = required_windows(journal)
        self.video_sums = source.video_sums or {}
        self.has_file_packets = bool(timeline.video_packets)
        # Первая принятая живая подача: от неё считается метка, отданная кодеру.
        live = [submit for submit in timeline.queued_submits if submit.get("kind") == "live"]
        self.first_pts_ns = live[0]["pts_ns"] if live else None

    def live_submit(self, sensor_ns: int) -> dict | None:
        frame = self.timeline.frame(sensor_ns)
        if frame is None:
            return None
        queued = [s for s in frame.submits if s.get("outcome") == "queued" and s.get("kind") == "live"]
        return queued[0] if queued else None

    def of(self, key: FrameKey) -> tuple[str, str | None]:
        """``(судьба, причина)``."""
        if key.lost is not None:
            return FATE_LOST, "; ".join(dict.fromkeys(key.lost.reasons))
        fate = self.index.fate_of(key.seq, key.sensor_ns)
        if fate.discards:
            return FATE_DISCARDED, "; ".join(dict.fromkeys(f"{item.place}: {item.cause}" for item in fate.discards))
        if self.timeline.file_time_us_of_frame(key.sensor_ns) is not None:
            return FATE_WRITTEN, None
        submit = self.live_submit(key.sensor_ns)
        if submit is not None:
            if self.has_file_packets:
                return FATE_SENT, "пакета этого кадра в файле нет"
            return FATE_SENT, None  # почему не «записан», сказано один раз в примечаниях, а не в каждой строке
        if fate.skip_reasons:
            return FATE_SKIPPED, "; ".join(fate.skip_reasons)
        frame = self.timeline.frame(key.sensor_ns)
        if frame is not None and frame.video_steps:
            step = frame.video_steps[0]
            return FATE_NOT_WRITTEN, f"шаг видео без подачи кодеру: route={step.get('route')}, outcome={step.get('outcome')}"
        required = self.windows.is_known and self.index.last_step_seq is not None and key.seq <= self.index.last_step_seq and self.windows.contains(key.seq, key.sensor_ns)
        return FATE_NO_STEP, "кадр без судьбы: шаг был обязан быть" if required else "вне окна записи или хвост журнала"


def _milliseconds(value_ns: int | None) -> float | None:
    return None if value_ns is None else value_ns / NANOSECONDS_PER_MILLISECOND


def _row_values(fates: _Fates, origin_ns: int | None) -> Provider:
    def values(key: FrameKey) -> dict:
        fate, reason = fates.of(key)
        submit = None if key.sensor_ns is None else fates.live_submit(key.sensor_ns)
        file_us = None if key.sensor_ns is None else fates.timeline.file_time_us_of_frame(key.sensor_ns)
        material = key.material
        return {
            "seq": key.seq, "sensor_ns": key.sensor_ns,
            "frame": None if material is None else material.index, "lap": None if material is None else material.lap,
            "time_s": None if key.sensor_ns is None or origin_ns is None else (key.sensor_ns - origin_ns) / NANOSECONDS_PER_SECOND,
            "fate": fate, "fate_reason": reason,
            "file_pts_s": None if file_us is None else file_us / MICROSECONDS_PER_SECOND,
            "encoder_pts_s": None if submit is None or fates.first_pts_ns is None else (submit["pts_ns"] - fates.first_pts_ns) / NANOSECONDS_PER_SECOND,
            "picture_sum": None if submit is None else fates.video_sums.get(submit["pts_ns"]),
        }

    return values


def _camera_values(key: FrameKey) -> dict:
    camera = key.camera or {}
    return {
        "exposure_ms": _milliseconds(int_field(camera, "exposure_ns")), "iso": int_field(camera, "iso"),
        "frame_duration_ms": _milliseconds(int_field(camera, "frame_duration_ns")),
    }


def _three_a_providers(source: TableInput, timeline: Timeline) -> dict[str, Provider]:
    index = ThreeAIndex(source.journal)
    join = StateJoin(index.by_kind["white_state"])

    def of_camera(build: Callable[[dict], dict]) -> Provider:
        return lambda key: {} if key.camera is None else build(key.camera)

    return {
        "exposure": of_camera(lambda camera: frame_row(index, timeline, camera)),
        "white": of_camera(lambda camera: white_row(index, timeline, camera, join)),
        "focus": of_camera(lambda camera: focus_row(index, timeline, camera)),
    }


def _denoise_values(index: DenoiseIndex) -> Provider:
    def values(key: FrameKey) -> dict:
        if key.seq is None or key.sensor_ns is None:
            return {}
        frame = index.frames_by_key.get((key.seq, key.sensor_ns), {})
        align = index.aligns_by_key.get((key.seq, key.sensor_ns), {})
        readout = index.summary_of("denoise_readout", key.sensor_ns)
        return {
            "outcome": str_field(frame, "outcome"), "restart_reason": str_field(sub(frame, "restart"), "reason"),
            "frames_held": history_of(frame)[0] if frame else None,
            "align_status": str_field(align, "status"), "model": str_field(align, "model"),
            "inlier_tiles": int_field(align, "inlier_tiles"), "expected_error_px": align.get("expected_error_px"),
            "n_eff": derived_frame_values(readout[0]).get("mean_n_eff") if readout else None,
        }

    return values


def _stab_values(index: StabIndex) -> Provider:
    def values(key: FrameKey) -> dict:
        frames = index.frames_by_sensor_ns.get(key.sensor_ns, [])
        if not frames:
            return {}
        frame = max(frames, key=lambda record: record["t"])  # при двух экземплярах стабилизатора — последний
        output = OutputFrame(frame, index.inputs_by_key.get((frame["instance"], frame["frame_id"])), None, False)
        row = aggregate_rows(index, [output], with_raw_gyro=False)
        mean = lambda spread: None if spread is None else spread["mean"]  # у одного кадра среднее = его значение
        return {
            "outcome": str_field(frame, "outcome"),
            **{f"correction_{axis}_deg": mean(row["correction_deg"][axis]) for axis in ("x", "y", "z")},
            "camera_speed_deg_s": mean(row["camera_speed_deg_s"]), "auto_zoom": mean(row["auto_zoom"]),
            "crop_scale": mean(row["crop_scale"]), "edge_margin_px": row["edge_margin_px_min"],
            "clamped": "да" if frame.get("clamped") is True else "нет",
        }

    return values


def _zoom_values(index: DenoiseIndex) -> Provider:
    def values(key: FrameKey) -> dict:
        plan = index.zoom_plan_by_sensor_ns.get(key.sensor_ns, {})
        return {"zoom": plan.get("zoom"), "kind": str_field(plan, "kind")}

    return values


def _time_values(source: TableInput, timeline: Timeline, thresholds: Thresholds) -> Provider:
    speeds = {row.sensor_ns: row for row in build_frame_speeds(SpeedIndex(source.journal, timeline, thresholds))}

    def values(key: FrameKey) -> dict:
        row = speeds.get(key.sensor_ns)
        return {} if row is None else {name: _milliseconds(value) for name, value in row.metrics.items()}

    return values


def _frame_keys(source: TableInput, timeline: Timeline, notes: list[str]) -> list[FrameKey]:
    """Строки: кадры камеры вне предыстории и потерянные кадры без ``camera_frame``."""
    journal = source.journal
    material = source.material or {}
    lost = {entry.sensor_ns: entry for entry in collect_lost_frames(journal, timeline) if not entry.is_camera_gap and entry.sensor_ns is not None}
    keys: dict[int, FrameKey] = {}
    prehistory = 0
    for record in journal.records:
        if record.get("k") != "camera_frame":
            continue
        key = frame_key(record)
        if key is None:
            continue
        if journal.is_prehistory(record):
            prehistory += 1
            continue
        seq, sensor_ns = key
        keys.setdefault(sensor_ns, FrameKey(seq, sensor_ns, record, lost.get(sensor_ns), material.get(sensor_ns)))
    camera_sensors = {int_field(r, "sensor_ns") for r in journal.records if r.get("k") == "camera_frame"}
    for sensor_ns, entry in lost.items():
        if sensor_ns not in camera_sensors and not journal.is_prehistory({"t": entry.t}):
            keys[sensor_ns] = FrameKey(entry.seq, sensor_ns, None, entry, material.get(sensor_ns))
    if prehistory:
        notes.append(f"кадров предыстории (до начала записи): {prehistory}, в таблицу не входят")
    camera_gaps = sum(entry.lost_frames or 1 for entry in collect_lost_frames(journal, timeline) if entry.is_camera_gap)
    if camera_gaps:
        notes.append(f"камера потеряла кадров без ключей: {camera_gaps}; строк для них нет")
    return [keys[sensor_ns] for sensor_ns in sorted(keys)]


def _select(keys: list[FrameKey], selection: RangeSelection, source: TableInput, origin_ns: int | None) -> list[FrameKey]:
    if selection.frames is not None:
        if not source.material:
            raise TableProblem("--frames: номера кадров материала есть только у папки прогона симулятора с replay.jsonl (для журнала — --seq или --time)")
        low, high = selection.frames
        return [key for key in keys if key.material is not None and low <= key.material.index <= high]
    if selection.seq is not None:
        low, high = selection.seq
        return [key for key in keys if key.seq is not None and low <= key.seq <= high]
    if selection.time_s is not None:
        start, end = selection.time_s
        return [key for key in keys if origin_ns is not None and start <= (key.sensor_ns - origin_ns) / NANOSECONDS_PER_SECOND < end]
    return keys


def column_totals(column: ColumnSpec, values: list) -> dict | None:
    """Итог колонки по отрезку; у опознавательных колонок итога нет."""
    if column.kind is ColumnKind.KEY:
        return None
    known = [value for value in values if value is not None]
    missing = len(values) - len(known)
    if column.kind is ColumnKind.CATEGORY:
        return {"count": len(known), "missing": missing, "values": counts([str(value) for value in known])}
    if not known:
        return {"count": 0, "missing": missing}
    return {
        "count": len(known), "missing": missing, "mean": statistics.fmean(known), "median": statistics.median(known),
        "p95": percentile(known, 0.95), "min": min(known), "max": max(known),
    }


def _empty_column_notes(source: TableInput, columns: list[ColumnSpec], rows: list[dict]) -> list[str]:
    """Почему колонки пусты целиком: слой выключен или нужной записи в отрезке нет."""
    journal = source.journal
    layer_off: dict[str, list[str]] = {}
    no_records: dict[str, list[str]] = {}
    for column in columns:
        if column.layer is not None and not layer_enabled(journal, column.layer):
            layer_off.setdefault(column.layer, []).append(column.name)
        elif all(row[column.name] is None for row in rows) and column.name != "fate_reason":
            no_records.setdefault(column.record, []).append(column.name)
    notes = [f"колонки {', '.join(names)} пусты: слой {layer} выключен" for layer, names in layer_off.items()]
    notes.extend(f"колонки {', '.join(names)} пусты: в отрезке нет значений из {record}" for record, names in no_records.items())
    return notes


def build_table(source: TableInput, thresholds: Thresholds, selection: RangeSelection, columns: list[ColumnSpec]) -> dict:
    """Отчёт словарём: колонки, строки (все, без обрезки), итоги по отрезку, примечания."""
    journal = source.journal
    timeline = Timeline(journal, thresholds)
    notes = list(source.notes)
    keys = _frame_keys(source, timeline, notes)
    if not keys:
        raise TableProblem("в журнале нет ни одного кадра камеры (вне предыстории)")
    origin_ns = keys[0].sensor_ns
    chosen = _select(keys, selection, source, origin_ns)
    if not chosen:
        raise TableProblem(f"в отрезке ({selection.describe()}) нет кадров")
    fates = _Fates(source, timeline)
    denoise_index = DenoiseIndex(journal)
    providers: dict[str, Provider] = {
        ROW_GROUP: _row_values(fates, origin_ns), "camera": _camera_values, **_three_a_providers(source, timeline),
        "denoise": _denoise_values(denoise_index), "zoom": _zoom_values(denoise_index),
        "stab": _stab_values(StabIndex(journal)), "time": _time_values(source, timeline, thresholds),
    }
    used = {column.group for column in columns}
    rows = []
    for key in chosen:
        values = {group: providers[group](key) for group in used}
        rows.append({column.name: values[column.group].get(column.key) for column in columns})
    totals = {
        column.name: found for column in columns
        if (found := column_totals(column, [row[column.name] for row in rows])) is not None
    }
    notes.extend(_empty_column_notes(source, columns, rows))
    if not fates.has_file_packets and fates.first_pts_ns is not None:
        notes.append("в журнале нет пакетов файла (muxer_packet): судьба «отдан кодеру» значит, что кадр ушёл в кодер, а попал ли в файл — журнал не говорит")
    return {
        "input": str(source.run_directory or journal.path), "selection": selection.describe(), "frames": len(rows),
        "columns": [{"name": c.name, "unit": c.unit, "meaning": c.meaning, "record": c.record, "kind": c.kind.value} for c in columns],
        "rows": rows, "totals": totals, "notes": notes, "warnings": list(journal.warnings),
    }
