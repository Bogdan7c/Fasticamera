"""Слой «Stabilization & Gyro» (сессия 03): индекс записей слоя и общие помощники для команд ``stab``, ``stab-export``,
``stab-replay``, а также разделов ``at``/``summary``/``anomalies``.

Виды записей слоя (точный словарь — ``crates/frame-journal/src/record/stabilization/``):

    stab_config    настройки экземпляра стабилизатора (при создании и при старте записи), ``spec`` вложен объектом
    stab_input     на КАЖДЫЙ кадр, поданный стабилизатору: что подано и что увидел гироскоп (``push``)
    stab_frame     на каждый ВЫХОДНОЙ кадр: поправка, автозум, упор, окно look-ahead, горизонт
    gyro_samples   сырые отсчёты гироскопа (до 32 на запись; массив времён называется ``ts``, ``t`` занят меткой журнала; число отсчётов — длина ``ts``; ``count`` схемы 3 сверяется с ней, ``n`` не читается)
    stab_control   что случилось со стабилизатором (ориентация, сброс, смена кольца гироскопа)
    stab_grid      полная сетка искажения (только если включена в заголовке)

Связь ``stab_input`` <-> ``stab_frame`` — по ключу ``(instance, frame_id)``: выходной кадр отстаёт от входного на
глубину look-ahead, поэтому ``stab_frame`` стоит в файле НЕ рядом со своим ``stab_input``; ``seq`` у пары обязан
совпадать (расхождение — ``key_conflicts``, сбой журнала). С остальными записями журнала (кадр камеры, пакет файла)
выходной кадр связан по ``sensor_ns``/``seq`` обычной осью времени (``Timeline``).

Любое число с плавающей точкой в журнале может быть ``null`` (нечисло телефон пишет так): помощники ниже возвращают
``None`` и не падают, а потребитель сам решает, считать это сбоем или пропустить.
Модуль только читает журнал и ничего не печатает.
"""

from __future__ import annotations

import math
from bisect import bisect_left, bisect_right
from dataclasses import dataclass
from typing import NamedTuple

from flight_recorder_log import Journal, int_field, str_field

STAB_LAYER_NAME = "stabilization"  # имя слоя в header.layers
STAB_KINDS = ("stab_config", "stab_input", "stab_frame", "gyro_samples", "stab_control", "stab_grid")
LAYER_OFF_NOTE = "слой stabilization выключен на этой записи (в header.layers его нет): записей стабилизации нет, разбирать нечего"
# Операции stab_control, после которых очередь look-ahead опустошена или сброшена: у кадров перед ними выхода может не быть.
QUEUE_EMPTYING_OPS = frozenset({"reset", "dropped", "flush"})
NANOSECONDS_PER_SECOND = 1e9


# ---- безопасное чтение чисел ----


