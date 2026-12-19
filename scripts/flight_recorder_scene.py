"""Журнал записи сцены (схема 2, sim-04): что в нём про сцену, и какие её события — аномалии.

Сцена — это запись сырых кадров без видеофайла; её журнал лежит в каталоге сцены. Заголовок: ``mode = "scene"`` и блок
``scene.scene_id`` вместо ``video``. События сцены (слой «основа», пишутся всегда):

    scene_started             номер сцены, первый записываемый кадр (``first_sequence``), длина разгона (``warm_up_ns``)
    scene_warm_up_ended       разгон кончился на кадре (``seq``, ``sensor_ns``)
    scene_frame_not_recorded  рекордер не записал кадр потока ``stream`` (``queue_overflow`` | ``buffer_read_failed``): это
                              конец сцены
    scene_frames_discarded    смена потока (объектив, перезапуск) выбросила принятые кадры потока ``stream``: номера
                              ``first_seq``..``last_seq``, их число ``count``, причина ``stream_changed``; сцена продолжается.
                              Исключение: рекордер уже потерял кадр, а смена потока выбросила кадры до него, — тогда за
                              событием сразу идёт ``scene_ended`` (``recorder_lost``), смены и сегмента нет
    scene_stream_changed      посреди сцены сменился поток камеры (переворот, объектив, пересборка сессии), сцена продолжается:
                              ``stream``, ``cause`` (``camera_switched`` | ``stream_restarted``), новая ``camera``, последний
                              записанный кадр прежнего потока (``last_seq``, ``last_sensor_ns``), первый нового (``seq``,
                              ``sensor_ns``), ``discarded`` — сколько кадров очереди выброшено (их номера названы
                              ``scene_frames_discarded`` прямо перед этим событием, если сцена продолжилась); разбор — ``flight_recorder_scene_switch``
    scene_stream_ended        поток второй камеры (Dual-Cam) кончился и за срок не вернулся, сцена идёт одной основной
                              (``last_seq``/``last_sensor_ns`` может не быть: второй поток не дал кадров); вернётся камера —
                              придёт ``scene_stream_changed`` с ``stream = secondary``
    scene_ended               причина конца (``reason``) и последний записанный кадр (``last_seq``)
    memory_reset              память алгоритма (``owner``) сброшена на старте сцены (``cause = scene_start``)

Аномалии: ``scene_frame_not_recorded`` (всегда) и ``scene_ended`` с причиной из ``ABNORMAL_END_REASONS``. Остальные события
сцены — штатные: они только описывают сцену в ``summary`` и аномалиями не считаются. В том числе ``scene_frames_discarded``:
смена объектива — нормальная часть сцены, выброшенные при ней кадры названы явно (``summary``, ``scene-reconcile``), но это
не поломка записи. То же ``scene_stream_changed`` и ``scene_stream_ended``: пауза между кадрами на смене камеры и номера кадров, не
дождавшиеся ответа камеры, называются в ``summary``; пауза на стыке не даёт ``seq_gap`` и ``sensor_gap`` (``flight_recorder_scene_switch``).

Потеря кадра камерой (``frame_lost``) — отдельное событие и отдельная аномалия: «камера не отдала кадр» и «рекордер не
записал отданный» — разные причины (E68).
"""

from __future__ import annotations

from collections import Counter

from flight_recorder_log import Journal, int_field, str_field

EVENT_STARTED = "scene_started"
EVENT_WARM_UP_ENDED = "scene_warm_up_ended"
EVENT_FRAME_NOT_RECORDED = "scene_frame_not_recorded"
EVENT_FRAMES_DISCARDED = "scene_frames_discarded"
EVENT_STREAM_CHANGED = "scene_stream_changed"
EVENT_STREAM_ENDED = "scene_stream_ended"
EVENT_ENDED = "scene_ended"
EVENT_MEMORY_RESET = "memory_reset"

