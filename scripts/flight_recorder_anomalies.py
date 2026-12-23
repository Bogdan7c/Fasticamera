"""Поиск аномалий в журнале (решения E7, FR4): телефон пишет факты, странности ищет ПК по порогам из toml.

Каждая аномалия — одна запись ``Anomaly``: вид, время (в журнале и, если связь есть, в файле), кадр
(``seq``, ``sensor_ns``) и короткий текст. Связь с кадром и временем в файле — через ``Timeline``.
"""

from __future__ import annotations

import statistics
from collections import Counter
from dataclasses import asdict, dataclass

from flight_recorder_config import MIN_INTERVALS_FOR_MEDIAN, Thresholds
from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_denoise import DENOISE_LAYER_NAME, layer_enabled
from flight_recorder_denoise_anomalies import explained_base_event_keys, find_denoise_anomalies
from flight_recorder_discard import EVENT_NAME as DISCARD_EVENT
from flight_recorder_discard import find_discard_anomalies
from flight_recorder_exposure import HANDLED_BASE_EVENTS
from flight_recorder_exposure_anomalies import find_three_a_anomalies
from flight_recorder_frame_fate import find_fateless_anomalies
from flight_recorder_lan_share import EVENT_NAME as LAN_SHARE_EVENT
from flight_recorder_lan_share import find_lan_share_anomalies
from flight_recorder_losses import EVENT_NAME as RECORDS_LOST_EVENT
from flight_recorder_losses import describe_loss, loss_frame_reference, loss_text
from flight_recorder_pace import SKIPPED_EVENT
from flight_recorder_scene import SCENE_EVENT_NAMES, find_scene_anomalies
from flight_recorder_scene_switch import is_stream_junction, main_stream_junctions
from flight_recorder_speed_anomalies import find_speed_anomalies
from flight_recorder_stab_anomalies import find_stab_anomalies
from flight_recorder_stop_tail import EVENT_NAME as STOP_TAIL_EVENT
from flight_recorder_stop_tail import stop_tail_text
from flight_recorder_timeline import (
    LINK_AMBIGUOUS,
    LINK_NO_SUBMIT,
    SHOWN_TICK_OUTCOMES,
    Timeline,
    census_untimed_presents,
    timed_present_intervals,
)

# Поля события, которые не печатаем в тексте (они служебные).
EVENT_SERVICE_FIELDS = frozenset({"k", "t", "event"})



@dataclass(frozen=True)
class AnomalyReport:
    """Результат поиска: аномалии и предупреждения самого поиска (какие проверки пропущены и почему)."""

    anomalies: list[Anomaly]
    warnings: list[str]


@dataclass
class Anomaly:
    """Одна аномалия. ``file_time_us`` — время кадра в файле по явной записи пакета, ``None`` — связи нет."""

    kind: str
    t: int
    journal_seconds: float | None
    seq: int | None
    sensor_ns: int | None
    file_time_us: int | None
    text: str
    prehistory: bool = False

    def to_json(self) -> dict:
        data = asdict(self)
        data["file_time_s"] = None if self.file_time_us is None else self.file_time_us / 1e6
        return data


class _Collector:
    """Складывает аномалии, подставляя время журнала, кадр и время в файле одним местом."""

    def __init__(self, journal: Journal, timeline: Timeline) -> None:
        self._journal = journal
        self._timeline = timeline
        self.found: list[Anomaly] = []

    def add(self, kind: str, record: dict, text: str, *, frame_ref: dict | None = None) -> None:
        """``frame_ref`` — запись, из которой берётся кадр (по умолчанию сама ``record``)."""
        reference = frame_ref if frame_ref is not None else record
        sensor_ns = self._timeline.sensor_ns_of(reference)
        seq = int_field(reference, "seq")
        if seq is None and sensor_ns is not None:
            frame = self._timeline.frame(sensor_ns)
            seq = frame.seq if frame else None
        file_time_us = None if sensor_ns is None else self._timeline.file_time_us_of_frame(sensor_ns)
        time_ns = record["t"]
        self.found.append(
            Anomaly(
                kind=kind,
                t=time_ns,
                journal_seconds=self._journal.journal_seconds(time_ns),
                seq=seq,
                sensor_ns=sensor_ns,
                file_time_us=file_time_us,
                text=text,
                prehistory=self._journal.is_prehistory(record),
            )
        )


