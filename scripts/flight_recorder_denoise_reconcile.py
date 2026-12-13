"""Сверка счётчиков журнала шумодава со старой диагностикой (раздел ``denoiser`` отчёта ``video-budget``).

Соответствие счётчиков записям журнала (проверено по ``viewfinder_stats.rs`` и ``motion_bridge_sliding::record_solver_stats``):

    frames_folded              ``denoise_frame{outcome: folded}``
    frames_restarted           сбросы процессора (``denoise_frame{outcome: restarted}`` или base ``denoise_reset``)
    frames_grid_carried        ``denoise_frame.fold.grid_carry == true``
    frames_motion_unavailable  сбросы с причиной ``motion_unavailable`` или ``motion_unreliable``
    frames_bypassed_no_noise   сбросы с причиной ``no_noise_model``
    gpu_fallback_resets        сбросы видеокарты (``denoise_align{status: fallback_reset}`` / base ``denoise_gpu_reset``)
    soft_rebases               ``denoise_align.soft_rebase == true``
    keyframe_promotions        ``denoise_align.promoted_keyframe == true``
    translation_fallbacks      ``denoise_align{status: applied_image_fit, model: translation}``
    zoom_plan_switches         ``zoom_plan_changed``  (нужен слой processing_zoom)
    params_resolved            ``processing_params{cause: resolved}``  (нужен слой processing_zoom); записи ``stages_changed`` (смена
                               набора стадий без пересчёта), ``journal_file_start`` и ``layer_enabled`` (повтор состояния камерой
                               для нового файла журнала / после включения слоя, FR36) счётчик не считает. Журнал без поля
                               ``cause`` (до пакета F3): запись с одним ``changed == ["stages"]`` — не пересчёт

Время события счётчика — метка ``t`` ТОЙ записи, которую счётчик отражает (``denoise_frame`` — счётчики процессора,
``denoise_align`` — счётчики видеокарты, ``processing_params``, ``zoom_plan_changed``).

Как судим (честные границы, а не плоский допуск). Показание счётчика, снятое в момент ``T`` по ``CLOCK_BOOTTIME``, отражает события
до какого-то момента из ``[T - age, T]``, где ``age`` — ``counters_max_age_ms`` раздела (период опроса диагностики рендера на
телефоне ≈ 250 мс, у стенда ПК 0; нет поля — порог ``denoise_reconcile_counters_max_age_ms``). Отсюда у разности
``delta_until_stop = at_stop - before`` две границы по записям журнала:

    наименьшая:  записей с ``t`` в ``(before, at_stop - age]``     (точно успели попасть в оба показания в нужном порядке)
    наибольшая:  записей с ``t`` в ``(before - age, at_stop]``     (могли попасть)

Отчёт внутри границ — ``ok``, вне — ``mismatch``. Число переключений зума селектор считает при приёме кадра, РАНЬШЕ, чем
эмитится ``zoom_plan_changed`` (до глубины упреждения): у этого счётчика обе границы расширены на
``denoise_reconcile_ingest_lead_ms`` (наименьшая начинается с ``before + lead``, наибольшая кончается на ``at_stop + lead``).

Вердикта нет (``not_compared`` у счётчика, причина названа), когда: журнал не покрывает ``[before - age, at_stop]`` (предыстория
короткая, журнал оборван); потеряны записи полосы, которая несёт отражаемые записи (события основы — основная очередь,
записи слоёв шумодава и обработки — полоса ``processing``); счётчик перезапускался внутри окна; значения нет в ``before`` или
``at_stop``; нет слоя журнала; проба плана зума не отдавала показание; шумодава не было. Общий вердикт — ``not_compared``,
если не сверено ничего.
"""

from __future__ import annotations

from bisect import bisect_right
from collections.abc import Sequence

from flight_recorder_config import Thresholds
from flight_recorder_denoise import DenoiseIndex, sub
from flight_recorder_log import Journal, int_field

