"""Команда ``stab``: «движение камеры и поправка» на отрезке записи — по секундам файла (умолчание) или по кадрам.

Строка отчёта (секунда или кадр) — одни и те же числа, у кадра по одному значению:

    скорость камеры  — измеренный по гироскопу поворот между кадрами (``push.step_rotation`` / ``step_dt_ns``), °/с;
    сглаженная скорость — ``stab_frame.angular_speed_rad_s``, °/с;
    поправка         — ``stab_frame.correction`` по осям камеры x (вправо) / y (вниз) / z (в сцену), градусы;
    автозум, масштаб кропа, упор (``clamped``), наименьший запас до края ``edge_margin_px``;
    смещения ограничителя (``limiter``), окно look-ahead, горизонт, гироскоп (частота, наибольший промежуток).

Отрезок выбирается так же, как у ``time``: ``--from/--to`` — секунды ВИДЕОФАЙЛА (кадр попадает, если явная запись пакета
журнала ставит его в этот отрезок), ``--seq-from/--seq-to`` — номера кадров камеры, иначе вся запись без предыстории.
Время файла и кадр связаны записями ``encoder_submit``/``muxer_packet`` (E2), не арифметикой. В JSON углы — градусы
(``*_deg``, ``*_deg_s``), время — нс (``*_ns``) или мс (``*_ms``), пиксели — ``*_px``.
"""

from __future__ import annotations

import statistics
from dataclasses import dataclass

from flight_recorder_log import Journal, int_field
from flight_recorder_stab import (
    LAYER_OFF_NOTE,
    NANOSECONDS_PER_SECOND,
    StabIndex,
    child,
    number_field,
    number_list,
    to_degrees,
    vector_length,
)
from flight_recorder_time import MICROSECONDS_PER_SECOND, TimeSelection
from flight_recorder_timeline import Timeline

PER_SECOND = "second"
PER_FRAME = "frame"
AXES = ("x", "y", "z")
LIMITER_AXES = ("swing_x", "swing_y", "roll")


@dataclass
class OutputFrame:
    """Выходной кадр стабилизатора, его входная запись (если нашлась) и время кадра в видеофайле."""

    frame: dict
    input: dict | None
    file_time_us: int | None
    prehistory: bool

    @property
    def seq(self) -> int:
        return self.frame["seq"]

    @property
    def sensor_ns(self) -> int:
        return self.frame["sensor_ns"]


def output_frames(index: StabIndex, timeline: Timeline) -> list[OutputFrame]:
    """Все выходные кадры слоя по порядку времени сенсора, с входом по ключу ``(instance, frame_id)``."""
    rows = [
        OutputFrame(
            frame=frame,
            input=index.inputs_by_key.get((frame["instance"], frame["frame_id"])),
            file_time_us=timeline.file_time_us_of_frame(frame["sensor_ns"]),
            prehistory=index.journal.is_prehistory(frame),
        )
        for frame in index.frames
    ]
    return sorted(rows, key=lambda row: (row.sensor_ns, row.frame["t"]))


def in_selection(row: OutputFrame, selection: TimeSelection) -> bool:
    """Тот же выбор, что у ``time``: предыстория не входит; по файлу — только кадры со связью с пакетом файла."""
    if row.prehistory:
        return False
    if selection.file_from_s is not None or selection.file_to_s is not None:
        if row.file_time_us is None:
            return False
        low = -float("inf") if selection.file_from_s is None else selection.file_from_s * MICROSECONDS_PER_SECOND
        high = float("inf") if selection.file_to_s is None else selection.file_to_s * MICROSECONDS_PER_SECOND
        return low <= row.file_time_us <= high
    if selection.seq_from is not None or selection.seq_to is not None:
        return (selection.seq_from is None or row.seq >= selection.seq_from) and (selection.seq_to is None or row.seq <= selection.seq_to)
    return True


def select_output_frames(index: StabIndex, timeline: Timeline, selection: TimeSelection) -> list[OutputFrame]:
    return [row for row in output_frames(index, timeline) if in_selection(row, selection)]


# ---- числа одного кадра ----


def camera_speed_rad_s(step_input: dict | None) -> float | None:
    """Скорость камеры по измеренному повороту: длина ``push.step_rotation`` / ``step_dt_ns``. Первый кадр (dt=0) — ``None``."""
    if step_input is None:
        return None
    push = child(step_input, "push")
    rotation = number_list(push, "step_rotation", 3)
    step_dt_ns = int_field(push, "step_dt_ns")
    if rotation is None or step_dt_ns is None or step_dt_ns <= 0:
        return None
    return vector_length(rotation) / (step_dt_ns / NANOSECONDS_PER_SECOND)


def _spread(values: list[float | None], *, absolute: bool = False) -> dict | None:
    """Число, среднее, наименьшее и наибольшее по известным значениям (``None`` пропущены); пусто — ``None``."""
    known = [abs(value) if absolute else value for value in values if value is not None]
    if not known:
        return None
    return {"count": len(known), "mean": statistics.fmean(known), "min": min(known), "max": max(known)}