def analyze_journal(journal: Journal, timeline: Timeline, thresholds: Thresholds) -> AnomalyReport:
    """Все аномалии журнала по времени записи плюс предупреждения о пропущенных проверках."""
    collector = _Collector(journal, timeline)
    warnings: list[str] = []
    frames = _camera_frames(journal)
    period_ns = _median_sensor_period_ns(frames)  # один период кадра на обе проверки: разрыв сенсора и шаг видео
    _events(journal, collector, thresholds)
    _camera_frame_gaps(frames, period_ns, collector, thresholds, main_stream_junctions(journal))
    _video_steps(journal, collector, thresholds, period_ns, warnings)
    find_fateless_anomalies(journal, collector)  # кадр камеры без шага, потери и выброса там, где шаг обязан быть (sim-04d)
    find_discard_anomalies(journal, collector)  # frame_discarded: справкой, не потеря скорости (sim-04d)
    find_lan_share_anomalies(journal, collector)  # lan_share: раздача сцен работала в записи — справкой (sim-05)
    _submits_and_packets(journal, timeline, collector)
    _screen_skip_runs(timeline, collector, thresholds)
    _screen_repeats_and_skips(timeline, collector, thresholds)
    _uneven_presents(timeline, collector, thresholds)
    _untimed_presents(journal, collector, warnings)
    find_speed_anomalies(journal, timeline, thresholds, period_ns, collector, warnings)  # слой Speed & Encoder (выкл. — пропуск)
    find_stab_anomalies(journal, thresholds, collector, warnings)  # слой Stabilization & Gyro (выкл. — пропуск)
    find_denoise_anomalies(journal, thresholds, collector, warnings)  # слой Denoise & Motion (выкл. — пропуск, кроме потери полосы)
    find_three_a_anomalies(journal, thresholds, collector, warnings)  # слои Exposure / White Balance / Focus (события основы и потеря полосы — и без слоёв)
    find_scene_anomalies(journal, collector)  # журнал сцены (схема 2): кадр, не записанный рекордером, и нештатный конец
    _footer_records_lost(journal, collector)
    collector.found.sort(key=lambda anomaly: anomaly.t)
    return AnomalyReport(collector.found, warnings)


def find_anomalies(journal: Journal, timeline: Timeline, thresholds: Thresholds) -> list[Anomaly]:
    """Только аномалии (без предупреждений поиска); полный результат — ``analyze_journal``."""
    return analyze_journal(journal, timeline, thresholds).anomalies


def count_by_kind(anomalies: list[Anomaly]) -> dict[str, int]:
    return dict(Counter(anomaly.kind for anomaly in anomalies))


def _describe_fields(record: dict, skip: frozenset[str]) -> str:
    return " ".join(f"{key}={value}" for key, value in record.items() if key not in skip)


# ---- события телефона (FR4): все — аномалии ----


# События основы про сбросы шумодава (E36): при включённом слое их разбирают свои проверки (`denoise_reset_run`,
# `denoise_gpu_fallback_run`, `denoise_reset_unexplained`) и сводка; общей строкой «событие» они бы забили вывод (каждый сброс на
# 4K60). Слой выключен — собственных проверок нет, и события идут общим путём, как любые другие; кроме штатного первого кадра и
# сбросов, объяснённых причиной или событием рядом (`explained_base_event_keys`): остальные собираются в серии.
DENOISE_RESET_EVENTS = frozenset({"denoise_reset", "denoise_gpu_reset"})