# События сцены целиком: общий разбор событий их отдельными аномалиями не печатает (иначе штатный старт сцены был бы
# «аномалией»); свои проверки — ``find_scene_anomalies``.
SCENE_EVENT_NAMES = frozenset(
    {
        EVENT_STARTED,
        EVENT_WARM_UP_ENDED,
        EVENT_FRAME_NOT_RECORDED,
        EVENT_FRAMES_DISCARDED,
        EVENT_STREAM_CHANGED,
        EVENT_STREAM_ENDED,
        EVENT_ENDED,
        EVENT_MEMORY_RESET,
    }
)

# Причины конца сцены, которые не штатны: сцена кончилась не потому, что её остановили, достигнут предел объёма или
# приложение ушло в фон. Остальные причины (``stopped``, ``size_limit``, ``app_paused``) — обычный конец.
ABNORMAL_END_REASONS = frozenset({"recorder_lost", "write_failed", "out_of_space", "camera_interrupted"})

# События без поля ``stream`` пишет журнал, где оно ещё не было заведено: это основная камера.
DEFAULT_STREAM = "main"

KIND_FRAME_NOT_RECORDED = "scene_frame_not_recorded"
KIND_ENDED_ABNORMALLY = "scene_ended"


def scene_events(journal: Journal, name: str) -> list[dict]:
    """События сцены с именем ``name`` в порядке файла (предыстория сюда не попадает по построению: события пишет сцена)."""
    return [record for record in journal.records if record.get("k") == "event" and record.get("event") == name]


def stream_of(record: dict) -> str:
    """Поток события сцены (``main`` | ``secondary``); у события без поля — основная камера."""
    return str_field(record, "stream") or DEFAULT_STREAM


def first_scene_event(journal: Journal, name: str) -> dict | None:
    events = scene_events(journal, name)
    return events[0] if events else None


def scene_summary(journal: Journal) -> dict | None:
    """Раздел ``scene`` сводки; ``None`` у журнала видео. Всё берётся из событий и заголовка, а не угадывается."""
    if not journal.is_scene:
        return None
    started = first_scene_event(journal, EVENT_STARTED)
    warm_up_ended = first_scene_event(journal, EVENT_WARM_UP_ENDED)
    ended = first_scene_event(journal, EVENT_ENDED)
    unrecorded = scene_events(journal, EVENT_FRAME_NOT_RECORDED)
    discarded = scene_events(journal, EVENT_FRAMES_DISCARDED)
    resets = Counter(str_field(record, "owner") or "?" for record in scene_events(journal, EVENT_MEMORY_RESET))
    return {
        "scene_id": journal.scene_id,
        "scene_id_in_event": None if started is None else str_field(started, "scene_id"),
        "first_sequence": None if started is None else int_field(started, "first_sequence"),
        "warm_up_ns": None if started is None else int_field(started, "warm_up_ns"),
        "warm_up_ended": None if warm_up_ended is None else {"seq": int_field(warm_up_ended, "seq"), "sensor_ns": int_field(warm_up_ended, "sensor_ns")},
        "ended": None if ended is None else {"reason": str_field(ended, "reason"), "last_seq": int_field(ended, "last_seq")},
        "frames_not_recorded": [
            {"stream": stream_of(record), "seq": int_field(record, "seq"), "sensor_ns": int_field(record, "sensor_ns"), "reason": str_field(record, "reason")}
            for record in unrecorded
        ],
        "frames_discarded": [
            {
                "stream": stream_of(record),
                "first_seq": int_field(record, "first_seq"),
                "last_seq": int_field(record, "last_seq"),
                "count": int_field(record, "count"),
                "reason": str_field(record, "reason"),
                "scene_continued": not scene_ended_on_discarded(journal, record),
            }
            for record in discarded
        ],
        "memory_resets": dict(sorted(resets.items())),
    }


