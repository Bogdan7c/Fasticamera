"""Слои «Denoise & Motion» и «Обработка и зум» (сессия 04): индекс записей и общие помощники для команды ``denoise``,
разделов ``at``/``summary``/``anomalies`` и ``zones``.

Виды записей (точный словарь — ``crates/frame-journal/src/record/``; имена полей здесь — ДОГОВОР брифа сессии 04):

    denoise_frame      по одной на ОТПРАВЛЕННЫЙ шаг: политика, исход (сложен/начат заново/отказ), причина сброса, история, шум
    denoise_align      вердикт совмещения НА ВИДЕОКАРТЕ (после fence слота, через 1-3 кадра): статус, модель, плитки (24),
                       разбор выбора модели ``model_f_ratio``/``model_rss_perspective`` (px²; ``null`` — F-тест не считался;
                       порог — ``header.settings.denoise_model_f_threshold``). Это решения, а не входы
    processing_params  полное состояние обработки (уровни, белое, гамма, тон…) и повод записи ``cause``: resolved (пересчёт),
                       stages_changed (смена набора стадий), journal_file_start / layer_enabled (повтор камерой для нового файла / слоя)
    zoom_plan          план зума кадра видео (широкий/чёткий, кроп, шаг чтения)
    zoom_plan_changed  план сменился: откуда и куда
    stream_change      смена поколения потока (новый паспорт или поток неактивен)

и события основы (всегда при включённом журнале, E36): ``denoise_reset{seq,sensor_ns,reason,cause?}`` — сброс памяти
процессором, ``denoise_gpu_reset{seq,sensor_ns,usable_tiles,inlier_tiles,required_inliers}`` — вердикт видеокарты
«запасной сброс». Плюс сводки шейдеров стадий ``denoise_hot|denoise_temporal|denoise_readout|denoise_spatial``.

У кадра шумодава ДВЕ правды (E35): решение процессора (``denoise_frame``, пишется при отправке) и вердикт видеокарты
(``denoise_align``, пишется после fence). Связь между записями — ТОЛЬКО по ключу ``(seq, sensor_ns)``, не по порядку в
файле: вердикт видеокарты стоит в файле позже процессорных записей следующих кадров. Склейка двух правд — в
``flight_recorder_denoise_join``.

Любое поле может отсутствовать (разбор терпим к версии телефона): помощники возвращают ``None``, нечитаемые записи
считаются (``unreadable_records``), а не прячутся и не роняют разбор. Неизвестные виды записей считает ``Journal``.
Модуль только читает журнал и ничего не печатает.
"""

from __future__ import annotations

from bisect import bisect_left, bisect_right
from dataclasses import dataclass

from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_zones import ParsedSummary, parse_summary

DENOISE_LAYER_NAME = "denoise"  # имя слоя «Denoise & Motion» в header.layers
PROCESSING_ZOOM_LAYER_NAME = "processing_zoom"  # слой «Обработка и зум» (его записи сессии 04 идут той же полосой processing)
DENOISE_KINDS = ("denoise_frame", "denoise_align")
PROCESSING_KINDS = ("processing_params", "zoom_plan", "zoom_plan_changed", "stream_change")
DENOISE_SUMMARY_STAGES = ("denoise_hot", "denoise_temporal", "denoise_readout", "denoise_spatial")
PROCESSING_LANE = "processing"  # полоса записей слоёв шумодава и обработки; потеря — journal_records_lost{lane: processing}
BASE_LANE_LABELS = (None, "base", "main")  # ``lane`` потери основной очереди: у неё поле не пишется (``LossLane::Base`` скрыт)

# Исходы кадра шумодава, на которых у памяти есть смысл говорить об «истории» (на байпасе памяти нет).
HISTORY_OUTCOMES = frozenset({"folded", "restarted"})
GPU_RESET_STATUS = "fallback_reset"  # denoise_align.status: решатель сказал «сброс»
GPU_FALLBACK_ANCHOR_MISSING = "gpu_fallback_reset"  # denoise_frame.restart.anchor_missing: опоры нет из-за сброса на видеокарте
STAND_IN_RESTART_REASON = "motion_unavailable"  # причина-заменитель, под которой процессор узнаёт о сбросе на видеокарте (E35)
LAYER_OFF_NOTE = (
    f"слой {DENOISE_LAYER_NAME} выключен на этой записи (в header.layers его нет): покадровых записей шумодава нет, "
    "остались только события основы denoise_reset / denoise_gpu_reset (если были сбросы)"
)
PROCESSING_OFF_NOTE = f"слой {PROCESSING_ZOOM_LAYER_NAME} выключен на этой записи (в header.layers его нет): записей обработки и зума нет"
NANOSECONDS_PER_SECOND = 1e9
NANOSECONDS_PER_MILLISECOND = 1e6


