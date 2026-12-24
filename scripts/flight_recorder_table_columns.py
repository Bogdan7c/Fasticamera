"""Колонки команды ``table``: описание КАЖДОЙ колонки данными в одном месте.

Новая колонка = одна запись в ``COLUMNS``. Значение колонки берётся из словаря чисел своей группы (``key``), который строит
``flight_recorder_table`` из готовых разборов систем (экспозиция, белое, фокус, шумодав, стабилизатор, скорость): логика
разбора здесь не повторяется. ``layer`` — слой журнала, без которого колонка пуста (``None`` — основа, есть всегда);
``record`` — откуда число берётся (для ``--list-columns`` и для причины пустоты).
"""

from __future__ import annotations

from dataclasses import dataclass
from enum import StrEnum


class ColumnKind(StrEnum):
    """Как считать итоги по отрезку."""

    KEY = "key"  # опознавательное значение (номера, времена, суммы): итогов нет
    NUMBER = "number"  # число значений, среднее, медиана, p95, минимум, максимум
    CATEGORY = "category"  # решение или состояние: сколько раз какое значение


@dataclass(frozen=True)
class ColumnSpec:
    name: str
    group: str
    unit: str
    meaning: str
    record: str
    kind: ColumnKind
    key: str  # ключ в словаре чисел группы
    layer: str | None = None
    default: bool = False  # входит в обзор по умолчанию


def _column(name: str, group: str, unit: str, kind: ColumnKind, meaning: str, record: str, *, key: str | None = None, layer: str | None = None, default: bool = False) -> ColumnSpec:
    return ColumnSpec(name, group, unit, meaning, record, kind, key or name, layer, default)


KEY, NUM, CAT = ColumnKind.KEY, ColumnKind.NUMBER, ColumnKind.CATEGORY
ROW_GROUP = "row"  # колонки о самом кадре (не из системы)
ALWAYS_SHOWN = ("seq", "frame", "time_s")