def _degrees_spread(values: list[float | None], *, absolute: bool = False) -> dict | None:
    return _spread([to_degrees(value) for value in values], absolute=absolute)


def _axis_values(rows: list[OutputFrame], name: str, axis_count: int) -> list[list[float | None]]:
    """Значения ``name`` по каждой оси: список по осям, в каждом — по кадрам (``None`` — нечисло в записи)."""
    vectors = [number_list(row.frame, name, axis_count) for row in rows]
    return [[None if vector is None else vector[axis] for vector in vectors] for axis in range(axis_count)]


def _gyro_of_frames(index: StabIndex, rows: list[OutputFrame]) -> dict | None:
    """Частота и наибольший промежуток СЫРЫХ отсчётов за время кадров строки (нужно ≥ 2 отсчётов)."""
    points = index.points_between(rows[0].sensor_ns, rows[-1].sensor_ns)
    if len(points) < 2 or points[-1].ts == points[0].ts:
        return None
    spacings = [after.ts - before.ts for before, after in zip(points, points[1:])]
    return {
        "samples": len(points),
        "rate_hz": (len(points) - 1) / ((points[-1].ts - points[0].ts) / NANOSECONDS_PER_SECOND),
        "max_gap_ms": max(spacings) / 1e6,
    }


def _push_of_frames(rows: list[OutputFrame]) -> dict:
    """Что ``push`` каждого кадра видел в гироскопе: покрытие, отсчётов в окне, наибольший промежуток."""
    # Кадры, не поданные стабилизатору (`no_geometry`, `bad_timing`), отчёта о подаче не имеют: гироскоп они не смотрели.
    pushes = [child(row.input, "push") for row in rows if row.input is not None and isinstance(row.input.get("push"), dict)]
    spacings = [int_field(push, "max_spacing_ns") for push in pushes]
    samples = [int_field(push, "samples") for push in pushes]
    coverage: dict[str, int] = {}
    for push in pushes:
        name = str(push.get("coverage"))
        coverage[name] = coverage.get(name, 0) + 1
    known_spacings = [value for value in spacings if value is not None]
    known_samples = [value for value in samples if value is not None]
    return {
        "inputs": len(pushes),
        "coverage": dict(sorted(coverage.items())),
        "samples_min": min(known_samples) if known_samples else None,
        "max_spacing_ms": max(known_spacings) / 1e6 if known_spacings else None,
    }


def aggregate_rows(index: StabIndex, rows: list[OutputFrame], *, with_raw_gyro: bool) -> dict:
    """Числа строки отчёта по выходным кадрам ``rows`` (не пусто). У одного кадра mean = min = max = значение кадра."""
    frames = [row.frame for row in rows]
    outcomes: dict[str, int] = {}
    for frame in frames:
        outcomes[str(frame.get("outcome"))] = outcomes.get(str(frame.get("outcome")), 0) + 1
    correction = _axis_values(rows, "correction", 3)
    limiter = _axis_values(rows, "limiter", 3)
    look_ahead = [child(frame, "look_ahead") for frame in frames]
    horizon = [child(frame, "horizon") for frame in frames]
    clamped = sum(1 for frame in frames if frame.get("clamped") is True)
    numeric_names = ("auto_zoom", "crop_scale", "edge_margin_px", "angular_speed_rad_s", "grid_shift_max_px")
    non_finite = sum(1 for frame in frames if any(number_field(frame, name) is None for name in numeric_names) or number_list(frame, "correction", 3) is None)
    first, last = rows[0], rows[-1]
    return {
        "frames": len(rows),
        "seq_first": first.seq,
        "seq_last": last.seq,
        "file_from_s": None if first.file_time_us is None else first.file_time_us / MICROSECONDS_PER_SECOND,
        "outcomes": dict(sorted(outcomes.items())),
        "camera_speed_deg_s": _degrees_spread([camera_speed_rad_s(row.input) for row in rows]),
        "smoothed_speed_deg_s": _degrees_spread([number_field(frame, "angular_speed_rad_s") for frame in frames]),
        "correction_deg": {axis: _degrees_spread(correction[number], absolute=True) for number, axis in enumerate(AXES)},
        "auto_zoom": _spread([number_field(frame, "auto_zoom") for frame in frames]),
        "crop_scale": _spread([number_field(frame, "crop_scale") for frame in frames]),
        "clamped_frames": clamped,
        "clamped_share": clamped / len(rows),
        "grid_boundary_frames": sum(1 for frame in frames if frame.get("grid_boundary_flag") is True),  # не равно clamped: см. StabFrameRecord
        "fallback_grid_frames": sum(1 for frame in frames if frame.get("grid_source") == "fallback_identity"),
        "edge_margin_px_min": min((v for v in (number_field(frame, "edge_margin_px") for frame in frames) if v is not None), default=None),
        "grid_shift_max_px": max((v for v in (number_field(frame, "grid_shift_max_px") for frame in frames) if v is not None), default=None),
        "limiter_deg": {
            name: {
                "max_abs": (_degrees_spread(limiter[number], absolute=True) or {}).get("max"),
                "last": to_degrees(limiter[number][-1]),
            }
            for number, name in enumerate(LIMITER_AXES)
        },
        "look_ahead": {
            "future_frames_min": min((v for v in (int_field(item, "future_frames") for item in look_ahead) if v is not None), default=None),
            "future_span_ms_min": min((v / 1e6 for v in (int_field(item, "future_span_ns") for item in look_ahead) if v is not None), default=None),
            "narrowing_min": min((v for v in (number_field(item, "narrowing") for item in look_ahead) if v is not None), default=None),
        },
        "horizon": {
            "camera_roll_deg_max_abs": (_degrees_spread([number_field(item, "camera_roll_rad") for item in horizon], absolute=True) or {}).get("max"),
            "applied_roll_deg_max_abs": (_degrees_spread([number_field(item, "applied_roll_rad") for item in horizon], absolute=True) or {}).get("max"),
            "file_tilt_deg_max_abs": (_degrees_spread([number_field(item, "file_tilt_rad") for item in horizon], absolute=True) or {}).get("max"),
            "at_limit_frames": sum(1 for item in horizon if item.get("at_limit") is True),
        },
        "push": _push_of_frames(rows),
        "gyro": _gyro_of_frames(index, rows) if with_raw_gyro and len(rows) > 1 else None,
        "non_finite_frames": non_finite,
    }


