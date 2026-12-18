"""Склейка двух правд шумодава (E35) и связи сброса с событиями вокруг него.

Сброс памяти шумодава виден в журнале с двух сторон:

  * видеокарта (``denoise_align{status: fallback_reset}`` или base ``denoise_gpu_reset``) — РЕАЛЬНЫЙ кадр сброса N,
    вердикт известен после fence слота;
  * процессор узнаёт об этом КАДРОМ ПОЗЖЕ: на кадре N+k у него нет опоры совмещения, и он пишет свой сброс
    (``denoise_frame{outcome: restarted, restart.anchor_missing: gpu_fallback_reset}``, а у сборок без этого поля —
    с причиной-заменителем ``motion_unavailable``). Это ЭХО, а не второй сброс.

``build_episodes`` склеивает пару в ОДИН эпизод с реальным кадром N и задержкой эха в кадрах; сбросы процессора без
пары остаются отдельными эпизодами. Частота сбросов, список сбросов и аномалии считают эпизоды, а сверка со старыми
счётчиками — СЫРЫЕ записи (``frames_restarted`` старой диагностики включает и эхо).

Связь с кадром — по ключу ``(seq, sensor_ns)``; с остальными событиями (смена зума, потока, объектива) — по метке
журнала ``t`` в окне ``denoise_link_window_ms``: у ``stream_change{stream_inactive}`` и ``action{lens_switched}`` ключа
кадра может не быть.
"""

from __future__ import annotations

from bisect import bisect_right
from dataclasses import dataclass, field

from flight_recorder_denoise import (
    GPU_FALLBACK_ANCHOR_MISSING,
    NANOSECONDS_PER_MILLISECOND,
    NANOSECONDS_PER_SECOND,
    STAND_IN_RESTART_REASON,
    CpuRestart,
    DenoiseIndex,
    GpuReset,
    frame_key,
    number_of,
    sub,
)
from flight_recorder_config import Thresholds
from flight_recorder_log import int_field, str_field

# Виды эпизода.
KIND_CPU = "cpu"  # сброс решил процессор сам (первый кадр, запрос, смена потока, шум не готов…)
KIND_GPU_ECHOED = "gpu_echoed"  # сброс на видеокарте кадра N + эхо процессора на кадре N+k
KIND_GPU_UNECHOED = "gpu_unechoed"  # сброс на видеокарте без эха на процессоре в пределах задержки
KIND_ECHO_ORPHAN = "echo_orphan"  # эхо процессора («опоры нет из-за сброса на видеокарте»), а записи видеокарты нет
# Основание склейки.
BASIS_ANCHOR = "anchor_missing"  # процессор сам написал, что опоры нет из-за сброса на видеокарте
BASIS_STAND_IN = "motion_unavailable_stand_in"  # записи кадра нет, остался base-сброс: только причина «нет движения»

# Причина запроса, которая сбой, а не объяснение: исполнитель не смог выполнить решение, память в неизвестном состоянии.
FAILURE_CAUSES = frozenset({"processing_failed"})
KNOWN_CAUSES = frozenset(
    {
        "seek", "reenabled", "lens_changed", "mode_changed", "stream_restarted", "returned_from_background", "surface_lost",
        "processing_failed", "explicit", "recreated_new_extent", "recreated_after_vram_release", "scene_start",
    }
)


