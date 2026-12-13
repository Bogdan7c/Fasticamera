"""Команда ``exposure``: экспозиция на отрезке записи — что измерено, что решено, что запрошено и что применила камера.

    exposure <журнал> [--from СЕК --to СЕК | --seq-from N --seq-to N] [--per second|frame] [--json]

Отрезок выбирается так же, как у ``stab``/``denoise``: ``--from/--to`` — секунды ВИДЕОФАЙЛА, ``--seq-from/--seq-to`` — номера
кадров камеры, иначе вся запись без предыстории. Единица экспозиции везде — ``log2(выдержка в секундах × ISO)`` («с·ISO»), в ней
же цель и замер автоматики, поэтому «применённое + подтяжка − цель» читается сразу в EV.

Что в отчёте:

  * ряд по секундам файла (умолчание) или по кадрам: применённое камерой (выдержка, ISO, произведение), остаточная подтяжка ISP
    ТОГО ЖЕ кадра, эффективная экспозиция (произведение + подтяжка), цель автоматики, замер (яркость КАДРА в области замера и потребность сцены), сходимость, власть
    (авто/полуавто/ручная), пауза, блокировка, точка замера, EV, расписание статистики (вердикт кадра и период), номер запроса;
  * цепочка «замер → предложение → ворота → запрос (номер) → первый кадр с номером»: у каждого запроса — задержка в кадрах
    (определение — в ``flight_recorder_exposure_chain``), распределение задержек, запросы, которых ни один кадр не нёс;
  * кадры, где применённое разошлось с запрошенным (допуски — пороги ``exposure_mismatch_*``);
  * метки экспозиции: эхо (из цели / явное) и потерянные, происхождение результатов;
  * действия человека на отрезке (тап, сброс точки, EV, ручные ISO и выдержка, мерцание, частота замера).

Слой выключен — отчёт честно говорит об этом и строит ряд по кадрам камеры (выдержка, ISO) и действиям основы.
"""

from __future__ import annotations

import statistics
from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_denoise import frame_key, number_of, sub
from flight_recorder_exposure import (
    EXPOSURE_ACTIONS,
    EXPOSURE_LAYER_NAME,
    LAYER_OFF_NOTES,
    NANOSECONDS_PER_MILLISECOND,
    ThreeAIndex,
    tag,
)
from flight_recorder_exposure_chain import RequestChain, build_chains, find_mismatches, latency_summary
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_stab_report import in_selection
from flight_recorder_time import MICROSECONDS_PER_SECOND, TimeSelection
from flight_recorder_timeline import Timeline

PER_SECOND = "second"
PER_FRAME = "frame"


@dataclass(frozen=True)
class SelectableFrame:
    """То, что нужно выбору отрезка (``flight_recorder_stab_report.in_selection``): кадр, время в файле, предыстория."""

    seq: int
    sensor_ns: int
    file_time_us: int | None
    prehistory: bool


def counts(values: list[str | None]) -> dict[str, int]:
    """Сколько раз встретилось каждое значение; ``None`` — «?»; по убыванию числа."""
    result: dict[str, int] = {}
    for value in values:
        name = "?" if value is None else str(value)
        result[name] = result.get(name, 0) + 1
    return dict(sorted(result.items(), key=lambda item: (-item[1], item[0])))


def seconds_of(file_time_us: int | None) -> float | None:
    return None if file_time_us is None else file_time_us / MICROSECONDS_PER_SECOND


def selected_frames(index: ThreeAIndex, timeline: Timeline, selection: TimeSelection) -> list[dict]:
    """Кадры камеры отрезка (``camera_frame``) по возрастанию времени сенсора; предыстория не входит."""
    return [
        record for record in index.camera_frames
        if in_selection(  # type: ignore[arg-type]  # в выборе нужны только seq, file_time_us, prehistory
            SelectableFrame(record["seq"], record["sensor_ns"], timeline.file_time_us_of_frame(record["sensor_ns"]), index.journal.is_prehistory(record)),
            selection,
        )
    ]


def _area_text(area: dict) -> str | None:
    if not area:
        return None
    if area.get("kind") == "point":
        return f"point#{area.get('request')}"
    return str_field(area, "kind")


