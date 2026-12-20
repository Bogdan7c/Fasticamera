"""Аномалии слоя «Stabilization & Gyro» (сессия 03, E7): пороги из ``flight_recorder_thresholds.toml``, имена ``stab_*``.

    stab_clamp_run              серия кадров подряд с упором в край (``stab_frame.clamped``), не короче порога
    stab_fallback_grid          серия кадров с запасной тождественной сеткой (``grid_source = fallback_identity``): поворот НЕ применён
    stab_horizon_limit_run      серия кадров подряд с упором горизонта (``horizon.at_limit``), не короче порога
    stab_degraded_run           серия выходных кадров с деградацией (``outcome=degraded``) с причиной и дырой
    stab_gyro_gap               дыра в сырых отсчётах гироскопа дольше допуска; видел ли её стабилизатор (``push.coverage``)
    stab_gyro_order             дубль или шаг назад во времени у сырых отсчётов: в журнале этого быть не должно (сбой журнала)
    stab_correction_jump        поправка резко сменилась между соседними выходными кадрами (градусы на кадр) И заметно
                                сильнее, чем сам телефон повернулся за это время по сырым отсчётам гироскопа
    stab_non_finite_output      в выходной записи нечисло (``null`` на месте числа)
    stab_lane_records_lost      полоса слоя потеряла записи (``journal_records_lost{lane: stabilization}``)
    stab_input_without_output   кадр подан стабилизатору, а выхода нет (потерян в look-ahead)
    stab_output_without_input   выход есть, а подачи нет
    stab_key_mismatch           у пары вход/выход с одним ``frame_id`` разный ``seq``
    stab_key_extra_change       ключ потока приёма (``stab_input.stream``) сменился при той же камере и без остановки потока (sim-04d)
    stab_geometry_assumed       геометрия камеры придумана, а не из профиля (``geometry.source = assumed``), по камерам (sim-04d)

Допустимые «странности», которые НЕ аномалии: хвост входов без выхода в конце экземпляра и перед reset/dropped/flush
(в пределах глубины look-ahead + запаса), выходы, чей вход старше записанного окна предыстории, скачок поправки рядом
с операцией ``stab_control``. Если в журнале есть потери полосы слоя, находки «вход без выхода»/«выход без входа» и
дыры/порядок отсчётов НЕ считаются дефектом стабилизатора: первые становятся предупреждением, вторые получают пометку.
Слой выключен (``header.layers``) — все проверки молча пропускаются. Время аномалий — метка журнала; кадр — ключ записи.
"""

from __future__ import annotations

import math
from collections.abc import Callable
from dataclasses import dataclass

from flight_recorder_config import Thresholds
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_speed_anomalies import AnomalySink
from flight_recorder_stab import QUEUE_EMPTYING_OPS, GyroPoint, StabIndex, child, number_field, number_list
from flight_recorder_stab_key import find_stream_key_anomalies

LOSS_LABEL = " [в журнале есть потери полосы stabilization: это может быть дыра журнала, а не датчика]"


@dataclass(frozen=True)
class _Context:
    """Всё, что нужно проверкам: индекс, пороги, приёмник аномалий и список предупреждений."""

    index: StabIndex
    thresholds: Thresholds
    sink: AnomalySink
    warnings: list[str]


def find_stab_anomalies(journal: Journal, thresholds: Thresholds, sink: AnomalySink, warnings: list[str]) -> None:
    index = StabIndex(journal)
    if not index.layer_enabled:
        return
    context = _Context(index, thresholds, sink, warnings)
    if index.unreadable_records:
        warnings.append(f"слой stabilization: записей без ключей или с битыми массивами {index.unreadable_records}, пропущены")
    _frame_runs(context)
    _correction_jumps(context)
    _gyro_gaps(context)
    _gyro_order(context)
    _lane_losses(context)
    _orphans(context)
    _key_mismatches(context)
    find_stream_key_anomalies(journal, index.inputs, sink)  # ключ потока и источник геометрии (sim-04d)


# ---- серии выходных кадров ----


def _frames_by_instance(index: StabIndex) -> dict[int, list[dict]]:
    """Выходные кадры экземпляров по возрастанию ``frame_id`` (порядок файла для выхода не обязан быть строгим)."""
    grouped: dict[int, list[dict]] = {}
    for frame in index.frames:
        grouped.setdefault(frame["instance"], []).append(frame)
    return {instance: sorted(frames, key=lambda frame: frame["frame_id"]) for instance, frames in grouped.items()}


