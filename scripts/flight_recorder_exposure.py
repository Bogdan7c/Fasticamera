"""Слои «Exposure», «White Balance» и «Focus» (сессия 05): общий индекс записей автоматики 3A для команд ``exposure``,
``white``, ``focus``, разделов ``at``/``summary`` и проверок ``anomalies``.

Три слоя пишутся одной полосой ``three_a`` (E13: каждая запись — ровно одному слою) и читаются одним индексом
``ThreeAIndex``. Точный словарь записей — ``crates/frame-journal/src/record/three_a/`` (эталонные строки — тесты
``exposure_records``, ``white_focus_records``, ``three_a_base_records``):

    слой exposure:  ae_frame (кадр обработки рендера), ae_metering (замер ИЗМЕРЕННОГО кадра), ae_proposal_review (ворота
                    движка), ae_request (запрос с номером, принятый бэкендом), ae_point_released (снятие точки тапа),
                    exposure_frame (кадр камеры с эхом номера запроса и метки), плитки замера — ``shader_summary`` стадии
                    ``ae_tiles``;
    слой white:     white_frame (применённое рендером), white_state (удерживаемое белое движка), white_hint (оценка HAL);
    слой focus:     focus_frame (состояние AF и линзы кадра), focus_state (план и прогресс фокуса движка);
    основа (всегда): действия человека (``metering_point``, ``exposure_bias``, ``manual_exposure``, ``white_*``,
                    ``flicker_protection``, ``metering_period`` …) и события (``focus_failed``, ``white_take_refused``,
                    ``ae_measurement_failed``, ``exposure_stamp_lost``).

Связи — ТОЛЬКО явными ключами: кадр — ``(seq, sensor_ns)``, запрос — ``ticket`` (номер запроса, FR40), замер — ключ
измеренного кадра (у ``ae_metering`` это ``seq/sensor_ns`` ИЗМЕРЕННОГО кадра, а не кадра, на котором ответ получен).

Любое поле может отсутствовать (разбор терпим к версии телефона): помощники возвращают ``None``, нечитаемые записи
считаются (``unreadable_records``), а не прячутся. Модуль только читает журнал и ничего не печатает.
"""

from __future__ import annotations

import math
from dataclasses import dataclass

from flight_recorder_denoise import BASE_LANE_LABELS, frame_key, layer_enabled, sub
from flight_recorder_log import Journal, int_field, str_field

EXPOSURE_LAYER_NAME = "exposure"
WHITE_LAYER_NAME = "white"
FOCUS_LAYER_NAME = "focus"
THREE_A_LANE = "three_a"  # полоса записей трёх слоёв; потеря — journal_records_lost{lane: three_a}
EXPOSURE_KINDS = ("ae_frame", "ae_metering", "ae_proposal_review", "ae_request", "ae_point_released", "exposure_frame")
WHITE_KINDS = ("white_frame", "white_state", "white_hint")
FOCUS_KINDS = ("focus_frame", "focus_state")
THREE_A_KINDS = (*EXPOSURE_KINDS, *WHITE_KINDS, *FOCUS_KINDS)
AE_TILES_STAGE = "ae_tiles"  # стадия сводки: плитки статистики автоматики «как есть» (слой exposure)

# Причины записи ``ae_request``, которые НЕ новая отправка: повтор запроса в силе для нового файла журнала / после включения слоя (FR36).
REPEAT_CAUSES = frozenset({"journal_file_start", "layer_enabled"})
SUBMITTED_CAUSE = "submitted"

