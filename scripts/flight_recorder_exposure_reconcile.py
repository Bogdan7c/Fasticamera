"""Сверка счётчиков журнала автоматики 3A со старой диагностикой (раздел ``three_a`` отчёта ``video-budget``).

Правила судейства — те же, что у шумодава (``flight_recorder_denoise_reconcile``): показание счётчика, снятое в момент ``T`` по
``CLOCK_BOOTTIME``, отражает события до какого-то момента из ``[T - age, T]``, где ``age`` — ``counters_max_age_ms`` раздела
(телефон ≈ 250 мс, стенд ПК 0; нет поля — порог ``three_a_reconcile_counters_max_age_ms``). У разности ``delta_until_stop =
at_stop - before`` две границы по записям журнала с меткой ``t``:

    наименьшая:  записей в ``(before, at_stop - age]``     (точно успели попасть в оба показания)
    наибольшая:  записей в ``(before - age, at_stop]``     (могли попасть)

Отношение счётчика к журналу (``relation``):

    equal                    отчёт внутри границ — ``ok``, вне — ``mismatch``;
    journal_at_most_report   журнал видит только то, что дошло до записи (результаты, ставшие кадрами), счётчик считает ВСЕ результаты
                             у бэкенда: журнал не может превосходить отчёт, равенство невозможно. ``ok``, пока наименьшая граница
                             журнала не больше отчёта; ``mismatch`` — журнал насчитал больше, чем счётчик.

Вердикта нет (``not_compared``, причина названа), когда: журнал не покрывает ``[before - age, at_stop]``; потеряны записи полосы,
которая несёт отражаемые записи (слои — полоса ``three_a``, события основы — основная очередь); счётчик перезапускался внутри окна;
значения нет в ``before``/``at_stop``; нужного слоя нет; в отчёте нет раздела ``three_a``. Общий вердикт — ``not_compared``, если
не сверено ничего.

Форму раздела отчёта читает ОДИН адаптер (``read_counter``). Раздел собирает приложение (``video_budget_three_a.rs``) из шести
групп по источникам: ``auto_exposure`` и ``statistics`` (рендер), ``white_render`` (рендер), ``engine`` и ``white_engine``
(движок), ``android`` (бэкенд); у каждого источника свой срок жизни и своя давность, поэтому и возраст показаний
(``counters_max_age_ms: {render, engine, android}``, ``engine: null`` — не измеряется, берётся порог), и признак перезапуска
(``counters_restarted: {render_auto_exposure, render_statistics, render_white, engine, android}``) считаются ПО ИСТОЧНИКУ.
Счётчик ищется в своей группе, затем плоско (запасная форма: число вместо объекта возраста — один возраст на все группы).
"""

from __future__ import annotations

from collections.abc import Callable
from dataclasses import dataclass
from enum import StrEnum

from flight_recorder_config import Thresholds
from flight_recorder_denoise import sub
from flight_recorder_counter_windows import coverage_reason, count_between, non_negative_ms, to_ns
from flight_recorder_exposure import (
    EXPOSURE_LAYER_NAME,
    FOCUS_FAILED_EVENT,
    FOCUS_LAYER_NAME,
    STAMP_LOST_EVENT,
    ThreeAIndex,
)
from flight_recorder_log import int_field

OBSERVATION_CAUSES = frozenset({"scene_changed", "region_outside_frame"})  # причины наблюдения «точка устарела» (их считает point_obsolete_ignored)
# Группы раздела отчёта по источникам счётчиков (имена полей ``ThreeATotals`` приложения) и ключи возраста показаний.
AUTO_EXPOSURE_GROUP, STATISTICS_GROUP, ENGINE_GROUP, ANDROID_GROUP = "auto_exposure", "statistics", "engine", "android"
AGE_KEY_OF_GROUP = {AUTO_EXPOSURE_GROUP: "render", STATISTICS_GROUP: "render", ENGINE_GROUP: "engine", ANDROID_GROUP: "android"}
RESTART_FLAG_OF_GROUP = {AUTO_EXPOSURE_GROUP: "render_auto_exposure", STATISTICS_GROUP: "render_statistics", ENGINE_GROUP: "engine", ANDROID_GROUP: "android"}
AE_VERDICT_COUNTERS = (
    "accepted", "failed", "rejected_foreign_area", "rejected_stale", "ignored_manual", "ignored_holding", "skipped_no_paired_exposure",
    "skipped_no_exposure_stamp", "skipped_meter_busy", "skipped_area_unavailable", "statistics_stale",
)


class Source(StrEnum):
    """Откуда в журнале берутся записи, которые отражает счётчик (от этого зависят нужный слой и полоса потерь)."""

    EXPOSURE_LAYER = "exposure_layer"
    FOCUS_LAYER = "focus_layer"
    BASE_EVENT = "base_event"


