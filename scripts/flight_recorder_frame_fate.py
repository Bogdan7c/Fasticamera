"""Судьба кадра камеры (sim-04d): у каждого кадра, дошедшего до видеопути, должна быть запись о том, что с ним стало.

Судьба — это ОДНО из:

    ``video_step``        кадр дошёл до шага видео (любой исход шага: сбой шага — тоже судьба, он назван в ``outcome``);
    ``frame_lost``        потерян со скоростью (по ``seq`` ИЛИ по ``sensor_ns``: часть потерь ключа ``seq`` не несёт);
    ``frame_discarded``   выброшен видеопутём сознательно (``flight_recorder_discard``);
    ``frame_skipped``     пропущен намеренно (кадр серии или вспышки, замещён более новым в фото-видоискателе).

Аномалия ``frame_without_fate``: у кадра есть ``camera_frame``, а судьбы нет — он исчез между камерой и шагом видео без единой
записи (так было на сменах камеры до sim-04d). Подряд идущие номера собираются в один пункт.

Судим только там, где шаг ОБЯЗАН быть (``required_windows``):

  * запись видео — от границы ``record_start`` до границы ``record_stop`` (поле ``boundary_ns``, метка сенсора; нет поля — берётся
    ``t`` действия: оно на той же оси времени), вне пауз ``record_pause`` .. ``record_resume``; окно по времени сенсора;
  * сцена — от ``scene_started.first_sequence`` до ``scene_ended.last_seq`` по НОМЕРАМ кадров (время сенсора на смене потока
    не монотонно: кадр нового потока бывает «раньше» последнего кадра прежнего);
  * до записи и вне записи шаги видео не обязаны быть (видеопуть может быть не взведён) — там судьбу не требуем.

Хвост журнала, где кадры ещё не дошли до шага (номера больше номера последнего ``video_step``), не аномалия. Нет ни одного
``video_step`` — точки отсчёта хвоста нет, и проверка не судит (шаг не доказал, что видеопуть вообще работал).

Чего журнал СТАРОЙ сборки (без ``pace_records`` в заголовке) не показывает: кадры серии с брекетингом и кадр разового запроса
со вспышкой видеопуть отпускает без шага (``viewfinder_frame_role`` в ``render-loop``), а в ``camera_frame`` происхождения запроса
нет. Такой кадр, снятый ВО ВРЕМЯ записи, выглядит как кадр без судьбы; сомнение называется в тексте пункта, когда рядом есть
действие ``photo_in_recording``. Новые сборки называют такие кадры ``frame_skipped``.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from flight_recorder_discard import OVERFLOW_REASON, DiscardedFrame, cause_text, discarded_frames, overflow_place_of, place_text
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_pace import SKIPPED_EVENT

KIND_WITHOUT_FATE = "frame_without_fate"
FRAME_LOST_EVENT = "frame_lost"
# Действия записи, из которых строится окно видео.
RECORD_START, RECORD_PAUSE, RECORD_RESUME, RECORD_STOP = "record_start", "record_pause", "record_resume", "record_stop"
PHOTO_IN_RECORDING = "photo_in_recording"
# Запас (нс) вокруг фото во время записи: кадр без судьбы в нём может быть кадром серии или вспышки, которые видеопуть отпускает без шага.
PHOTO_NEIGHBOURHOOD_NS = 500_000_000


class _Sink(Protocol):
    def add(self, kind: str, record: dict, text: str, *, frame_ref: dict | None = None) -> None: ...


# ---- окно, где шаг обязан быть ----


@dataclass(frozen=True)
class RequiredWindows:
    """Где шаг видео обязан быть: отрезки по времени сенсора ``[от, до)`` (видео) или отрезок номеров ``[от, до]`` (сцена)."""

    sensor_segments: tuple[tuple[int, int | None], ...] = ()  # ``до = None`` — запись не закрыта
    seq_range: tuple[int, int | None] | None = None  # ``до = None`` — конец сцены не записан

    def contains(self, seq: int, sensor_ns: int) -> bool:
        if self.seq_range is not None:
            first, last = self.seq_range
            return seq >= first and (last is None or seq <= last)
        return any(low <= sensor_ns and (high is None or sensor_ns < high) for low, high in self.sensor_segments)

    @property
    def is_known(self) -> bool:
        return self.seq_range is not None or bool(self.sensor_segments)


def _boundary_ns(action: dict) -> int:
    """Граница действия на оси времени сенсора: ``boundary_ns``, нет поля (старые журналы) — ``t`` действия (та же ось)."""
    explicit = int_field(action, "boundary_ns")
    return explicit if explicit is not None else action["t"]


def required_windows(journal: Journal) -> RequiredWindows:
    """Окно обязательных шагов журнала; записи в журнале нет (нет ``record_start`` / ``scene_started``) — окно неизвестно."""
    if journal.is_scene:
        return _scene_window(journal)
    return _video_window(journal)


def _scene_window(journal: Journal) -> RequiredWindows:
    started = next((r for r in journal.records if r.get("k") == "event" and r.get("event") == "scene_started"), None)
    first = None if started is None else int_field(started, "first_sequence")
    if first is None:
        return RequiredWindows()
    ended = next((r for r in journal.records if r.get("k") == "event" and r.get("event") == "scene_ended"), None)
    return RequiredWindows(seq_range=(first, None if ended is None else int_field(ended, "last_seq")))


def _video_window(journal: Journal) -> RequiredWindows:
    segments: list[tuple[int, int | None]] = []
    opened_at: int | None = None
    started = False
    for record in journal.records:
        if record.get("k") != "action":
            continue
        name = record.get("action")
        if name == RECORD_START and not started:
            started, opened_at = True, _boundary_ns(record)
        elif not started:
            continue
        elif name == RECORD_PAUSE and opened_at is not None:
            segments.append((opened_at, _boundary_ns(record)))
            opened_at = None
        elif name == RECORD_RESUME and opened_at is None:
            opened_at = _boundary_ns(record)
        elif name == RECORD_STOP:
            if opened_at is not None:
                segments.append((opened_at, _boundary_ns(record)))
            return RequiredWindows(sensor_segments=tuple(segments))
    if opened_at is not None:
        segments.append((opened_at, None))  # запись не закрыта (журнал оборван): хвост отсечёт последний шаг видео
    return RequiredWindows(sensor_segments=tuple(segments))


# ---- индекс судеб ----


@dataclass(frozen=True)
class FrameFate:
    """Что журнал знает о судьбе одного кадра."""

    video_steps: int
    lost_reasons: tuple[str, ...]
    discards: tuple[DiscardedFrame, ...]
    skip_reasons: tuple[str, ...]
    overflow_places: tuple[str, ...]

    @property
    def exists(self) -> bool:
        return bool(self.video_steps or self.lost_reasons or self.discards or self.skip_reasons)


class FateIndex:
    """Шаги видео, потери, выбросы и пропуски журнала по ``seq`` и по ``sensor_ns`` (одним проходом)."""

    def __init__(self, journal: Journal) -> None:
        self._steps_by_seq: dict[int, int] = {}
        self._lost_by_seq: dict[int, list[str]] = {}
        self._lost_by_sensor: dict[int, list[str]] = {}
        self._discards_by_seq: dict[int, list[DiscardedFrame]] = {}
        self._discards_by_sensor: dict[int, list[DiscardedFrame]] = {}
        self._skips_by_seq: dict[int, list[str]] = {}
        self._places_by_seq: dict[int, list[str]] = {}
        self._places_by_sensor: dict[int, list[str]] = {}
        for record in journal.records:
            kind = record.get("k")
            if kind == "video_step" and (seq := int_field(record, "seq")) is not None:
                self._steps_by_seq[seq] = self._steps_by_seq.get(seq, 0) + 1
            elif kind == "event" and record.get("event") == FRAME_LOST_EVENT:
                reason = str_field(record, "reason") or "причина не указана"
                self._keep(self._lost_by_seq, int_field(record, "seq"), reason)
                self._keep(self._lost_by_sensor, int_field(record, "sensor_ns"), reason)
                if (place := overflow_place_of(record)) is not None:
                    self._keep(self._places_by_seq, int_field(record, "seq"), place)
                    self._keep(self._places_by_sensor, int_field(record, "sensor_ns"), place)
            elif kind == "event" and record.get("event") == SKIPPED_EVENT:
                self._keep(self._skips_by_seq, int_field(record, "seq"), str_field(record, "reason") or "причина не указана")
        for item in discarded_frames(journal):
            self._keep(self._discards_by_seq, item.seq, item)
            self._keep(self._discards_by_sensor, item.sensor_ns, item)
        self.last_step_seq = max(self._steps_by_seq, default=None)

    @staticmethod
    def _keep(target: dict, key: int | None, value: object) -> None:
        if key is not None:
            target.setdefault(key, []).append(value)

    def fate_of(self, seq: int | None, sensor_ns: int) -> FrameFate:
        lost = [*self._lost_by_seq.get(seq, []), *self._lost_by_sensor.get(sensor_ns, [])]
        discards = [*self._discards_by_seq.get(seq, []), *self._discards_by_sensor.get(sensor_ns, [])]
        unique_discards = tuple({id(item): item for item in discards}.values())  # одно событие с обоими ключами — одна запись
        skips = tuple(dict.fromkeys(self._skips_by_seq.get(seq, [])))
        places = tuple(dict.fromkeys([*self._places_by_seq.get(seq, []), *self._places_by_sensor.get(sensor_ns, [])]))
        return FrameFate(self._steps_by_seq.get(seq, 0), tuple(dict.fromkeys(lost)), unique_discards, skips, places)


# ---- кадры без судьбы ----


@dataclass(frozen=True)
class FatelessRun:
    """Подряд идущие номера кадров без судьбы."""

    frames: tuple[dict, ...]  # записи ``camera_frame``

    @property
    def first(self) -> dict:
        return self.frames[0]

    @property
    def last(self) -> dict:
        return self.frames[-1]


def _camera_frames(journal: Journal) -> list[dict]:
    """``camera_frame`` с целыми ``seq`` и ``sensor_ns`` по возрастанию ``seq`` (повтор номера — первая запись)."""
    by_seq: dict[int, dict] = {}
    for record in journal.records:
        if record.get("k") == "camera_frame" and int_field(record, "seq") is not None and int_field(record, "sensor_ns") is not None:
            by_seq.setdefault(record["seq"], record)
    return [by_seq[seq] for seq in sorted(by_seq)]


def fateless_frames(journal: Journal) -> list[dict]:
    """Кадры в окне обязательных шагов (без хвоста), у которых судьбы нет."""
    windows = required_windows(journal)
    index = FateIndex(journal)
    if not windows.is_known or index.last_step_seq is None:
        return []
    return [
        frame
        for frame in _camera_frames(journal)
        if frame["seq"] <= index.last_step_seq
        and windows.contains(frame["seq"], frame["sensor_ns"])
        and not index.fate_of(frame["seq"], frame["sensor_ns"]).exists
    ]


def fateless_runs(journal: Journal) -> list[FatelessRun]:
    runs: list[list[dict]] = []
    for frame in fateless_frames(journal):
        if runs and frame["seq"] == runs[-1][-1]["seq"] + 1:
            runs[-1].append(frame)
        else:
            runs.append([frame])
    return [FatelessRun(tuple(run)) for run in runs]


def find_fateless_anomalies(journal: Journal, sink: _Sink) -> None:
    """Аномалия ``frame_without_fate`` на каждую серию подряд идущих кадров без судьбы."""
    photo_times = [r["t"] for r in journal.records if r.get("k") == "action" and r.get("action") == PHOTO_IN_RECORDING]
    for run in fateless_runs(journal):
        sink.add(KIND_WITHOUT_FATE, run.first, _run_text(journal, run, photo_times))


def _run_text(journal: Journal, run: FatelessRun, photo_times: list[int]) -> str:
    first, last = run.first, run.last
    seconds = [journal.journal_seconds(frame["t"]) for frame in (first, last)]
    when = "" if None in seconds else f", j{seconds[0]:+.3f}..{seconds[1]:+.3f} с"
    if len(run.frames) == 1:
        title = f"кадр без судьбы: seq {first['seq']}, sensor_ns {first['sensor_ns']}{when}"
    else:
        title = f"кадры без судьбы: seq {first['seq']}..{last['seq']} ({len(run.frames)} шт.), sensor_ns {first['sensor_ns']}..{last['sensor_ns']}{when}"
    text = f"{title}: camera_frame есть, а video_step, frame_lost, frame_discarded и frame_skipped нет — кадр исчез между камерой и шагом видео без записи"
    near_photo = any(first["t"] - PHOTO_NEIGHBOURHOOD_NS <= time <= last["t"] + PHOTO_NEIGHBOURHOOD_NS for time in photo_times)
    if near_photo:
        text += "; рядом фото во время записи: кадры серии и вспышки видеопуть отпускает без шага, а журнал их не помечает — возможно, это они"
    return text


# ---- строка команды at ----


def fate_section_of_frame(journal: Journal, seq: int | None, sensor_ns: int) -> dict:
    """Раздел ``fate`` команды ``at``: шаги, потери, выбросы кадра и требовался ли шаг (кадр в окне, не в хвосте).

    У кадра без номера (``seq`` нет) окно не применяется: шаг обязательным не считается."""
    index = FateIndex(journal)
    fate = index.fate_of(seq, sensor_ns)
    windows = required_windows(journal)
    required = (
        seq is not None and windows.is_known and index.last_step_seq is not None
        and seq <= index.last_step_seq and windows.contains(seq, sensor_ns)
    )
    return {
        "video_steps": fate.video_steps,
        "lost": list(fate.lost_reasons),
        "lost_places": list(fate.overflow_places),
        "discarded": [{"place": item.place, "cause": item.cause} for item in fate.discards],
        "skipped": list(fate.skip_reasons),
        "step_required": required,
        "has_fate": fate.exists,
    }


def render_fate_lines(section: dict | None) -> list[str]:
    """Строка «судьба кадра» для текста ``at``: что стало с кадром и (если ничего) аномалия это или нет."""
    if section is None:
        return []
    parts = []
    if section["video_steps"]:
        parts.append(f"шаг видео есть ({section['video_steps']})")
    places = ", ".join(place_text(place) for place in section["lost_places"])
    parts.extend(
        f"потерян со скоростью (frame_lost: {reason}" + (f"; место: {places}" if reason == OVERFLOW_REASON and places else "") + ")"
        for reason in section["lost"]
    )
    parts.extend(
        f"выброшен видеопутём сознательно, не потеря скорости (frame_discarded: {place_text(item['place'])}; {cause_text(item['cause'])})"
        for item in section["discarded"]
    )
    parts.extend(f"пропущен намеренно (frame_skipped: {reason})" for reason in section["skipped"])
    if parts:
        return ["  судьба кадра: " + "; ".join(parts)]
    verdict = "кадр в окне, где шаг обязан быть: это аномалия frame_without_fate" if section["step_required"] else "кадр вне окна обязательных шагов (или хвост журнала): не аномалия"
    return [f"  судьба кадра: в журнале нет ни video_step, ни frame_lost, ни frame_discarded, ни frame_skipped; {verdict}"]