# Действия основы про экспозицию, белое и фокус (имена ``action``): по ним команды ищут «что сделал человек».
EXPOSURE_ACTIONS = frozenset({"metering_point", "metering_point_reset", "exposure_bias", "manual_exposure", "flicker_protection", "metering_period"})
WHITE_ACTIONS = frozenset({"white_take", "white_follow", "white_follow_speed", "white_follow_pause", "white_manual", "white_adjust", "white_resume_rule"})
# Действия основы про сцену и поток кадров, которые сами по себе меняют яркость и цвет кадра (зум, смена объектива, пауза и возобновление
# записи, фото в записи, фонарик): для НАЗЫВАНИЯ причины скачка. ``torch`` — выбор человека (off/on/auto); ``torch_auto_latched`` —
# системное действие: фонарик в Auto при старте записи сам зажёгся или нет (``lit``); причиной скачка он служит только при ``lit: true``
# (см. ``is_cause_action``).
CONTEXT_ACTIONS = frozenset(
    {"zoom", "lens_switched", "camera_stream_inactive", "first_live_frame", "photo_in_recording", "record_pause", "record_resume", "torch", "torch_auto_latched"}
)
TORCH_AUTO_LATCHED = "torch_auto_latched"
# События основы про автоматику: свои проверки разбирают их сами (серии, один сбой — одна находка), общий путь ``event:<имя>`` их пропускает.
STAMP_LOST_EVENT = "exposure_stamp_lost"
FOCUS_FAILED_EVENT = "focus_failed"
HANDLED_BASE_EVENTS = frozenset({STAMP_LOST_EVENT, FOCUS_FAILED_EVENT})

LAYER_OFF_NOTES = {
    EXPOSURE_LAYER_NAME: f"слой {EXPOSURE_LAYER_NAME} выключен на этой записи (в header.layers его нет): записей замера, предложений, запросов и кадров с эхом номера нет; остались кадры камеры (выдержка, ISO), действия человека и события основы",
    WHITE_LAYER_NAME: f"слой {WHITE_LAYER_NAME} выключен на этой записи (в header.layers его нет): записей белого нет; остались действия человека и события основы",
    FOCUS_LAYER_NAME: f"слой {FOCUS_LAYER_NAME} выключен на этой записи (в header.layers его нет): записей фокуса нет; остались действия человека и события основы (focus_failed)",
}
NANOSECONDS_PER_SECOND = 1e9
NANOSECONDS_PER_MILLISECOND = 1e6


# ---- числа ----


def log2_seconds_iso(exposure_ns: int | None, iso: int | None) -> float | None:
    """``log2(выдержка в секундах × ISO)`` — единица цели и замера автоматики (с·ISO); нет выдержки или ISO — ``None``."""
    if exposure_ns is None or iso is None or exposure_ns <= 0 or iso <= 0:
        return None
    return math.log2(exposure_ns / NANOSECONDS_PER_SECOND * iso)


def mired_of_kelvin(kelvin: float | None) -> float | None:
    """Mired из кельвинов (``белое движка`` пишется в K, ``белое рендера`` — в mired); нет значения — ``None``."""
    if kelvin is None or kelvin <= 0:
        return None
    return 1_000_000.0 / kelvin


def tag(record: dict, name: str, key: str = "kind") -> str | None:
    """Тег вложенного объекта записи (``{"kind": ...}``, у эха метки и перехода белого — ``{"state": ...}``)."""
    nested = sub(record, name)
    return str_field(nested, key)


# ---- индекс ----


@dataclass(frozen=True)
class AppliedExposure:
    """То, что камера применила на кадре: выдержка, ISO и их произведение в log2 с·ISO (по записи ``camera_frame``)."""

    seq: int
    sensor_ns: int
    frame_number: int | None
    exposure_ns: int | None
    iso: int | None

    @property
    def log2_s_iso(self) -> float | None:
        return log2_seconds_iso(self.exposure_ns, self.iso)


def is_cause_action(record: dict) -> bool:
    """Действие основы, которое индекс хранит как возможную причину скачка: про экспозицию, белое или контекст сцены.
    ``torch_auto_latched{lit: false}`` — «фонарик НЕ зажёгся»: яркость от него не менялась, причиной не служит."""
    name = record.get("action")
    if name == TORCH_AUTO_LATCHED:
        return record.get("lit") is True
    return name in EXPOSURE_ACTIONS or name in WHITE_ACTIONS or name in CONTEXT_ACTIONS