def _runs(frames: list[dict], same_run: Callable[[dict], object | None]) -> list[list[dict]]:
    """Серии подряд идущих (``frame_id`` +1) кадров, у которых ``same_run`` даёт одно и то же не-``None`` значение."""
    runs: list[list[dict]] = []
    current: list[dict] = []
    current_key: object | None = None
    for frame in frames:
        key = same_run(frame)
        continues = bool(current) and key is not None and key == current_key and frame["frame_id"] == current[-1]["frame_id"] + 1
        if continues:
            current.append(frame)
            continue
        if current:
            runs.append(current)
        current, current_key = ([frame], key) if key is not None else ([], None)
    if current:
        runs.append(current)
    return runs


def _frame_runs(context: _Context) -> None:
    thresholds, sink = context.thresholds, context.sink
    for frames in _frames_by_instance(context.index).values():
        for run in _runs(frames, lambda frame: True if frame.get("clamped") is True else None):
            if len(run) >= thresholds.stab_clamp_run_min_frames:
                margins = [m for m in (number_field(frame, "edge_margin_px") for frame in run) if m is not None]
                sink.add(
                    "stab_clamp_run", run[0],
                    f"упор в край {len(run)} кадров подряд (seq {run[0]['seq']}..{run[-1]['seq']}; порог не меньше {thresholds.stab_clamp_run_min_frames}), "
                    f"запас до края мин {'н/д' if not margins else f'{min(margins):.1f}'} px",
                )
        for run in _runs(frames, lambda frame: True if frame.get("grid_source") == "fallback_identity" else None):
            sink.add(  # любая серия — находка: запасная сетка означает, что даже нулевая поправка выходила за сенсор
                "stab_fallback_grid", run[0],
                f"запасная тождественная сетка {len(run)} кадров подряд (seq {run[0]['seq']}..{run[-1]['seq']}): стабилизация на них не применена",
            )
        for run in _runs(frames, lambda frame: True if child(frame, "horizon").get("at_limit") is True else None):
            if len(run) >= thresholds.stab_horizon_limit_run_min_frames:
                sink.add(
                    "stab_horizon_limit_run", run[0],
                    f"упор горизонта {len(run)} кадров подряд (seq {run[0]['seq']}..{run[-1]['seq']}; порог не меньше {thresholds.stab_horizon_limit_run_min_frames})",
                )
        for run in _runs(frames, lambda frame: str_field(frame, "reason") or "?" if frame.get("outcome") == "degraded" else None):
            sink.add("stab_degraded_run", run[0], _degraded_text(run))
        for run in _runs(frames, _non_finite_fields):
            sink.add("stab_non_finite_output", run[0], f"нечисло в выходной записи ({_non_finite_fields(run[0])}): {len(run)} кадров подряд, seq {run[0]['seq']}..{run[-1]['seq']}")


def _non_finite_fields(frame: dict) -> str | None:
    """Имена полей выхода с ``null`` вместо числа (через запятую) или ``None``, если все числа на месте."""
    broken = [name for name in ("auto_zoom", "crop_scale", "edge_margin_px", "angular_speed_rad_s", "grid_shift_max_px") if number_field(frame, name) is None]
    broken += [name for name in ("correction", "limiter") if number_list(frame, name, 3) is None]
    return ",".join(broken) if broken else None


def _degraded_text(run: list[dict]) -> str:
    first = run[0]
    gap_from, gap_to = int_field(first, "gap_from_ns"), int_field(first, "gap_to_ns")
    gap = "" if gap_from is None or gap_to is None else f", дыра гироскопа {(gap_to - gap_from) / 1e6:.1f} мс (ts {gap_from}..{gap_to})"
    return f"деградация стабилизации: причина {first.get('reason')}, выходных кадров {len(run)} (seq {first['seq']}..{run[-1]['seq']}){gap}"


# ---- скачок поправки ----

_Jump = tuple[dict, dict, float, float]  # (кадр до, кадр после, скачок в градусах, поворот телефона в градусах)