def _by_second(rows: list[OutputFrame]) -> list[tuple[str, list[OutputFrame]]]:
    """Группы по секундам видеофайла; кадры без связи с файлом — отдельной группой в конце."""
    groups: dict[int | None, list[OutputFrame]] = {}
    for row in rows:
        second = None if row.file_time_us is None else row.file_time_us // MICROSECONDS_PER_SECOND
        groups.setdefault(second, []).append(row)
    ordered = sorted((key for key in groups if key is not None))
    labelled = [(f"файл {key} с", groups[key]) for key in ordered]
    if None in groups:
        labelled.append(("без времени файла", groups[None]))
    return labelled


def _config_summary(index: StabIndex, instance: int) -> dict:
    configs = index.configs_of(instance)
    last = configs[-1] if configs else {}
    return {
        "instance": instance,
        "reasons": [config.get("reason") for config in configs],
        "mode": last.get("mode"),
        "algorithm_version": last.get("algorithm_version"),
        "look_ahead_frames": last.get("look_ahead_frames"),
        "latency_budget_ms": None if int_field(last, "latency_budget_ns") is None else last["latency_budget_ns"] / 1e6,
        "spec": last.get("spec"),
    }


def build_stab_report(journal: Journal, timeline: Timeline, selection: TimeSelection, per: str) -> dict:
    """Отчёт ``stab`` словарём (из него делается и текст, и ``--json``)."""
    index = StabIndex(journal)
    notes: list[str] = []
    warnings = list(journal.warnings)
    problems: list[str] = []
    report: dict = {
        "file": str(journal.path), "layer_enabled": index.layer_enabled, "selection": selection.describe(), "per": per,
        "frames": 0, "notes": notes, "warnings": warnings, "problems": problems, "configs": [], "total": None, "rows": [],
        "modes": [], "lane_records_lost": index.lane_records_lost,
    }
    if not index.layer_enabled:
        problems.append(LAYER_OFF_NOTE)
        return report
    if index.unreadable_records:
        warnings.append(f"записей слоя без ключей или с битыми массивами: {index.unreadable_records}, пропущены")
    if index.lane_records_lost:
        warnings.append(f"полоса stabilization потеряла {index.lane_records_lost} записей: числа ниже могут быть неполными")
    rows = select_output_frames(index, timeline, selection)
    report["frames"] = len(rows)
    instances = sorted({row.frame["instance"] for row in rows})
    report["configs"] = [_config_summary(index, instance) for instance in instances]
    report["modes"] = sorted({str(row.frame.get("mode")) for row in rows})
    if not rows:
        problems.append(f"в отрезке ({selection.describe()}) нет выходных кадров стабилизатора")
        return report
    unlinked = sum(1 for row in rows if row.file_time_us is None)
    if unlinked and per == PER_SECOND:
        notes.append(f"кадров без связи с пакетом файла: {unlinked} — они собраны в группу «без времени файла»")
    report["total"] = aggregate_rows(index, rows, with_raw_gyro=True)
    if per == PER_FRAME:
        report["rows"] = [{"label": f"seq {row.seq}", "file_time_us": row.file_time_us, **aggregate_rows(index, [row], with_raw_gyro=False)} for row in rows]
    else:
        report["rows"] = [{"label": label, **aggregate_rows(index, group, with_raw_gyro=True)} for label, group in _by_second(rows)]
    return report