@dataclass(frozen=True)
class ResetEpisode:
    """Один настоящий сброс памяти: реальный кадр, сторона процессора, сторона видеокарты и как они склеены."""

    kind: str
    seq: int  # РЕАЛЬНЫЙ кадр сброса: у склеенной пары — кадр видеокарты N
    sensor_ns: int
    t: int  # метка журнала записи кадра сброса (запись кадра процессора, иначе запись видеокарты)
    cpu: CpuRestart | None  # у склеенной пары это ЭХО на кадре N+k
    gpu: GpuReset | None
    delay_frames: int | None  # задержка эха: seq эха - seq кадра видеокарты
    join_basis: str | None
    prehistory: bool
    notes: tuple[str, ...] = ()
    follow_ups: tuple[GpuReset, ...] = ()  # хвосты гонки конвейера того же сброса видеокарты (см. ``GpuReset.is_pipeline_follow_up``)

    @property
    def counts_toward_frequency(self) -> bool:
        """Входит ли сброс в частоту и в серии: предыстория и первый кадр цепочки БЕЗ названной причины запроса (память
        начинается по определению) — нет. ``first_frame`` с причиной (пересоздание шумодава: ``recreated_*``, смена объектива…) —
        настоящий сброс посреди записи, он считается."""
        return not self.prehistory and not (self.reason == "first_frame" and self.cause is None)

    @property
    def reason(self) -> str | None:
        """Причина сброса, как её называет журнал: для сброса видеокарты — ``gpu_fallback_reset``, иначе причина процессора."""
        if self.gpu is not None:
            return "gpu_fallback_reset"
        return None if self.cpu is None else self.cpu.reason

    @property
    def cause(self) -> str | None:
        """Причина ЗАПРОСА сброса (MemoryResetCause), если есть; у эха видеокарты запроса нет."""
        return None if self.cpu is None or self.gpu is not None else self.cpu.cause

    def to_json(self) -> dict:
        return {
            "kind": self.kind, "seq": self.seq, "sensor_ns": self.sensor_ns, "reason": self.reason, "cause": self.cause,
            "cpu": None if self.cpu is None else self.cpu.to_json(), "gpu": None if self.gpu is None else self.gpu.to_json(),
            "delay_frames": self.delay_frames, "join_basis": self.join_basis, "prehistory": self.prehistory, "notes": list(self.notes),
            "pipeline_follow_ups": [follow_up.seq for follow_up in self.follow_ups],
        }


def _echo_basis(restart: CpuRestart) -> str | None:
    """Может ли сброс процессора быть эхом сброса видеокарты и по какому признаку; ``None`` — не может.

    Причина ``motion_unavailable`` без ``anchor_missing`` у записи кадра — НАСТОЯЩИЙ отказ движения этой сборки (``too_large``,
    ``excessive_motion_blur``, ``no_evidence``…): сборка сама пишет, почему опоры нет, и тут она молчит, значит опора была. Слабое
    основание допустимо, только когда записи кадра нет и остался лишь base-событие ``denoise_reset`` (в нём ни ``anchor_missing``,
    ни ``motion`` нет — различить нечем); такой сброс остаётся слабой догадкой с пометкой в эпизоде."""
    if restart.anchor_missing == GPU_FALLBACK_ANCHOR_MISSING:
        return BASIS_ANCHOR
    if restart.anchor_missing is None and not restart.from_frame_record and restart.reason == STAND_IN_RESTART_REASON:
        return BASIS_STAND_IN
    return None


