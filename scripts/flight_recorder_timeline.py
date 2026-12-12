"""Ось времени журнала: связь «время в файле ↔ пакет ↔ подача в кодер ↔ кадр камеры ↔ записи кадра» (решение E2).

Связь строится ТОЛЬКО явными записями журнала, арифметикой начала отсчёта она не восстанавливается:

    muxer_packet.file_pts_us  (время в файле)
        │  та же запись: raw_pts_us
        ▼
    encoder_submit.pts_ns     (совпадение по мкс, допуск на округление кодека; два кандидата — неоднозначность)
        │  та же запись: sensor_ns (+ seq)
        ▼
    camera_frame / video_step / video_step_gpu / shader_summary / screen_tick(shown_*)  — всё про один кадр

Модуль только читает журнал и ничего не печатает: потребители (anomalies, at, reconcile) сами решают,
как показать «нет связи» или «неоднозначно».
"""

from __future__ import annotations

import statistics
from bisect import bisect_left, bisect_right
from dataclasses import dataclass, field
from enum import StrEnum

from flight_recorder_config import MIN_INTERVALS_FOR_MEDIAN, Thresholds
from flight_recorder_log import Journal, int_field, str_field

LINK_OK = "linked"
LINK_NO_SUBMIT = "no_submit"
LINK_AMBIGUOUS = "ambiguous"

# Исходы тика экрана, на которых кадр камеры реально ушёл на стекло: ``presented`` (показ принят) и ``deferred``
# (показ отложен до конца работы GPU; на PC-стенде и при отложенном показе это ВСЕ показанные тики). Оба несут
# ``present_id`` и ``shown_seq`` (бриф сессии 01): считать показом только ``presented`` значит ослепнуть на экране.
SHOWN_TICK_OUTCOMES = frozenset({"presented", "deferred"})


@dataclass
class PacketLink:
    """Итог связи одного видеопакета с подачей в кодер."""

    packet: dict
    status: str
    submit: dict | None = None
    candidates: list[dict] = field(default_factory=list)  # при неоднозначности — все подходящие подачи


@dataclass
class FrameRecords:
    """Все записи одного кадра камеры (ключ — ``sensor_ns``)."""

    sensor_ns: int
    camera_frame: dict | None = None
    video_steps: list[dict] = field(default_factory=list)
    video_step_gpus: list[dict] = field(default_factory=list)
    submits: list[dict] = field(default_factory=list)
    shown_ticks: list[dict] = field(default_factory=list)  # screen_tick, на которых показан этот кадр
    shader_summaries: list[dict] = field(default_factory=list)  # shader_summary: сводки шейдерных стадий кадра

    @property
    def seq(self) -> int | None:
        for record in (self.camera_frame, *self.video_steps, *self.submits):
            value = int_field(record, "seq") if record else None
            if value is not None:
                return value
        return None