def _events(journal: Journal, collector: _Collector, thresholds: Thresholds) -> None:
    denoise_checks_on = layer_enabled(journal, DENOISE_LAYER_NAME)
    # Слой выключен: сбросы, объяснённые причиной или событием рядом (смена объектива, потока, зума), аномалией не считаются —
    # те же правила, что у слоя, по тому, что есть в основе. Нормальная запись с переключением объективов остаётся тихой.
    explained_resets = set() if denoise_checks_on else explained_base_event_keys(journal, thresholds)
    layer_off_resets: list[dict] = []
    for record in journal.records:
        if record.get("k") != "event":
            continue
        name = str_field(record, "event") or "?"
        if name in SCENE_EVENT_NAMES:
            continue  # события сцены: штатные (старт, разгон, сброс памяти) аномалией не считаются, нештатные разбирает find_scene_anomalies
        if name == DISCARD_EVENT:
            continue  # выброшенные кадры собирает find_discard_anomalies: справка по серии, а не строка на кадр
        if name == SKIPPED_EVENT:
            continue  # намеренный пропуск (серия, вспышка, замещение в фото-видоискателе) — норма; счёт есть в сводке
        if name == LAN_SHARE_EVENT:
            continue  # состояние раздачи сцен собирает find_lan_share_anomalies: одна справка на журнал, а не строка на событие
        if name == RECORDS_LOST_EVENT:
            loss = describe_loss(record)  # схема 3: потеря сама называет номера n и кадры (E139); кадр, если назван, привязывает аномалию
            collector.add(f"event:{name}", record, f"{name}: {loss_text(loss)}", frame_ref=loss_frame_reference(loss))
            continue
        if name == STOP_TAIL_EVENT:
            collector.add(f"event:{name}", record, stop_tail_text(record))  # с полями журнала: сколько миллисекунд не хватило файлу
            continue
        if name in HANDLED_BASE_EVENTS:
            continue  # exposure_stamp_lost (серии) и focus_failed (одна находка на сбой) разбирают проверки автоматики 3A
        if denoise_checks_on and name in DENOISE_RESET_EVENTS:
            continue
        if name == "denoise_reset" and record.get("reason") == "first_frame" and record.get("cause") is None:
            continue  # начало цепочки шумодава — штатный сброс (E36 пишет его всегда); без слоя иначе у каждой записи была бы «аномалия»
        if name in DENOISE_RESET_EVENTS:
            if (int_field(record, "seq"), int_field(record, "sensor_ns")) in explained_resets:
                continue
            layer_off_resets.append(record)  # слой выключен: сбросы собираются в серии ниже (на 4K60 их ~12 в секунду)
            continue
        details = _describe_fields(record, EVENT_SERVICE_FIELDS)
        collector.add(f"event:{name}", record, f"{name} {details}".strip())
    _layer_off_reset_runs(layer_off_resets, collector, thresholds)


def _layer_off_reset_runs(resets: list[dict], collector: _Collector, thresholds: Thresholds) -> None:
    """Сбросы шумодава из событий основы при ВЫКЛЮЧЕННОМ слое: соседние (не дальше ``denoise_cluster_gap_frames`` кадров) — одна находка.

    Без слоя нет записей кадров, по которым склеиваются сброс видеокарты и эхо процессора, поэтому каждое событие остаётся
    событием; но печатать их по одному на 4K60 (~12 в секунду) значит забить вывод. Одиночный сброс печатается как раньше.
    """
    clusters: list[list[dict]] = []
    for record in sorted((record for record in resets if int_field(record, "seq") is not None), key=lambda record: record["seq"]):
        if clusters and record["seq"] - clusters[-1][-1]["seq"] <= thresholds.denoise_cluster_gap_frames:
            clusters[-1].append(record)
        else:
            clusters.append([record])
    for record in resets:
        if int_field(record, "seq") is None:  # без ключа кадра склеивать нечем: как отдельное событие
            collector.add(f"event:{record.get('event')}", record, f"{record.get('event')} {_describe_fields(record, EVENT_SERVICE_FIELDS)}".strip())
    for cluster in clusters:
        if len(cluster) == 1:
            record = cluster[0]
            collector.add(f"event:{record.get('event')}", record, f"{record.get('event')} {_describe_fields(record, EVENT_SERVICE_FIELDS)}".strip())
            continue
        by_name = Counter(str_field(record, "event") for record in cluster)
        reasons = Counter(str_field(record, "reason") for record in cluster if record.get("event") == "denoise_reset")
        span_s = (cluster[-1]["t"] - cluster[0]["t"]) / 1e9
        collector.add(
            "event:denoise_reset_run", cluster[0],
            f"{len(cluster)} сбросов памяти шумодава за {span_s:.2f} с (seq {cluster[0]['seq']}..{cluster[-1]['seq']}): "
            + ", ".join(f"{name}={count}" for name, count in sorted(by_name.items()))
            + (f"; причины процессора: {', '.join(f'{reason}={count}' for reason, count in reasons.most_common())}" if reasons else "")
            + "; слой Denoise & Motion выключен: включите его, чтобы склеить сброс видеокарты с эхом процессора и увидеть причину каждого сброса",
        )


