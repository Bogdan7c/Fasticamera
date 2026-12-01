#!/usr/bin/env python3
"""Независимый разбор MP4 видеопробы 06a через ``ffprobe`` и оценку рассинхрона A/V по хлопкам."""

from __future__ import annotations

import argparse
import json
import math
import statistics
import struct
import subprocess
import sys
from pathlib import Path


def _parse_fps(rate_str: str | None) -> float | None:
    if not rate_str or rate_str == "0/0":
        return None
    if "/" in rate_str:
        num, den = rate_str.split("/", 1)
        d = float(den)
        return float(num) / d if d > 0 else None
    return float(rate_str)


def _rotation_from_stream(stream: dict) -> int | None:
    for sd in stream.get("side_data_list") or []:
        if "rotation" in sd:
            return int(sd["rotation"])
    tags = stream.get("tags") or {}
    if "rotate" in tags:
        return int(tags["rotate"])
    return None


def analyze_probe_data(
    streams_info: dict,
    video_packets: list[dict],
    audio_packets: list[dict] | None = None,
    *,
    expect_format: str | None = None,
    expect_audio: bool = False,
    min_fps: float = 0.0,
) -> tuple[dict, list[str]]:
    """Разбирает метаданные и PTS пакетов MP4; возвращает ``(report_dict, problems)``."""
    streams = streams_info.get("streams") or []
    fmt = streams_info.get("format") or {}
    video = next((s for s in streams if s.get("codec_type") == "video"), None)
    audio = next((s for s in streams if s.get("codec_type") == "audio"), None)
    problems: list[str] = []

    if video is None:
        return {"error": "no video stream"}, ["в MP4 нет видеодорожки"]

    v_codec = video.get("codec_name")
    v_profile = video.get("profile")
    v_transfer = video.get("color_transfer")
    v_fps = _parse_fps(video.get("avg_frame_rate"))
    v_dur = float(video.get("duration") or fmt.get("duration") or 0.0)
    rotation = _rotation_from_stream(video)

    if v_codec != "hevc":
        problems.append(f"ожидался кодек hevc, получен {v_codec!r}")
    if expect_format == "hlg10":
        if v_profile != "Main 10":
            problems.append(f"hlg10: ожидался профиль 'Main 10', получен {v_profile!r}")
        if v_transfer != "arib-std-b67":
            problems.append(f"hlg10: ожидался color_transfer 'arib-std-b67', получен {v_transfer!r}")
    elif expect_format == "sdr8":
        if v_profile not in ("Main", "Main 10"):
            problems.append(f"sdr8: неожиданный профиль {v_profile!r}")

    if min_fps > 0 and (v_fps is None or v_fps < min_fps):
        problems.append(f"avg_fps={v_fps} ниже порога {min_fps}")

    v_pts_ms = [float(p["pts_time"]) * 1000.0 for p in video_packets if "pts_time" in p]
    pts_monotonic = all(b > a for a, b in zip(v_pts_ms, v_pts_ms[1:]))
    gaps_ms = [b - a for a, b in zip(v_pts_ms, v_pts_ms[1:])]
    if not pts_monotonic and v_pts_ms:
        problems.append("PTS видеокадров не строго возрастают")

    report: dict = {
        "video": {
            "codec": v_codec,
            "profile": v_profile,
            "pix_fmt": video.get("pix_fmt"),
            "color_transfer": v_transfer,
            "color_primaries": video.get("color_primaries"),
            "width": video.get("width"),
            "height": video.get("height"),
            "rotation_degrees": rotation,
            "avg_fps": round(v_fps, 2) if v_fps is not None else None,
            "duration_s": round(v_dur, 3),
            "packet_count": len(video_packets),
            "pts_monotonic": pts_monotonic,
            "min_pts_gap_ms": round(min(gaps_ms), 2) if gaps_ms else None,
            "median_pts_gap_ms": round(statistics.median(gaps_ms), 2) if gaps_ms else None,
            "max_pts_gap_ms": round(max(gaps_ms), 2) if gaps_ms else None,
            "gaps_over_25ms": sum(1 for g in gaps_ms if g > 25.0),
        }
    }

    if audio is not None:
        a_pts_ms = [float(p["pts_time"]) * 1000.0 for p in (audio_packets or []) if "pts_time" in p]
        a_monotonic = all(b >= a for a, b in zip(a_pts_ms, a_pts_ms[1:]))
        if not a_monotonic and a_pts_ms:
            problems.append("PTS аудиопакетов не монотонны")
        if audio.get("codec_name") != "aac":
            problems.append(f"ожидался аудиокодек aac, получен {audio.get('codec_name')!r}")
        report["audio"] = {
            "codec": audio.get("codec_name"),
            "sample_rate": int(audio.get("sample_rate") or 0),
            "channels": audio.get("channels"),
            "duration_s": round(float(audio.get("duration") or v_dur), 3),
            "packet_count": len(audio_packets or []),
            "pts_monotonic": a_monotonic,
        }
    elif expect_audio:
        problems.append("ожидалась аудиодорожка AAC, но в MP4 её нет")

    return report, problems