COUNTER_NAMES = (
    "frames_folded", "frames_restarted", "frames_grid_carried", "frames_motion_unavailable", "frames_bypassed_no_noise",
    "gpu_fallback_resets", "soft_rebases", "keyframe_promotions", "translation_fallbacks", "zoom_plan_switches", "params_resolved",
)
# Причина записи ``processing_params``, которую считает счётчик ``params_resolved``: пересчёт параметров ISP.
RESOLVED_CAUSE = "resolved"
# Журналы до пакета F3 поля ``cause`` не писали. Имя входа в ``processing_params.changed``, которым они называли смену набора
# стадий ISP: запись, где оно единственное, — не пересчёт параметров (пересчёт всегда называет хотя бы один вход ключа).
STAGES_ONLY_CHANGE = "stages"
MOTION_REASONS = frozenset({"motion_unavailable", "motion_unreliable"})
ABSENT_PRESENCE = frozenset({"absent", "none", "off", "no_denoiser", "no_denoise"})  # значения presence «шумодава не было»

# Какому слою журнала принадлежит счётчик: без слоя в журнале есть только события основы (сбросы процессора и видеокарты).
BASE_EVENT_COUNTERS = frozenset({"frames_restarted", "frames_motion_unavailable", "frames_bypassed_no_noise", "gpu_fallback_resets"})
PROCESSING_COUNTERS = frozenset({"zoom_plan_switches", "params_resolved"})
# Семьи счётчиков: перезапуск шумодава обнуляет все его счётчики разом, а зум и параметры от шумодава не зависят.
ZOOM_COUNTERS = frozenset({"zoom_plan_switches"})
PARAMS_COUNTERS = frozenset({"params_resolved"})
DENOISER_COUNTERS = frozenset(COUNTER_NAMES) - ZOOM_COUNTERS - PARAMS_COUNTERS
NANOSECONDS_PER_MILLISECOND = 1e6


def is_params_resolve(record: dict) -> bool:
    """Запись ``processing_params`` — пересчёт параметров (его считает ``params_resolved``). Есть ``cause`` — решает он; нет (журнал до
    пакета F3) — запасное правило: не пересчёт только запись с единственным ``changed == ["stages"]``."""
    cause = record.get("cause")
    if cause is not None:
        return cause == RESOLVED_CAUSE
    return record.get("changed") != [STAGES_ONLY_CHANGE]


def mirrored_event_times(index: DenoiseIndex) -> dict[str, list[int]]:
    """Метки ``t`` записей, которые отражает каждый счётчик, по возрастанию. Счётчика без слоя здесь не отличить от нуля — это
    решает ``unavailable_layer_reason``."""
    restarts = index.cpu_restarts()
    times: dict[str, list[int]] = {
        "frames_folded": [frame["t"] for frame in index.frames if frame.get("outcome") == "folded"],
        "frames_restarted": [restart.t for restart in restarts],
        "frames_grid_carried": [frame["t"] for frame in index.frames if sub(frame, "fold").get("grid_carry") is True],
        "frames_motion_unavailable": [restart.t for restart in restarts if restart.reason in MOTION_REASONS],
        "frames_bypassed_no_noise": [restart.t for restart in restarts if restart.reason == "no_noise_model"],
        "gpu_fallback_resets": [reset.t for reset in index.gpu_resets()],
        "soft_rebases": [align["t"] for align in index.aligns if align.get("soft_rebase") is True],
        "keyframe_promotions": [align["t"] for align in index.aligns if align.get("promoted_keyframe") is True],
        "translation_fallbacks": [
            align["t"] for align in index.aligns if align.get("status") == "applied_image_fit" and align.get("model") == "translation"
        ],
        "zoom_plan_switches": [record["t"] for record in index.zoom_changes],
        "params_resolved": [record["t"] for record in index.params if is_params_resolve(record)],
    }
    return {name: sorted(values) for name, values in times.items()}


def unavailable_layer_reason(index: DenoiseIndex, name: str) -> str | None:
    """Причина, по которой счётчик журналом не определён (нужного слоя нет); ``None`` — определён."""
    if not index.layer_enabled and name not in BASE_EVENT_COUNTERS:
        return "нельзя сверить: нужный слой журнала (denoise) выключен"
    if not index.processing_zoom_enabled and name in PROCESSING_COUNTERS:
        return "нельзя сверить: нужный слой журнала (processing_zoom) выключен"
    return None


def count_between(times: Sequence[int], after_ns: int, until_ns: int) -> int:
    """Сколько меток в ``(after_ns, until_ns]`` (``times`` по возрастанию); окно перевёрнуто — 0."""
    if until_ns <= after_ns:
        return 0
    return bisect_right(times, until_ns) - bisect_right(times, after_ns)