def frame_row(index: ThreeAIndex, timeline: Timeline, camera: dict) -> dict:
    """Все числа экспозиции одного кадра (``--per frame`` печатает их как есть, секунды агрегируют)."""
    key = frame_key(camera)
    applied = index.applied(key)
    ae = index.ae_frames_by_key.get(key, {})
    echo = index.exposure_frames_by_key.get(key, {})
    metering = index.meterings_by_key.get(key, {})
    measurement = sub(metering, "measurement")
    gain = number_of(ae, "display_gain_ev")
    applied_log2 = None if applied is None else applied.log2_s_iso
    effective = None if applied_log2 is None else applied_log2 + (gain or 0.0)
    target = number_of(ae, "target_log2_s_iso")
    stats = sub(ae, "stats")
    return {
        "seq": camera["seq"], "sensor_ns": camera["sensor_ns"], "file_time_s": seconds_of(timeline.file_time_us_of_frame(camera["sensor_ns"])),
        "frame_number": None if applied is None else applied.frame_number,
        "exposure_ns": None if applied is None else applied.exposure_ns, "iso": None if applied is None else applied.iso,
        "applied_log2_s_iso": applied_log2, "display_gain_ev": gain, "effective_log2_s_iso": effective,
        "target_log2_s_iso": target, "effective_minus_target_ev": None if effective is None or target is None else effective - target,
        "convergence": str_field(ae, "convergence"), "quality": str_field(ae, "quality"), "authority": str_field(ae, "authority"),
        "tracking": str_field(ae, "tracking"), "lock": str_field(ae, "lock"), "area": _area_text(sub(ae, "area")), "bias_ev": number_of(ae, "bias_ev"),
        "stats_verdict": str_field(stats, "verdict"), "stats_reason": str_field(stats, "reason"), "stats_period": int_field(stats, "period"),
        "proposal_published": "proposal" in ae, "directive_generation": int_field(ae, "directive_generation"),
        "metering_verdict": str_field(metering, "verdict"), "frame_luminance_log2": number_of(measurement, "scene_log2_luminance"),
        "required_log2_s_iso": number_of(measurement, "required_log2_s_iso"),
        "ticket": int_field(echo, "ticket"), "origin": str_field(echo, "origin"), "stamp": tag(echo, "stamp", "state") if echo else None,
        "ae_state": str_field(echo, "ae_state"), "scene_flicker": str_field(echo, "scene_flicker"),
    }