def build_episodes(index: DenoiseIndex, thresholds: Thresholds) -> list[ResetEpisode]:
    """Эпизоды сбросов по возрастанию времени сенсора. Каждая запись процессора и видеокарты попадает ровно в один эпизод."""
    restarts = index.cpu_restarts()
    gpu_resets, follow_ups = _attach_follow_ups(index.gpu_resets(), thresholds.denoise_join_max_delay_frames)
    gpu_by_seq_order = sorted(gpu_resets, key=lambda reset: reset.seq)
    gpu_seqs = [reset.seq for reset in gpu_by_seq_order]  # по возрастанию seq для поиска «ближайшего предыдущего»
    max_delay = thresholds.denoise_join_max_delay_frames

    # Эхо принадлежит БЛИЖАЙШЕМУ предшествующему сбросу видеокарты в пределах задержки; из претендентов сброс забирает
    # первое сильное основание, иначе первое слабое. Остальные остаются обычными сбросами процессора.
    candidates: dict[tuple[int, int], list[tuple[str, CpuRestart]]] = {}
    orphan_echoes: list[CpuRestart] = []
    for restart in restarts:
        basis = _echo_basis(restart)
        if basis is None:
            continue
        position = bisect_right(gpu_seqs, restart.seq - 1) - 1  # последний сброс видеокарты со seq строго меньше
        owner = gpu_by_seq_order[position] if position >= 0 and restart.seq - gpu_by_seq_order[position].seq <= max_delay else None
        if owner is None:
            if basis == BASIS_ANCHOR:  # слабое основание без записи видеокарты — просто сброс «нет движения»
                orphan_echoes.append(restart)
            continue
        candidates.setdefault(owner.key, []).append((basis, restart))

    claimed: dict[tuple[int, int], tuple[str, CpuRestart]] = {}
    for key, options in candidates.items():
        options.sort(key=lambda item: (item[0] != BASIS_ANCHOR, item[1].seq))  # сильное основание первым, дальше по кадрам
        claimed[key] = options[0]
    echo_keys = {echo.key for _, echo in claimed.values()}  # эхо уже вошло в эпизод сброса видеокарты
    orphan_keys = {orphan.key for orphan in orphan_echoes}

    episodes: list[ResetEpisode] = []
    for reset in gpu_resets:
        echo = claimed.get(reset.key)
        real_t = _frame_t(index, reset.key, fallback=reset.t)
        if echo is None:
            note = f"эха сброса на процессоре в пределах {max_delay} кадров нет (запись оборвана или кадры не отправлены)"
            episodes.append(
                ResetEpisode(
                    KIND_GPU_UNECHOED, reset.seq, reset.sensor_ns, real_t, None, reset, None, None, reset.prehistory, (note,),
                    tuple(follow_ups.get(reset.key, ())),
                )
            )
            continue
        basis, restart = echo
        notes = () if basis == BASIS_ANCHOR else ("склейка по причине «нет движения» base-события: записи кадра процессора нет, признака anchor_missing не видно",)
        episodes.append(
            ResetEpisode(
                KIND_GPU_ECHOED, reset.seq, reset.sensor_ns, real_t, restart, reset, restart.seq - reset.seq, basis,
                reset.prehistory, notes, tuple(follow_ups.get(reset.key, ())),
            )
        )
    for restart in restarts:
        if restart.key in echo_keys:
            continue
        orphan = restart.key in orphan_keys
        notes = ("процессор написал «опоры нет из-за сброса на видеокарте», а записи видеокарты (denoise_align/denoise_gpu_reset) нет",) if orphan else ()
        episodes.append(
            ResetEpisode(
                KIND_ECHO_ORPHAN if orphan else KIND_CPU, restart.seq, restart.sensor_ns, restart.t, restart, None, None,
                BASIS_ANCHOR if orphan else None, restart.prehistory, notes,
            )
        )
    return sorted(episodes, key=lambda episode: (episode.sensor_ns, episode.seq))


def _attach_follow_ups(resets: list[GpuReset], max_delay: int) -> tuple[list[GpuReset], dict[tuple[int, int], list[GpuReset]]]:
    """Отделяет хвосты гонки конвейера от настоящих сбросов видеокарты и привязывает каждый к ближайшему предшествующему настоящему
    сбросу не дальше ``max_delay`` кадров. Хвост без такого сброса (запись началась посреди гонки, настоящий потерян) остаётся
    самостоятельным сбросом: прятать его нельзя. Возвращает ``(сбросы без привязанных хвостов, ключ настоящего → его хвосты)``."""
    real = [reset for reset in resets if not reset.is_pipeline_follow_up]
    attached: dict[tuple[int, int], list[GpuReset]] = {}
    kept = list(real)
    for follow_up in (reset for reset in resets if reset.is_pipeline_follow_up):
        owner = max(
            (reset for reset in real if 0 < follow_up.seq - reset.seq <= max_delay), key=lambda reset: reset.seq, default=None
        )
        if owner is None:
            kept.append(follow_up)
        else:
            attached.setdefault(owner.key, []).append(follow_up)
    return sorted(kept, key=lambda reset: (reset.sensor_ns, reset.seq)), attached


