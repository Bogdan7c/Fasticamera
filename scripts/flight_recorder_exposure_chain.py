"""Цепочка автоматики экспозиции: «замер → предложение → ворота движка → запрос (номер) → первый кадр с номером».

Строится ТОЛЬКО явными ключами журнала (E2, FR40), без арифметики времени:

    ae_metering{seq, sensor_ns}                  замер измеренного кадра M
    ae_frame.proposal.measured_sensor_ns == M    предложение, опубликованное рендером по этому замеру
    ae_proposal_review.measured_sensor_ns == M   вердикт ворот движка
    ae_request{ticket, source.measured_sensor_ns == M}   запрос, который отправил движок (авто-источник)
    exposure_frame{ticket}                       кадры, снятые с этим запросом (эхо номера)

Роль запроса в цепочке (``chain_role``). Движок переотправляет запрос (тап, EV, ручные ISO и выдержка, смена потока), оставляя прежнее
предложение, поэтому у нескольких запросов один и тот же ``source.auto.measured_sensor_ns``. Вердикт ворот, замер и предложение
засчитываются ТОЛЬКО первому запросу, отправленному после вердикта (по метке ``t``): каждый вердикт ``ae_proposal_review`` уходит
ровно одному запросу с его замером. Роли: ``fresh`` — запрос взял вердикт (у него есть замер, ворота, предложение); ``resend`` —
повторная отправка того же замера (без вердикта; ``resend_causes`` — действия человека и команды в окне ``exposure_cause_window_ms``
вокруг запроса, пусто — причина не найдена); ``unreviewed`` — первый запрос с этим замером, но вердикта о нём в журнале нет (ушёл до
включения слоя или потерян); ``no_measurement`` — ручной запрос или авто без замера; ``repeat_only`` — только повтор FR36.
«Полные цепочки» считаются по различным предложениям — это ``fresh`` с замером, воротами, предложением и кадрами.

Задержка в кадрах (ТОЧНОЕ определение, на нём держатся стенды): ``латентность = frame_number первого кадра с номером запроса
минус frame_number якоря``, где якорь — ``ae_request.last_result`` (последний результат, который видел движок в момент отправки),
а ``frame_number`` обоих берётся из записей ``camera_frame``. Оба конца — Camera2-номера кадров, то есть задержка 1 — «следующий
же кадр после якоря уже снят с новым запросом». Первый кадр с номером — кадр с наименьшим ``(sensor_ns, seq)`` среди
``exposure_frame{ticket}``. Нет ``frame_number`` у одного из концов — запасной счёт по ``seq`` (якорь ищется по ``sensor_ns``
среди ``camera_frame``); якоря нет совсем (``last_result`` не записан или такого кадра нет) — задержка ``None``, а не догадка.
Номер кадра сквозной только внутри одной сессии камеры (переворот, повышение тёплой камеры начинают счёт заново), поэтому разность
называется, только если ЯКОРЬ найден среди ``camera_frame`` (по ``sensor_ns``, и его ``frame_number`` совпадает с записанным в запросе)
и на пути от якоря до первого кадра с номером номера кадров идут сплошь: шаг соседних кадров от 1 до
``exposure_latency_frame_number_step_max``. Иначе числа нет, а причина названа в ``latency_basis`` (``anchor_not_in_journal``,
``anchor_mismatch``, ``frame_numbers_not_continuous``, ``first_before_anchor``) — разность номеров через границу сессий была бы мусором.
Задержка считается ТОЛЬКО у запросов основной линии (``ae_request.line == "primary"``; поля нет в журнале старой сборки — основная). У тёплой
(``standby``) и вторичной (``secondary``) линий якоря ``last_result`` нет: кадры несут номер их запроса только после повышения тёплой камеры,
и «задержка от якоря» там не определена — ``latency_basis: "non_primary_line"``, в «не наблюдался»/«неизвестна» такие запросы не входят.
Повторы запроса FR36 (``cause: journal_file_start | layer_enabled``) в задержки не входят: их якорь — «сейчас», а не момент отправки.

Номера общие с тёплой и вторичной камерой и расходуются при отказе отправки: дырки в номерах и запрос без единого кадра — не
дефект, они считаются отдельно («не наблюдался») от «опоздал».
"""