class Relation(StrEnum):
    EQUAL = "equal"
    JOURNAL_AT_MOST_REPORT = "journal_at_most_report"


@dataclass(frozen=True)
class MirroredCounter:
    """Счётчик старой диагностики и то, как его воспроизводит журнал."""

    name: str
    source: Source
    group: str  # группа раздела отчёта (источник счётчика у приложения): auto_exposure | statistics | engine | android
    times: Callable[[ThreeAIndex], list[int]]  # метки ``t`` записей, которые отражает счётчик
    relation: Relation = Relation.EQUAL
    aliases: tuple[str, ...] = ()  # другие имена того же счётчика в отчёте


def _verdict_times(verdict: str) -> Callable[[ThreeAIndex], list[int]]:
    return lambda index: [record["t"] for record in index.by_kind["ae_metering"] if record.get("verdict") == verdict]


def _released_times(index: ThreeAIndex) -> list[int]:
    """Движок сам отпустил точку (смена сцены, уход региона, возврат из фона). Снятие при смене камеры (``camera_switch``) — по команде
    конфига, счётчик ``points_released`` его не считает (``announce_point_release`` туда не заходит)."""
    return [record["t"] for record in index.by_kind["ae_point_released"] if record.get("outcome") == "released" and record.get("cause") != "camera_switch"]


def _obsolete_ignored_times(index: ThreeAIndex) -> list[int]:
    """Наблюдение «точка устарела» разобрано и НЕ применено. Возврат из фона и смена камеры — не наблюдения, их отказы счётчик не считает."""
    return [
        record["t"] for record in index.by_kind["ae_point_released"]
        if record.get("outcome") != "released" and record.get("cause") in OBSERVATION_CAUSES
    ]


def _event_times(name: str, **match: str) -> Callable[[ThreeAIndex], list[int]]:
    return lambda index: [event["t"] for event in index.events.get(name, []) if all(event.get(key) == value for key, value in match.items())]


def _focus_triggers_sent_times(index: ThreeAIndex) -> list[int]:
    """Триггер ушёл: у номера тапа есть прогресс ``scanning`` или исход, кроме ``trigger_not_delivered``; время — первая такая запись.
    Повторы состояния FR36 (``journal_file_start``/``layer_enabled``) не в счёт: они повторяют уже бывший тап для нового файла."""
    first: dict[int, int] = {}
    for state in index.by_kind["focus_state"]:
        if state.get("cause") != "changed":
            continue
        progress = sub(state, "progress")
        request = int_field(progress, "request")
        if request is None or request in first:
            continue
        if progress.get("kind") == "scanning" or (progress.get("kind") == "settled" and progress.get("outcome") != "trigger_not_delivered"):
            first[request] = state["t"]
    return sorted(first.values())


MIRRORED_COUNTERS: tuple[MirroredCounter, ...] = (
    *(MirroredCounter(name, Source.EXPOSURE_LAYER, AUTO_EXPOSURE_GROUP, _verdict_times(name)) for name in AE_VERDICT_COUNTERS),
    MirroredCounter("proposals_published", Source.EXPOSURE_LAYER, AUTO_EXPOSURE_GROUP, lambda index: [record["t"] for record in index.by_kind["ae_frame"] if "proposal" in record]),
    MirroredCounter(
        "requested", Source.EXPOSURE_LAYER, STATISTICS_GROUP,
        times=lambda index: [record["t"] for record in index.by_kind["ae_frame"] if sub(record, "stats").get("verdict") == "computed"],
    ),
    MirroredCounter(
        "skipped_by_period", Source.EXPOSURE_LAYER, STATISTICS_GROUP,
        times=lambda index: [record["t"] for record in index.by_kind["ae_frame"] if sub(record, "stats").get("verdict") == "skipped_by_period"],
    ),
    MirroredCounter("points_released", Source.EXPOSURE_LAYER, ENGINE_GROUP, _released_times),
    MirroredCounter("point_obsolete_ignored", Source.EXPOSURE_LAYER, ENGINE_GROUP, _obsolete_ignored_times),
    MirroredCounter(
        "ae_foreign_camera_proposals_rejected", Source.EXPOSURE_LAYER, ENGINE_GROUP,
        lambda index: [record["t"] for record in index.by_kind["ae_proposal_review"] if record.get("verdict") == "rejected_foreign_camera"],
    ),
    MirroredCounter("focus_timeouts", Source.BASE_EVENT, ENGINE_GROUP, _event_times(FOCUS_FAILED_EVENT, outcome="timed_out")),
    MirroredCounter("focus_trigger_failures", Source.BASE_EVENT, ENGINE_GROUP, _event_times(FOCUS_FAILED_EVENT, outcome="trigger_not_delivered")),
    MirroredCounter("focus_triggers_sent", Source.FOCUS_LAYER, ENGINE_GROUP, _focus_triggers_sent_times),
    MirroredCounter("lost_exposure_stamps", Source.BASE_EVENT, ANDROID_GROUP, _event_times(STAMP_LOST_EVENT), Relation.JOURNAL_AT_MOST_REPORT),
)
COUNTERS_BY_NAME = {counter.name: counter for counter in MIRRORED_COUNTERS}


