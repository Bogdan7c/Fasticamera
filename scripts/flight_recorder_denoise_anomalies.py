"""Аномалии слоя «Denoise & Motion» (сессия 04, E7): пороги из ``flight_recorder_thresholds.toml``, имена ``denoise_*``.

    denoise_reset_run              настоящих сбросов памяти чаще порога в секунду (``denoise_reset_run_per_second``); сброс на
                                   видеокарте и его эхо на процессоре — ОДИН сброс (E35); первый кадр цепочки не считается
    denoise_gpu_fallback_run       видеокарта сказала «запасной сброс» (серия не короче ``denoise_gpu_fallback_run_min_count``)
    denoise_short_history_run      история короче ``denoise_short_history_frames`` кадров подряд не меньше
                                   ``denoise_short_history_run_min_frames`` кадров: память не копится, сбросы идут один за другим
    denoise_history_rejected_burst на кадре отвергнута большая доля истории (``denoise_burst_rejected_share``) при том, что сброса
                                   памяти нет: провал виден только по сводке ``denoise_temporal`` (подробности — flight_recorder_denoise_burst)
    denoise_refused                шумодав отказался или упал на кадре (серия подряд одной метки — одна находка)
    denoise_reset_unexplained      сброс в записи, который не объяснён ни первым кадром, ни запросом с известной причиной, ни
                                   сменой зума/потока/объектива рядом (окно ``denoise_link_window_ms``); соседние (не дальше
                                   ``denoise_cluster_gap_frames`` кадров) — одна находка на серию
    processing_lane_records_lost   полоса ``processing`` потеряла записи (``journal_records_lost{lane: processing}``)

Допустимые «странности», которые НЕ аномалии: сброс первого кадра цепочки без названной причины, запрос с известной причиной, короткая история
в самом начале (после ОДНОГО сброса честно остаются ``denoise_short_history_frames`` коротких кадров), предыстория (до
записи шумодав взводится дважды — несколько ``first_frame``). Слой выключен — все проверки, кроме потери полосы, молча
пропускаются. Если полоса потеряла записи, находки о «необъяснённом» сбросе получают пометку: объясняющая запись могла пропасть.
"""

from __future__ import annotations

from flight_recorder_config import Thresholds
from flight_recorder_denoise import HISTORY_OUTCOMES, NANOSECONDS_PER_SECOND, DenoiseIndex
from flight_recorder_denoise_burst import describe_burst, find_rejected_bursts
from flight_recorder_denoise_join import ResetEpisode, build_episodes, history_of, is_short_history, link_episode
from flight_recorder_log import Journal
from flight_recorder_speed_anomalies import AnomalySink

LOSS_LABEL = " [в журнале есть потери полосы processing: объясняющая запись (смена зума, потока) могла пропасть]"
REFUSAL_OUTCOMES = frozenset({"refused", "failed"})


def _reference(episode: ResetEpisode) -> dict:
    """Запись-ссылка для сборщика аномалий: метка журнала и ключ реального кадра сброса."""
    return {"t": episode.t, "seq": episode.seq, "sensor_ns": episode.sensor_ns}


def find_denoise_anomalies(journal: Journal, thresholds: Thresholds, sink: AnomalySink, warnings: list[str]) -> None:
    index = DenoiseIndex(journal)
    for record in index.lane_losses:
        sink.add(
            "processing_lane_records_lost", record,
            f"полоса processing потеряла {record.get('count')} записей: записи шумодава и обработки на этом отрезке неполны, сбросы и смены плана могли не попасть в журнал",
        )
    if not index.layer_enabled:
        return
    if index.unreadable_records:
        warnings.append(f"слой denoise: записей без ключа кадра {index.unreadable_records}, пропущены")
    warnings.extend(index.unreadable_summaries)
    if thresholds.denoise_short_history_run_min_frames <= thresholds.denoise_short_history_frames:
        warnings.append(
            "порог denoise_short_history_run_min_frames не больше denoise_short_history_frames: после одного честного сброса короткая история "
            "уже считалась бы серией; проверка denoise_short_history_run даст ложные срабатывания"
        )
    episodes = [episode for episode in build_episodes(index, thresholds) if not episode.prehistory]
    _reset_runs(episodes, thresholds, sink)
    reported_gpu_resets = _gpu_fallback_runs(episodes, thresholds, sink)
    _short_history_runs(index, thresholds, sink)
    _rejected_bursts(index, thresholds, sink)
    _refusals(index, sink)
    _unexplained(index, episodes, thresholds, sink, skip_keys=reported_gpu_resets)


# ---- сбросы ----