# ---- ось кадров камеры ----


def _camera_frames(journal: Journal) -> list[dict]:
    """Записи ``camera_frame`` с целыми ``seq`` и ``sensor_ns``, по возрастанию ``(seq, sensor_ns)``."""
    frames = [r for r in journal.records if r.get("k") == "camera_frame"]
    frames = [r for r in frames if int_field(r, "seq") is not None and int_field(r, "sensor_ns") is not None]
    frames.sort(key=lambda r: (r["seq"], r["sensor_ns"]))
    return frames


def _median_sensor_period_ns(frames: list[dict]) -> float | None:
    """Период кадра камеры: медиана интервалов сенсора между соседними seq (устойчива к разрывам); мало данных — ``None``."""
    sensor_steps = [b["sensor_ns"] - a["sensor_ns"] for a, b in zip(frames, frames[1:]) if b["seq"] == a["seq"] + 1]
    return statistics.median(sensor_steps) if len(sensor_steps) >= MIN_INTERVALS_FOR_MEDIAN else None


def _camera_frame_gaps(
    frames: list[dict], period_ns: float | None, collector: _Collector, thresholds: Thresholds, junctions: dict[int, int]
) -> None:
    """``seq_gap`` и ``sensor_gap`` между соседними по номеру кадрами камеры.

    ``junctions`` — стыки основного потока из событий ``scene_stream_changed`` (журнал сцены): разрыв номеров и времени на
    самом стыке объяснён сменой камеры (пауза 350-530 мс и номера, не дождавшиеся ответа камеры) и аномалией не считается;
    он назван в ``summary``. Разрыв где-либо ещё, в том числе внутри потока, находится как раньше."""
    for previous, current in zip(frames, frames[1:]):
        if is_stream_junction(junctions, previous["seq"], current["seq"]):
            continue
        seq_jump = current["seq"] - previous["seq"]
        if seq_jump != 1:
            missing = f"seq {previous['seq'] + 1}..{current['seq'] - 1} нет" if seq_jump > 1 else "seq не растёт"
            collector.add(
                "seq_gap",
                current,
                f"разрыв seq: {previous['seq']} -> {current['seq']} ({missing})",
                frame_ref={"seq": previous["seq"] + 1 if seq_jump > 1 else current["seq"]},
            )
        gap_ns = current["sensor_ns"] - previous["sensor_ns"]
        if period_ns and gap_ns > thresholds.sensor_gap_factor * period_ns:
            collector.add(
                "sensor_gap",
                current,
                f"разрыв времени сенсора {gap_ns / 1e6:.2f} мс при периоде {period_ns / 1e6:.2f} мс "
                f"(порог {thresholds.sensor_gap_factor:g}x), кадры {previous['seq']} -> {current['seq']}",
            )


# ---- шаг видео ----


def _video_steps(journal: Journal, collector: _Collector, thresholds: Thresholds, period_ns: float | None, warnings: list[str]) -> None:
    """Исход шага и три времени шага; пороги времён — доли периода кадра (см. комментарии в thresholds.toml)."""
    for record in journal.records:
        if record.get("k") == "video_step":
            outcome = str_field(record, "outcome")
            if outcome not in (None, "submitted"):
                collector.add("video_step_outcome", record, f"шаг видео не отправлен: outcome={outcome}")
    if period_ns is None:
        warnings.append(
            "проверки времени шага видео (cpu_ns, wait_ns, gpu_total_ns) пропущены: период кадра неизвестен "
            f"(нужно хотя бы {MIN_INTERVALS_FOR_MEDIAN} соседних кадров camera_frame)"
        )
        return
    _fraction_of_period_check(
        journal, collector, record_kind="video_step", field_name="cpu_ns", period_ns=period_ns,
        fraction=thresholds.video_step_cpu_period_fraction,
    )
    _fraction_of_period_check(
        journal, collector, record_kind="video_step_gpu", field_name="gpu_total_ns", period_ns=period_ns,
        fraction=thresholds.video_step_gpu_total_period_fraction,
    )
    _wait_excess_check(journal, collector, thresholds, period_ns, warnings)