# ---- адаптер формы раздела отчёта ----


def read_counter(snapshot: dict, counter: MirroredCounter) -> int | None:
    """Значение счётчика в снимке. Отчёт приложения разбит на группы по источникам: счётчик ищется ТОЛЬКО в своей группе
    (``auto_exposure.accepted``; группа ``null`` — источника не было — значения не даёт, а имя из чужой группы не подставляется).
    Снимок без единой известной группы читается запасным путём: плоско и в любых вложенных объектах на один уровень вглубь."""
    names = (counter.name, *counter.aliases)
    grouped = any(group in snapshot for group in AGE_KEY_OF_GROUP)
    scopes = [sub(snapshot, counter.group)] if grouped else [snapshot, *(nested for nested in snapshot.values() if isinstance(nested, dict))]
    for scope in scopes:
        for name in names:
            value = int_field(scope, name)
            if value is not None:
                return value
    return None


def unavailable_reason(index: ThreeAIndex, counter: MirroredCounter) -> str | None:
    """Причина, по которой счётчик журналом не определён (нужного слоя нет); ``None`` — определён."""
    if counter.source is Source.EXPOSURE_LAYER and not index.exposure_enabled:
        return f"нельзя сверить: нужный слой журнала ({EXPOSURE_LAYER_NAME}) выключен"
    if counter.source is Source.FOCUS_LAYER and not index.focus_enabled:
        return f"нельзя сверить: нужный слой журнала ({FOCUS_LAYER_NAME}) выключен"
    return None


def _lane_loss_reason(index: ThreeAIndex, counter: MirroredCounter) -> str | None:
    if counter.source is Source.BASE_EVENT:
        if index.base_lane_records_lost:
            return f"основная очередь журнала потеряла {index.base_lane_records_lost} записей: события основы неполны"
        return None
    if index.lane_records_lost:
        return f"полоса three_a потеряла {index.lane_records_lost} записей: журнал неполон"
    return None


def _delta(report: dict, counter: MirroredCounter) -> int | None:
    """``delta_until_stop`` счётчика: из раздела, а нет — ``at_stop - before`` по снимкам."""
    declared = read_counter(sub(report, "delta_until_stop"), counter)
    if declared is not None:
        return declared
    before, at_stop = read_counter(sub(report, "before"), counter), read_counter(sub(report, "at_stop"), counter)
    return None if before is None or at_stop is None else at_stop - before


def _age_ms(report: dict, counter: MirroredCounter, thresholds: Thresholds) -> tuple[float, str]:
    """Возраст показаний счётчика, мс, и откуда он: ``report`` (раздел назвал его) или ``threshold`` (не назвал: берётся порог).

    ``counters_max_age_ms`` — объект ``{render, engine, android}`` (``engine: null`` — давность движка не измеряется) либо одно число
    на все группы (запасная форма)."""
    ages = report.get("counters_max_age_ms")
    declared = non_negative_ms(ages.get(AGE_KEY_OF_GROUP[counter.group])) if isinstance(ages, dict) else non_negative_ms(ages)
    if declared is not None:
        return declared, "report"
    return float(thresholds.three_a_reconcile_counters_max_age_ms), "threshold"