def finite_number(value: object) -> float | None:
    """Конечное число или ``None`` (``null`` журнала, строка, ``bool`` и бесконечность числом не считаются)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    return number if math.isfinite(number) else None


def number_field(record: dict, name: str) -> float | None:
    return finite_number(record.get(name))


def number_list(record: dict, name: str, length: int) -> tuple[float, ...] | None:
    """Массив из ``length`` конечных чисел или ``None``, если массива нет, длина другая или хоть один элемент не число."""
    values = record.get(name)
    if not isinstance(values, list) or len(values) != length:
        return None
    numbers = tuple(finite_number(value) for value in values)
    return None if any(number is None for number in numbers) else numbers  # type: ignore[return-value]


def child(record: dict, name: str) -> dict:
    """Вложенный объект записи; нет или не объект — пустой словарь (чтение вглубь не падает)."""
    value = record.get(name)
    return value if isinstance(value, dict) else {}


def vector_length(values: tuple[float, ...]) -> float:
    return math.sqrt(sum(value * value for value in values))


def to_degrees(radians: float | None) -> float | None:
    return None if radians is None else math.degrees(radians)


# ---- сырые отсчёты ----


class GyroPoint(NamedTuple):
    """Один сырой отсчёт гироскопа; ось ``None`` — в журнале стояло ``null`` (нечисло)."""

    ts: int
    x: float | None
    y: float | None
    z: float | None
    record_t: int  # метка журнала пачки, из которой отсчёт


@dataclass(frozen=True)
class GyroGap:
    """Промежуток между соседними отсчётами (по времени отсчёта): от ``from_ns`` до ``to_ns``."""

    from_ns: int
    to_ns: int
    record_t: int  # метка журнала пачки, где закончился промежуток

    @property
    def length_ns(self) -> int:
        return self.to_ns - self.from_ns


def gyro_points_of_record(record: dict) -> list[GyroPoint] | None:
    """Отсчёты пачки ``gyro_samples`` по порядку записи или ``None``, если массивы не сходятся.

    Число отсчётов — длина массива ``ts``. Поле ``n`` НЕ читается: в схемах 1–2 это было число отсчётов, а со схемы 3 это
    сквозной номер строки (E134), и число отсчётов переехало в ``count``. Длина массива одинакова в обеих схемах, поэтому
    схему знать не нужно (так же читает запись crate ``frame-journal``). Если ``count`` есть, он обязан совпасть с длиной.
    """
    times, xs, ys, zs = (record.get(name) for name in ("ts", "x", "y", "z"))
    arrays = (times, xs, ys, zs)
    if not all(isinstance(array, list) for array in arrays) or len({len(array) for array in arrays}) != 1:
        return None
    declared_count = record.get("count")
    if declared_count is not None and (isinstance(declared_count, bool) or declared_count != len(times)):
        return None
    if any(isinstance(ts, bool) or not isinstance(ts, int) for ts in times):
        return None
    return [GyroPoint(ts, finite_number(x), finite_number(y), finite_number(z), record["t"]) for ts, x, y, z in zip(times, xs, ys, zs)]


# ---- индекс слоя ----


class StabIndex:
    """Записи слоя и события стабилизации, разложенные по ключам связи. Нечитаемые записи считаются, а не прячутся."""

    def __init__(self, journal: Journal) -> None:
        self.journal = journal
        layers = journal.header.get("layers")
        self.layer_enabled = isinstance(layers, list) and STAB_LAYER_NAME in layers
        self.configs: list[dict] = []
        self.inputs: list[dict] = []
        self.frames: list[dict] = []
        self.gyro_records: list[dict] = []
        self.controls: list[dict] = []
        self.grid_count = 0
        self.degraded_events: list[dict] = []
        self.lane_losses: list[dict] = []  # journal_records_lost{lane: stabilization}
        self.points: list[GyroPoint] = []  # сырые отсчёты в порядке файла
        self.unreadable_records = 0  # записи слоя без нужных ключей/массивов: пропущены, но посчитаны
        self._collect()
        self.inputs_by_key = {(r["instance"], r["frame_id"]): r for r in self.inputs}
        self.frames_by_key = {(r["instance"], r["frame_id"]): r for r in self.frames}
        self.frames_by_sensor_ns: dict[int, list[dict]] = {}
        for frame in self.frames:
            self.frames_by_sensor_ns.setdefault(frame["sensor_ns"], []).append(frame)
        self.inputs_by_seq: dict[int, list[dict]] = {}
        for entered in self.inputs:
            self.inputs_by_seq.setdefault(entered["seq"], []).append(entered)
        self._points_by_time = sorted(self.points, key=lambda point: point.ts)
        self._times_sorted = [point.ts for point in self._points_by_time]

    # ---- разбор ----

    def _collect(self) -> None:
        handlers = {
            "stab_config": self._keep_config,
            "stab_input": self._keep_input,
            "stab_frame": self._keep_frame,
            "gyro_samples": self._keep_gyro,
            "stab_control": self._keep_control,
        }
        for record in self.journal.records:
            kind = record.get("k")
            if kind in handlers:
                handlers[kind](record)
            elif kind == "stab_grid":
                self.grid_count += 1
            elif kind == "event":
                self._keep_event(record)

    def _keep_if_keyed(self, record: dict, target: list[dict], names: tuple[str, ...]) -> None:
        if all(int_field(record, name) is not None for name in names):
            target.append(record)
        else:
            self.unreadable_records += 1

    def _keep_config(self, record: dict) -> None:
        self._keep_if_keyed(record, self.configs, ("instance",))

    def _keep_input(self, record: dict) -> None:
        keyed = all(int_field(record, name) is not None for name in ("instance", "frame_id", "seq", "sensor_ns"))
        # Отчёт о подаче (`push`) есть только у кадров, дошедших до стабилизатора (`ingest: pushed`); у `no_geometry` и
        # `bad_timing` его нет, и это не порча записи.
        reported = isinstance(record.get("push"), dict) and str_field(record["push"], "coverage") is not None
        if keyed and (reported or str_field(record, "ingest") not in (None, "pushed")):
            self.inputs.append(record)
        else:
            self.unreadable_records += 1

    def _keep_frame(self, record: dict) -> None:
        keyed = all(int_field(record, name) is not None for name in ("instance", "frame_id", "seq", "sensor_ns"))
        if keyed and str_field(record, "outcome") is not None:
            self.frames.append(record)
        else:
            self.unreadable_records += 1

    def _keep_control(self, record: dict) -> None:
        self._keep_if_keyed(record, self.controls, ("instance", "before_frame_id"))

    def _keep_gyro(self, record: dict) -> None:
        points = gyro_points_of_record(record)
        if points is None:
            self.unreadable_records += 1
            return
        self.gyro_records.append(record)
        self.points.extend(points)

    def _keep_event(self, record: dict) -> None:
        name = record.get("event")
        if name == "stabilization_degraded":
            self.degraded_events.append(record)
        elif name == "journal_records_lost" and record.get("lane") == STAB_LAYER_NAME:
            self.lane_losses.append(record)

    # ---- запросы ----

    @property
    def lane_records_lost(self) -> int:
        """Сколько записей слоя потеряно по событиям полосы (журнал сам об этом сообщил)."""
        return sum(int_field(record, "count") or 0 for record in self.lane_losses)

    def recording_window(self) -> tuple[int, int | None] | None:
        """Окно записи по меткам журнала ``t``: от первого ``action:record_start`` до последнего ``action:record_stop``.

        ``None`` — старта записи в журнале нет (окно неизвестно); конец ``None`` — стопа нет (запись оборвана), окно открыто.
        """
        starts = [r["t"] for r in self.journal.records if r.get("k") == "action" and r.get("action") == "record_start"]
        stops = [r["t"] for r in self.journal.records if r.get("k") == "action" and r.get("action") == "record_stop"]
        if not starts:
            return None
        return min(starts), (max(stops) if stops else None)

    @property
    def has_stab_records(self) -> bool:
        return bool(self.inputs or self.frames or self.points)

    @property
    def key_conflicts(self) -> list[tuple[dict, dict]]:
        """Пары ``stab_input``/``stab_frame`` с одним ``(instance, frame_id)``, но разным ``seq`` или повтором ключа."""
        conflicts = []
        for key, frame in self.frames_by_key.items():
            matched = self.inputs_by_key.get(key)
            if matched is not None and matched["seq"] != frame["seq"]:
                conflicts.append((matched, frame))
        return conflicts

    def duplicate_keys(self) -> int:
        """Сколько записей ``stab_input``/``stab_frame`` повторили чужой ключ (в журнале ключ уникален)."""
        return (len(self.inputs) - len(self.inputs_by_key)) + (len(self.frames) - len(self.frames_by_key))

    def instances(self) -> list[int]:
        found = {r["instance"] for r in (*self.configs, *self.inputs, *self.frames)}
        return sorted(found)

    def configs_of(self, instance: int) -> list[dict]:
        return [config for config in self.configs if config["instance"] == instance]

    def config_value(self, instance: int, name: str) -> object:
        """Поле ПОСЛЕДНЕЙ записи ``stab_config`` экземпляра (конфиг за жизнь экземпляра неизменен)."""
        configs = self.configs_of(instance)
        return configs[-1].get(name) if configs else None

    def look_ahead_frames_of(self, instance: int) -> int | None:
        """Глубина look-ahead экземпляра: из ``stab_config``, иначе наибольшее ``future_frames`` его выходных кадров."""
        configured = self.config_value(instance, "look_ahead_frames")
        if isinstance(configured, int) and not isinstance(configured, bool):
            return configured
        observed = [int_field(child(f, "look_ahead"), "future_frames") for f in self.frames if f["instance"] == instance]
        observed = [value for value in observed if value is not None]
        return max(observed) if observed else None

    def max_gyro_gap_ns(self, instance: int | None, fallback_ms: float) -> tuple[int, str]:
        """Допуск дыры гироскопа в нс и откуда он взят: ``spec.max_gyro_gap`` экземпляра (serde ``Duration``), иначе порог."""
        candidates = [instance] if instance is not None else self.instances()
        for candidate in candidates:
            spec = child(self.configs_of(candidate)[-1], "spec") if self.configs_of(candidate) else {}
            gap = spec.get("max_gyro_gap")
            if isinstance(gap, dict):
                seconds, nanos = int_field(gap, "secs"), int_field(gap, "nanos")
                if seconds is not None and nanos is not None and (seconds or nanos):
                    return seconds * 1_000_000_000 + nanos, "stab_config.spec.max_gyro_gap"
        return round(fallback_ms * 1e6), "порог stab_gyro_gap_ms"

    def points_between(self, from_ns: int, to_ns: int) -> list[GyroPoint]:
        """Сырые отсчёты со временем в ``[from_ns, to_ns]`` по возрастанию времени."""
        low = bisect_left(self._times_sorted, from_ns)
        high = bisect_right(self._times_sorted, to_ns)
        return self._points_by_time[low:high]

    def gyro_gaps(self, limit_ns: int) -> list[GyroGap]:
        """Промежутки БОЛЬШЕ ``limit_ns`` между соседними (по времени) отсчётами."""
        gaps = []
        for before, after in zip(self._points_by_time, self._points_by_time[1:]):
            if after.ts - before.ts > limit_ns:
                gaps.append(GyroGap(before.ts, after.ts, after.record_t))
        return gaps

    def repeated_sample_times(self) -> int:
        """Сколько отсчётов записано повторно: лишние экземпляры одного и того же времени ``ts`` по всему журналу."""
        return len(self.points) - len({point.ts for point in self.points})

    def gyro_order_violations(self) -> list[tuple[str, GyroPoint, GyroPoint]]:
        """Нарушения порядка в ФАЙЛЕ: ``("duplicate"|"backwards", предыдущий, этот)``. В журнале их быть не должно."""
        violations = []
        for before, after in zip(self.points, self.points[1:]):
            if after.ts == before.ts:
                violations.append(("duplicate", before, after))
            elif after.ts < before.ts:
                violations.append(("backwards", before, after))
        return violations