def frame_key(record: dict) -> tuple[int, int] | None:
    """Ключ связи записи ``(seq, sensor_ns)`` или ``None``, если у записи нет одного из них (она не привязана к кадру)."""
    seq, sensor_ns = int_field(record, "seq"), int_field(record, "sensor_ns")
    return None if seq is None or sensor_ns is None else (seq, sensor_ns)


def sub(record: dict, name: str) -> dict:
    """Вложенный объект записи; нет или не объект — пустой словарь (чтение вглубь не падает)."""
    value = record.get(name)
    return value if isinstance(value, dict) else {}


def layer_enabled(journal: Journal, name: str) -> bool:
    layers = journal.header.get("layers")
    return isinstance(layers, list) and name in layers


def recording_window(journal: Journal) -> tuple[int, int | None] | None:
    """Окно записи по меткам ``t``: от первого ``record_start`` до последнего ``record_stop``.

    ``None`` — старта записи в журнале нет; конец ``None`` — стопа нет (запись оборвана), окно открыто.
    """
    starts = [r["t"] for r in journal.records if r.get("k") == "action" and r.get("action") == "record_start"]
    stops = [r["t"] for r in journal.records if r.get("k") == "action" and r.get("action") == "record_stop"]
    if not starts:
        return None
    return min(starts), (max(stops) if stops else None)


# ---- факты процессора и видеокарты в одном виде ----


@dataclass(frozen=True)
class CpuRestart:
    """Сброс памяти шумодава, который решил процессор (``denoise_frame{outcome: restarted}`` или base ``denoise_reset``).

    Богаче запись кадра (в ней есть ``anchor_missing`` и числа движения); base-событие используется, когда записи
    кадра нет (слой выключен или полоса ``processing`` потеряла запись): тогда этих полей нет и остаются ``None``.
    """

    seq: int
    sensor_ns: int
    t: int
    reason: str | None
    cause: str | None
    motion: str | None
    anchor_missing: str | None
    expected_error_px: float | None
    tolerance_px: float | None
    no_model: str | None
    from_frame_record: bool
    prehistory: bool

    @property
    def key(self) -> tuple[int, int]:
        return (self.seq, self.sensor_ns)

    def to_json(self) -> dict:
        return {
            "seq": self.seq, "sensor_ns": self.sensor_ns, "reason": self.reason, "cause": self.cause, "motion": self.motion,
            "anchor_missing": self.anchor_missing, "expected_error_px": self.expected_error_px, "tolerance_px": self.tolerance_px,
            "no_model": self.no_model, "source": "denoise_frame" if self.from_frame_record else "base_event",
        }


@dataclass(frozen=True)
class GpuReset:
    """Вердикт видеокарты «запасной сброс» кадра: ``denoise_align{status: fallback_reset}`` и/или base ``denoise_gpu_reset``."""

    seq: int
    sensor_ns: int
    t: int
    usable_tiles: int | None
    inlier_tiles: int | None
    required_inliers: int | None
    has_align_record: bool
    has_base_event: bool
    prehistory: bool

    @property
    def key(self) -> tuple[int, int]:
        return (self.seq, self.sensor_ns)

    @property
    def is_pipeline_follow_up(self) -> bool:
        """Хвост гонки конвейера, а не самостоятельное решение решателя.

        Слотов совмещения три. Когда один слот сказал «сброс», опора обнуляется, и слоты в полёте решатель даже не запускает —
        они отвечают «сброс» с нулями (``attempted_tiles = 0``, ``required_inliers = 0``; шейдер ``tile_solve_homography``, «защита
        от гонки конвейера»). Настоящий сброс несёт требуемое число согласных плиток (не нуль). Хвост — того же сброса, что
        предыдущий настоящий, и считать его вторым нельзя (иначе на каждый сброс приходится по два)."""
        return self.required_inliers == 0

    def to_json(self) -> dict:
        source = "both" if self.has_align_record and self.has_base_event else ("denoise_align" if self.has_align_record else "base_event")
        return {
            "seq": self.seq, "sensor_ns": self.sensor_ns, "usable_tiles": self.usable_tiles, "inlier_tiles": self.inlier_tiles,
            "required_inliers": self.required_inliers, "source": source,
        }


# ---- индекс ----


