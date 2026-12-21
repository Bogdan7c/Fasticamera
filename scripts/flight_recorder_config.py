"""Константы и пороги инструмента чёрного ящика (``scripts/flight_recorder.py``).

Коды выхода и пути здесь, пороги странностей — в ``flight_recorder_thresholds.toml`` (единственный источник
умолчаний: в коде их нет, чтобы не разошлись с файлом).
"""

from __future__ import annotations

import tomllib
from dataclasses import dataclass, fields
from pathlib import Path

EXIT_OK = 0
EXIT_PROBLEMS = 1  # расхождения (reconcile), связь не найдена (at), проблемы переноса (pull)
EXIT_UNREADABLE = 2  # журнал/видео не читается, нет устройства или инструмента
EXIT_UNSUPPORTED_SCHEMA = 3  # schema журнала неизвестна инструменту: честный отказ
EXIT_USAGE = 64

# Схемы журнала, которые понимает инструмент. Схема 2 (sim-04) добавила запись сцены (``header.mode = "scene"``, блок
# ``scene`` вместо ``video``) и события сцены; записи видео в ней те же, что в схеме 1. Схема 3 (sim-05) добавила сквозной
# номер ``n`` у каждой строки (кроме ``header``/``footer``), записи-входы человека и датчиков (``settings_change``,
# ``settings_state``, ``look_recipe``, ``sensor_delivery``, поля ``after`` и ``cause`` у действий) и переименовала число
# отсчётов ``gyro_samples`` из ``n`` в ``count``. Вперёд-совместимость внутри схемы: новые виды и поля не ломают разбор, а
# неизвестная схема (4+) — отказ, чтобы не выдать уверенную чушь по чужому формату.
SUPPORTED_SCHEMAS = (1, 2, 3)

# С какой схемы у строк журнала есть сквозной номер ``n`` и пишутся записи-входы (sim-05, E134).
INPUTS_SINCE_SCHEMA = 3

# Минимум интервалов (или шагов), при котором медиана «обычного» значения что-то значит.
MIN_INTERVALS_FOR_MEDIAN = 5

DEFAULT_PACKAGE = "dev.fasticamera"
# Каталог журналов внутри внешней папки приложения (getExternalFilesDir(null)).
JOURNAL_SUBDIRECTORY = "flight-recorder"
JOURNAL_SUFFIX = ".journal.jsonl"
# Куда приложение кладёт готовое видео; имя файла берётся из заголовка журнала (video.file_name).
PHONE_VIDEO_DIRECTORY = "/sdcard/DCIM/Camera"
DEFAULT_DESTINATION = Path.home() / "fasticamera-captures" / "flight-recorder"

DEFAULT_THRESHOLDS_PATH = Path(__file__).with_name("flight_recorder_thresholds.toml")


# Значения ``video.muxer_backend`` заголовка журнала. Свои муксеры пишут время точно (только округление до тика
# контейнера), системный MPEG4Writer Android сам «подгоняет» длительности сэмплов и сдвигает время.
OWN_MUXER_BACKENDS = frozenset({"rust_mov", "rust_mp4"})
SYSTEM_MP4_BACKEND = "system_mp4"


class ThresholdsError(ValueError):
    """Файл порогов не читается или содержит неизвестный/неверный ключ."""


@dataclass(frozen=True)
class Thresholds:
    """Пороги странностей. Поля один в один совпадают с ключами ``flight_recorder_thresholds.toml``."""

    sensor_gap_factor: float
    video_step_cpu_period_fraction: float
    video_step_wait_excess_period_fraction: float
    video_step_gpu_total_period_fraction: float
    screen_skip_outcomes: tuple[str, ...]
    screen_skip_run_min: int
    screen_hard_outcomes: tuple[str, ...]
    shown_repeat_factor: float
    shown_repeat_min_runs: int
    shown_repeat_max: int
    present_interval_deviation_fraction: float
    pts_match_tolerance_ns: int
    muxer_write_period_fraction: float
    muxer_lock_wait_period_fraction: float
    encoder_latency_excess_period_fraction: float
    writer_queue_backlog_depth: int
    lost_window_frames: int
    lost_outlier_period_fraction: float
    lost_clock_window_periods: float
    lost_clock_tail_periods: float
    reconcile_pts_tolerance_own_muxer_us: int
    reconcile_pts_tolerance_system_mp4_us: int
    reconcile_report_limit: int
    stab_clamp_run_min_frames: int
    stab_horizon_limit_run_min_frames: int
    stab_gyro_gap_ms: float
    stab_correction_jump_deg_per_frame: float
    stab_correction_jump_motion_ratio: float
    stab_look_ahead_slack_frames: int
    stab_at_gyro_rows: int
    stab_export_warmup_s: float
    stab_export_margin_before_ms: float
    stab_export_margin_after_ms: float
    denoise_reset_run_per_second: float
    denoise_gpu_fallback_run_min_count: int
    denoise_cluster_gap_frames: int
    denoise_short_history_frames: int
    denoise_short_history_run_min_frames: int
    denoise_link_window_ms: float
    denoise_join_max_delay_frames: int
    denoise_reconcile_counters_max_age_ms: float
    denoise_reconcile_ingest_lead_ms: float
    denoise_report_row_limit: int
    denoise_plastic_d2_ratio: float
    denoise_plastic_rejected_share_max: float
    denoise_plastic_y_cleaned_share_min: float
    denoise_burst_rejected_share: float
    denoise_burst_min_evaluated_share: float
    denoise_burst_gap_frames: int
    exposure_mismatch_shutter_tolerance_fraction: float
    exposure_mismatch_iso_tolerance_fraction: float
    exposure_jump_ev_per_frame: float
    exposure_jump_window_ev: float
    exposure_jump_window_frames: int
    exposure_jump_cluster_gap_frames: int
    exposure_cause_window_ms: float
    exposure_request_late_frames: int
    exposure_latency_frame_number_step_max: int
    exposure_stamp_lost_run_min_frames: int
    exposure_report_row_limit: int
    white_jump_mired: float
    white_jump_duv: float
    focus_hunting_window_ms: float
    focus_hunting_min_af_changes: int
    focus_hunting_min_reversals: int
    focus_hunting_min_step_diopters: float
    three_a_reconcile_counters_max_age_ms: float