def _fraction_of_period_check(
    journal: Journal, collector: _Collector, *, record_kind: str, field_name: str, period_ns: float, fraction: float
) -> None:
    """Аномалия ``slow_<поле>``: значение больше ``fraction × период кадра``."""
    limit_ns = fraction * period_ns
    for record in journal.records:
        value = int_field(record, field_name) if record.get("k") == record_kind else None
        if value is not None and value > limit_ns:
            collector.add(
                f"slow_{field_name}",
                record,
                f"{field_name}={value / 1e6:.2f} мс (порог {limit_ns / 1e6:.2f} мс = {fraction:g} x период кадра {period_ns / 1e6:.2f} мс)",
            )


def _wait_excess_check(journal: Journal, collector: _Collector, thresholds: Thresholds, period_ns: float, warnings: list[str]) -> None:
    """``slow_wait_ns``: ожидание шага выше обычного для ЭТОГО журнала на долю периода кадра.

    ``wait_ns`` — возраст кадра от прихода в узел потока до начала шага, и он включает окно упреждения стабилизатора,
    поэтому «обычное» значение берётся из самого журнала (медиана по шагам без предыстории), а не из константы.
    """
    steps = [r for r in journal.records if r.get("k") == "video_step" and int_field(r, "wait_ns") is not None]
    typical_sample = [r["wait_ns"] for r in steps if not journal.is_prehistory(r)]
    if len(typical_sample) < MIN_INTERVALS_FOR_MEDIAN:
        warnings.append(
            f"проверка wait_ns шага видео пропущена: шагов без предыстории {len(typical_sample)}, для медианы нужно хотя бы {MIN_INTERVALS_FOR_MEDIAN}"
        )
        return
    typical_ns = statistics.median(typical_sample)
    fraction = thresholds.video_step_wait_excess_period_fraction
    limit_ns = typical_ns + fraction * period_ns
    for record in steps:
        if record["wait_ns"] > limit_ns:
            collector.add(
                "slow_wait_ns",
                record,
                f"wait_ns={record['wait_ns'] / 1e6:.2f} мс (порог {limit_ns / 1e6:.2f} мс = обычное {typical_ns / 1e6:.2f} мс "
                f"+ {fraction:g} x период кадра {period_ns / 1e6:.2f} мс)",
            )


# ---- подачи в кодер и пакеты ----


def _submits_and_packets(journal: Journal, timeline: Timeline, collector: _Collector) -> None:
    last_packet_pts_us = max((p["raw_pts_us"] for p in timeline.video_packets), default=None)
    for record in journal.records:
        kind = record.get("k")
        if kind == "encoder_submit" and record.get("outcome") == "dropped":
            reason = str_field(record, "drop_reason") or "причина не указана"
            collector.add("submit_dropped", record, f"подача в кодер отброшена ({record.get('kind')}): {reason}")
        elif kind == "muxer_packet" and record.get("track") == "video":
            _packet_flags(record, collector)
    for link in timeline.packet_links:
        if link.status == LINK_NO_SUBMIT:
            collector.add("packet_without_submit", link.packet, _packet_text("пакет без подачи в кодер", link.packet))
        elif link.status == LINK_AMBIGUOUS:
            pts_list = ", ".join(str(s.get("pts_ns")) for s in link.candidates)
            collector.add(
                "packet_ambiguous_submit",
                link.packet,
                _packet_text(f"НЕОДНОЗНАЧНО: пакет подходит к нескольким подачам (pts_ns {pts_list})", link.packet),
            )
    complete = journal.is_complete
    for submit in timeline.queued_submits:
        submit_id = id(submit)
        if journal.is_prehistory(submit) or submit_id in timeline.ambiguously_claimed_submit_ids:
            continue
        packets = timeline.packets_of_submit.get(submit_id, [])
        # В оборванном журнале хвост подач мог не дойти до пакетов: судим только подачи раньше последнего пакета.
        beyond_known_packets = last_packet_pts_us is None or submit["pts_ns"] > last_packet_pts_us * 1000
        if not packets and (complete or not beyond_known_packets):
            collector.add(
                "submit_without_packet",
                submit,
                f"подача pts_ns={submit['pts_ns']} ({submit.get('kind')}) принята кодером, пакета в файле нет",
            )
        elif len(packets) > 1:
            collector.add("submit_multiple_packets", submit, f"подаче pts_ns={submit['pts_ns']} соответствует {len(packets)} пакетов")