def _correction_jumps(context: _Context) -> None:
    """Скачки поправки между соседними кадрами; подряд идущие скачки — одна находка (серия), у её первого кадра.

    Скачок — аномалия, только если он больше порога И не объясняется движением телефона: поправка гасит поворот камеры,
    поэтому за кадр она законно меняется примерно на столько, на сколько повернулся телефон. Скачок больше
    ``stab_correction_jump_motion_ratio`` x поворот телефона (по сырым отсчётам между метками кадров) — картинка дёрнулась
    сильнее руки: это «стаб дрожит». Нет отсчётов на промежутке (начало журнала, дыра гироскопа) — скачок не судится:
    сравнить не с чем, а дыру и так находит ``stab_gyro_gap``.
    """
    index, limit_deg = context.index, context.thresholds.stab_correction_jump_deg_per_frame
    motion_ratio = context.thresholds.stab_correction_jump_motion_ratio
    slack = context.thresholds.stab_look_ahead_slack_frames
    for instance, frames in _frames_by_instance(index).items():
        reach = (index.look_ahead_frames_of(instance) or 0) + slack
        gap_limit_ns, _ = index.max_gyro_gap_ns(instance, context.thresholds.stab_gyro_gap_ms)
        control_ids = [c["before_frame_id"] for c in index.controls if c["instance"] == instance]
        jumps: list[_Jump] = []
        for before, after in zip(frames, frames[1:]):
            if after["frame_id"] != before["frame_id"] + 1 or before.get("outcome") != "ready" or after.get("outcome") != "ready":
                continue
            if any(abs(after["frame_id"] - control_id) <= reach for control_id in control_ids):
                continue  # рядом сброс/смена ориентации: поправка законно меняется
            vectors = number_list(before, "correction", 3), number_list(after, "correction", 3)
            if vectors[0] is None or vectors[1] is None:
                continue  # нечисло — отдельная аномалия stab_non_finite_output
            jump_deg = math.degrees(math.dist(vectors[0], vectors[1]))
            if jump_deg <= limit_deg:
                continue
            device_deg = _device_rotation_deg(index, before["sensor_ns"], after["sensor_ns"], gap_limit_ns)
            if device_deg is None:
                continue  # поворот телефона неизвестен: судить не по чему
            if jump_deg <= motion_ratio * device_deg:
                continue  # телефон сам повернулся на сравнимый угол: поправка честно гасит рывок
            jumps.append((before, after, jump_deg, device_deg))
        for series in _jump_series(jumps):
            first_before, first_after, first_jump, first_device = series[0]
            biggest = max(series, key=lambda jump: jump[2])
            context.sink.add(
                "stab_correction_jump", first_after,
                f"поправка сменилась на {first_jump:.2f}° за кадр (порог {limit_deg:g}°; seq {first_before['seq']} -> {first_after['seq']}), "
                f"а телефон повернулся на {first_device:.2f}° (допуск x{motion_ratio:g}); "
                f"скачков подряд {len(series)}, наибольший {biggest[2]:.2f}° при повороте телефона {biggest[3]:.2f}° "
                f"(до seq {series[-1][1]['seq']})",
            )


def _device_rotation_deg(index: StabIndex, from_ns: int | None, to_ns: int | None, gap_limit_ns: int) -> float | None:
    """Угол, на который телефон повернулся между метками двух кадров: интеграл |ω| по сырым отсчётам (градусы).

    Это верхняя оценка угла поворота (повороты в разные стороны складываются), поэтому детектор скорее промолчит, чем
    обвинит честную поправку. Отсчёты берутся с запасом в один шаг по обе стороны, а промежутки обрезаются по
    ``[from_ns, to_ns]``: иначе края промежутка (до 2,5 мс из 16,7 при 400 Гц) терялись бы. ``None`` — меток нет,
    отсчётов не хватает, чтобы покрыть промежуток, или внутри него дыра длиннее ``gap_limit_ns`` (через дыру скорость
    не интерполируется: что делал телефон в дыре, неизвестно).
    """
    if from_ns is None or to_ns is None or to_ns <= from_ns:
        return None
    reach_ns = to_ns - from_ns  # запас: не меньше одного шага гироскопа при любом разумном периоде кадра
    points = [p for p in index.points_between(from_ns - reach_ns, to_ns + reach_ns) if None not in (p.x, p.y, p.z)]
    if len(points) < 2 or points[0].ts > from_ns or points[-1].ts < to_ns:
        return None
    total_rad = 0.0
    for earlier, later in zip(points, points[1:]):
        overlap_ns = min(later.ts, to_ns) - max(earlier.ts, from_ns)
        if overlap_ns <= 0:
            continue
        if later.ts - earlier.ts > gap_limit_ns:
            return None
        speed = (math.hypot(earlier.x, earlier.y, earlier.z) + math.hypot(later.x, later.y, later.z)) / 2
        total_rad += speed * overlap_ns / 1e9
    return math.degrees(total_rad)


def _jump_series(jumps: list[_Jump]) -> list[list[_Jump]]:
    """Скачки, у которых «кадр после» одного — «кадр до» следующего, собираются в серии."""
    series: list[list[_Jump]] = []
    for jump in jumps:
        if series and series[-1][-1][1]["frame_id"] == jump[0]["frame_id"]:
            series[-1].append(jump)
        else:
            series.append([jump])
    return series


