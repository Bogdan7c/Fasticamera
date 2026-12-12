"""Окно «в момент потери (по часам)» для команды ``lost``: что делали ВСЕ системы в момент потери кадра.

Кадр теряется в момент ``t`` события (часы BOOTTIME), а запись в файл, державшая в этот момент поток слива и замок,
принадлежит кадру, снятому на несколько кадров раньше (окно стабилизатора ~70 мс + задержка кодера): на телефоне это
6-8 кадров назад, вне окна соседей по времени сенсора. Поэтому подозреваемого ищем по ЧАСАМ: берём окно
``[t_потери − W, t_потери + хвост]`` и в нём все интервалы активности, пересекающиеся с окном:

    запись в файл ``[write_start_ns, +write_ns]`` (видео и звук), ожидание замка ``[write_start_ns − lock_wait_ns, write_start_ns]``,
    слив кодера: ожидание пакета ``[dequeued_ns − dequeue_wait_ns, dequeued_ns]``, занятость ``[dequeued_ns, +busy_ns]``,
    ожидание места в очереди записи и ожидание писателя, показ кодеру ``[t − present_call_ns, t]``, пакет в кодере
    ``[encoder_present.t, dequeued_ns]``, шаг видео: процессор ``[t шага − cpu_ns, t шага]``, видеокарта ``[t шага, +gpu_total_ns]``.

Интервал «выбивается», если он длиннее медианы своего журнала больше чем на ``lost_outlier_period_fraction`` периода
кадра. Главный подозреваемый — выброс с наибольшим превышением; называем и момент (относительно потери), и владельца:
кадр (``seq``) по связи пакет -> показ -> подача, для звука — ``raw_pts_us``. Глубина очереди записи — счётчик окна, не интервал.

Причинный порядок (настоящие потери 4K60): задержка кодера и ожидание очереди записи — СЛЕДСТВИЕ, они копят любую остановку
слива и поэтому всегда «больше» причины. Выброс получает ``role``:
    * ``consequence`` — ``encoder_latency`` у пакета, чей слив НЕ ждал кодек (``dequeue_wait_ns`` не выбивается: пакеты лежали
      готовыми), и ``writer_queue_wait``;
    * ``evidence`` — ожидание слива, подтверждающее задержку кодера того же пакета (кодек и правда медлил);
    * ``cause`` — всё остальное, включая задержку кодера, подтверждённую ожиданием слива.
Подозреваемый — ``cause`` с наибольшим превышением; одни следствия без причины подозреваемого не дают.
"""

from __future__ import annotations

import statistics
from bisect import bisect_left, bisect_right
from dataclasses import dataclass

from flight_recorder_config import MIN_INTERVALS_FOR_MEDIAN
from flight_recorder_log import int_field, str_field
from flight_recorder_speed import SpeedIndex
from flight_recorder_speed_frames import SUSPECT_GROUP_OF_METRIC, FrameSpeed


ROLE_CAUSE, ROLE_CONSEQUENCE, ROLE_EVIDENCE = "cause", "consequence", "evidence"


@dataclass(frozen=True)
class Activity:
    """Интервал активности системы: показатель, границы по часам BOOTTIME и владелец (кадр или пакет звука)."""

    metric: str
    start_ns: int
    end_ns: int
    seq: int | None = None
    sensor_ns: int | None = None
    raw_pts_us: int | None = None
    buffered_before_start: bool = False  # запись сброса пакетов, ждавших старта муксера

    @property
    def duration_ns(self) -> int:
        return self.end_ns - self.start_ns

    @property
    def median_key(self) -> str:
        """Звук судится по той же медиане, что видео: тот же замок и тот же файл."""
        return self.metric.removeprefix("audio_")


def _span(metric: str, start_ns: int, duration_ns: int | None, **owner) -> Activity | None:
    """Интервал ``[start, start + duration]``; нет длительности или она отрицательна (разъезд часов) — активности нет."""
    if duration_ns is None or duration_ns < 0:
        return None
    return Activity(metric, start_ns, start_ns + duration_ns, **owner)