def _non_negative_ms(value: object) -> float | None:
    """Неотрицательное конечное число миллисекунд (``bool`` числом не считается) или ``None``."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    return number if number >= 0 and number != float("inf") else None


def _ns(milliseconds: float) -> int:
    return round(milliseconds * NANOSECONDS_PER_MILLISECOND)


# ---- покрытие журнала ----


def journal_coverage(journal: Journal) -> tuple[int | None, int | None]:
    """Отрезок меток ``t``, который журнал заведомо покрывает: ``(начало, конец)``; неизвестная граница — ``None``.

    Начало — старт записи минус длина предыстории из ``header.config.prehistory_ms`` (до неё записей в файле нет, и их нехватка
    ничего не значит). Конец — итог ``footer.ended_ns`` у целого журнала; у оборванного — последняя запись минус период сброса
    на диск (``flush_interval_ms``): убитое приложение не успевает сбросить последние записи.
    """
    config = sub(journal.header, "config")
    started = journal.started_ns
    prehistory_ms = _non_negative_ms(config.get("prehistory_ms")) or 0.0
    start = None if started is None else started - _ns(prehistory_ms)
    last_record = max((record["t"] for record in journal.records), default=None)
    if journal.is_complete:
        ended = int_field(journal.footer or {}, "ended_ns")
        return start, ended if ended is not None else last_record
    flush_ms = _non_negative_ms(config.get("flush_interval_ms")) or 0.0
    return start, None if last_record is None else last_record - _ns(flush_ms)


def _coverage_reason(journal: Journal, needed_from: int, needed_to: int) -> str | None:
    start, end = journal_coverage(journal)
    if start is None or end is None:
        return "границы покрытия журнала неизвестны (нет started_ns в заголовке или нет записей)"
    if start > needed_from:
        return (
            f"журнал начинается на {(start - needed_from) / 1e6:.0f} мс позже, чем нужно сверке "
            "(предыстория короче окна: показание before снято раньше начала журнала)"
        )
    if end < needed_to:
        return f"журнал кончается на {(needed_to - end) / 1e6:.0f} мс раньше at_stop (оборван или обрезан)"
    return None


def _lane_loss_reason(index: DenoiseIndex, name: str) -> str | None:
    """Потеряны ли записи полосы, которая несёт записи этого счётчика (полоса ``processing`` и основная очередь)."""
    processing = index.lane_records_lost
    base = index.base_lane_records_lost
    # Сбросы процессора и видеокарты журнал даёт двумя путями (запись слоя и событие основы): без слоя — только событие основы.
    mixed = name in BASE_EVENT_COUNTERS
    needs_processing = not mixed or index.layer_enabled
    needs_base = mixed
    if needs_processing and processing:
        return f"полоса processing потеряла {processing} записей: журнал неполон"
    if needs_base and base:
        return f"основная очередь журнала потеряла {base} записей: события основы неполны"
    return None


# ---- перезапуск счётчиков ----


def _decreased(earlier: dict, later: dict) -> set[str]:
    """Счётчики, у которых показание ``later`` меньше ``earlier`` (оба значения есть): они перезапускались между снимками."""
    names = set()
    for name in COUNTER_NAMES:
        old, new = int_field(earlier, name), int_field(later, name)
        if old is not None and new is not None and new < old:
            names.add(name)
    return names


def _restarted_families(report: dict) -> tuple[frozenset[str], str | None]:
    """Счётчики, перезапущенные между ``before`` и ``at_stop``, и причина общего отказа (флаг без видимого перезапуска).

    Флаг ``counters_restarted`` у раздела один и описывает окно ``before..after``; какие именно счётчики перезапускались, видно по
    самим снимкам. Шумодав обнуляет все свои счётчики вместе (семья), зум и параметры — отдельно. Перезапуск после ``at_stop``
    (виден только в ``after``) разность до остановки не портит.
    """
    until_stop = _decreased(sub(report, "before"), sub(report, "at_stop"))
    after_stop = _decreased(sub(report, "at_stop"), sub(report, "after"))
    restarted: set[str] = set()
    for family in (DENOISER_COUNTERS, ZOOM_COUNTERS, PARAMS_COUNTERS):
        if family & until_stop:
            restarted |= family
    if report.get("counters_restarted") is True and not until_stop and not after_stop:
        return frozenset(), "counters_restarted=true, но по снимкам не видно, какие счётчики перезапускались: разности не проверить"
    return frozenset(restarted), None


# ---- сверка ----


def _entry(name: str, reported: int, whole: dict[str, int | None], absolute: dict) -> dict:
    return {
        "counter": name, "report": reported, "journal": None, "journal_min": None, "journal_max": None, "difference": None,
        "verdict": "not_compared", "ok": None, "whole_journal": whole[name], "at_stop_absolute": int_field(absolute, name),
    }


def _not_applicable_reason(report: dict, name: str, restarted: frozenset[str]) -> str | None:
    """Причина не сверять счётчик по данным ОТЧЁТА (слой журнала и потери полос проверяются отдельно)."""
    presence = report.get("presence")
    if name in DENOISER_COUNTERS and isinstance(presence, str) and presence in ABSENT_PRESENCE:
        return f"presence={presence}: шумодава в сценарии не было, его счётчики нулевые «по умолчанию»"
    if name in restarted:
        return "счётчик перезапускался внутри окна (значение после перезапуска меньше прежнего): разность занижена"
    before, at_stop = sub(report, "before"), sub(report, "at_stop")
    if name in ZOOM_COUNTERS and (before.get("zoom_plan_present") is False or at_stop.get("zoom_plan_present") is False):
        return "проба плана зума не отдавала показание (zoom_plan_present=false): 0 в снимке — «не знаем», а не «не было»"
    if int_field(before, name) is None or int_field(at_stop, name) is None:
        return "значения счётчика нет (или null) в before/at_stop отчёта"
    return None


def reconcile(index: DenoiseIndex, report: dict, thresholds: Thresholds, whole: dict[str, int | None]) -> dict:
    """Сверка счётчиков журнала с разделом ``denoiser`` отчёта (границы — в докстринге модуля)."""
    declared_age = _non_negative_ms(report.get("counters_max_age_ms"))
    age_ms = declared_age if declared_age is not None else float(thresholds.denoise_reconcile_counters_max_age_ms)
    lead_ms = float(thresholds.denoise_reconcile_ingest_lead_ms)
    result: dict = {
        "presence": report.get("presence"), "counters_max_age_ms": age_ms,
        "counters_max_age_source": "report" if declared_age is not None else "threshold", "ingest_lead_ms": lead_ms,
        "verdict": "not_compared", "reasons": [], "counters": [],
    }
    before, at_stop = sub(report, "before"), sub(report, "at_stop")
    start, stop = int_field(before, "boottime_ns"), int_field(at_stop, "boottime_ns")
    delta = sub(report, "delta_until_stop")
    if start is None or stop is None or not delta:
        result["reasons"].append("в разделе denoiser нет before/at_stop.boottime_ns или delta_until_stop")
        return result
    restarted, restart_failure = _restarted_families(report)
    if restart_failure is not None:
        result["reasons"].append(restart_failure)
        return result
    age_ns, lead_ns = _ns(age_ms), _ns(lead_ms)
    coverage_failure = _coverage_reason(index.journal, start - age_ns, stop)
    if coverage_failure is not None:
        result["reasons"].append(coverage_failure)
        return result

    times = mirrored_event_times(index)
    absolute = sub(report, "at_stop")
    for name in COUNTER_NAMES:
        reported = int_field(delta, name)
        if reported is None:
            continue  # счётчика нет в отчёте этой сборки
        entry = _entry(name, reported, whole, absolute)
        result["counters"].append(entry)
        reason = unavailable_layer_reason(index, name) or _not_applicable_reason(report, name, restarted) or _lane_loss_reason(index, name)
        if reason is not None:
            entry["reason"] = reason
            continue
        lead = lead_ns if name in ZOOM_COUNTERS else 0
        lowest = count_between(times[name], start + lead, stop - age_ns)
        highest = count_between(times[name], start - age_ns, stop + lead)
        nearest = min(max(reported, lowest), highest)  # число журнала, ближайшее к отчёту внутри границ
        entry.update(
            journal=nearest, journal_min=lowest, journal_max=highest, difference=nearest - reported,
            ok=lowest <= reported <= highest,
        )
        entry["verdict"] = "ok" if entry["ok"] else "mismatch"
    compared = [entry for entry in result["counters"] if entry["ok"] is not None]
    if any(entry["ok"] is False for entry in compared):
        result["verdict"] = "mismatch"
    elif compared:
        result["verdict"] = "ok"
    else:
        result["reasons"].append("ни один счётчик не сверен: у каждого свой отказ (см. reason у счётчиков)")
    return result