class DenoiseIndex:
    """Записи слоёв шумодава и обработки и события основы, разложенные по ключу кадра. Нечитаемое считается, а не прячется."""

    def __init__(self, journal: Journal) -> None:
        self.journal = journal
        self.layer_enabled = layer_enabled(journal, DENOISE_LAYER_NAME)
        self.processing_zoom_enabled = layer_enabled(journal, PROCESSING_ZOOM_LAYER_NAME)
        self.frames: list[dict] = []
        self.aligns: list[dict] = []
        self.reset_events: list[dict] = []  # base denoise_reset
        self.gpu_reset_events: list[dict] = []  # base denoise_gpu_reset
        self.params: list[dict] = []
        self.zoom_plans: list[dict] = []
        self.zoom_changes: list[dict] = []
        self.stream_changes: list[dict] = []
        self.lens_switches: list[dict] = []  # action{lens_switched}: у него может не быть seq
        self.stream_inactive_actions: list[dict] = []  # action{camera_stream_inactive}: тоже без seq
        self.lane_losses: list[dict] = []  # journal_records_lost{lane: processing}
        self.base_lane_losses: list[dict] = []  # journal_records_lost основной очереди (поля lane нет или base/main)
        self.summaries: dict[str, dict[int, list[ParsedSummary]]] = {stage: {} for stage in DENOISE_SUMMARY_STAGES}
        self.unreadable_records = 0  # записи без ключей кадра/исхода: пропущены, но посчитаны
        self.unreadable_summaries: list[str] = []  # причины нечитаемых сводок шумодава
        self._collect()
        self.frames.sort(key=lambda record: (record["sensor_ns"], record["seq"]))
        self.frames_by_key = {frame_key(record): record for record in self.frames}
        self.frames_by_sensor_ns: dict[int, list[dict]] = {}
        for record in self.frames:
            self.frames_by_sensor_ns.setdefault(record["sensor_ns"], []).append(record)
        self.aligns_by_sensor_ns: dict[int, list[dict]] = {}
        for record in self.aligns:
            self.aligns_by_sensor_ns.setdefault(record["sensor_ns"], []).append(record)
        self.aligns_by_key = {frame_key(record): record for record in self.aligns}
        self._frames_by_time = sorted(self.frames, key=lambda record: record["t"])  # для поиска кадров «рядом по времени»
        self._frame_times = [record["t"] for record in self._frames_by_time]
        self.zoom_plan_by_sensor_ns = {record["sensor_ns"]: record for record in self.zoom_plans if int_field(record, "sensor_ns") is not None}
        self.params.sort(key=lambda record: record["t"])
        self.zoom_changes.sort(key=lambda record: record["t"])
        self.stream_changes.sort(key=lambda record: record["t"])
        self.lens_switches.sort(key=lambda record: record["t"])
        self.stream_inactive_actions.sort(key=lambda record: record["t"])

    # ---- разбор ----

    def _collect(self) -> None:
        for record in self.journal.records:
            kind = record.get("k")
            if kind == "denoise_frame":
                self._keep(record, self.frames, require_str="outcome")
            elif kind == "denoise_align":
                self._keep(record, self.aligns, require_str="status")
            elif kind == "event":
                self._keep_event(record)
            elif kind == "action":
                if record.get("action") == "lens_switched":
                    self.lens_switches.append(record)
                elif record.get("action") == "camera_stream_inactive":
                    self.stream_inactive_actions.append(record)
            elif kind == "processing_params":
                self.params.append(record)
            elif kind == "zoom_plan":
                self.zoom_plans.append(record)
            elif kind == "zoom_plan_changed":
                self.zoom_changes.append(record)
            elif kind == "stream_change":
                self.stream_changes.append(record)  # ключа кадра у `stream_inactive` может не быть: это норма
            elif kind == "shader_summary" and record.get("stage") in DENOISE_SUMMARY_STAGES:
                self._keep_summary(record)

    def _keep(self, record: dict, target: list[dict], *, require_str: str | None = None) -> None:
        if frame_key(record) is not None and (require_str is None or str_field(record, require_str) is not None):
            target.append(record)
        else:
            self.unreadable_records += 1

    def _keep_event(self, record: dict) -> None:
        name = record.get("event")
        if name == "denoise_reset":
            self._keep(record, self.reset_events)  # причина — не ключ: событие без неё остаётся сбросом, причина «?»
        elif name == "denoise_gpu_reset":
            if frame_key(record) is not None:
                self.gpu_reset_events.append(record)
            else:
                self.unreadable_records += 1
        elif name == "journal_records_lost" and record.get("lane") == PROCESSING_LANE:
            self.lane_losses.append(record)
        elif name == "journal_records_lost" and record.get("lane") in BASE_LANE_LABELS:
            self.base_lane_losses.append(record)  # события основы (denoise_reset, denoise_gpu_reset) едут по основной очереди

    def _keep_summary(self, record: dict) -> None:
        parsed = parse_summary(record)
        if isinstance(parsed, str):
            self.unreadable_summaries.append(f"сводка {record.get('stage')} seq={record.get('seq')} не разобрана: {parsed}")
            return
        self.summaries[parsed.stage].setdefault(parsed.sensor_ns, []).append(parsed)

    # ---- простые запросы ----

    @property
    def lane_records_lost(self) -> int:
        """Сколько записей полосы ``processing`` потеряно по событиям (журнал сам об этом сообщил)."""
        return sum(int_field(record, "count") or 0 for record in self.lane_losses)

    @property
    def base_lane_records_lost(self) -> int:
        """Сколько записей основной очереди потеряно по событиям (события основы шумодава едут по ней)."""
        return sum(int_field(record, "count") or 0 for record in self.base_lane_losses)

    @property
    def has_denoise_records(self) -> bool:
        return bool(self.frames or self.aligns or self.reset_events or self.gpu_reset_events)

    def summary_of(self, stage: str, sensor_ns: int, variant: str | None = None) -> list[ParsedSummary]:
        """Сводки стадии кадра (вариантов может быть несколько; ``variant`` оставляет один)."""
        found = self.summaries.get(stage, {}).get(sensor_ns, [])
        return [item for item in found if variant is None or item.variant == variant]

    def frames_between_t(self, from_t: int, to_t: int) -> list[dict]:
        """Записи ``denoise_frame`` с меткой журнала ``t`` в ``[from_t, to_t]`` по возрастанию ``t``."""
        low = bisect_left(self._frame_times, from_t)
        high = bisect_right(self._frame_times, to_t)
        return self._frames_by_time[low:high]

    def cpu_restarts(self) -> list[CpuRestart]:
        """Сбросы памяти процессором по возрастанию ``(sensor_ns, seq)``: из записи кадра, а где её нет — из base-события."""
        restarts: dict[tuple[int, int], CpuRestart] = {}
        for event in self.reset_events:  # сначала события основы (всегда есть), потом запись кадра дополняет их
            restarts[frame_key(event)] = self._restart_of(event, event, from_frame=False)
        for frame in self.frames:
            if frame.get("outcome") == "restarted":
                restarts[frame_key(frame)] = self._restart_of(frame, sub(frame, "restart") or frame, from_frame=True)
        return sorted(restarts.values(), key=lambda restart: (restart.sensor_ns, restart.seq))

    def _restart_of(self, record: dict, details: dict, *, from_frame: bool) -> CpuRestart:
        return CpuRestart(
            seq=record["seq"], sensor_ns=record["sensor_ns"], t=record["t"],
            reason=str_field(details, "reason"), cause=str_field(details, "cause"), motion=str_field(details, "motion"),
            anchor_missing=str_field(details, "anchor_missing"),
            expected_error_px=_number(details.get("expected_error_px")), tolerance_px=_number(details.get("tolerance_px")),
            no_model=str_field(details, "no_model"), from_frame_record=from_frame, prehistory=self.journal.is_prehistory(record),
        )

    def gpu_resets(self) -> list[GpuReset]:
        """Сбросы на видеокарте по возрастанию ``(sensor_ns, seq)``: запись совмещения и base-событие одного кадра — ОДИН сброс."""
        merged: dict[tuple[int, int], dict] = {}
        for event in self.gpu_reset_events:
            merged.setdefault(frame_key(event), {})["event"] = event
        for align in self.aligns:
            if align.get("status") == GPU_RESET_STATUS:
                merged.setdefault(frame_key(align), {})["align"] = align
        resets = []
        for key, parts in merged.items():
            align, event = parts.get("align"), parts.get("event")
            numbers = align if align is not None else event
            # Предыстория — по времени ОТПРАВКИ кадра (запись denoise_frame), а не по метке вердикта: вердикт видеокарты приходит
            # через 1-3 кадра после fence, и у кадра на краю старта записи его метка уже после старта, а кадр — в предыстории.
            frame = self.frames_by_key.get(key)
            resets.append(
                GpuReset(
                    seq=key[0], sensor_ns=key[1], t=(align or event)["t"],
                    usable_tiles=int_field(numbers, "usable_tiles"), inlier_tiles=int_field(numbers, "inlier_tiles"),
                    required_inliers=int_field(numbers, "required_inliers"),
                    has_align_record=align is not None, has_base_event=event is not None,
                    prehistory=self.journal.is_prehistory(frame or align or event),
                )
            )
        return sorted(resets, key=lambda reset: (reset.sensor_ns, reset.seq))


def _number(value: object) -> float | None:
    """Конечное число или ``None`` (``null`` журнала — нечисло, ``bool`` числом не считается)."""
    if isinstance(value, bool) or not isinstance(value, (int, float)):
        return None
    number = float(value)
    return number if number == number and abs(number) != float("inf") else None


def number_of(record: dict, name: str) -> float | None:
    return _number(record.get(name))