def build_activities(index: SpeedIndex, rows: list[FrameSpeed]) -> list[Activity]:
    """Все интервалы активности журнала по возрастанию начала."""
    found: list[Activity | None] = []
    for row in rows:  # шаги видео
        frame = index.timeline.frame(row.sensor_ns)
        step = frame.video_steps[0] if frame and frame.video_steps else None
        if step is None:
            continue
        owner = {"seq": row.seq, "sensor_ns": row.sensor_ns}
        cpu_ns, gpu_ns = int_field(step, "cpu_ns"), row.metrics.get("gpu_total")
        found.append(None if cpu_ns is None else _span("cpu_total", step["t"] - cpu_ns, cpu_ns, **owner))
        found.append(None if gpu_ns is None else _span("gpu_total", step["t"], gpu_ns, **owner))
    for chain in index.chains:  # показ кодеру и путь пакета в кодере
        present = chain.present
        owner = {"seq": int_field(present, "seq"), "sensor_ns": present["sensor_ns"]}
        call_ns = int_field(present, "present_call_ns")
        found.append(None if call_ns is None else _span("encoder_present_call", present["t"] - call_ns, call_ns, **owner))
        if chain.output is not None:
            found.append(_span("encoder_latency", present["t"], chain.output["dequeued_ns"] - present["t"], **owner))
            handoff_ns = int_field(chain.output, "handoff_wait_ns") or 0
            if chain.write is not None and chain.write.get("buffered_before_start") is not True and str_field(chain.output, "write_mode") == "decoupled":
                start = chain.output["dequeued_ns"] + handoff_ns
                found.append(_span("writer_queue_wait", start, chain.write["write_start_ns"] - start, **owner))
    for output in index.outputs:  # слив кодера (владелец — кадр, если связь однозначна, иначе пакет)
        chain = index.chain_of_output(output)
        owner = {"seq": int_field(chain.present, "seq"), "sensor_ns": chain.present["sensor_ns"]} if chain else {"raw_pts_us": output["raw_pts_us"]}
        dequeued = output["dequeued_ns"]
        wait_ns = int_field(output, "dequeue_wait_ns")
        found.append(None if wait_ns is None else _span("drain_dequeue_wait", dequeued - wait_ns, wait_ns, **owner))
        found.append(_span("drain_busy", dequeued, int_field(output, "busy_ns"), **owner))
        handoff_ns = int_field(output, "handoff_wait_ns")
        found.append(None if handoff_ns is None else _span("writer_handoff_wait", dequeued, handoff_ns, **owner))
    for write in index.writes:  # запись в файл и замок (видео и звук)
        chain = index.chain_of_write(write)
        owner = {"seq": int_field(chain.present, "seq"), "sensor_ns": chain.present["sensor_ns"]} if chain else {"raw_pts_us": write["raw_pts_us"]}
        prefix = "" if write["track"] == "video" else "audio_"
        start = write["write_start_ns"]
        buffered = write.get("buffered_before_start") is True
        found.append(_span(f"{prefix}muxer_write", start, int_field(write, "write_ns"), buffered_before_start=buffered, **owner))
        lock_ns = int_field(write, "lock_wait_ns")
        found.append(None if lock_ns is None else _span(f"{prefix}muxer_lock_wait", start - lock_ns, lock_ns, buffered_before_start=buffered, **owner))
    return sorted((activity for activity in found if activity is not None), key=lambda activity: activity.start_ns)


