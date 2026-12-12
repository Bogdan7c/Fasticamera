"""Обёртки над внешними ``ffprobe``/``ffmpeg``: пакеты видеодорожки и точное извлечение кадра по pts.

Время везде — микросекунды относительно начала файла. Считается из целого ``pts`` и ``time_base`` потока
(рациональная арифметика), а не из округлённого ``pts_time`` текста ffprobe.
"""

from __future__ import annotations

import json
import subprocess
from dataclasses import dataclass
from fractions import Fraction
from pathlib import Path

TOOL_TIMEOUT_SECONDS = 300.0


class VideoToolError(Exception):
    """ffprobe/ffmpeg нет, упал или вернул не то, что ожидалось (код выхода 2)."""


@dataclass(frozen=True)
class VideoPacketTime:
    """Пакет видеодорожки: время показа в мкс (``pts``) относительно начала файла и размер в байтах."""

    pts_us: int
    size_bytes: int


def _run_tool(arguments: list[str]) -> str:
    try:
        completed = subprocess.run(
            arguments, capture_output=True, text=True, errors="replace", timeout=TOOL_TIMEOUT_SECONDS, check=False
        )
    except FileNotFoundError as error:
        raise VideoToolError(f"не найден {arguments[0]}: {error}") from error
    except subprocess.TimeoutExpired as error:
        raise VideoToolError(f"{arguments[0]} не ответил за {TOOL_TIMEOUT_SECONDS:g} с") from error
    if completed.returncode != 0:
        raise VideoToolError(f"{arguments[0]} вернул код {completed.returncode}: {completed.stderr.strip()[:300]}")
    return completed.stdout


def _probe_json(video: Path, entry: str) -> dict:
    """``entry``: ``-show_packets`` или ``-show_frames``; в ответе ещё и ``time_base`` видеопотока."""
    wanted = "stream=time_base:packet=pts,size" if entry == "-show_packets" else "stream=time_base:frame=pts"
    text = _run_tool(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_streams", entry, "-show_entries", wanted, "-of", "json", str(video)]
    )
    try:
        return json.loads(text)
    except json.JSONDecodeError as error:
        raise VideoToolError(f"ffprobe вернул не JSON: {error}") from error


def _time_base(probed: dict, video: Path) -> Fraction:
    streams = probed.get("streams") or []
    if not streams:
        raise VideoToolError(f"в {video} нет видеодорожки")
    try:
        numerator, denominator = str(streams[0]["time_base"]).split("/")
        return Fraction(int(numerator), int(denominator))
    except (KeyError, ValueError, ZeroDivisionError) as error:
        raise VideoToolError(f"у видеодорожки {video} нет понятного time_base") from error


def _to_microseconds(pts_values: list, time_base: Fraction, what: str) -> list[int]:
    result = []
    for entry in pts_values:
        raw = entry.get("pts")
        if raw is None or raw == "N/A":
            raise VideoToolError(f"ffprobe не дал pts у {what}: время по нему не восстановить")
        result.append(round(Fraction(int(raw)) * time_base * 1_000_000))
    return result


def _packet_sizes(packets: list[dict]) -> list[int]:
    """Размеры пакетов в байтах из ответа ffprobe (он отдаёт их строками); нет размера — ошибка, а не нуль."""
    sizes = []
    for entry in packets:
        try:
            sizes.append(int(entry["size"]))
        except (KeyError, TypeError, ValueError) as error:
            raise VideoToolError(f"ffprobe не дал размер пакета ({entry!r}): сверить пакет с журналом по размеру нельзя") from error
    return sizes


def probe_video_packets(video: Path) -> list[VideoPacketTime]:
    """Пакеты видеодорожки (время и размер) по возрастанию pts (в файле они лежат в порядке декодирования)."""
    probed = _probe_json(video, "-show_packets")
    packets = probed.get("packets", [])
    times = _to_microseconds(packets, _time_base(probed, video), "пакета")
    sizes = _packet_sizes(packets)
    return sorted((VideoPacketTime(pts_us, size) for pts_us, size in zip(times, sizes)), key=lambda packet: packet.pts_us)


def probe_frame_pts_us(video: Path) -> list[int]:
    """pts декодированных кадров в порядке показа: индекс в списке = номер кадра для фильтра ``select=eq(n,..)``."""
    probed = _probe_json(video, "-show_frames")
    return _to_microseconds(probed.get("frames", []), _time_base(probed, video), "кадра")


def extract_frame_png(video: Path, frame_index: int, output_png: Path) -> None:
    """Вынимает кадр ``frame_index`` (по номеру в порядке показа, найденному по pts) в PNG.

    Номер найден точным совпадением pts, поэтому кадр тот самый, а не «ближайший по времени».
    """
    output_png.parent.mkdir(parents=True, exist_ok=True)
    _run_tool(
        [
            "ffmpeg", "-v", "error", "-y", "-i", str(video),
            "-vf", f"select=eq(n\\,{frame_index})",
            "-frames:v", "1", "-fps_mode", "passthrough", str(output_png),
        ]
    )
    if not output_png.is_file() or output_png.stat().st_size == 0:
        raise VideoToolError(f"ffmpeg не вынул кадр {frame_index} из {video}")


def find_frame_index(frame_pts_us: list[int], target_pts_us: int, tolerance_us: int) -> int | None:
    """Номер кадра с pts в пределах допуска; два подходящих — ``None`` (неоднозначность не угадываем)."""
    matches = [index for index, pts_us in enumerate(frame_pts_us) if abs(pts_us - target_pts_us) <= tolerance_us]
    return matches[0] if len(matches) == 1 else None