def estimate_clap_offset_ms(
    audio_rms_series: list[tuple[float, float]],
    video_luma_diff_series: list[tuple[float, float]],
) -> float | None:
    """Оценивает рассинхрон (``audio_peak_ms - video_peak_ms``) по пикам громкости и яркости в окне хлопка."""
    if not audio_rms_series or not video_luma_diff_series:
        return None
    a_peak_ms, _ = max(audio_rms_series, key=lambda item: item[1])
    v_peak_ms, _ = max(video_luma_diff_series, key=lambda item: item[1])
    return round(a_peak_ms - v_peak_ms, 2)


def _ffprobe_json(args: list[str]) -> dict:
    proc = subprocess.run(
        ["ffprobe", "-v", "error", "-of", "json", *args],
        check=True,
        capture_output=True,
        text=True,
    )
    return json.loads(proc.stdout)


def _measure_clap_window(mp4_path: Path, start_s: float, end_s: float) -> float | None:
    duration_s = max(0.5, end_s - start_s)
    audio_proc = subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-ss",
            str(start_s),
            "-t",
            str(duration_s),
            "-i",
            str(mp4_path),
            "-ac",
            "1",
            "-ar",
            "48000",
            "-f",
            "s16le",
            "pipe:1",
        ],
        check=True,
        capture_output=True,
    )
    pcm = audio_proc.stdout
    step_samples = 480  # 10 мс окно
    audio_rms: list[tuple[float, float]] = []
    for off in range(0, len(pcm) - step_samples * 2 + 1, step_samples * 2):
        samples = struct.unpack_from(f"<{step_samples}h", pcm, off)
        rms = math.sqrt(sum(s * s for s in samples) / step_samples)
        t_ms = (off // 2) / 48.0
        audio_rms.append((t_ms, rms))

    video_proc = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-read_intervals",
            f"{start_s}%+{duration_s}",
            "-select_streams",
            "v:0",
            "-show_entries",
            "frame=pts_time:frame_tags=lavfi.signalstats.YAVG",
            "-f",
            "lavfi",
            f"movie={mp4_path},signalstats",
            "-of",
            "json",
        ],
        capture_output=False,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    if video_proc.returncode != 0:
        return None
    frames = json.loads(video_proc.stdout).get("frames") or []
    luma_series: list[tuple[float, float]] = []
    for f in frames:
        tags = f.get("tags") or {}
        if "lavfi.signalstats.YAVG" in tags and "pts_time" in f:
            t_ms = (float(f["pts_time"]) - start_s) * 1000.0
            if 0.0 <= t_ms <= duration_s * 1000.0:
                luma_series.append((t_ms, float(tags["lavfi.signalstats.YAVG"])))
    if len(luma_series) < 2:
        return None
    diff_series = [(t2, abs(y2 - y1)) for (_, y1), (t2, y2) in zip(luma_series, luma_series[1:])]
    return estimate_clap_offset_ms(audio_rms, diff_series)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Разбор MP4 видеопробы 06a (ffprobe + clap A/V sync)")
    parser.add_argument("mp4", type=Path, help="Путь к локальному MP4-файлу")
    parser.add_argument("--expect-format", choices=("hlg10", "sdr8"), default=None)
    parser.add_argument("--expect-audio", action="store_true")
    parser.add_argument("--min-fps", type=float, default=0.0)
    parser.add_argument("--clap-window", action="append", default=[], help="Окно хлопка START_S,END_S")
    args = parser.parse_args(argv)

    streams_info = _ffprobe_json(["-show_streams", "-show_format", str(args.mp4)])
    v_packets = _ffprobe_json(["-select_streams", "v:0", "-show_packets", str(args.mp4)]).get("packets") or []
    a_packets = _ffprobe_json(["-select_streams", "a:0", "-show_packets", str(args.mp4)]).get("packets") or []
    report, problems = analyze_probe_data(
        streams_info,
        v_packets,
        a_packets,
        expect_format=args.expect_format,
        expect_audio=args.expect_audio,
        min_fps=args.min_fps,
    )
    claps = []
    for win in args.clap_window:
        s_str, e_str = win.split(",", 1)
        offset = _measure_clap_window(args.mp4, float(s_str), float(e_str))
        claps.append({"window": win, "audio_minus_video_ms": offset})
    if claps:
        report["clap_offsets"] = claps

    print(json.dumps({"report": report, "problems": problems}, ensure_ascii=False, indent=2))
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