def scene_ended_on_discarded(journal: Journal, gap: dict) -> bool:
    """Сцена кончилась на этих выброшенных кадрах (``gap`` — событие ``scene_frames_discarded``): рекордер потерял кадр позже
    них, а нового потока в сцене уже нет. Последний записанный кадр основного потока тогда раньше выброшенных."""
    ended = first_scene_event(journal, EVENT_ENDED)
    first, last, stream = int_field(gap, "first_seq"), int_field(gap, "last_seq"), stream_of(gap)
    if ended is None or str_field(ended, "reason") != "recorder_lost" or first is None or last is None:
        return False

    def later_than_gap(name: str) -> bool:
        return any(stream_of(record) == stream and (int_field(record, "seq") or 0) > last for record in scene_events(journal, name))

    last_recorded = int_field(ended, "last_seq")
    recorded_after = stream == DEFAULT_STREAM and last_recorded is not None and last_recorded > first
    return later_than_gap(EVENT_FRAME_NOT_RECORDED) and not later_than_gap(EVENT_STREAM_CHANGED) and not recorded_after


def render_scene_lines(scene: dict | None) -> list[str]:
    """Строки раздела ``scene`` для текста ``summary``: вид, номер, первый кадр, конец разгона, причина конца."""
    if scene is None:
        return []
    started = scene["first_sequence"]
    warm_up_s = None if scene["warm_up_ns"] is None else scene["warm_up_ns"] / 1e9
    lines = [
        f"Сцена {scene['scene_id'] or '?'}: первый кадр seq={'н/д (нет scene_started)' if started is None else started}, "
        f"разгон {'н/д' if warm_up_s is None else f'{warm_up_s:g} с'}"
    ]
    warm_up_ended = scene["warm_up_ended"]
    if warm_up_ended is None:
        lines.append("  Разгон: конец не записан (сцена кончилась раньше конца разгона или записи нет)")
    else:
        lines.append(f"  Разгон кончился на кадре seq={warm_up_ended['seq']} sensor_ns={warm_up_ended['sensor_ns']}")
    ended = scene["ended"]
    if ended is None:
        lines.append("  Конец сцены: не записан (журнал оборван или сцена не закрыта)")
    else:
        last = ended["last_seq"]
        lines.append(f"  Конец сцены: {ended['reason']}, последний записанный кадр seq={'нет' if last is None else last}")
    for frame in scene["frames_not_recorded"]:
        lines.append(f"  Рекордер не записал кадр seq={frame['seq']} (поток {frame['stream']}): {frame['reason']}")
    for gap in scene["frames_discarded"]:
        lines.append(
            f"  Смена потока выбросила {gap['count']} кадров seq={gap['first_seq']}..{gap['last_seq']} (поток {gap['stream']}): "
            f"{gap['reason']}; {'сцена продолжается' if gap['scene_continued'] else 'дальше сцены нет: её кончила потеря кадра'}"
        )
    if scene["memory_resets"]:
        owners = ", ".join(f"{owner}={count}" for owner, count in scene["memory_resets"].items())
        lines.append(f"  Память сброшена на старте: {owners}")
    return lines


def find_scene_anomalies(journal: Journal, collector) -> None:
    """Аномалии сцены: кадр, не записанный рекордером, и нештатный конец сцены. У журнала видео ничего не ищет.

    Кадры, выброшенные сменой потока (``scene_frames_discarded``), аномалией не считаются: это явный пропуск нормальной смены
    объектива, он виден в ``summary`` и ``scene-reconcile``."""
    if not journal.is_scene:
        return
    for record in scene_events(journal, EVENT_FRAME_NOT_RECORDED):
        reason = str_field(record, "reason") or "?"
        collector.add(KIND_FRAME_NOT_RECORDED, record, f"рекордер не записал кадр: {reason} (поток {stream_of(record)}; конец сцены)")
    for record in scene_events(journal, EVENT_ENDED):
        reason = str_field(record, "reason")
        if reason in ABNORMAL_END_REASONS:
            last = int_field(record, "last_seq")
            collector.add(KIND_ENDED_ABNORMALLY, record, f"сцена кончилась нештатно: {reason}; последний записанный кадр seq={'нет' if last is None else last}")
