"""Экспозиция, белое и фокус в команде ``summary``: что слои записали и сверка со старыми счётчиками диагностики.

Раздел ``three_a`` сводки: включены ли слои, счёт видов записей, исходы замеров, расписание статистики, ворота предложений, запросы
(сколько, сколько увидели кадры, задержки), метки, состояния белого, исходы фокуса, потери полосы ``three_a`` и ``counters`` —
счётчики журнала в тех же именах, что у старой диагностики (за весь журнал и за окно записи), и ``reconciliation`` (если дан
отчёт ``--video-budget``): вердикт ``ok`` / ``mismatch`` / ``not_compared``. Правила сверки — в
``flight_recorder_exposure_reconcile``.

Отчёт ``video-budget`` читается ОДИН раз: ``load_video_budget_sections`` отдаёт разделы ``denoiser`` и ``three_a`` (любой из них
может отсутствовать, но не оба сразу — тогда ошибка чтения, код выхода 2).
"""

from __future__ import annotations

import json
from collections.abc import Callable
from pathlib import Path

from flight_recorder_config import Thresholds
from flight_recorder_counter_windows import find_section
from flight_recorder_denoise import recording_window, sub
from flight_recorder_denoise_summary import VideoBudgetReportError
from flight_recorder_exposure import FOCUS_KINDS, THREE_A_KINDS, WHITE_KINDS, EXPOSURE_KINDS, ThreeAIndex, tag
from flight_recorder_exposure_chain import build_chains, latency_summary
from flight_recorder_exposure_reconcile import MIRRORED_COUNTERS, mirrored_counts, reconcile_three_a
from flight_recorder_log import Journal, str_field


NOT_MIRRORED_SHOWN = 8  # сколько имён несверяемых счётчиков печатать в тексте сводки


def load_video_budget_sections(path: Path) -> tuple[dict | None, dict | None]:
    """``(denoiser, three_a)`` отчёта сценария ``video-budget``; нет обоих — ``VideoBudgetReportError``."""
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except OSError as error:
        raise VideoBudgetReportError(f"отчёт video-budget {path} не читается: {error}") from error
    except json.JSONDecodeError as error:
        raise VideoBudgetReportError(f"отчёт video-budget {path} не JSON: {error}") from error
    denoiser, three_a = find_section(document, "denoiser", depth=3), find_section(document, "three_a", depth=3)
    if denoiser is None and three_a is None:
        raise VideoBudgetReportError(
            f"в отчёте {path} нет раздела denoiser (старая сборка или шумодав в сценарии не снимался) и нет раздела three_a (автоматика 3A не снималась)"
        )
    return denoiser, three_a