def _frame_t(index: DenoiseIndex, key: tuple[int, int], *, fallback: int) -> int:
    """Метка журнала записи кадра процессора (когда кадр отправлен); нет записи — запасное значение."""
    frame = index.frames_by_key.get(key)
    return fallback if frame is None else frame["t"]


def peak_count_per_second(times_ns: list[int]) -> int:
    """Наибольшее число событий в любом окне длиной 1 с (``times_ns`` по возрастанию); пусто — 0."""
    peak, first = 0, 0
    for last, time_ns in enumerate(times_ns):
        while time_ns - times_ns[first] >= NANOSECONDS_PER_SECOND:  # окно [t_first, t_first + 1 с) — полуоткрытое
            first += 1
        peak = max(peak, last - first + 1)
    return peak


# ---- связи эпизода с соседними событиями ----


@dataclass(frozen=True)
class EpisodeLinks:
    """Что происходило рядом с реальным кадром сброса (окно ``denoise_link_window_ms``) и чем сброс объяснён."""

    zoom_plan_changed: list[dict] = field(default_factory=list)
    stream_change: list[dict] = field(default_factory=list)
    lens_switched: list[dict] = field(default_factory=list)
    stream_inactive: list[dict] = field(default_factory=list)  # action{camera_stream_inactive}: камера замолчала, цепочка перезапускается
    motion: list[dict] = field(default_factory=list)  # совмещение кадров окна: статус, плитки, ожидаемая ошибка
    explained_by: list[str] = field(default_factory=list)

    @property
    def explained(self) -> bool:
        return bool(self.explained_by)

    def to_json(self) -> dict:
        return {
            "zoom_plan_changed": self.zoom_plan_changed, "stream_change": self.stream_change, "lens_switched": self.lens_switched,
            "stream_inactive": self.stream_inactive, "motion": self.motion, "explained_by": self.explained_by,
        }


def _near(records: list[dict], center_t: int, window_ns: float) -> list[dict]:
    return [record for record in records if abs(record["t"] - center_t) <= window_ns]


def _brief(record: dict, *names: str) -> dict:
    """Короткая выжимка записи: метка журнала, кадр (если есть) и выбранные поля."""
    return {"t": record["t"], "seq": record.get("seq"), **{name: record.get(name) for name in names}}


def motion_digest(index: DenoiseIndex, frame: dict) -> dict | None:
    """Совмещение кадра (по ключу): статус, модель, плитки, ошибки; кадра без записи совмещения нет — ``None``."""
    align = index.aligns_by_key.get(frame_key(frame))
    if align is None:
        return None
    return {
        "seq": align["seq"], "status": align.get("status"), "model": align.get("model"), "usable_tiles": align.get("usable_tiles"),
        "inlier_tiles": align.get("inlier_tiles"), "required_inliers": align.get("required_inliers"),
        "expected_error_px": number_of(align, "expected_error_px"), "residual_px": number_of(align, "residual_px"),
    }


def explanation_of(episode: ResetEpisode, links: EpisodeLinks) -> list[str]:
    """Чем объяснён сброс: названная причина (первый кадр, смена потока, запрос с ИЗВЕСТНОЙ причиной) и события рядом.

    Причина-сбой (``processing_failed``) и неизвестная метка запроса не объясняют ничего: сброс остаётся необъяснённым, а
    метка видна в тексте находки. У эха сброса видеокарты своей причины нет — его объясняют только события рядом.
    """
    explained: list[str] = []
    cpu = episode.cpu if episode.gpu is None else None
    if cpu is not None and cpu.cause not in FAILURE_CAUSES:
        known_cause = cpu.cause is not None and cpu.cause in KNOWN_CAUSES
        if cpu.reason in ("first_frame", "stream_changed") or (cpu.reason == "requested" and known_cause):
            explained.append(f"reason={cpu.reason}")
        if known_cause:
            explained.append(f"cause={cpu.cause}")
    if links.zoom_plan_changed:
        explained.append("zoom_plan_changed рядом")
    if links.stream_change:
        explained.append("stream_change рядом")
    if links.lens_switched:
        explained.append("lens_switched рядом")
    if links.stream_inactive:
        explained.append("camera_stream_inactive рядом")
    return explained