def _degrees_text(vector: tuple[float, ...]) -> str:
    return "[" + ", ".join(f"{math.degrees(value):.2f}" for value in vector) + "]°"


# ---- сырые отсчёты ----


def _loss_label(index: StabIndex) -> str:
    return LOSS_LABEL if index.lane_records_lost else ""


def _gyro_gaps(context: _Context) -> None:
    index = context.index
    limit_ns, source = index.max_gyro_gap_ns(None, context.thresholds.stab_gyro_gap_ms)
    windows = [(int_field(child(i, "push"), "window_from_ns"), int_field(child(i, "push"), "window_to_ns"), i) for i in index.inputs]
    windows = [(low, high, record) for low, high, record in windows if low is not None and high is not None and high > 0]  # 0 — «окно не посчитано»
    covered_from = min((low for low, _, _ in windows), default=None)
    covered_to = max((high for _, high, _ in windows), default=None)
    lives: dict[int, tuple[int, int]] = {}  # жизнь экземпляра по окнам его подач: [наименьшее начало, наибольший конец]
    for low, high, record in windows:
        old_low, old_high = lives.get(record["instance"], (low, high))
        lives[record["instance"]] = (min(old_low, low), max(old_high, high))
    outside = between_instances = 0
    for gap in index.gyro_gaps(limit_ns):
        if covered_from is None or covered_to is None or gap.to_ns < covered_from or gap.from_ns > covered_to:
            outside += 1  # дыра вне окон всех кадров (до первого или после последнего): стабилизатор её видеть не мог
            continue
        if not any(low <= gap.from_ns and gap.to_ns <= high for low, high in lives.values()):
            between_instances += 1  # перевзвод: старый экземпляр снят, новый ещё не создан, подписка на гироскоп была снята — не сбой
            continue
        covering = [record for low, high, record in windows if low < gap.to_ns and high > gap.from_ns]
        seen = [record for record in covering if child(record, "push").get("coverage") in ("gap", "no_samples")]
        verdict = _gap_verdict(covering, seen)
        anchor = (seen or covering or [None])[0]
        stub = anchor if anchor is not None else {"t": gap.record_t}
        context.sink.add(
            "stab_gyro_gap", stub,
            f"дыра в сырых отсчётах {gap.length_ns / 1e6:.1f} мс (ts {gap.from_ns}..{gap.to_ns}; допуск {limit_ns / 1e6:g} мс из {source}): {verdict}{_loss_label(index)}",
            frame_ref=anchor,
        )
    if between_instances:
        context.warnings.append(f"дыр в сырых отсчётах между экземплярами стабилизатора (перевзвод, подписка на гироскоп снята): {between_instances}, не сбой")
    if outside:
        context.warnings.append(f"дыр в сырых отсчётах вне окон всех кадров (до первого/после последнего): {outside}, не оценены")


def _gap_verdict(covering: list[dict], seen: list[dict]) -> str:
    if seen:
        reports = ", ".join(sorted({str(child(record, "push").get("coverage")) for record in seen}))
        return f"стабилизатор ВИДЕЛ её: на {len(seen)} из {len(covering)} кадров с этим интервалом push.coverage={reports} (первый seq {seen[0]['seq']})"
    if not covering:
        return "ни одно окно кадра не покрывает эту дыру: стабилизатор её не проверял"
    return f"стабилизатор НЕ ВИДЕЛ её: {len(covering)} кадров с окнами поверх дыры, у всех push.coverage=ok (первый seq {covering[0]['seq']})"


def _gyro_order(context: _Context) -> None:
    """Нарушения порядка сырых отсчётов: одна находка на пачку ``gyro_samples`` (а не на каждый отсчёт)."""
    index = context.index
    violations = index.gyro_order_violations()
    if not violations:
        return
    repeated = index.repeated_sample_times()  # сколько отсчётов записано повторно (даже если повтор не соседний в файле)
    ring_swapped = any(control.get("op") == "ring_swapped" for control in index.controls)
    by_batch: dict[int, list[tuple[str, GyroPoint, GyroPoint]]] = {}
    for violation in violations:
        by_batch.setdefault(violation[2].record_t, []).append(violation)
    for record_t, batch in by_batch.items():
        duplicates = sum(1 for kind, _, _ in batch if kind == "duplicate")
        backwards = len(batch) - duplicates
        first = batch[0]
        extra = " [в журнале была смена кольца гироскопа (ring_swapped): возможен законный возврат курсора]" if ring_swapped and backwards else ""
        context.sink.add(
            "stab_gyro_order", {"t": record_t},
            f"порядок сырых отсчётов нарушен в пачке: дублей времени {duplicates}, шагов назад {backwards} (первое: ts {first[1].ts} -> {first[2].ts}); "
            f"всего повторно записанных отсчётов в журнале {repeated} (каждый обязан быть один раз и по порядку){extra}{_loss_label(index)}",
        )