class Timeline:
    """Индексы журнала для быстрых запросов по кадру, пакету и подаче."""

    def __init__(self, journal: Journal, thresholds: Thresholds) -> None:
        self.journal = journal
        self._tolerance_ns = thresholds.pts_match_tolerance_ns
        self.frames: dict[int, FrameRecords] = {}
        self.seq_to_sensor_ns: dict[int, int] = {}
        self.queued_submits: list[dict] = []  # подачи, принятые кодером, по возрастанию pts_ns
        self.all_submits_by_pts: dict[int, list[dict]] = {}
        self.video_packets: list[dict] = []  # записанные видеопакеты, по возрастанию file_pts_us
        self.screen_ticks: list[dict] = []
        self.presented_by_present_id: dict[tuple[int, int], dict] = {}  # (swapchain_gen, present_id) -> screen_presented
        self._build_indexes()
        self.packet_links = [self._link_packet(packet) for packet in self.video_packets]
        # Подача → пакеты, однозначно с ней связанные. Подачи, на которые претендует неоднозначный пакет,
        # копим отдельно: «подача без пакета» про них говорить нельзя, у них спорный пакет есть.
        self.packets_of_submit: dict[int, list[dict]] = {}
        self.ambiguously_claimed_submit_ids: set[int] = set()
        for link in self.packet_links:
            if link.status == LINK_OK and link.submit is not None:
                self.packets_of_submit.setdefault(id(link.submit), []).append(link.packet)
            elif link.status == LINK_AMBIGUOUS:
                self.ambiguously_claimed_submit_ids.update(id(candidate) for candidate in link.candidates)
        self._link_by_packet_id = {id(link.packet): link for link in self.packet_links}

    # ---- построение индексов ----

    def _frame(self, sensor_ns: int) -> FrameRecords:
        return self.frames.setdefault(sensor_ns, FrameRecords(sensor_ns))

    def _build_indexes(self) -> None:
        for record in self.journal.records:
            kind = record.get("k")
            sensor_ns = int_field(record, "sensor_ns")
            if kind == "camera_frame" and sensor_ns is not None:
                self._frame(sensor_ns).camera_frame = record
                seq = int_field(record, "seq")
                if seq is not None:
                    self.seq_to_sensor_ns[seq] = sensor_ns
            elif kind == "video_step" and sensor_ns is not None:
                self._frame(sensor_ns).video_steps.append(record)
            elif kind == "video_step_gpu" and sensor_ns is not None:
                self._frame(sensor_ns).video_step_gpus.append(record)
            elif kind == "shader_summary" and sensor_ns is not None:
                self._frame(sensor_ns).shader_summaries.append(record)
            elif kind == "encoder_submit":
                self._index_submit(record, sensor_ns)
            elif kind == "muxer_packet":
                if record.get("track") == "video" and record.get("outcome") == "written":
                    if int_field(record, "file_pts_us") is not None and int_field(record, "raw_pts_us") is not None:
                        self.video_packets.append(record)
            elif kind == "screen_tick":
                self.screen_ticks.append(record)
        self.presented_by_present_id = index_timed_presents(self.journal.records)
        self.queued_submits.sort(key=lambda submit: submit["pts_ns"])
        self._queued_pts = [submit["pts_ns"] for submit in self.queued_submits]
        self.video_packets.sort(key=lambda packet: packet["file_pts_us"])
        for tick in self.screen_ticks:
            shown = self.sensor_ns_of_tick_shown(tick)
            if shown is not None:
                self._frame(shown).shown_ticks.append(tick)

    def _index_submit(self, record: dict, sensor_ns: int | None) -> None:
        pts_ns = int_field(record, "pts_ns")
        if pts_ns is None:
            return
        self.all_submits_by_pts.setdefault(pts_ns, []).append(record)
        if sensor_ns is not None:
            self._frame(sensor_ns).submits.append(record)
        if record.get("outcome") == "queued":
            self.queued_submits.append(record)

    def sensor_ns_of_tick_shown(self, tick: dict) -> int | None:
        """Какой кадр камеры показан на тике: по ``shown_sensor_ns``, иначе по ``shown_seq``."""
        direct = int_field(tick, "shown_sensor_ns")
        if direct is not None:
            return direct
        shown_seq = int_field(tick, "shown_seq")
        return None if shown_seq is None else self.seq_to_sensor_ns.get(shown_seq)

    # ---- связь пакет → подача ----

    def _link_packet(self, packet: dict) -> PacketLink:
        raw_ns = packet["raw_pts_us"] * 1000
        low = bisect_left(self._queued_pts, raw_ns - self._tolerance_ns)
        high = bisect_right(self._queued_pts, raw_ns + self._tolerance_ns)
        candidates = self.queued_submits[low:high]
        if not candidates:
            return PacketLink(packet, LINK_NO_SUBMIT)
        if len(candidates) > 1:
            return PacketLink(packet, LINK_AMBIGUOUS, candidates=candidates)
        return PacketLink(packet, LINK_OK, submit=candidates[0], candidates=candidates)

    def link_of(self, packet: dict) -> PacketLink:
        return self._link_by_packet_id[id(packet)]

    def packet_at_file_time(self, file_time_us: int, tolerance_us: int) -> dict | None:
        """Пакет, который на ``file_time_us`` на экране плеера: последний с ``file_pts_us`` не позже времени.

        ``tolerance_us`` — запас на округление при вводе времени (пользователь пишет секунды с 6 знаками).
        Время раньше первого пакета — пакета нет (``None``). Время после последнего пакета дальше одного
        его шага — тоже ``None``: это уже за концом видео, а не «последний кадр».
        """
        if not self.video_packets:
            return None
        pts_values = [packet["file_pts_us"] for packet in self.video_packets]
        index = bisect_right(pts_values, file_time_us + tolerance_us) - 1
        if index < 0:
            return None
        if index == len(pts_values) - 1 and index > 0:
            last_step = pts_values[index] - pts_values[index - 1]
            if file_time_us - pts_values[index] > last_step:
                return None
        return self.video_packets[index]

    # ---- кадр → всё остальное ----

    def sensor_ns_of(self, record: dict) -> int | None:
        """Кадр, к которому относится запись: по ``sensor_ns``, иначе по ``seq``, иначе по ``pts_ns`` подачи."""
        if record.get("k") == "screen_tick":
            return self.sensor_ns_of_tick_shown(record)  # у тика свой кадр — показанный, а не его собственный
        direct = int_field(record, "sensor_ns")
        if direct is not None:
            return direct
        seq = int_field(record, "seq")
        if seq is not None and seq in self.seq_to_sensor_ns:
            return self.seq_to_sensor_ns[seq]
        pts_ns = int_field(record, "pts_ns")
        if pts_ns is not None:
            submits = [s for s in self.all_submits_by_pts.get(pts_ns, []) if int_field(s, "sensor_ns") is not None]
            if len(submits) == 1:
                return int_field(submits[0], "sensor_ns")
        return None

    def frame(self, sensor_ns: int) -> FrameRecords | None:
        return self.frames.get(sensor_ns)

    def file_time_us_of_frame(self, sensor_ns: int) -> int | None:
        """Время кадра в файле по явной записи пакета (живая подача предпочтительна). Нет связи — ``None``."""
        frame = self.frames.get(sensor_ns)
        if frame is None:
            return None
        ordered = sorted(frame.submits, key=lambda submit: str_field(submit, "kind") != "live")
        for submit in ordered:
            packets = self.packets_of_submit.get(id(submit), [])
            if len(packets) == 1:
                return int(packets[0]["file_pts_us"])
        return None

    def present_of_tick(self, tick: dict) -> dict | None:
        """Запись ``screen_presented`` с реальным временем показа для тика (по ``swapchain_gen`` + ``present_id``)."""
        generation = int_field(tick, "swapchain_gen")
        present_id = int_field(tick, "present_id")
        if generation is None or present_id is None:
            return None
        return self.presented_by_present_id.get((generation, present_id))