from __future__ import annotations

import statistics
from bisect import bisect_left, bisect_right
from dataclasses import dataclass, field

from flight_recorder_config import Thresholds
from flight_recorder_denoise import frame_key, sub
from flight_recorder_exposure import CONTEXT_ACTIONS, EXPOSURE_ACTIONS, REPEAT_CAUSES, ThreeAIndex, request_exposure
from flight_recorder_log import int_field, str_field

LATENCY_BASIS_FRAME_NUMBER = "frame_number"
LATENCY_BASIS_SEQ = "seq"
ANCHOR_UNKNOWN = "anchor_unknown"  # у запроса нет last_result: задержку считать не от чего
FRAME_MISSING = "frame_missing"  # у первого кадра с номером нет camera_frame
ANCHOR_NOT_IN_JOURNAL = "anchor_not_in_journal"  # кадра-якоря среди camera_frame нет (до начала журнала, потерян)
ANCHOR_MISMATCH = "anchor_mismatch"  # у кадра с sensor_ns якоря другой frame_number, чем записан в запросе
NON_PRIMARY_LINE = "non_primary_line"  # запрос тёплой или вторичной линии: якоря нет, задержка не определена
PRIMARY_LINE = "primary"
FRESH, RESEND, UNREVIEWED, NO_MEASUREMENT, REPEAT_ONLY = "fresh", "resend", "unreviewed", "no_measurement", "repeat_only"
NUMBERS_NOT_CONTINUOUS = "frame_numbers_not_continuous"  # на пути от якоря до кадра номера прерываются: смена потока
FIRST_BEFORE_ANCHOR = "first_before_anchor"  # первый кадр с номером раньше якоря по времени сенсора


@dataclass(frozen=True)
class RequestChain:
    """Один запрос автоматики со всем, что к нему привязано по явным ключам."""

    ticket: int
    request: dict  # ae_request (настоящая отправка предпочтительнее повтора FR36)
    line: str  # линия запроса: primary | standby | secondary
    submitted: bool  # настоящая отправка (а не только повтор запроса в силе для нового файла журнала)
    measured_sensor_ns: int | None  # какой замер лёг в основу запроса (только авто-источник)
    metering: dict | None
    review: dict | None
    proposal_frame: dict | None  # ae_frame, на котором предложение опубликовано
    chain_role: str = ""  # fresh | resend | unreviewed | no_measurement | repeat_only (правило — в докстринге модуля)
    resend_causes: tuple[str, ...] = ()  # действия человека и команды рядом с переотправкой (имена), пусто — причина не найдена
    frames: list[dict] = field(default_factory=list)  # exposure_frame с этим номером, по возрастанию (sensor_ns, seq)
    latency_frames: int | None = None
    latency_basis: str | None = None  # frame_number | seq | anchor_unknown | frame_missing | no_frames

    @property
    def measurable(self) -> bool:
        """Задержку этого запроса вообще можно мерить: настоящая отправка основной линии."""
        return self.submitted and self.line == PRIMARY_LINE

    @property
    def first_frame(self) -> dict | None:
        return self.frames[0] if self.frames else None

    def to_json(self) -> dict:
        first = self.first_frame
        exposure_ns, iso = request_exposure(self.request)
        return {
            "ticket": self.ticket, "line": self.line, "submitted": self.submitted, "chain_role": self.chain_role, "resend_causes": list(self.resend_causes), "plan": self.request.get("plan"),
            "exposure_ns": exposure_ns, "iso": iso, "source": sub(self.request, "source").get("kind"),
            "anchor": self.request.get("last_result"), "measured_sensor_ns": self.measured_sensor_ns,
            "metering_verdict": None if self.metering is None else self.metering.get("verdict"),
            "review_verdict": None if self.review is None else self.review.get("verdict"),
            "proposal_seq": None if self.proposal_frame is None else self.proposal_frame["seq"],
            "first_frame_seq": None if first is None else first["seq"],
            "first_frame_sensor_ns": None if first is None else first["sensor_ns"],
            "frames": len(self.frames), "latency_frames": self.latency_frames, "latency_basis": self.latency_basis,
        }


