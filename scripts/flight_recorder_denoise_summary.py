"""Шумодав и обработка в команде ``summary``: что слои записали и сверка со старыми счётчиками диагностики.

Раздел ``denoise`` сводки: включены ли слои, счёт видов записей, исходы кадров, причины сбросов, статусы совмещения,
потери полосы ``processing`` и ``counters`` — сырые счётчики журнала в тех же именах, что у старой диагностики
(``RenderStatus.viewfinder.denoise``), за весь журнал и за окно записи. Сырые, а не по эпизодам: ``frames_restarted``
старой диагностики включает и эхо сброса видеокарты (E35).

Соответствие счётчиков записям журнала и правила сверки (границы по возрасту показаний, покрытие журнала, потери полос,
перезапуски) — в ``flight_recorder_denoise_reconcile``. Вердикт сверки: ``ok`` / ``mismatch`` / ``not_compared`` (не сверено ничего).
"""

from __future__ import annotations

import json
from collections.abc import Callable
from pathlib import Path

from flight_recorder_config import Thresholds
from flight_recorder_denoise import (
    DENOISE_KINDS,
    DENOISE_LAYER_NAME,
    PROCESSING_KINDS,
    PROCESSING_ZOOM_LAYER_NAME,
    DenoiseIndex,
    recording_window,
)
from flight_recorder_denoise_reconcile import (
    COUNTER_NAMES,
    mirrored_event_times,
    reconcile,
    unavailable_layer_reason,
)
from flight_recorder_log import Journal, str_field


class VideoBudgetReportError(Exception):
    """Отчёт ``video-budget`` не читается или в нём нет раздела ``denoiser`` (код выхода 2, текст — человеку)."""


def load_denoiser_section(path: Path) -> dict:
    """Раздел ``denoiser`` отчёта сценария ``video-budget``: на верхнем уровне файла или в одном из вложенных объектов."""
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise VideoBudgetReportError(f"отчёт video-budget {path} не читается: {error}") from error
    except json.JSONDecodeError as error:
        raise VideoBudgetReportError(f"отчёт video-budget {path} не JSON: {error}") from error
    section = _find_section(document, "denoiser", depth=3)
    if section is None:
        raise VideoBudgetReportError(f"в отчёте {path} нет раздела denoiser (старая сборка или шумодав в сценарии не снимался)")
    return section


def _find_section(node: object, name: str, depth: int) -> dict | None:
    if not isinstance(node, dict):
        return None
    if isinstance(node.get(name), dict):
        return node[name]
    if depth <= 0:
        return None
    return next((found for child in node.values() if (found := _find_section(child, name, depth - 1)) is not None), None)


# ---- сырые счётчики журнала ----


def _counters(index: DenoiseIndex, in_range: Callable[[dict], bool]) -> dict[str, int | None]:
    """Счётчики по записям, подходящим под ``in_range`` (по метке ``t``); ``None`` — нужного слоя в журнале нет."""
    times = mirrored_event_times(index)
    values: dict[str, int | None] = {}
    for name in COUNTER_NAMES:
        # Слоя нет — счётчик не определён (0 был бы ложным «ничего не случилось»).
        values[name] = None if unavailable_layer_reason(index, name) else sum(1 for moment in times[name] if in_range({"t": moment}))
    return values


def _breakdown(index: DenoiseIndex, in_range: Callable[[dict], bool]) -> dict[str, dict[str, int]]:
    """Исходы кадров, причины сбросов процессора и запросы по записям, подходящим под ``in_range`` (по метке ``t``)."""
    restarts = [restart for restart in index.cpu_restarts() if in_range({"t": restart.t})]
    return {
        "outcomes": _count([str_field(frame, "outcome") for frame in index.frames if in_range(frame)]),
        "restart_reasons": _count([restart.reason for restart in restarts]),
        "restart_causes": _count([restart.cause for restart in restarts if restart.cause is not None]),
        "align_status": _count([str_field(align, "status") for align in index.aligns if in_range(align)]),
    }


def _in_window(window: tuple[int, int | None]) -> Callable[[dict], bool]:
    start, stop = window
    return lambda record: record["t"] >= start and (stop is None or record["t"] <= stop)


def denoise_summary(journal: Journal, thresholds: Thresholds, denoiser_report: dict | None = None) -> dict:
    """Раздел ``denoise`` сводки: слои, счёт записей, исходы, причины сбросов, счётчики и (если дан отчёт) сверка."""
    index = DenoiseIndex(journal)
    kinds = journal.kind_counts()
    window = recording_window(journal)
    whole = _counters(index, lambda record: True)
    section = {
        "layer_enabled": index.layer_enabled,
        "processing_zoom_enabled": index.processing_zoom_enabled,
        "counts": {kind: kinds.get(kind, 0) for kind in (*DENOISE_KINDS, *PROCESSING_KINDS)},
        "base_events": {"denoise_reset": len(index.reset_events), "denoise_gpu_reset": len(index.gpu_reset_events)},
        # Исходы и причины — как и счётчики: за весь журнал (в нём и предыстория, где первый кадр цепочки взводится дважды) и за окно записи.
        "breakdown": {
            "whole_journal": _breakdown(index, lambda record: True),
            "recording_window": None if window is None else _breakdown(index, _in_window(window)),
        },
        "lane_records_lost": index.lane_records_lost,
        "unreadable_records": index.unreadable_records + len(index.unreadable_summaries),
        "counters": {
            "whole_journal": whole,
            "recording_window": None if window is None else {"from_t": window[0], "to_t": window[1], **_counters(index, _in_window(window))},
        },
        "reconciliation": None if denoiser_report is None else reconcile(index, denoiser_report, thresholds, whole),
    }
    return section