def reconcile_three_a(index: ThreeAIndex, report: dict | None, thresholds: Thresholds) -> dict:
    """Сверка счётчиков журнала с разделом ``three_a`` отчёта; ``report=None`` — раздела в отчёте нет."""
    result: dict = {
        "presence": None if report is None else report.get("presence"), "max_age_ms": {}, "verdict": "not_compared", "reasons": [], "counters": [], "not_mirrored": [],
    }
    if report is None:
        result["reasons"].append("в отчёте video-budget нет раздела three_a (старая сборка или автоматика 3A в сценарии не снималась)")
        return result
    before, at_stop = sub(report, "before"), sub(report, "at_stop")
    start, stop = int_field(before, "boottime_ns"), int_field(at_stop, "boottime_ns")
    if start is None or stop is None:
        result["reasons"].append("в разделе three_a нет before/at_stop.boottime_ns")
        return result
    ages = {counter.name: _age_ms(report, counter, thresholds) for counter in MIRRORED_COUNTERS}
    by_age_key = {AGE_KEY_OF_GROUP[counter.group]: ages[counter.name] for counter in MIRRORED_COUNTERS}
    result["max_age_ms"] = {key: age for key, (age, _) in by_age_key.items()}
    result["max_age_sources"] = {key: source for key, (_, source) in by_age_key.items()}
    widest_ns = to_ns(max(age for age, _ in ages.values()))
    coverage_failure = coverage_reason(index.journal, start - widest_ns, stop)
    if coverage_failure is not None:
        result["reasons"].append(coverage_failure)
        return result
    if report.get("presence") == "no_own_auto_exposure":
        result["reasons"].append("нашего AE на рендере не было (presence=no_own_auto_exposure): счётчики AE и расписания статистики в отчёте пусты и не сверяются")
    for counter in MIRRORED_COUNTERS:
        reported = _delta(report, counter)
        if reported is None:
            continue  # счётчика нет в отчёте этой сборки (или его источника в прогоне не было)
        age_ms, age_source = ages[counter.name]
        entry = {
            "counter": counter.name, "group": counter.group, "report": reported, "relation": str(counter.relation), "age_ms": age_ms, "age_source": age_source,
            "journal": None, "journal_min": None, "journal_max": None, "difference": None, "verdict": "not_compared", "ok": None,
        }
        result["counters"].append(entry)
        reason = unavailable_reason(index, counter) or _lane_loss_reason(index, counter) or _restart_reason(report, counter)
        if reason is not None:
            entry["reason"] = reason
            continue
        age_ns = to_ns(age_ms)
        times = sorted(counter.times(index))
        lowest = count_between(times, start, stop - age_ns)
        highest = count_between(times, start - age_ns, stop)
        nearest = min(max(reported, lowest), highest)
        within = lowest <= reported <= highest if counter.relation is Relation.EQUAL else lowest <= reported
        entry.update(journal=nearest, journal_min=lowest, journal_max=highest, difference=nearest - reported, ok=within, verdict="ok" if within else "mismatch")
    result["not_mirrored"] = _not_mirrored(report)
    compared = [entry for entry in result["counters"] if entry["ok"] is not None]
    if any(entry["ok"] is False for entry in compared):
        result["verdict"] = "mismatch"
    elif compared:
        result["verdict"] = "ok"
    else:
        result["reasons"].append("ни один счётчик не сверен: у каждого свой отказ (см. reason у счётчиков) или нужных счётчиков нет в отчёте")
    return result


def _restart_reason(report: dict, counter: MirroredCounter) -> str | None:
    """Источник счётчика перезапускался внутри окна: разность занижена, судить нельзя.

    Два признака: флаг источника в ``counters_restarted`` (его считает приложение по разностям своих снимков) и сам счётчик в
    ``at_stop`` меньше, чем в ``before`` (виден и без флага)."""
    restarted = report.get("counters_restarted")
    flag = RESTART_FLAG_OF_GROUP[counter.group]
    if (isinstance(restarted, dict) and restarted.get(flag) is True) or restarted is True:
        return f"источник счётчика ({counter.group}) перезапускался внутри окна (counters_restarted): разность занижена"
    before, at_stop = read_counter(sub(report, "before"), counter), read_counter(sub(report, "at_stop"), counter)
    if before is not None and at_stop is not None and at_stop < before:
        return "счётчик перезапускался внутри окна (значение после перезапуска меньше прежнего): разность занижена"
    return None


def _not_mirrored(report: dict) -> list[str]:
    """Целочисленные счётчики отчёта (``группа.имя``), которые журнал не воспроизводит: честное «это не сверялось»."""
    delta = sub(report, "delta_until_stop")
    known = {(counter.group, name) for counter in MIRRORED_COUNTERS for name in (counter.name, *counter.aliases)}
    names: set[str] = set()
    for key, value in delta.items():
        if isinstance(value, dict):
            names.update(f"{key}.{name}" for name, number in value.items() if isinstance(number, int) and not isinstance(number, bool) and (key, name) not in known)
        elif isinstance(value, int) and not isinstance(value, bool):
            names.add(key)
    return sorted(names)


def mirrored_counts(index: ThreeAIndex, in_range: Callable[[int], bool]) -> dict[str, int | None]:
    """Счётчики журнала по меткам ``t``, подходящим под ``in_range``; ``None`` — нужного слоя в журнале нет (0 был бы ложью)."""
    values: dict[str, int | None] = {}
    for counter in MIRRORED_COUNTERS:
        values[counter.name] = None if unavailable_reason(index, counter) else sum(1 for moment in counter.times(index) if in_range(moment))
    return values