def _latency(
    index: ThreeAIndex, camera_by_sensor_ns: dict[int, dict], sensor_times: list[int], request: dict, first_frame: dict | None, step_max: int
) -> tuple[int | None, str]:
    """Задержка в кадрах и чем она посчитана (определение и условия, при которых числа нет, — в докстринге модуля)."""
    if first_frame is None:
        return None, "no_frames"
    anchor = sub(request, "last_result")
    if not anchor:
        return None, ANCHOR_UNKNOWN
    first_camera = index.camera_by_key.get(frame_key(first_frame))
    if first_camera is None:
        return None, FRAME_MISSING
    anchor_camera = camera_by_sensor_ns.get(int_field(anchor, "sensor_ns"))
    if anchor_camera is None:
        return None, ANCHOR_NOT_IN_JOURNAL
    anchor_number, journal_number = int_field(anchor, "frame_number"), int_field(anchor_camera, "frame_number")
    if anchor_number is not None and journal_number is not None and anchor_number != journal_number:
        return None, ANCHOR_MISMATCH
    if first_camera["sensor_ns"] < anchor_camera["sensor_ns"]:
        return None, FIRST_BEFORE_ANCHOR
    path = index.camera_frames[bisect_left(sensor_times, anchor_camera["sensor_ns"]) : bisect_right(sensor_times, first_camera["sensor_ns"])]
    numbers = [int_field(record, "frame_number") for record in path]
    if all(number is not None for number in numbers):
        steps = [later - earlier for earlier, later in zip(numbers, numbers[1:])]  # type: ignore[operator]
        if any(step < 1 or step > step_max for step in steps):
            return None, NUMBERS_NOT_CONTINUOUS
        return numbers[-1] - numbers[0], LATENCY_BASIS_FRAME_NUMBER  # type: ignore[operator]
    return first_camera["seq"] - anchor_camera["seq"], LATENCY_BASIS_SEQ


def _claim_reviews(index: ThreeAIndex, requests: dict[int, dict]) -> dict[int, dict]:
    """``{номер запроса: ae_proposal_review}``: каждый вердикт ворот достаётся первому ещё не взявшему запросу с тем же замером,
    отправленному не раньше вердикта (по метке ``t``)."""
    by_measured: dict[int, list[dict]] = {}
    for request in requests.values():
        source = sub(request, "source")
        measured = int_field(source, "measured_sensor_ns") if source.get("kind") == "auto" else None
        if measured is not None and str_field(request, "cause") not in REPEAT_CAUSES:
            by_measured.setdefault(measured, []).append(request)
    claims: dict[int, dict] = {}
    for review in sorted(index.by_kind["ae_proposal_review"], key=lambda record: record["t"]):
        candidates = sorted(by_measured.get(review["measured_sensor_ns"], []), key=lambda request: (request["t"], request["ticket"]))
        taker = next((request for request in candidates if request["ticket"] not in claims and request["t"] >= review["t"]), None)
        if taker is not None:
            claims[taker["ticket"]] = review
    return claims


def _proposal_of(index: ThreeAIndex, review: dict, window_ms: float) -> dict | None:
    """Кадр обработки, опубликовавший предложение по замеру вердикта: ``ae_frame`` с этим замером, ближайший по метке ``t`` к вердикту
    в пределах окна ``window_ms``. Рендер публикует предложение и пишет ``ae_frame`` на потоке рендера, а вердикт пишет движок на
    своём потоке: на телефоне ``ae_frame`` стоит в файле на ~13 мкс ПОЗЖЕ вердикта, поэтому «не позже вердикта» не подходит."""
    published = [
        frame for frame in index.by_kind["ae_frame"]
        if int_field(sub(frame, "proposal"), "measured_sensor_ns") == review["measured_sensor_ns"]
        and abs(frame["t"] - review["t"]) <= window_ms * 1e6
    ]
    return min(published, key=lambda frame: abs(frame["t"] - review["t"]), default=None)