def _lane_losses(context: _Context) -> None:
    for record in context.index.lane_losses:
        context.sink.add(
            "stab_lane_records_lost", record,
            f"полоса stabilization потеряла {record.get('count')} записей: стабилизация на этом отрезке описана неполно, повтор по нему недостоверен",
        )


# ---- пары вход/выход ----


def _orphans(context: _Context) -> None:
    index, slack = context.index, context.thresholds.stab_look_ahead_slack_frames
    findings: list[tuple[str, dict, str]] = []
    for instance in index.instances():
        findings.extend(_orphans_of_instance(index, instance, slack))
    if index.lane_records_lost:
        if findings:  # потери полосы объясняют недостающие пары: не дефект стабилизатора, а предупреждение
            context.warnings.append(f"вход без выхода/выход без входа: {len(findings)} находок не считаются аномалиями — в журнале потеряно записей полосы stabilization: {index.lane_records_lost}")
        return
    for kind, record, text in findings:
        context.sink.add(kind, record, text)


def _orphans_of_instance(index: StabIndex, instance: int, slack: int) -> list[tuple[str, dict, str]]:
    reach = (index.look_ahead_frames_of(instance) or 0) + slack
    inputs = sorted((r for r in index.inputs if r["instance"] == instance and r.get("ingest") == "pushed"), key=lambda r: r["frame_id"])
    output_ids = {frame["frame_id"] for frame in index.frames if frame["instance"] == instance}
    last_output = max(output_ids, default=None)
    exempt_ids: set[int] = set()
    for control in index.controls:
        if control["instance"] == instance and control.get("op") in QUEUE_EMPTYING_OPS:
            exempt_ids.update(range(control["before_frame_id"] - reach, control["before_frame_id"]))
    missing = [record for record in inputs if record["frame_id"] not in output_ids]
    is_tail = [last_output is None or record["frame_id"] > last_output for record in missing]
    interior = [record for record, tailed in zip(missing, is_tail) if not tailed and record["frame_id"] not in exempt_ids]
    tail = [record for record, tailed in zip(missing, is_tail) if tailed and record["frame_id"] not in exempt_ids]
    findings: list[tuple[str, dict, str]] = []
    for run in _id_runs(interior):
        findings.append(("stab_input_without_output", run[0], f"кадр подан стабилизатору, а выхода нет: {len(run)} кадров (seq {run[0]['seq']}..{run[-1]['seq']}, frame_id {run[0]['frame_id']}..{run[-1]['frame_id']}) — потерян в look-ahead"))
    if len(tail) > reach:  # хвост допустим в пределах глубины look-ahead + запаса; больше — выход оборвался раньше конца
        extra = tail[reach:]
        findings.append(("stab_input_without_output", extra[0], f"в конце экземпляра {instance} {len(tail)} кадров подано без выхода (допустимо не больше {reach}: look-ahead + запас); seq {tail[0]['seq']}..{tail[-1]['seq']}"))
    first_input = inputs[0]["frame_id"] if inputs else None
    for frame in sorted((f for f in index.frames if f["instance"] == instance), key=lambda f: f["frame_id"]):
        known = (instance, frame["frame_id"]) in index.inputs_by_key
        predates = first_input is not None and frame["frame_id"] < first_input  # вход старше записанного окна предыстории
        if not known and not predates:
            findings.append(("stab_output_without_input", frame, f"выходной кадр без подачи: seq {frame['seq']} frame_id {frame['frame_id']} (stab_input с таким ключом нет)"))
    return findings


def _id_runs(records: list[dict]) -> list[list[dict]]:
    runs: list[list[dict]] = []
    for record in records:
        if runs and record["frame_id"] == runs[-1][-1]["frame_id"] + 1:
            runs[-1].append(record)
        else:
            runs.append([record])
    return runs


def _key_mismatches(context: _Context) -> None:
    for entered, produced in context.index.key_conflicts:
        context.sink.add(
            "stab_key_mismatch", produced,
            f"у кадра frame_id {produced['frame_id']} вход и выход с разным seq: stab_input seq={entered['seq']}, stab_frame seq={produced['seq']}",
        )
    duplicates = context.index.duplicate_keys()
    if duplicates:
        context.warnings.append(f"слой stabilization: повторов ключа (instance, frame_id) у stab_input/stab_frame: {duplicates}")