def link_episode(index: DenoiseIndex, episode: ResetEpisode, thresholds: Thresholds) -> EpisodeLinks:
    """События вокруг реального кадра сброса и объяснение сброса (``explained_by``; пусто — сброс ничем не объяснён)."""
    window_ns = thresholds.denoise_link_window_ms * NANOSECONDS_PER_MILLISECOND
    centre = episode.t
    motion_frames = index.frames_between_t(centre - round(window_ns), centre)  # кадры окна ДО сброса и сам кадр сброса
    motion = [digest for digest in (motion_digest(index, frame) for frame in motion_frames) if digest is not None]
    links = EpisodeLinks(
        zoom_plan_changed=[_brief(record, "from", "to", "switches") for record in _near(index.zoom_changes, centre, window_ns)],
        stream_change=[_brief(record, "generation", "camera", "cause") for record in _near(index.stream_changes, centre, window_ns)],
        lens_switched=[_brief(record, "camera") for record in _near(index.lens_switches, centre, window_ns)],
        stream_inactive=[_brief(record) for record in _near(index.stream_inactive_actions, centre, window_ns)],
        motion=motion,
    )
    return EpisodeLinks(
        links.zoom_plan_changed, links.stream_change, links.lens_switched, links.stream_inactive, links.motion,
        explanation_of(episode, links),
    )


def tile_status_counts(align: dict) -> dict[str, int]:
    """Сколько плиток каждого статуса в записи совмещения (``tiles`` есть, только если копия снята); плиток нет — пусто."""
    counts: dict[str, int] = {}
    tiles = align.get("tiles")
    for tile in tiles if isinstance(tiles, list) else []:
        status = str_field(tile, "status") if isinstance(tile, dict) else None
        counts[status or "?"] = counts.get(status or "?", 0) + 1
    return counts


def align_tile_grid(align: dict) -> tuple[int, int] | None:
    """Сетка плиток ``(колонки, строки)`` записи совмещения или ``None``."""
    grid = align.get("tile_grid")
    if isinstance(grid, list) and len(grid) == 2 and all(isinstance(side, int) and not isinstance(side, bool) for side in grid):
        return grid[0], grid[1]
    return None


def is_short_history(frame: dict, min_history: int) -> bool | None:
    """История кадра короче ``min_history``? ``None`` — ``frames_held`` в записи нет (кадр не судится).

    Предел накопления ``history.limit`` меньше порога делает порог недостижимым: тогда «короткая» — только история короче
    самого предела (иначе при ``limit`` ≤ порога КАЖДЫЙ кадр записи считался бы коротким).
    """
    held, _ = history_of(frame)
    if held is None:
        return None
    return held < effective_min_history(frame, min_history)


def effective_min_history(frame: dict, min_history: int) -> int:
    """Порог «короткой» истории для кадра: не выше предела накопления ``history.limit`` самого кадра (иначе порог недостижим)."""
    limit = history_of(frame)[1]
    return min(min_history, limit) if limit is not None and limit > 0 else min_history


def history_of(frame: dict) -> tuple[int | None, int | None]:
    """``(frames_held, limit)`` записи кадра шумодава; нет поля — ``None``."""
    history = sub(frame, "history")
    return int_field(history, "frames_held"), int_field(history, "limit")