class ThreeAIndex:
    """Записи трёх слоёв автоматики, события основы и кадры камеры, разложенные по ключам."""

    def __init__(self, journal: Journal) -> None:
        self.journal = journal
        self.exposure_enabled = layer_enabled(journal, EXPOSURE_LAYER_NAME)
        self.white_enabled = layer_enabled(journal, WHITE_LAYER_NAME)
        self.focus_enabled = layer_enabled(journal, FOCUS_LAYER_NAME)
        self.by_kind: dict[str, list[dict]] = {kind: [] for kind in THREE_A_KINDS}
        self.camera_frames: list[dict] = []  # camera_frame с целыми seq и sensor_ns, по возрастанию (sensor_ns, seq)
        self.actions: list[dict] = []  # действия основы про экспозицию, белое, фокус и контекст сцены 
        self.events: dict[str, list[dict]] = {}  # события основы про автоматику (по имени)
        self.lane_losses: list[dict] = []  # journal_records_lost{lane: three_a}
        self.base_lane_losses: list[dict] = []  # потери основной очереди (по ней едут действия и события основы)
        self.ae_tiles: list[dict] = []  # shader_summary{stage: ae_tiles} (разбор — flight_recorder_zones)
        self.unreadable_records = 0  # записи без нужных ключей: пропущены, но посчитаны
        self._collect()
        self.camera_frames.sort(key=lambda record: (record["sensor_ns"], record["seq"]))
        self.camera_by_key = {frame_key(record): record for record in self.camera_frames}
        self.camera_by_seq = {record["seq"]: record for record in self.camera_frames}
        for kind in ("ae_frame", "ae_metering", "exposure_frame", "white_frame", "white_hint", "focus_frame"):
            self.by_kind[kind].sort(key=lambda record: (record["sensor_ns"], record["seq"]))
        for kind in ("ae_request", "ae_proposal_review", "ae_point_released", "white_state", "focus_state"):
            self.by_kind[kind].sort(key=lambda record: record["t"])
        self.ae_frames_by_key = {frame_key(record): record for record in self.by_kind["ae_frame"]}
        self.exposure_frames_by_key = {frame_key(record): record for record in self.by_kind["exposure_frame"]}
        self.white_frames_by_key = {frame_key(record): record for record in self.by_kind["white_frame"]}
        self.white_hints_by_key = {frame_key(record): record for record in self.by_kind["white_hint"]}
        self.focus_frames_by_key = {frame_key(record): record for record in self.by_kind["focus_frame"]}
        self.meterings_by_key = {frame_key(record): record for record in self.by_kind["ae_metering"]}
        self.reviews_by_measured: dict[int, list[dict]] = {}
        for record in self.by_kind["ae_proposal_review"]:
            self.reviews_by_measured.setdefault(record["measured_sensor_ns"], []).append(record)
        self.requests_by_ticket: dict[int, list[dict]] = {}
        for record in self.by_kind["ae_request"]:
            self.requests_by_ticket.setdefault(record["ticket"], []).append(record)
        self.frames_by_ticket: dict[int, list[dict]] = {}
        for record in self.by_kind["exposure_frame"]:
            ticket = int_field(record, "ticket")
            if ticket is not None:
                self.frames_by_ticket.setdefault(ticket, []).append(record)

    # ---- разбор ----

    def _collect(self) -> None:
        for record in self.journal.records:
            kind = record.get("k")
            if kind in self.by_kind:
                self._keep(kind, record)
            elif kind == "camera_frame":
                if frame_key(record) is not None:
                    self.camera_frames.append(record)
            elif kind == "action":
                if is_cause_action(record):
                    self.actions.append(record)
            elif kind == "event":
                self._keep_event(record)
            elif kind == "shader_summary" and record.get("stage") == AE_TILES_STAGE:
                self.ae_tiles.append(record)

    def _keep(self, kind: str, record: dict) -> None:
        keyed = kind in ("ae_frame", "ae_metering", "exposure_frame", "white_frame", "white_hint", "focus_frame")
        if keyed and frame_key(record) is None:
            self.unreadable_records += 1
        elif kind == "ae_request" and int_field(record, "ticket") is None:
            self.unreadable_records += 1
        elif kind == "ae_proposal_review" and int_field(record, "measured_sensor_ns") is None:
            self.unreadable_records += 1
        else:
            self.by_kind[kind].append(record)

    def _keep_event(self, record: dict) -> None:
        name = record.get("event")
        if name in HANDLED_BASE_EVENTS or name in ("white_take_refused", "ae_measurement_failed"):
            self.events.setdefault(name, []).append(record)
        elif name == "journal_records_lost" and record.get("lane") == THREE_A_LANE:
            self.lane_losses.append(record)
        elif name == "journal_records_lost" and record.get("lane") in BASE_LANE_LABELS:
            self.base_lane_losses.append(record)

    # ---- простые запросы ----

    @property
    def lane_records_lost(self) -> int:
        """Сколько записей полосы ``three_a`` потеряно по событиям (журнал сам об этом сообщил)."""
        return sum(int_field(record, "count") or 0 for record in self.lane_losses)

    @property
    def base_lane_records_lost(self) -> int:
        """Сколько записей основной очереди потеряно по событиям (действия и события основы едут по ней)."""
        return sum(int_field(record, "count") or 0 for record in self.base_lane_losses)

    def applied(self, key: tuple[int, int]) -> AppliedExposure | None:
        """Выдержка и ISO, которые камера применила на кадре ``key`` (``camera_frame``); кадра нет — ``None``."""
        record = self.camera_by_key.get(key)
        if record is None:
            return None
        return AppliedExposure(
            seq=record["seq"], sensor_ns=record["sensor_ns"], frame_number=int_field(record, "frame_number"),
            exposure_ns=int_field(record, "exposure_ns"), iso=int_field(record, "iso"),
        )

    def standing_request(self, ticket: int) -> dict | None:
        """Запись запроса номера ``ticket``: настоящая отправка предпочтительнее повтора FR36 (у повтора якорь «сейчас», а не при отправке)."""
        records = self.requests_by_ticket.get(ticket, [])
        for record in records:
            if str_field(record, "cause") == SUBMITTED_CAUSE:
                return record
        return records[0] if records else None

    def submitted_requests(self) -> list[dict]:
        """Настоящие отправки запросов (повторы FR36 не входят), по возрастанию времени записи."""
        return [record for record in self.by_kind["ae_request"] if str_field(record, "cause") not in REPEAT_CAUSES]

    def nearest_camera_frame(self, time_ns: int) -> dict | None:
        """Кадр камеры, чья метка ``t`` ближе всего к ``time_ns`` (для записей без ключа кадра: событий, запросов, состояний)."""
        if not self.camera_frames:
            return None
        return min(self.camera_frames, key=lambda record: abs(record["t"] - time_ns))

    def actions_near(self, time_ns: int, window_ms: float, names: frozenset[str] | None = None) -> list[dict]:
        """Действия человека с меткой ``t`` не дальше ``window_ms`` от ``time_ns`` (по желанию — только названные)."""
        half_ns = window_ms * NANOSECONDS_PER_MILLISECOND
        return [
            action for action in self.actions
            if abs(action["t"] - time_ns) <= half_ns and (names is None or action.get("action") in names)
        ]


def request_exposure(request: dict) -> tuple[int | None, int | None]:
    """``(exposure_ns, iso)``, которые запрос просил у сенсора; ``(None, None)`` у вендорского AE (``plan: vendor_auto``)."""
    if request.get("plan") != "sensor":
        return None, None
    return int_field(request, "exposure_ns"), int_field(request, "iso")


def describe_exposure(exposure_ns: int | None, iso: int | None) -> str:
    """Короткий текст «выдержка 8.33 мс, ISO 200» для находок и отчётов."""
    shutter = "н/д" if exposure_ns is None else f"{exposure_ns / NANOSECONDS_PER_MILLISECOND:.3f} мс"
    return f"выдержка {shutter}, ISO {'н/д' if iso is None else iso}"