def index_timed_presents(records: list[dict]) -> dict[tuple[int, int], dict]:
    """Записи ``screen_presented`` (время показа от драйвера) по ключу ``(swapchain_gen, present_id)``."""
    timed: dict[tuple[int, int], dict] = {}
    for record in records:
        if record.get("k") != "screen_presented":
            continue
        generation, present_id = int_field(record, "swapchain_gen"), int_field(record, "present_id")
        if generation is not None and present_id is not None:
            timed[(generation, present_id)] = record
    return timed


def timed_present_intervals(timed: dict[tuple[int, int], dict]) -> list[tuple[dict, dict, int]]:
    """Интервалы ``actual_ns`` между подряд идущими ``present_id`` одного ``swapchain_gen``: (прежний, текущий, нс).

    Берутся только пары, где время есть у ОБОИХ соседних id: интервал через id без записи (драйвер её не вернул)
    вдвое длиннее настоящего и ни о какой неровности не говорит.
    """
    pairs = []
    for (generation, present_id), previous in sorted(timed.items()):
        current = timed.get((generation, present_id + 1))
        if current is None:
            continue
        previous_ns, current_ns = int_field(previous, "actual_ns"), int_field(current, "actual_ns")
        if previous_ns is not None and current_ns is not None:
            pairs.append((previous, current, current_ns - previous_ns))
    return pairs