def _count(values: list[str | None]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for value in values:
        key = str(value) if value is not None else "?"
        counts[key] = counts.get(key, 0) + 1
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


# ---- текст ----


def _format(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _counter_text(values: dict) -> str:
    return ", ".join(f"{name}={'н/д' if values[name] is None else values[name]}" for name in COUNTER_NAMES)


def render_denoise_lines(section: dict) -> list[str]:
    """Строки сводки про шумодав и обработку; выключенные слои без сбросов — одна строка."""
    base = section["base_events"]
    if not section["layer_enabled"]:
        line = f"Слой Denoise & Motion: выключен (в header.layers нет {DENOISE_LAYER_NAME})"
        if base["denoise_reset"] or base["denoise_gpu_reset"]:
            line += f"; события основы: сбросов процессора {base['denoise_reset']}, сбросов видеокарты {base['denoise_gpu_reset']}"
        if section["processing_zoom_enabled"]:
            line += "; " + _processing_line(section).strip()  # одна строка на оба слоя: сводка журнала без шумодава остаётся короткой
        return [line]
    lines = [f"Слой Denoise & Motion: включён; потеряно записей полосы processing: {section['lane_records_lost']}"]
    lines.extend(_breakdown_lines(section["breakdown"]))
    if section["processing_zoom_enabled"]:
        lines.append(_processing_line(section))
    else:
        lines.append(f"  слой {PROCESSING_ZOOM_LAYER_NAME} выключен: счётчики зума и параметров не определены")
    lines.extend(_counter_lines(section))
    lines.extend(_reconciliation_lines(section["reconciliation"]))
    if section["unreadable_records"]:
        lines.append(f"  записей шумодава без ключа кадра или нечитаемых сводок: {section['unreadable_records']} (пропущены)")
    return lines


def _breakdown_lines(breakdown: dict) -> list[str]:
    lines = []
    for label, part in (("за окно записи", breakdown["recording_window"]), ("за весь журнал", breakdown["whole_journal"])):
        if part is None:
            lines.append(f"  {label}: окна записи нет (нет record_start)")
            continue
        lines.append(
            f"  {label}: кадры по исходам {_format(part['outcomes'])}; сбросы процессора по причинам {_format(part['restart_reasons'])}; "
            f"запросы {_format(part['restart_causes'])}; совмещение {_format(part['align_status'])}"
        )
    return lines


def _processing_line(section: dict) -> str:
    counts = section["counts"]
    return f"  Слой Обработка и зум: включён; processing_params={counts['processing_params']}, zoom_plan={counts['zoom_plan']}, zoom_plan_changed={counts['zoom_plan_changed']}, stream_change={counts['stream_change']}"


def _counter_lines(section: dict) -> list[str]:
    lines = []
    counters = section["counters"]
    for label, part in (("за окно записи (record_start..record_stop)", counters["recording_window"]), ("за весь журнал", counters["whole_journal"])):
        lines.append(
            f"  счётчики журнала {label}: " + ("окна записи нет (нет record_start)" if part is None else _counter_text(part))
        )
    return lines


def _reconciliation_lines(reconciliation: dict | None) -> list[str]:
    if reconciliation is None:
        return []
    if reconciliation["verdict"] == "not_compared" and not reconciliation["counters"]:
        return [f"  сверка с video-budget.denoiser НЕ выполнена: {'; '.join(reconciliation['reasons'])}"]
    lines = [
        f"  сверка с video-budget.denoiser (журнал против delta_until_stop; возраст показаний ≤ {reconciliation['counters_max_age_ms']:g} мс "
        f"({'из отчёта' if reconciliation['counters_max_age_source'] == 'report' else 'порог'})): {reconciliation['verdict']}"
    ]
    lines.extend(f"    {reason}" for reason in reconciliation["reasons"])
    for entry in reconciliation["counters"]:
        if entry["ok"] is None:
            lines.append(f"    {entry['counter']}: отчёт {entry['report']} — не сверено: {entry.get('reason')}")
            continue
        bounds = str(entry["journal_min"]) if entry["journal_min"] == entry["journal_max"] else f"{entry['journal_min']}..{entry['journal_max']}"
        status = "сошлось" if entry["ok"] else "РАСХОДИТСЯ"
        lines.append(f"    {entry['counter']}: журнал {bounds} против отчёта {entry['report']} (разность {entry['difference']}) — {status}")
    return lines