def _second_rows(rows: list[dict]) -> list[dict]:
    """Строки ``--per second``: группа кадров секунды файла; кадры без связи с файлом — отдельной группой в конце."""
    groups: dict[int | None, list[dict]] = {}
    for row in rows:
        second = None if row["file_time_s"] is None else int(row["file_time_s"])
        groups.setdefault(second, []).append(row)
    result = []
    for second in sorted(key for key in groups if key is not None) + ([None] if None in groups else []):
        members = groups[second]
        applied = [row["applied_log2_s_iso"] for row in members if row["applied_log2_s_iso"] is not None]
        effective = [row["effective_log2_s_iso"] for row in members if row["effective_log2_s_iso"] is not None]
        # ``scene_log2_luminance`` журнала — log2 средней яркости КАДРА в области замера (зависит от экспозиции кадра), а не яркость сцены;
        # потребность сцены, не зависящая от экспозиции кадра, — ``required_log2_s_iso``.
        luminances = [row["frame_luminance_log2"] for row in members if row["frame_luminance_log2"] is not None]
        needs = [row["required_log2_s_iso"] for row in members if row["required_log2_s_iso"] is not None]
        gaps = [abs(row["effective_minus_target_ev"]) for row in members if row["effective_minus_target_ev"] is not None]
        targets = [row["target_log2_s_iso"] for row in members if row["target_log2_s_iso"] is not None]
        tickets = {row["ticket"] for row in members if row["ticket"] is not None}
        iso = [row["iso"] for row in members if row["iso"] is not None]
        shutters = [row["exposure_ns"] for row in members if row["exposure_ns"] is not None]
        result.append(
            {
                "label": "без времени файла" if second is None else f"файл {second} с", "second": second, "frames": len(members),
                "tickets": len(tickets), "shutter_ms_median": statistics.median(shutters) / NANOSECONDS_PER_MILLISECOND if shutters else None,
                "iso_median": statistics.median(iso) if iso else None,
                "applied_ev_min": min(applied, default=None), "applied_ev_max": max(applied, default=None),
                "effective_ev_min": min(effective, default=None), "effective_ev_max": max(effective, default=None),
                "target_last": targets[-1] if targets else None, "gap_to_target_max_ev": max(gaps, default=None),
                "frame_luminance_log2_median": statistics.median(luminances) if luminances else None,
                "required_log2_s_iso_median": statistics.median(needs) if needs else None, "metering_records": len(luminances),
                "convergence": counts([row["convergence"] for row in members if row["convergence"] is not None]),
                "authority": counts([row["authority"] for row in members if row["authority"] is not None]),
                "locked_frames": sum(1 for row in members if row["lock"] == "locked"),
                "paused_frames": sum(1 for row in members if row["tracking"] == "paused"),
                "areas": counts([row["area"] for row in members if row["area"] is not None]),
                "bias_ev_last": next((row["bias_ev"] for row in reversed(members) if row["bias_ev"] is not None), None),
                "stats": counts([row["stats_verdict"] for row in members if row["stats_verdict"] is not None]),
                "stats_period_last": next((row["stats_period"] for row in reversed(members) if row["stats_period"] is not None), None),
                "stats_periods": sorted({row["stats_period"] for row in members if row["stats_period"] is not None}),
                "proposals": sum(1 for row in members if row["proposal_published"]),
                "lost_stamps": sum(1 for row in members if row["stamp"] == "lost"),
            }
        )
    return result


def _action_entry(index: ThreeAIndex, timeline: Timeline, action: dict) -> dict:
    """Действие человека с ближайшим кадром (у действия нет ключа кадра)."""
    nearest = index.nearest_camera_frame(action["t"])
    details = {key: value for key, value in action.items() if key not in ("k", "t", "action")}
    return {
        "action": action.get("action"), "details": details, "journal_t": action["t"],
        "seconds_in_journal": index.journal.journal_seconds(action["t"]), "nearest_seq": None if nearest is None else nearest["seq"],
        "file_time_s": None if nearest is None else seconds_of(timeline.file_time_us_of_frame(nearest["sensor_ns"])),
    }


def _chain_report(index: ThreeAIndex, chains: list[RequestChain], keys: set[tuple[int, int]], thresholds: Thresholds, *, whole_record: bool) -> dict:
    """Цепочки запросов, чей первый кадр в отрезке; запрос без единого кадра — если в отрезке кадр его якоря (у запросов тёплой и вторичной линий якоря нет), а при отчёте по всей записи — всегда."""
    sensor_times = {sensor_ns for _, sensor_ns in keys}
    chosen = [
        chain for chain in chains
        if (chain.first_frame is not None and frame_key(chain.first_frame) in keys)
        or (chain.first_frame is None and (whole_record or int_field(sub(chain.request, "last_result"), "sensor_ns") in sensor_times))
    ]
    mismatches = find_mismatches(index, chosen, thresholds)
    late = [chain for chain in chosen if chain.submitted and chain.latency_frames is not None and chain.latency_frames > thresholds.exposure_request_late_frames]
    reviews = counts([str_field(chain.review, "verdict") for chain in chosen if chain.review is not None])  # вердикт засчитан одному запросу
    claimed = {chain.review["t"] for chain in chains if chain.review is not None}
    unclaimed = counts([str_field(review, "verdict") for review in index.by_kind["ae_proposal_review"] if review["t"] not in claimed])
    return {
        "requests": len(chosen), "submitted": sum(1 for chain in chosen if chain.submitted),
        "with_frames": sum(1 for chain in chosen if chain.frames), "auto_requests": sum(1 for chain in chosen if chain.measured_sensor_ns is not None),
        "complete_auto_chains": sum(1 for chain in chosen if chain.chain_role == "fresh" and chain.metering and chain.review and chain.proposal_frame and chain.frames),
        "roles": counts([chain.chain_role for chain in chosen]),
        "latency": latency_summary(chosen), "late_threshold_frames": thresholds.exposure_request_late_frames, "late": [chain.ticket for chain in late],
        "review_verdicts": reviews, "reviews_without_request": unclaimed, "mismatches": [mismatch.to_json() for mismatch in mismatches],
        "entries": [chain.to_json() for chain in chosen],
    }