def _reset_runs(episodes: list[ResetEpisode], thresholds: Thresholds, sink: AnomalySink) -> None:
    """Серии: любой отрезок в 1 с с числом сбросов БОЛЬШЕ порога; пересекающиеся отрезки — одна находка."""
    counted = sorted((episode for episode in episodes if episode.counts_toward_frequency), key=lambda episode: episode.t)
    in_run = [False] * len(counted)
    end = 0
    for start, first in enumerate(counted):
        end = max(end, start)
        while end < len(counted) and counted[end].t - first.t < NANOSECONDS_PER_SECOND:
            end += 1
        if end - start > thresholds.denoise_reset_run_per_second:  # окно [t_start, t_start + 1 с)
            for position in range(start, end):
                in_run[position] = True
    for run in _marked_runs(counted, in_run):
        span_s = (run[-1].t - run[0].t) / NANOSECONDS_PER_SECOND
        reasons = _count_text([episode.reason for episode in run])
        sink.add(
            "denoise_reset_run", _reference(run[0]),
            f"{len(run)} сбросов памяти за {span_s:.2f} с (seq {run[0].seq}..{run[-1].seq}; порог больше {thresholds.denoise_reset_run_per_second:g} в секунду); причины: {reasons}",
        )


def _marked_runs(items: list[ResetEpisode], marked: list[bool]) -> list[list[ResetEpisode]]:
    """Подряд идущие отмеченные сбросы — одной серией."""
    runs: list[list[ResetEpisode]] = []
    current: list[ResetEpisode] = []
    for item, flag in zip(items, marked):
        if flag:
            current.append(item)
        elif current:
            runs.append(current)
            current = []
    if current:
        runs.append(current)
    return runs


def _count_text(values: list[str | None]) -> str:
    counts: dict[str, int] = {}
    for value in values:
        counts[str(value)] = counts.get(str(value), 0) + 1
    return ", ".join(f"{name}={count}" for name, count in sorted(counts.items(), key=lambda item: (-item[1], item[0])))


def _gpu_fallback_runs(episodes: list[ResetEpisode], thresholds: Thresholds, sink: AnomalySink) -> set[tuple[int, int]]:
    """Серии сбросов на видеокарте; возвращает ключи ``(seq, sensor_ns)`` сбросов, уже названных находкой (их свой вердикт — числа
    решателя в тексте серии — и есть объяснение, второй раз как «необъяснённые» они не называются)."""
    reported: set[tuple[int, int]] = set()
    gpu = sorted((episode for episode in episodes if episode.gpu is not None), key=lambda episode: episode.seq)
    clusters: list[list[ResetEpisode]] = []
    for episode in gpu:
        if clusters and episode.seq - clusters[-1][-1].seq <= thresholds.denoise_cluster_gap_frames:
            clusters[-1].append(episode)
        else:
            clusters.append([episode])
    for cluster in clusters:
        if len(cluster) < thresholds.denoise_gpu_fallback_run_min_count:
            continue
        first = cluster[0]
        reported.update((episode.seq, episode.sensor_ns) for episode in cluster)
        delays = [episode.delay_frames for episode in cluster if episode.delay_frames is not None]
        echo = f"; эхо на процессоре через {min(delays)}..{max(delays)} кадров" if delays else "; эха на процессоре нет"
        tiles = first.gpu
        follow_ups = sum(len(episode.follow_ups) for episode in cluster)
        tail = f"; ещё {follow_ups} хвостовых вердиктов «сброс» слотов в полёте (тот же сброс, не новый)" if follow_ups else ""
        sink.add(
            "denoise_gpu_fallback_run", _reference(first),
            f"видеокарта сбросила память {len(cluster)} раз (seq {first.seq}..{cluster[-1].seq}): плиток годных {tiles.usable_tiles}, согласных {tiles.inlier_tiles}, "
            f"нужно {tiles.required_inliers}{echo}{tail}; реальный кадр сброса — кадр видеокарты, а не эхо процессора",
        )
    return reported


# ---- история ----