def _read_toml(path: Path) -> dict:
    try:
        with path.open("rb") as handle:
            return tomllib.load(handle)
    except OSError as error:
        raise ThresholdsError(f"файл порогов {path} не читается: {error}") from error
    except tomllib.TOMLDecodeError as error:
        raise ThresholdsError(f"файл порогов {path} не TOML: {error}") from error


def load_thresholds(override_path: Path | None = None) -> Thresholds:
    """Умолчания из ``flight_recorder_thresholds.toml``, поверх них (если задан) ключи из ``override_path``."""
    merged = _read_toml(DEFAULT_THRESHOLDS_PATH)
    if override_path is not None:
        merged.update(_read_toml(override_path))
    expected = {field.name: field for field in fields(Thresholds)}
    unknown = sorted(set(merged) - set(expected))
    if unknown:
        raise ThresholdsError(f"неизвестные пороги: {', '.join(unknown)}")
    missing = sorted(set(expected) - set(merged))
    if missing:
        raise ThresholdsError(f"в файле порогов нет ключей: {', '.join(missing)}")
    prepared: dict[str, object] = {}
    for name, value in merged.items():
        if isinstance(value, list):
            value = tuple(value)
        if isinstance(value, bool) or not isinstance(value, (int, float, tuple)):
            raise ThresholdsError(f"порог {name}: неожиданное значение {value!r}")
        prepared[name] = value
    return Thresholds(**prepared)  # type: ignore[arg-type]


@dataclass(frozen=True)
class PtsTolerance:
    """Допуск времени пакета «файл против журнала» и то, откуда он взят (для отчёта и предупреждений)."""

    tolerance_us: int
    muxer_backend: str | None  # как записано в заголовке журнала; ``None`` — не указан
    warning: str | None  # не ``None``, если бэкенд неизвестен и применён строгий допуск


def pts_tolerance_for(header: dict, thresholds: Thresholds) -> PtsTolerance:
    """Единственное место, где допуск времени выбирается по ``video.muxer_backend`` заголовка журнала.

    Им пользуются и ``reconcile``, и ``at --frame-out`` — допуск не может разойтись между командами.
    Неизвестный или пропавший бэкенд — не сбой: берём СТРОГИЙ допуск (ложное расхождение лучше ложного «сошлось»)
    и сообщаем об этом громко в ``warning``.
    """
    video = header.get("video")
    backend = video.get("muxer_backend") if isinstance(video, dict) else None
    if not isinstance(backend, str):
        backend = None
    if backend == SYSTEM_MP4_BACKEND:
        return PtsTolerance(thresholds.reconcile_pts_tolerance_system_mp4_us, backend, None)
    if backend in OWN_MUXER_BACKENDS:
        return PtsTolerance(thresholds.reconcile_pts_tolerance_own_muxer_us, backend, None)
    shown = "не указан" if backend is None else repr(backend)
    warning = (
        f"video.muxer_backend в заголовке журнала {shown} (известны: {SYSTEM_MP4_BACKEND}, "
        f"{', '.join(sorted(OWN_MUXER_BACKENDS))}): применён строгий допуск времени "
        f"{thresholds.reconcile_pts_tolerance_own_muxer_us} мкс; для системного муксера он может дать ложные расхождения"
    )
    return PtsTolerance(thresholds.reconcile_pts_tolerance_own_muxer_us, backend, warning)