COLUMNS: tuple[ColumnSpec, ...] = (
    _column("seq", "row", "—", KEY, "номер кадра камеры", "camera_frame.seq", default=True),
    _column("frame", "row", "—", KEY, "номер кадра материала (как play --frames)", "replay.jsonl index (папка прогона)", default=True),
    _column("time_s", "row", "с", KEY, "время от первого кадра таблицы по метке сенсора", "camera_frame.sensor_ns", default=True),
    _column("sensor_ns", "row", "нс", KEY, "метка сенсора кадра", "camera_frame.sensor_ns"),
    _column("lap", "row", "—", KEY, "круг повтора сцены", "replay.jsonl lap (папка прогона)"),
    _column("fate", "row", "—", CAT, "судьба: записан, отдан кодеру, потерян, выброшен, пропущен, не записан, без шага", "video_step, encoder_submit, muxer_packet, frame_lost…", default=True),
    _column("fate_reason", "row", "—", CAT, "причина судьбы", "frame_lost / frame_discarded / frame_skipped / video_step", default=True),
    _column("file_pts_s", "row", "с", KEY, "метка кадра в видеофайле (только записанный в файл)", "muxer_packet.file_pts_us", default=True),
    _column("encoder_pts_s", "row", "с", KEY, "метка, отданная кодеру, от первой подачи", "encoder_submit.pts_ns", default=True),
    _column("picture_sum", "row", "—", KEY, "контрольная сумма картинки, отданной кодеру", "video-sums.jsonl (папка прогона)"),
    _column("exposure_ms", "camera", "мс", NUM, "выдержка, применённая камерой", "camera_frame.exposure_ns", default=True),
    _column("iso", "camera", "ISO", NUM, "чувствительность, применённая камерой", "camera_frame.iso", default=True),
    _column("frame_duration_ms", "camera", "мс", NUM, "длительность кадра сенсора", "camera_frame.frame_duration_ns"),
    _column("luminance_log2", "exposure", "log2", NUM, "средняя яркость кадра в области замера", "ae_metering", key="frame_luminance_log2", layer="exposure", default=True),
    _column("need_log2", "exposure", "log2 с·ISO", NUM, "потребная экспозиция сцены по замеру", "ae_metering", key="required_log2_s_iso", layer="exposure"),
    _column("target_log2", "exposure", "log2 с·ISO", NUM, "цель автоматики экспозиции", "ae_frame", key="target_log2_s_iso", layer="exposure"),
    _column("ev_gap", "exposure", "EV", NUM, "(применённое + подтяжка) минус цель", "ae_frame, camera_frame", key="effective_minus_target_ev", layer="exposure", default=True),
    _column("gain_ev", "exposure", "EV", NUM, "подтяжка яркости обработкой", "ae_frame", key="display_gain_ev", layer="exposure"),
    _column("ae_convergence", "exposure", "—", CAT, "сходимость автоэкспозиции", "ae_frame", key="convergence", layer="exposure"),
    _column("ae_authority", "exposure", "—", CAT, "кто управляет экспозицией", "ae_frame", key="authority", layer="exposure"),
    _column("ae_stats", "exposure", "—", CAT, "вердикт расписания статистики", "ae_frame", key="stats_verdict", layer="exposure"),
    _column("white_mired", "white", "mired", NUM, "белое, применённое рендером", "white_frame", key="mired", layer="white", default=True),
    _column("white_duv", "white", "duv", NUM, "сдвиг белого к зелёному/пурпурному", "white_frame", key="duv", layer="white"),
    _column("white_target_mired", "white", "mired", NUM, "цель белого", "white_frame", key="target_mired", layer="white"),
    _column("white_transition", "white", "—", CAT, "идёт ли переход белого", "white_frame", key="transition", layer="white"),
    _column("white_origin", "white", "—", CAT, "чьё это белое", "white_state", key="origin", layer="white"),
    _column("focus_diopters", "focus", "дптр", NUM, "дистанция фокусировки", "focus_frame", key="distance_diopters", layer="focus", default=True),
    _column("focus_state", "focus", "—", CAT, "состояние автофокуса", "focus_frame", key="af_state", layer="focus"),
    _column("lens_state", "focus", "—", CAT, "линза стоит или движется", "focus_frame", layer="focus"),
    _column("denoise_outcome", "denoise", "—", CAT, "что шумодав сделал с кадром", "denoise_frame", key="outcome", layer="denoise", default=True),
    _column("denoise_restart", "denoise", "—", CAT, "причина сброса памяти шумодава", "denoise_frame", key="restart_reason", layer="denoise"),
    _column("denoise_frames_held", "denoise", "кадры", NUM, "длина накопленной истории", "denoise_frame", key="frames_held", layer="denoise", default=True),
    _column("denoise_align", "denoise", "—", CAT, "вердикт совмещения на видеокарте", "denoise_align", key="align_status", layer="denoise", default=True),
    _column("denoise_model", "denoise", "—", CAT, "модель движения совмещения", "denoise_align", key="model", layer="denoise"),
    _column("denoise_inlier_tiles", "denoise", "плитки", NUM, "согласных плиток совмещения", "denoise_align", key="inlier_tiles", layer="denoise"),
    _column("denoise_error_px", "denoise", "px", NUM, "ожидаемая ошибка совмещения", "denoise_align", key="expected_error_px", layer="denoise"),
    _column("denoise_n_eff", "denoise", "кадры", NUM, "средняя эффективная длина накопления по кадру", "shader_summary denoise_readout", key="n_eff", layer="denoise"),
    _column("stab_outcome", "stab", "—", CAT, "исход стабилизатора", "stab_frame", key="outcome", layer="stabilization"),
    _column("stab_x_deg", "stab", "°", NUM, "поправка по горизонтали (модуль)", "stab_frame.correction", key="correction_x_deg", layer="stabilization", default=True),
    _column("stab_y_deg", "stab", "°", NUM, "поправка по вертикали (модуль)", "stab_frame.correction", key="correction_y_deg", layer="stabilization", default=True),
    _column("stab_roll_deg", "stab", "°", NUM, "поправка крена (модуль)", "stab_frame.correction", key="correction_z_deg", layer="stabilization"),
    _column("camera_speed_deg_s", "stab", "°/с", NUM, "скорость камеры по гироскопу", "stab_input.push", layer="stabilization", default=True),
    _column("auto_zoom", "stab", "×", NUM, "автозум стабилизатора", "stab_frame.auto_zoom", layer="stabilization", default=True),
    _column("crop_scale", "stab", "×", NUM, "масштаб кропа стабилизатора", "stab_frame.crop_scale", layer="stabilization"),
    _column("stab_clamped", "stab", "—", CAT, "поправка упёрлась в край", "stab_frame.clamped", key="clamped", layer="stabilization"),
    _column("stab_margin_px", "stab", "px", NUM, "запас до края кадра", "stab_frame.edge_margin_px", key="edge_margin_px", layer="stabilization"),
    _column("zoom_factor", "zoom", "×", NUM, "зум плана кадра", "zoom_plan", key="zoom", layer="processing_zoom"),
    _column("zoom_kind", "zoom", "—", CAT, "широкий или чёткий план", "zoom_plan", key="kind", layer="processing_zoom"),
    _column("cpu_ms", "time", "мс", NUM, "процессор шага целиком", "video_step.cpu_ns", key="cpu_total", default=True),
    _column("gpu_ms", "time", "мс", NUM, "видеокарта шага целиком", "video_step_gpu", key="gpu_total", default=True),
    _column("gpu_denoise_ms", "time", "мс", NUM, "видеокарта: совмещение шумодава", "video_step_gpu", key="gpu_denoise_align"),
    _column("gpu_isp_ms", "time", "мс", NUM, "видеокарта: ISP и варп", "video_step_gpu", key="gpu_isp_warp"),
    _column("cpu_record_ms", "time", "мс", NUM, "процессор: запись команд", "video_step_cpu", key="cpu_record", layer="speed_encoder"),
    _column("encoder_ms", "time", "мс", NUM, "задержка кодера (показ -> пакет)", "encoder_present, encoder_output", key="encoder_latency", layer="speed_encoder"),
    _column("muxer_write_ms", "time", "мс", NUM, "запись кадра в файл", "muxer_write", key="muxer_write", layer="speed_encoder"),
)