def _count(values: list[str | None]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for value in values:
        key = "?" if value is None else str(value)
        counts[key] = counts.get(key, 0) + 1
    return dict(sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _in_window(window: tuple[int, int | None]) -> Callable[[int], bool]:
    start, stop = window
    return lambda moment: moment >= start and (stop is None or moment <= stop)


def three_a_summary(journal: Journal, thresholds: Thresholds, three_a_report: dict | None, *, compare: bool) -> dict:
    """Раздел ``three_a`` сводки; ``compare`` — задан ли ``--video-budget`` (без него сверки нет, а не «нет раздела»)."""
    index = ThreeAIndex(journal)
    kinds = journal.kind_counts()
    window = recording_window(journal)
    chains = build_chains(index, thresholds)
    ae_frames, echoes = index.by_kind["ae_frame"], index.by_kind["exposure_frame"]
    return {
        "layers": {"exposure": index.exposure_enabled, "white": index.white_enabled, "focus": index.focus_enabled},
        "counts": {kind: kinds.get(kind, 0) for kind in THREE_A_KINDS},
        "ae_tiles_summaries": len(index.ae_tiles),
        "metering": _count([str_field(record, "verdict") for record in index.by_kind["ae_metering"]]),
        "schedule": _count([str_field(sub(record, "stats"), "verdict") for record in ae_frames]),
        "proposals_published": sum(1 for record in ae_frames if "proposal" in record),
        "proposal_reviews": _count([str_field(record, "verdict") for record in index.by_kind["ae_proposal_review"]]),
        "point_releases": _count([str_field(record, "outcome") for record in index.by_kind["ae_point_released"]]),
        "requests": {
            "tickets": len(chains), "submitted": sum(1 for chain in chains if chain.submitted), "observed": sum(1 for chain in chains if chain.frames),
            "latency": latency_summary(chains),
        },
        "stamps": _count([tag(record, "stamp", "state") for record in echoes]),
        "white_state_causes": _count([str_field(record, "cause") for record in index.by_kind["white_state"]]),
        "focus_outcomes": _count([str_field(event, "outcome") for event in index.events.get("focus_failed", [])]),
        "base_events": {name: len(records) for name, records in sorted(index.events.items())},
        "lane_records_lost": index.lane_records_lost, "base_lane_records_lost": index.base_lane_records_lost,
        "unreadable_records": index.unreadable_records,
        "counters": {
            "whole_journal": mirrored_counts(index, lambda moment: True),
            "recording_window": None if window is None else {"from_t": window[0], "to_t": window[1], **mirrored_counts(index, _in_window(window))},
        },
        "reconciliation": reconcile_three_a(index, three_a_report, thresholds) if compare else None,
    }


# ---- текст ----


def _format(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def render_three_a_lines(section: dict) -> list[str]:
    """Строки сводки про автоматику 3A; все слои выключены — одна строка про события основы (или ни одной, если событий нет)."""
    layers = section["layers"]
    enabled = [name for name, on in layers.items() if on]
    events = section["base_events"]
    if not enabled:
        shown = {name: count for name, count in events.items() if count}
        # Нет слоёв и нет событий — строки нет: список слоёв уже в шапке сводки («слои … только основа»), сводка остаётся короткой.
        return [f"Слои Exposure / White Balance / Focus: выключены; события основы: {_format(shown)}"] if shown else []
    lines = [f"Слои автоматики 3A: включены {', '.join(enabled)}; потеряно записей полосы three_a: {section['lane_records_lost']}"]
    counts = section["counts"]
    for title, kinds in (("exposure", EXPOSURE_KINDS), ("white", WHITE_KINDS), ("focus", FOCUS_KINDS)):
        if layers[title]:
            lines.append(f"  {title}: " + ", ".join(f"{kind}={counts[kind]}" for kind in kinds) + (f", плиток замера ae_tiles={section['ae_tiles_summaries']}" if title == "exposure" else ""))
    if layers["exposure"]:
        requests = section["requests"]
        latency = requests["latency"]
        lines.append(
            f"  замеры: {_format(section['metering'])}; расписание: {_format(section['schedule'])}; предложений {section['proposals_published']}, ворота: {_format(section['proposal_reviews'])}; "
            f"снятие точки: {_format(section['point_releases'])}"
        )
        lines.append(
            f"  запросы: номеров {requests['tickets']} (отправок {requests['submitted']}, кадры увидели {requests['observed']}); задержка в кадрах: наименьшая {latency['min']}, "
            f"медиана {latency['median']}, наибольшая {latency['max']}; метки на кадрах: {_format(section['stamps'])}"
        )
    if layers["white"]:
        lines.append(f"  белое: смены состояния по причинам {_format(section['white_state_causes'])}")
    shown_events = {name: count for name, count in events.items() if count}
    if shown_events or section["focus_outcomes"]:
        lines.append(f"  события основы: {_format(shown_events)}; сбои фокуса по исходам {_format(section['focus_outcomes'])}")
    lines.extend(_counter_lines(section))
    lines.extend(_reconciliation_lines(section["reconciliation"]))
    if section["unreadable_records"]:
        lines.append(f"  записей автоматики без ключа кадра или номера: {section['unreadable_records']} (пропущены)")
    return lines


def _counter_text(values: dict) -> str:
    return ", ".join(f"{counter.name}={'н/д' if values[counter.name] is None else values[counter.name]}" for counter in MIRRORED_COUNTERS)


def _counter_lines(section: dict) -> list[str]:
    counters = section["counters"]
    return [
        f"  счётчики журнала {label}: " + ("окна записи нет (нет record_start)" if part is None else _counter_text(part))
        for label, part in (("за окно записи (record_start..record_stop)", counters["recording_window"]), ("за весь журнал", counters["whole_journal"]))
    ]


def _reconciliation_lines(reconciliation: dict | None) -> list[str]:
    if reconciliation is None:
        return []
    if reconciliation["verdict"] == "not_compared" and not reconciliation["counters"]:
        return [f"  сверка с video-budget.three_a НЕ выполнена: {'; '.join(reconciliation['reasons'])}"]
    ages = ", ".join(
        f"{key} ≤ {age:g} мс ({'из отчёта' if reconciliation['max_age_sources'][key] == 'report' else 'порог'})" for key, age in reconciliation["max_age_ms"].items()
    )
    lines = [f"  сверка с video-budget.three_a (журнал против delta_until_stop; возраст показаний: {ages}): {reconciliation['verdict']}"]
    lines.extend(f"    {reason}" for reason in reconciliation["reasons"])
    for entry in reconciliation["counters"]:
        if entry["ok"] is None:
            lines.append(f"    {entry['counter']}: отчёт {entry['report']} — не сверено: {entry.get('reason')}")
            continue
        bounds = str(entry["journal_min"]) if entry["journal_min"] == entry["journal_max"] else f"{entry['journal_min']}..{entry['journal_max']}"
        status = "сошлось" if entry["ok"] else "РАСХОДИТСЯ"
        relation = " (журнал не больше отчёта)" if entry["relation"] == "journal_at_most_report" else ""
        lines.append(f"    {entry['counter']}: журнал {bounds} против отчёта {entry['report']}{relation} (разность {entry['difference']}) — {status}")
    not_mirrored = reconciliation["not_mirrored"]
    if not_mirrored:
        shown = ", ".join(not_mirrored[:NOT_MIRRORED_SHOWN]) + (f" и ещё {len(not_mirrored) - NOT_MIRRORED_SHOWN}" if len(not_mirrored) > NOT_MIRRORED_SHOWN else "")
        lines.append(f"    не отражаются журналом (не сверялись): {shown} (--json — все)")
    return lines