class ClockActivities:
    """Активности журнала с медианами и выбросами; ответ «что шло в окне вокруг момента потери»."""

    def __init__(self, index: SpeedIndex, rows: list[FrameSpeed], limit_ns: float | None, period_ns: float | None) -> None:
        self._period_ns = period_ns
        self._limit_ns = limit_ns
        self._index = index
        self._activities = build_activities(index, rows)
        self._starts = [activity.start_ns for activity in self._activities]
        self._max_duration_ns = max((activity.duration_ns for activity in self._activities), default=0)
        started = index.journal.started_ns
        samples: dict[str, list[int]] = {}
        for activity in self._activities:
            if started is None or activity.start_ns >= started:  # предыстория (до «Запись») в «обычное» не входит
                samples.setdefault(activity.median_key, []).append(activity.duration_ns)
        self._dequeue_wait_ns: dict[tuple, int] = {
            (a.seq, a.raw_pts_us): a.duration_ns for a in self._activities if a.metric == "drain_dequeue_wait"
        }
        self.medians = {key: statistics.median(values) for key, values in samples.items() if len(values) >= MIN_INTERVALS_FOR_MEDIAN}

    def _in_window(self, low_ns: int, high_ns: int) -> list[Activity]:
        """Интервалы, пересекающие ``[low_ns, high_ns]`` (начало не позже конца окна, конец не раньше начала окна)."""
        last = bisect_right(self._starts, high_ns)
        first = bisect_left(self._starts, low_ns - self._max_duration_ns)  # начавшиеся раньше этого уже не дотянутся до окна
        return [a for a in self._activities[first:last] if a.end_ns >= low_ns]

    def _outlier(self, activity: Activity, lost_t: int) -> dict | None:
        median = self.medians.get(activity.median_key)
        if median is None or self._limit_ns is None or self._period_ns is None:
            return None
        excess = activity.duration_ns - median
        if excess <= self._limit_ns:
            return None
        return {
            "metric": activity.metric, "cause": SUSPECT_GROUP_OF_METRIC.get(activity.metric, activity.metric),
            "seq": activity.seq, "sensor_ns": activity.sensor_ns, "raw_pts_us": activity.raw_pts_us,
            "buffered_before_start": activity.buffered_before_start,
            "value_ns": activity.duration_ns, "median_ns": median, "excess_ns": excess, "period_share": excess / self._period_ns,
            "start_ns": activity.start_ns, "end_ns": activity.end_ns,
            "start_from_loss_ns": activity.start_ns - lost_t, "end_from_loss_ns": activity.end_ns - lost_t,
            "running_at_loss": activity.start_ns <= lost_t <= activity.end_ns,
        }

    def _assign_roles(self, outliers: list[dict]) -> dict | None:
        """Раздаёт ``role`` выбросам (см. докстринг модуля) и возвращает сводку следствий (``None`` — следствий нет)."""
        latency_owners = {(o["seq"], o["raw_pts_us"]) for o in outliers if o["metric"] == "encoder_latency"}
        median_wait = self.medians.get("drain_dequeue_wait")
        limit = self._limit_ns
        # Слив ждал кодек на этом пакете: его ожидание выбивается из медианы журнала, даже если интервал ожидания вышел за окно.
        waited_owners = {
            owner for owner, wait_ns in self._dequeue_wait_ns.items()
            if median_wait is not None and limit is not None and wait_ns - median_wait > limit
        }
        for outlier in outliers:
            owner = (outlier["seq"], outlier["raw_pts_us"])
            if outlier["metric"] == "encoder_latency":
                outlier["role"] = ROLE_CAUSE if owner in waited_owners else ROLE_CONSEQUENCE  # кодек медлил, только если слив ждал
            elif outlier["metric"] == "writer_queue_wait":
                outlier["role"] = ROLE_CONSEQUENCE
            elif outlier["metric"] == "drain_dequeue_wait" and owner in latency_owners:
                outlier["role"] = ROLE_EVIDENCE
            else:
                outlier["role"] = ROLE_CAUSE
        effects = [o for o in outliers if o["role"] == ROLE_CONSEQUENCE]
        if not effects:
            return None
        waits = [self._dequeue_wait_ns[key] for o in effects if (key := (o["seq"], o["raw_pts_us"])) in self._dequeue_wait_ns]
        return {
            "metrics": sorted({o["metric"] for o in effects}), "count": len(effects),
            "seqs": sorted(o["seq"] for o in effects if o["seq"] is not None),
            "max_value_ns": max(o["value_ns"] for o in effects), "max_dequeue_wait_ns": max(waits, default=None),
        }

    def report(self, lost_t: int, before_ns: int, after_ns: int) -> dict:
        """Раздел ``clock`` пункта ``lost``: окно, счёт активностей по показателям, глубина очереди, выбросы и подозреваемый."""
        low_ns, high_ns = lost_t - before_ns, lost_t + after_ns
        inside = self._in_window(low_ns, high_ns)
        by_metric: dict[str, dict] = {}
        for activity in inside:
            entry = by_metric.setdefault(activity.metric, {"count": 0, "max_ns": 0})
            entry["count"] += 1
            entry["max_ns"] = max(entry["max_ns"], activity.duration_ns)
        outliers = sorted((o for a in inside if (o := self._outlier(a, lost_t))), key=lambda o: -o["excess_ns"])
        consequences = self._assign_roles(outliers)
        depths = [d for output in self._index.outputs if low_ns <= output["dequeued_ns"] <= high_ns and (d := int_field(output, "queue_depth")) is not None]
        return {
            "t": lost_t, "window_from_loss_ns": [-before_ns, after_ns], "activities": len(inside), "by_metric": by_metric,
            "queue_depth_max": max(depths, default=None), "outliers": outliers, "consequences": consequences,
            "suspect": next((o for o in outliers if o["role"] == ROLE_CAUSE), None),
        }