def _short_history_runs(index: DenoiseIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    limit = thresholds.denoise_short_history_frames
    frames = [frame for frame in index.frames if not index.journal.is_prehistory(frame)]
    runs: list[list[dict]] = []
    previous: dict | None = None
    for frame in frames:
        short = frame.get("outcome") in HISTORY_OUTCOMES and is_short_history(frame, limit) is True
        if not short:
            previous = None
            continue
        if previous is not None and frame["seq"] == previous["seq"] + 1:
            runs[-1].append(frame)
        else:
            runs.append([frame])
        previous = frame
    for run in runs:
        if len(run) >= thresholds.denoise_short_history_run_min_frames:
            peak = max(history_of(frame)[0] for frame in run)
            sink.add(
                "denoise_short_history_run", run[0],
                f"история короче {limit} кадров {len(run)} кадров подряд (seq {run[0]['seq']}..{run[-1]['seq']}; порог не меньше "
                f"{thresholds.denoise_short_history_run_min_frames}): память не копится, наибольшая {peak}",
            )


def _rejected_bursts(index: DenoiseIndex, thresholds: Thresholds, sink: AnomalySink) -> None:
    """Провалы истории без объявленного сброса: сброс на первом кадре серии называют проверки сбросов, дубль не нужен."""
    for burst in find_rejected_bursts(index, thresholds):
        if burst.reset_on_first_frame is None:
            sink.add("denoise_history_rejected_burst", burst.first.key(), describe_burst(burst, thresholds))


def _refusals(index: DenoiseIndex, sink: AnomalySink) -> None:
    runs: list[list[dict]] = []
    for frame in index.frames:
        if frame.get("outcome") not in REFUSAL_OUTCOMES or index.journal.is_prehistory(frame):
            continue
        label = (frame.get("outcome"), frame.get("refusal"))
        if runs and runs[-1][-1]["seq"] + 1 == frame["seq"] and (runs[-1][-1].get("outcome"), runs[-1][-1].get("refusal")) == label:
            runs[-1].append(frame)
        else:
            runs.append([frame])
    for run in runs:
        first = run[0]
        sink.add(
            "denoise_refused", first,
            f"шумодав {first.get('outcome')} {len(run)} кадров подряд (seq {first['seq']}..{run[-1]['seq']}): причина {first.get('refusal') or 'не названа'}",
        )


def _unexplained(
    index: DenoiseIndex, episodes: list[ResetEpisode], thresholds: Thresholds, sink: AnomalySink, skip_keys: set[tuple[int, int]]
) -> None:
    """Необъяснённые сбросы; соседние (не дальше ``denoise_cluster_gap_frames`` кадров) — одна находка на серию, как у остальных серий."""
    suffix = LOSS_LABEL if index.lane_records_lost else ""
    unexplained = [
        episode for episode in episodes
        if episode.counts_toward_frequency and (episode.seq, episode.sensor_ns) not in skip_keys
        and not link_episode(index, episode, thresholds).explained
    ]
    clusters: list[list[ResetEpisode]] = []
    for episode in sorted(unexplained, key=lambda item: item.seq):
        if clusters and episode.seq - clusters[-1][-1].seq <= thresholds.denoise_cluster_gap_frames:
            clusters[-1].append(episode)
        else:
            clusters.append([episode])
    window = f"ни смены плана зума, ни потока, ни объектива в пределах {thresholds.denoise_link_window_ms:g} мс и причина не названа"
    for cluster in clusters:
        if len(cluster) == 1:
            sink.add("denoise_reset_unexplained", _reference(cluster[0]), f"{_what(cluster[0])}: {window}{suffix}")
            continue
        first, last = cluster[0], cluster[-1]
        kinds = _count_text([_what(episode) for episode in cluster])
        sink.add(
            "denoise_reset_unexplained", _reference(first),
            f"{len(cluster)} необъяснённых сбросов подряд (seq {first.seq}..{last.seq}): {kinds}; {window}{suffix}",
        )


def _what(episode: ResetEpisode) -> str:
    """Что за сброс, коротко: числа решателя у сброса видеокарты, метки причины у сброса процессора."""
    if episode.gpu is not None:
        gpu = episode.gpu
        return f"сброс на видеокарте (плиток годных {gpu.usable_tiles}, согласных {gpu.inlier_tiles}, нужно {gpu.required_inliers})"
    cpu = episode.cpu
    labels = [f"reason={episode.reason}"]
    if cpu is not None and cpu.cause is not None:
        labels.append(f"cause={cpu.cause}")
    if cpu is not None and cpu.motion is not None:
        labels.append(f"motion={cpu.motion}")
    return "сброс процессора " + " ".join(labels)


def explained_base_event_keys(journal: Journal, thresholds: Thresholds) -> set[tuple[int, int]]:
    """Ключи ``(seq, sensor_ns)`` base-событий сбросов, которые ОБЪЯСНЕНЫ (слой выключен, записей кадров нет).

    Те же правила, что у слоя: причина сброса (первый кадр, смена потока, запрос с известной причиной) и события рядом (смена
    зума/потока/объектива, ``camera_stream_inactive``) в окне ``denoise_link_window_ms``. Эпизоды строятся из событий основы
    (сброс видеокарты и его эхо склеены слабой связью), так что объяснение эпизода покрывает оба события. Нормальная запись с
    переключением объективов остаётся тихой; необъяснённые сбросы разбирает ``flight_recorder_anomalies`` (серии и одиночки).
    """
    index = DenoiseIndex(journal)
    explained: set[tuple[int, int]] = set()
    for episode in build_episodes(index, thresholds):
        if link_episode(index, episode, thresholds).explained:
            if episode.cpu is not None:
                explained.add(episode.cpu.key)
            if episode.gpu is not None:
                explained.add(episode.gpu.key)
            explained.update(follow_up.key for follow_up in episode.follow_ups)
    return explained