class PresentVerdict(StrEnum):
    """Что известно про показ тика экрана по записям ``screen_presented`` (время показа от драйвера)."""

    TIMED = "timed"  # время показа пришло: кадр был на стекле
    DROPPED_BY_COMPOSITOR = "dropped_by_compositor"  # времени нет, а соседние показы в 1 периоде: SurfaceFlinger кадр не показал
    UNKNOWN = "unknown"  # времени нет, причина неизвестна: показан ли кадр — не знаем
    NOT_YET_DRAINED = "not_yet_drained"  # после последней записи времени: хвост журнала, записи ещё не успели прийти
    NOT_APPLICABLE = "not_applicable"  # тик не показ (пропуск, сбой) или без present_id


@dataclass(frozen=True)
class DroppedPresent:
    """Показ, отброшенный композитором: тик и расстояние между соседними показами (≈ 1 период)."""

    tick: dict
    span_ns: int


@dataclass(frozen=True)
class PresentTimingCensus:
    """Перепись показов без времени от драйвера (Android хранит не больше 10 записей времени, SurfaceFlinger может отбросить кадр).

    ``shown_total`` — показанные тики с ``present_id`` БЕЗ хвоста (знаменатель «N из M»).
    """

    shown_total: int
    dropped: list[DroppedPresent]
    unknown: list[dict]
    not_yet_drained: int
    period_ns: float | None
    _verdicts: dict[int, PresentVerdict]  # id(тик) -> вердикт

    def verdict_of(self, tick: dict) -> PresentVerdict:
        return self._verdicts.get(id(tick), PresentVerdict.NOT_APPLICABLE)


def census_untimed_presents(journal: Journal) -> PresentTimingCensus:
    """Раскладывает показанные тики по вердиктам. Сравнение соседних ``present_id`` — только внутри одного ``swapchain_gen``.

    Правило «отброшен композитором»: у ``present_id`` k нет ``screen_presented``, а у k-1 и k+1 есть, и их
    ``actual_ns`` отстоят на один период (P = медиана интервалов между подряд идущими present_id). Остальные
    случаи без времени — ``UNKNOWN``, поштучно не аномалии (их считает предупреждение). Тики после последней
    записи времени журнала (по ``(swapchain_gen, present_id)``) — хвост, который просто не успели выгрузить.
    """
    timed = index_timed_presents(journal.records)
    intervals = [interval for _, _, interval in timed_present_intervals(timed)]
    period_ns = statistics.median(intervals) if len(intervals) >= MIN_INTERVALS_FOR_MEDIAN else None
    last_timed_key = max(timed, default=None)
    verdicts: dict[int, PresentVerdict] = {}
    dropped: list[DroppedPresent] = []
    unknown: list[dict] = []
    for tick in journal.records:
        generation, present_id = int_field(tick, "swapchain_gen"), int_field(tick, "present_id")
        if tick.get("k") != "screen_tick" or tick.get("outcome") not in SHOWN_TICK_OUTCOMES or generation is None or present_id is None:
            continue
        key = (generation, present_id)
        if key in timed:
            verdicts[id(tick)] = PresentVerdict.TIMED
        elif last_timed_key is not None and key > last_timed_key:
            verdicts[id(tick)] = PresentVerdict.NOT_YET_DRAINED
        else:
            span_ns = _span_between_neighbours_ns(timed, generation, present_id)
            if span_ns is not None and period_ns and round(span_ns / period_ns) == 1:
                verdicts[id(tick)] = PresentVerdict.DROPPED_BY_COMPOSITOR
                dropped.append(DroppedPresent(tick, span_ns))
            else:
                verdicts[id(tick)] = PresentVerdict.UNKNOWN
                unknown.append(tick)
    drained = sum(1 for verdict in verdicts.values() if verdict is PresentVerdict.NOT_YET_DRAINED)
    return PresentTimingCensus(len(verdicts) - drained, dropped, unknown, drained, period_ns, verdicts)


def _span_between_neighbours_ns(timed: dict[tuple[int, int], dict], generation: int, present_id: int) -> int | None:
    """``actual_ns(k+1) - actual_ns(k-1)``, если у обоих соседей есть время показа; иначе ``None``."""
    before, after = timed.get((generation, present_id - 1)), timed.get((generation, present_id + 1))
    if before is None or after is None:
        return None
    before_ns, after_ns = int_field(before, "actual_ns"), int_field(after, "actual_ns")
    return None if before_ns is None or after_ns is None else after_ns - before_ns