def _packet_text(prefix: str, packet: dict) -> str:
    return f"{prefix}: raw_pts_us={packet['raw_pts_us']} file_pts_us={packet['file_pts_us']}"


def _packet_flags(packet: dict, collector: _Collector) -> None:
    if packet.get("outcome") == "dropped_negative_pts":
        collector.add("packet_dropped_negative_pts", packet, f"пакет не записан: отрицательное время raw_pts_us={packet.get('raw_pts_us')}")
    forced = int_field(packet, "forced_step_us")
    if forced is not None and packet.get("outcome") == "written":
        collector.add("packet_forced_step", packet, _packet_text(f"время пакета сдвинуто на {forced} мкс (не росло)", packet))


# ---- экран ----


def _screen_skip_runs(timeline: Timeline, collector: _Collector, thresholds: Thresholds) -> None:
    skip_outcomes = set(thresholds.screen_skip_outcomes)
    hard_outcomes = set(thresholds.screen_hard_outcomes)
    run: list[dict] = []
    last_shown: dict | None = None

    def close_run() -> None:
        if len(run) >= thresholds.screen_skip_run_min:
            outcomes = ", ".join(f"{name}x{count}" for name, count in Counter(t.get("outcome") for t in run).items())
            collector.add(
                "screen_skip_run",
                run[0],
                f"экран пропустил {len(run)} тиков подряд ({run[0].get('tick')}..{run[-1].get('tick')}): {outcomes}; "
                "на стекле держался последний показанный до пропуска кадр",
                frame_ref=last_shown,
            )
        run.clear()

    for tick in timeline.screen_ticks:
        outcome = tick.get("outcome")
        if outcome in skip_outcomes:
            run.append(tick)
            continue
        close_run()
        if outcome in hard_outcomes:
            collector.add("screen_hard_outcome", tick, f"тик {tick.get('tick')}: {outcome}", frame_ref=last_shown)
        if outcome in SHOWN_TICK_OUTCOMES and timeline.sensor_ns_of_tick_shown(tick) is not None:
            last_shown = tick
    close_run()


def _presented_ticks(timeline: Timeline) -> list[tuple[dict, int]]:
    """Показанные тики с кадром: (тик, ``sensor_ns`` показанного кадра), в порядке тиков."""
    result = []
    for tick in timeline.screen_ticks:
        if tick.get("outcome") not in SHOWN_TICK_OUTCOMES:
            continue
        sensor_ns = timeline.sensor_ns_of_tick_shown(tick)
        if sensor_ns is not None:
            result.append((tick, sensor_ns))
    return result


def _screen_repeats_and_skips(timeline: Timeline, collector: _Collector, thresholds: Thresholds) -> None:
    presented = _presented_ticks(timeline)
    _repeated_frames(presented, collector, thresholds)
    # Пропуск: между двумя соседними показами перескочили кадры камеры, которые существуют в журнале.
    for (tick_a, sensor_a), (tick_b, sensor_b) in zip(presented, presented[1:]):
        seq_a = _seq_of(timeline, sensor_a)
        seq_b = _seq_of(timeline, sensor_b)
        if seq_a is None or seq_b is None or seq_b <= seq_a + 1:
            continue
        skipped = [seq for seq in range(seq_a + 1, seq_b) if seq in timeline.seq_to_sensor_ns]
        if skipped:
            collector.add(
                "frame_skipped_by_screen",
                tick_b,
                f"экран пропустил кадр(ы) камеры seq={skipped[0]}"
                + (f" и ещё {len(skipped) - 1}" if len(skipped) > 1 else "")
                + f": между тиками {tick_a.get('tick')} и {tick_b.get('tick')} показаны seq {seq_a} -> {seq_b}",
                frame_ref={"seq": skipped[0]},
            )