def build_chains(index: ThreeAIndex, thresholds: Thresholds) -> list[RequestChain]:
    """Цепочка на каждый номер запроса, который есть в журнале в виде ``ae_request``, по возрастанию номера."""
    camera_by_sensor_ns = {record["sensor_ns"]: record for record in index.camera_frames}
    sensor_times = [record["sensor_ns"] for record in index.camera_frames]
    meterings_by_sensor_ns = {record["sensor_ns"]: record for record in index.by_kind["ae_metering"]}
    requests = {ticket: index.standing_request(ticket) for ticket in sorted(index.requests_by_ticket)}
    claims = _claim_reviews(index, requests)  # type: ignore[arg-type]
    first_with_measured: dict[int, int] = {}  # замер -> номер самого раннего запроса с ним (по метке t)
    for request in sorted(requests.values(), key=lambda record: record["t"]):  # type: ignore[union-attr]
        source = sub(request, "source")
        if source.get("kind") == "auto" and int_field(source, "measured_sensor_ns") is not None and str_field(request, "cause") not in REPEAT_CAUSES:
            first_with_measured.setdefault(source["measured_sensor_ns"], request["ticket"])
    names = EXPOSURE_ACTIONS | CONTEXT_ACTIONS
    chains = []
    for ticket, request in requests.items():
        assert request is not None  # ключ словаря есть только у номеров с записью
        source = sub(request, "source")
        measured = int_field(source, "measured_sensor_ns") if source.get("kind") == "auto" else None
        repeat_only = str_field(request, "cause") in REPEAT_CAUSES
        review = claims.get(ticket)
        if repeat_only:
            role = REPEAT_ONLY
        elif measured is None:
            role = NO_MEASUREMENT
        elif review is not None:
            role = FRESH
        elif first_with_measured.get(measured) == ticket:
            role = UNREVIEWED
        else:
            role = RESEND
        causes = tuple(sorted({str(action.get("action")) for action in index.actions_near(request["t"], thresholds.exposure_cause_window_ms, names)})) if role == RESEND else ()
        frames = index.frames_by_ticket.get(ticket, [])
        line = str_field(request, "line") or PRIMARY_LINE
        if repeat_only:
            latency, basis = None, "not_submitted"
        elif line != PRIMARY_LINE:
            latency, basis = None, NON_PRIMARY_LINE
        else:
            latency, basis = _latency(index, camera_by_sensor_ns, sensor_times, request, frames[0] if frames else None, thresholds.exposure_latency_frame_number_step_max)
        chains.append(
            RequestChain(
                ticket=ticket, request=request, line=line, submitted=not repeat_only, measured_sensor_ns=measured,
                metering=meterings_by_sensor_ns.get(measured) if role in (FRESH, UNREVIEWED) and measured is not None else None,
                review=review, proposal_frame=None if review is None else _proposal_of(index, review, thresholds.exposure_cause_window_ms),
                chain_role=role, resend_causes=causes, frames=frames, latency_frames=latency, latency_basis=basis,
            )
        )
    return chains


def latency_summary(chains: list[RequestChain]) -> dict:
    """Распределение задержек настоящих отправок основной линии (тёплая и вторичная считаются отдельно, ``non_primary_line``): число, наименьшая, медиана, p95, наибольшая и гистограмма «кадров → запросов»."""
    values = sorted(chain.latency_frames for chain in chains if chain.measurable and chain.latency_frames is not None)
    histogram: dict[int, int] = {}
    for value in values:
        histogram[value] = histogram.get(value, 0) + 1
    p95 = None if not values else values[min(len(values) - 1, round(0.95 * (len(values) - 1)))]
    return {
        "count": len(values), "min": min(values, default=None), "median": statistics.median(values) if values else None,
        "p95": p95, "max": max(values, default=None), "histogram": dict(sorted(histogram.items())),
        "not_observed": sum(1 for chain in chains if chain.measurable and not chain.frames),
        "non_primary_line": sum(1 for chain in chains if chain.submitted and chain.line != PRIMARY_LINE),
        "unknown": sum(1 for chain in chains if chain.measurable and chain.frames and chain.latency_frames is None),
        "unknown_by_basis": _count_bases([chain.latency_basis for chain in chains if chain.measurable and chain.frames and chain.latency_frames is None]),
    }