COLUMN_BY_NAME = {column.name: column for column in COLUMNS}
GROUPS = tuple(dict.fromkeys(column.group for column in COLUMNS))


class UnknownColumn(ValueError):
    """Имя колонки или группы, которого нет."""


def select_columns(request: str | None) -> list[ColumnSpec]:
    """Колонки по списку «имя или группа через запятую»; ``None`` — обзор по умолчанию. Опознавательные — всегда первыми."""
    if request is None:
        return [column for column in COLUMNS if column.default]
    chosen: list[ColumnSpec] = [COLUMN_BY_NAME[name] for name in ALWAYS_SHOWN]
    parts = [part.strip() for part in request.split(",") if part.strip()]
    if not parts:
        raise UnknownColumn("список колонок пуст")
    for part in parts:
        if part in COLUMN_BY_NAME:
            found = [COLUMN_BY_NAME[part]]
        elif part in GROUPS:
            found = [column for column in COLUMNS if column.group == part]
        else:
            raise UnknownColumn(f"неизвестная колонка или группа «{part}» (список — table --list-columns; группы: {', '.join(GROUPS)})")
        chosen.extend(column for column in found if column not in chosen)
    return chosen


def list_columns_text() -> str:
    """Таблица ``--list-columns``."""
    lines = ["имя                    группа    единица      обзор  смысл  [источник; слой]"]
    for column in COLUMNS:
        layer = "основа" if column.layer is None else f"слой {column.layer}"
        mark = "да" if column.default else ""
        lines.append(f"{column.name:<22} {column.group:<9} {column.unit:<12} {mark:<6} {column.meaning}  [{column.record}; {layer}]")
    return "\n".join(lines)