def _repeated_frames(presented: list[tuple[dict, int]], collector: _Collector, thresholds: Thresholds) -> None:
    """Серии показанных тиков подряд с одним и тем же кадром; аномалия — серия сильно длиннее обычной."""
    runs: list[tuple[int, int]] = []  # (индекс первого тика серии, длина)
    start = 0
    for index in range(1, len(presented) + 1):
        if index < len(presented) and presented[index][1] == presented[start][1]:
            continue
        runs.append((start, index - start))
        start = index
    if len(runs) >= thresholds.shown_repeat_min_runs:
        typical_length = statistics.median(length for _, length in runs)
        allowed = typical_length * thresholds.shown_repeat_factor
        allowed_text = f"обычно {typical_length:g}, порог {allowed:g}"
    else:
        allowed = thresholds.shown_repeat_max
        allowed_text = f"допустимо {allowed:g} (серий мало для медианы)"
    for first, length in runs:
        if length <= allowed:
            continue
        tick, sensor_ns = presented[first]
        collector.add(
            "frame_shown_repeatedly",
            tick,
            f"кадр показан на {length} тиках подряд ({allowed_text}), тики {tick.get('tick')}..{presented[first + length - 1][0].get('tick')}",
            frame_ref={"sensor_ns": sensor_ns},
        )


def _seq_of(timeline: Timeline, sensor_ns: int) -> int | None:
    frame = timeline.frame(sensor_ns)
    return None if frame is None else frame.seq


def _uneven_presents(timeline: Timeline, collector: _Collector, thresholds: Thresholds) -> None:
    """Неровный показ: судим ТОЛЬКО интервалы между подряд идущими ``present_id`` с временем в одном ``swapchain_gen``.

    Интервал через present_id без времени от драйвера не судим (в него входит пропавшая запись, а не неровность):
    такие показы разбирает перепись ``census_untimed_presents``.
    """
    pairs = timed_present_intervals(timeline.presented_by_present_id)
    if len(pairs) < MIN_INTERVALS_FOR_MEDIAN:
        return
    typical_ns = statistics.median(interval for _, _, interval in pairs)
    allowed_ns = thresholds.present_interval_deviation_fraction * typical_ns
    tick_by_present = {
        (int_field(t, "swapchain_gen"), int_field(t, "present_id")): t for t in timeline.screen_ticks if t.get("present_id") is not None
    }
    for previous, current, interval in pairs:
        if abs(interval - typical_ns) <= allowed_ns:
            continue
        tick = tick_by_present.get((current["swapchain_gen"], current["present_id"]))
        collector.add(
            "uneven_present",
            current,
            f"неровный показ: интервал {interval / 1e6:.2f} мс при обычном {typical_ns / 1e6:.2f} мс "
            f"(present_id {previous['present_id']} -> {current['present_id']})",
            frame_ref=tick,
        )


def _untimed_presents(journal: Journal, collector: _Collector, warnings: list[str]) -> None:
    """Показы без времени от драйвера: отброшенные композитором — аномалии, остальные — одно предупреждение."""
    census = census_untimed_presents(journal)
    for entry in census.dropped:
        tick = entry.tick
        collector.add(
            "screen_frame_dropped",
            tick,
            f"кадр отдан экрану (тик {tick.get('tick')}, present_id={tick.get('present_id')}, shown_seq={tick.get('shown_seq')}, "
            f"shown_sensor_ns={tick.get('shown_sensor_ns')}), но SurfaceFlinger его не показал: записи времени показа нет, "
            f"а соседние показы стоят в одном такте ({entry.span_ns / 1e6:.2f} мс при периоде {census.period_ns / 1e6:.2f} мс)",
            frame_ref=tick,
        )
    if census.unknown:
        warnings.append(
            f"показов без времени от драйвера: {len(census.unknown)} из {census.shown_total}; показан ли кадр — неизвестно "
            f"(ещё {len(census.dropped)} признаны отброшенными, хвост журнала не считан: {census.not_yet_drained})"
        )


def _footer_records_lost(journal: Journal, collector: _Collector) -> None:
    lost = int_field(journal.footer or {}, "records_lost") or 0
    already_reported = any(
        r.get("k") == "event" and r.get("event") == "journal_records_lost" for r in journal.records
    )
    if lost > 0 and not already_reported and journal.records:
        collector.add("journal_records_lost", journal.records[-1], f"итог журнала: потеряно записей {lost}")