def _count_bases(bases: list[str | None]) -> dict[str, int]:
    counts: dict[str, int] = {}
    for basis in bases:
        counts[str(basis)] = counts.get(str(basis), 0) + 1
    return dict(sorted(counts.items()))


# ---- запрошено и применено ----


@dataclass(frozen=True)
class RequestMismatch:
    """Кадры одного запроса, где камера применила не то, что просили: первый такой кадр и сколько их из скольких."""

    ticket: int
    seq: int
    sensor_ns: int
    requested_exposure_ns: int | None
    requested_iso: int | None
    applied_exposure_ns: int | None
    applied_iso: int | None
    shutter_error: float | None  # |применено - запрошено| / запрошено
    iso_error: float | None
    frames_mismatching: int
    frames_checked: int

    def to_json(self) -> dict:
        return {
            "ticket": self.ticket, "seq": self.seq, "sensor_ns": self.sensor_ns,
            "requested_exposure_ns": self.requested_exposure_ns, "requested_iso": self.requested_iso,
            "applied_exposure_ns": self.applied_exposure_ns, "applied_iso": self.applied_iso,
            "shutter_error": self.shutter_error, "iso_error": self.iso_error,
            "frames_mismatching": self.frames_mismatching, "frames_checked": self.frames_checked,
        }


def _relative_error(requested: int | None, applied: int | None) -> float | None:
    if requested is None or applied is None or requested <= 0:
        return None
    return abs(applied - requested) / requested


def find_mismatches(index: ThreeAIndex, chains: list[RequestChain], thresholds: Thresholds) -> list[RequestMismatch]:
    """Запросы сенсорного плана, у которых хоть один кадр применил выдержку или ISO вне допуска. Вендорский AE не сравнивается:
    выдержки и ISO в его запросе нет. Кадр без ``camera_frame`` или без чисел не судится (нечего сравнивать)."""
    found = []
    for chain in chains:
        requested_exposure, requested_iso = request_exposure(chain.request)
        if requested_exposure is None and requested_iso is None:
            continue
        first_bad: tuple[dict, int | None, int | None, float | None, float | None] | None = None
        checked = bad = 0
        for frame in chain.frames:
            applied = index.applied(frame_key(frame))
            if applied is None or (applied.exposure_ns is None and applied.iso is None):
                continue
            checked += 1
            shutter_error = _relative_error(requested_exposure, applied.exposure_ns)
            iso_error = _relative_error(requested_iso, applied.iso)
            outside = (shutter_error is not None and shutter_error > thresholds.exposure_mismatch_shutter_tolerance_fraction) or (
                iso_error is not None and iso_error > thresholds.exposure_mismatch_iso_tolerance_fraction
            )
            if outside:
                bad += 1
                if first_bad is None:
                    first_bad = (frame, applied.exposure_ns, applied.iso, shutter_error, iso_error)
        if first_bad is not None:
            frame, applied_exposure, applied_iso, shutter_error, iso_error = first_bad
            found.append(
                RequestMismatch(
                    ticket=chain.ticket, seq=frame["seq"], sensor_ns=frame["sensor_ns"], requested_exposure_ns=requested_exposure,
                    requested_iso=requested_iso, applied_exposure_ns=applied_exposure, applied_iso=applied_iso,
                    shutter_error=shutter_error, iso_error=iso_error, frames_mismatching=bad, frames_checked=checked,
                )
            )
    return found