def build_exposure_report(journal: Journal, timeline: Timeline, thresholds: Thresholds, selection: TimeSelection, per: str) -> dict:
    """Отчёт ``exposure`` словарём (из него делается и текст, и ``--json``)."""
    index = ThreeAIndex(journal)
    notes: list[str] = []
    warnings = list(journal.warnings)
    report: dict = {
        "file": str(journal.path), "layer_enabled": index.exposure_enabled, "selection": selection.describe(), "per": per, "frames": 0,
        "notes": notes, "warnings": warnings, "problems": [], "lane_records_lost": index.lane_records_lost,
        "metering": None, "schedule": None, "chains": None, "stamps": None, "actions": [], "rows": [],
    }
    if not index.exposure_enabled:
        notes.append(LAYER_OFF_NOTES[EXPOSURE_LAYER_NAME])
    if index.unreadable_records:
        warnings.append(f"записей автоматики без ключа кадра или номера: {index.unreadable_records}, пропущены")
    if index.lane_records_lost:
        warnings.append(f"полоса three_a потеряла {index.lane_records_lost} записей: числа ниже могут быть неполными")
    cameras = selected_frames(index, timeline, selection)
    report["frames"] = len(cameras)
    if not cameras:
        report["problems"].append(f"в отрезке ({selection.describe()}) нет кадров камеры")
        return report
    keys = {frame_key(camera) for camera in cameras}
    rows = [frame_row(index, timeline, camera) for camera in cameras]
    if index.exposure_enabled:
        meterings = [record for record in index.by_kind["ae_metering"] if frame_key(record) in keys]
        ae_frames = [record for record in index.by_kind["ae_frame"] if frame_key(record) in keys]
        echoes = [record for record in index.by_kind["exposure_frame"] if frame_key(record) in keys]
        report["metering"] = {
            "records": len(meterings), "verdicts": counts([str_field(record, "verdict") for record in meterings]),
            "quality": counts([str_field(sub(record, "measurement"), "quality") for record in meterings if record.get("measurement")]),
        }
        periods = [int_field(sub(record, "stats"), "period") for record in ae_frames]
        report["schedule"] = {
            "ae_frames": len(ae_frames), "verdicts": counts([str_field(sub(record, "stats"), "verdict") for record in ae_frames]),
            "reasons": counts([str_field(sub(record, "stats"), "reason") for record in ae_frames if str_field(sub(record, "stats"), "verdict") == "computed"]),
            "periods": counts([None if period is None else str(period) for period in periods]), "proposals_published": sum(1 for record in ae_frames if "proposal" in record),
        }
        report["chains"] = _chain_report(index, build_chains(index, thresholds), keys, thresholds, whole_record=selection == TimeSelection())
        report["stamps"] = {
            "frames": len(echoes), "states": counts([tag(record, "stamp", "state") for record in echoes]),
            "origins": counts([str_field(record, "origin") for record in echoes]), "lost_frames": [record["seq"] for record in echoes if tag(record, "stamp", "state") == "lost"],
        }
    first_t, last_t = min(camera["t"] for camera in cameras), max(camera["t"] for camera in cameras)
    report["actions"] = [
        _action_entry(index, timeline, action) for action in index.actions
        if action.get("action") in EXPOSURE_ACTIONS and first_t <= action["t"] <= last_t
    ]
    if per == PER_FRAME:
        report["rows"] = rows
    else:
        report["rows"] = _second_rows(rows)
        unlinked = sum(1 for row in rows if row["file_time_s"] is None)
        if unlinked:
            notes.append(f"кадров без связи с пакетом файла: {unlinked} — они собраны в группу «без времени файла»")
    return report
