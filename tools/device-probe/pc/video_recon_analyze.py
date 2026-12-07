#!/usr/bin/env python3
"""Офлайн-анализатор результатов видеоразведки `tools/device-probe` (сессия 00 плана `user/video/`).

Подкоманды:
  ois <dir>                          фазовая корреляция патчей RAW против интегрированного гироскопа 400 Гц
  codec <mp4> [--check-ramp10]       разбор MP4 через ffprobe и проверка 10-битного градиента через ffmpeg
  clap <dir> [--out-frames <dir>]    сверка A/V-синхрона хлопками в единых часах CLOCK_BOOTTIME
  --selftest                         синтетические тесты всех расчётов без телефона
"""

from __future__ import annotations

import argparse
import json
import math
import statistics
import struct
import subprocess
import sys
from pathlib import Path

import numpy as np


# --- 1. Фазовая корреляция и OIS --------------------------------------------------


def phase_correlate_shift(patch_a: np.ndarray, patch_b: np.ndarray) -> tuple[float, float, float]:
    """Оценивает сдвиг (dx, dy), на который нужно сдвинуть `patch_a`, чтобы получить `patch_b`.

    Возвращает `(dx, dy, response_peak)`. Использует окно Ханна + 2D FFT + субпиксельный
    параболический пик.
    """
    h, w = patch_a.shape
    a = patch_a.astype(np.float64) - float(np.mean(patch_a))
    b = patch_b.astype(np.float64) - float(np.mean(patch_b))
    win = np.outer(np.hanning(h), np.hanning(w))
    fa = np.fft.rfft2(a * win)
    fb = np.fft.rfft2(b * win)
    cross = fb * np.conj(fa)
    mag = np.abs(cross)
    cross /= np.maximum(mag, 1e-9)
    corr = np.fft.irfft2(cross, s=(h, w))

    peak_idx = int(np.argmax(corr))
    py, px = divmod(peak_idx, w)
    peak_val = float(corr[py, px])

    # Субпиксельная парабола вокруг пика (с циклическим wrap-around)
    xm1 = corr[py, (px - 1) % w]
    xp1 = corr[py, (px + 1) % w]
    ym1 = corr[(py - 1) % h, px]
    yp1 = corr[(py + 1) % h, px]

    denom_x = 2.0 * (xm1 - 2.0 * peak_val + xp1)
    denom_y = 2.0 * (ym1 - 2.0 * peak_val + yp1)
    sub_x = (xm1 - xp1) / denom_x if abs(denom_x) > 1e-12 else 0.0
    sub_y = (ym1 - yp1) / denom_y if abs(denom_y) > 1e-12 else 0.0
    sub_x = max(-0.5, min(0.5, float(sub_x)))
    sub_y = max(-0.5, min(0.5, float(sub_y)))

    dx = float(px if px <= w // 2 else px - w) + sub_x
    dy = float(py if py <= h // 2 else py - h) + sub_y
    return dx, dy, peak_val


def integrate_gyro_between(
    gyro_t: np.ndarray,
    gyro_w: np.ndarray,
    t0_ns: float,
    t1_ns: float,
) -> tuple[float, float, float]:
    """Интегрирует угловую скорость (рад/с) на интервале `[t0_ns, t1_ns]` методом трапеций."""
    if t1_ns <= t0_ns or len(gyro_t) < 2:
        return 0.0, 0.0, 0.0
    grid = np.linspace(t0_ns, t1_ns, max(4, int((t1_ns - t0_ns) / 1_000_000.0) + 2))
    wx = np.interp(grid, gyro_t, gyro_w[:, 0])
    wy = np.interp(grid, gyro_t, gyro_w[:, 1])
    wz = np.interp(grid, gyro_t, gyro_w[:, 2])
    dt_s = np.diff(grid) * 1e-9
    tx = float(np.sum(0.5 * (wx[:-1] + wx[1:]) * dt_s))
    ty = float(np.sum(0.5 * (wy[:-1] + wy[1:]) * dt_s))
    tz = float(np.sum(0.5 * (wz[:-1] + wz[1:]) * dt_s))
    return tx, ty, tz


def analyze_ois_dir(ois_dir: Path) -> dict:
    """Сравнивает сдвиги патчей камеры с интегрированным гироскопом 400 Гц."""
    meta = json.loads((ois_dir / "meta.json").read_text())
    frames = [json.loads(line) for line in (ois_dir / "frames.jsonl").read_text().splitlines() if line.strip()]
    gyro_rows = [json.loads(line) for line in (ois_dir / "gyro.jsonl").read_text().splitlines() if line.strip()]
    if len(frames) < 3 or len(gyro_rows) < 10:
        raise RuntimeError(f"мало данных в {ois_dir}: frames={len(frames)}, gyro={len(gyro_rows)}")

    w = int(meta["patch_width"])
    h = int(meta["patch_height"])
    downsample = int(meta["downsample"])
    cam_id = str(meta["camera_id"])
    calib = meta.get("optics", {}).get("lens_intrinsic_calibration")
    if isinstance(calib, list) and len(calib) >= 1 and calib[0] > 100.0:
        focal_px = float(calib[0])
    else:
        focal_px = 2865.85 if cam_id == "2" else 1651.3

    raw = np.fromfile(ois_dir / "patches.f32", dtype=np.float32)
    expected = len(frames) * w * h
    if raw.size < expected:
        raise RuntimeError(f"patches.f32 короче ожидаемого: {raw.size} < {expected}")
    patches = raw[:expected].reshape((len(frames), h, w))

    gyro_t = np.array([row["t"] for row in gyro_rows], dtype=np.float64)
    gyro_w = np.array([[row["wx"], row["wy"], row["wz"]] for row in gyro_rows], dtype=np.float64)

    # Сдвиг часов гироскопа к сенсору +3 мс (denoise 04) + середина экспозиции.
    clock_offset_ns = 3_000_000.0
    exp_ns = float(meta.get("exposure_ns") or 2_000_000.0)
    mid_offset_ns = exp_ns * 0.5 + 6_800_000.0 + clock_offset_ns

    gyro_mags: list[float] = []
    img_mags: list[float] = []
    residual_mags: list[float] = []
    damping_ratios: list[float] = []
    signed_x_pairs: list[tuple[float, float]] = []
    signed_y_pairs: list[tuple[float, float]] = []

    for i in range(len(frames) - 1):
        t0 = float(frames[i]["t"]) + mid_offset_ns
        t1 = float(frames[i + 1]["t"]) + mid_offset_ns
        if t1 <= t0 or t0 < gyro_t[0] or t1 > gyro_t[-1]:
            continue
        dx_patch, dy_patch, peak = phase_correlate_shift(patches[i], patches[i + 1])
        if peak < 0.05:
            continue
        img_dx = dx_patch * downsample
        img_dy = dy_patch * downsample
        tx, ty, _ = integrate_gyro_between(gyro_t, gyro_w, t0, t1)
        # По denoise 04 (orientation 90° задней камеры): +f*θx по x буфера, -f*θy по y буфера.
        gyro_dx = focal_px * tx
        gyro_dy = -focal_px * ty

        g_mag = math.hypot(gyro_dx, gyro_dy)
        i_mag = math.hypot(img_dx, img_dy)
        # Знак может отличаться (или корреляция инвертирована), проверяем лучший из двух общих знаков позже;
        # здесь считаем оба варианта остатка, чтобы не ошибиться в конвенции знака, и отдельно корреляцию по осям.
        res_same = math.hypot(img_dx - gyro_dx, img_dy - gyro_dy)
        res_opp = math.hypot(img_dx + gyro_dx, img_dy + gyro_dy)
        gyro_mags.append(g_mag)
        img_mags.append(i_mag)
        residual_mags.append(min(res_same, res_opp))
        signed_x_pairs.append((gyro_dx, img_dx))
        signed_y_pairs.append((gyro_dy, img_dy))
        if g_mag >= 0.8:
            damping_ratios.append(1.0 - (i_mag / g_mag))

    def _p(vals: list[float], pct: float) -> float | None:
        if not vals:
            return None
        s = sorted(vals)
        idx = int((len(s) - 1) * pct)
        return round(s[idx], 3)

    corr_x = float(np.corrcoef(*zip(*signed_x_pairs))[0, 1]) if len(signed_x_pairs) >= 5 else None
    corr_y = float(np.corrcoef(*zip(*signed_y_pairs))[0, 1]) if len(signed_y_pairs) >= 5 else None

    return {
        "dir": str(ois_dir),
        "camera_id": cam_id,
        "mode": meta.get("mode"),
        "ois_requested": meta.get("ois_requested"),
        "ois_echo_counts": meta.get("ois_echo_counts"),
        "frames_used": len(gyro_mags),
        "frames_total": len(frames),
        "focal_px": round(focal_px, 2),
        "gyro_shift_px_p50": _p(gyro_mags, 0.50),
        "gyro_shift_px_p90": _p(gyro_mags, 0.90),
        "image_shift_px_p50": _p(img_mags, 0.50),
        "image_shift_px_p90": _p(img_mags, 0.90),
        "residual_px_p50": _p(residual_mags, 0.50),
        "damping_active_pairs": len(damping_ratios),
        "damping_ratio_p50": _p(damping_ratios, 0.50),
        "axis_corr_x": round(corr_x, 3) if corr_x is not None and math.isfinite(corr_x) else None,
        "axis_corr_y": round(corr_y, 3) if corr_y is not None and math.isfinite(corr_y) else None,
    }


# --- 2. Разбор MP4 и 10-бит рампы ----------------------------------------------


def check_ramp10_levels(yuv_bytes: bytes, width: int, height: int) -> dict:
    """Анализирует Y-плоскость yuv420p10le (uint16 little-endian): число уникальных 10-бит уровней."""
    y_count = width * height
    if len(yuv_bytes) < y_count * 2:
        raise RuntimeError(f"недостаточно данных yuv420p10le: {len(yuv_bytes)} < {y_count * 2}")
    y_plane = np.frombuffer(yuv_bytes, dtype="<u2", count=y_count).reshape((height, width))
    # Верхняя половина кадра — чистая горизонтальная серая рампа 0..1023.
    roi = y_plane[height // 8 : height // 2, :]
    # Среднее по строкам (округлённое) и сырая центральная строка
    center_row = y_plane[height // 4, :]
    mean_profile = np.round(np.mean(roi, axis=0)).astype(np.int32)
    unique_raw = int(np.unique(center_row).size)
    unique_mean = int(np.unique(mean_profile).size)
    diffs = np.diff(mean_profile)
    inversions = int(np.sum(diffs < -2))
    return {
        "y_min": int(np.min(center_row)),
        "y_max": int(np.max(center_row)),
        "unique_levels_single_row": unique_raw,
        "unique_levels_row_mean": unique_mean,
        "monotonic_inversions_gt2": inversions,
        "likely_10bit_preserved": unique_raw > 256,
    }


def analyze_codec_mp4(mp4_path: Path, check_ramp10: bool = False) -> dict:
    proc = subprocess.run(
        [
            "ffprobe",
            "-v",
            "error",
            "-show_streams",
            "-show_format",
            "-show_packets",
            "-select_streams",
            "v:0",
            "-of",
            "json",
            str(mp4_path),
        ],
        check=True,
        capture_output=True,
        text=True,
    )
    info = json.loads(proc.stdout)
    stream = (info.get("streams") or [None])[0]
    fmt = info.get("format") or {}
    packets = info.get("packets") or []
    if stream is None:
        return {"file": str(mp4_path), "error": "no video stream"}

    pts_ms = [float(p["pts_time"]) * 1000.0 for p in packets if "pts_time" in p]
    gaps = [b - a for a, b in zip(pts_ms, pts_ms[1:])]
    monotonic = all(b > a for a, b in zip(pts_ms, pts_ms[1:])) if pts_ms else False
    dur_s = float(stream.get("duration") or fmt.get("duration") or 0.0)
    bit_rate = float(stream.get("bit_rate") or fmt.get("bit_rate") or 0.0)

    out = {
        "file": str(mp4_path),
        "codec_name": stream.get("codec_name"),
        "profile": stream.get("profile"),
        "pix_fmt": stream.get("pix_fmt"),
        "width": stream.get("width"),
        "height": stream.get("height"),
        "color_range": stream.get("color_range"),
        "color_space": stream.get("color_space"),
        "color_transfer": stream.get("color_transfer"),
        "color_primaries": stream.get("color_primaries"),
        "side_data_list": stream.get("side_data_list"),
        "avg_frame_rate": stream.get("avg_frame_rate"),
        "r_frame_rate": stream.get("r_frame_rate"),
        "duration_s": round(dur_s, 3),
        "bitrate_mbps": round(bit_rate / 1_000_000.0, 2),
        "packet_count": len(packets),
        "pts_monotonic": monotonic,
        "gap_ms_min": round(min(gaps), 2) if gaps else None,
        "gap_ms_median": round(statistics.median(gaps), 2) if gaps else None,
        "gap_ms_max": round(max(gaps), 2) if gaps else None,
    }
    if check_ramp10 and stream.get("width") and stream.get("height"):
        w = int(stream["width"])
        h = int(stream["height"])
        dec = subprocess.run(
            [
                "ffmpeg",
                "-v",
                "error",
                "-i",
                str(mp4_path),
                "-vframes",
                "1",
                "-f",
                "rawvideo",
                "-pix_fmt",
                "yuv420p10le",
                "pipe:1",
            ],
            check=True,
            capture_output=True,
        )
        out["ramp10"] = check_ramp10_levels(dec.stdout, w, h)
    return out


# --- 3. A/V-синхрон хлопками ------------------------------------------------------


def find_audio_clap_peaks_ms(
    pcm_bytes: bytes,
    sample_rate: int,
    channels: int,
    first_frame_boottime_ns: int,
    min_separation_s: float = 1.0,
) -> list[dict]:
    """Находит до 2 пиков хлопков в 16-бит PCM и переводит их в `CLOCK_BOOTTIME` (мс)."""
    samples = np.frombuffer(pcm_bytes, dtype="<i2")
    if channels > 1:
        samples = samples[: (len(samples) // channels) * channels].reshape((-1, channels)).mean(axis=1)
    samples = samples.astype(np.float64)
    # Ищем резкий фронт по скользящему окну 2 мс (чтобы поймать именно атаку хлопка).
    win = max(16, sample_rate // 500)
    n_win = len(samples) // win
    if n_win == 0:
        return []
    rms = np.sqrt(np.mean(samples[: n_win * win].reshape((n_win, win)) ** 2, axis=1))
    noise_floor = float(np.median(rms)) + 1e-6

    # Находим до 2 максимумов на расстоянии >= min_separation_s
    order = np.argsort(-rms)
    min_sep_win = int(min_separation_s * sample_rate / win)
    picked: list[int] = []
    for idx in order:
        if rms[idx] < noise_floor * 5.0:
            break
        if all(abs(int(idx) - p) >= min_sep_win for p in picked):
            picked.append(int(idx))
        if len(picked) >= 2:
            break
    picked.sort()

    peaks = []
    for w_idx in picked:
        # Уточняем точный образец внутри окна ±2 мс вокруг начала всплеска
        lo = max(0, (w_idx - 1) * win)
        hi = min(len(samples), (w_idx + 2) * win)
        seg = np.abs(samples[lo:hi])
        local_peak = lo + int(np.argmax(seg))
        boottime_ns = first_frame_boottime_ns + int(local_peak * 1_000_000_000 / sample_rate)
        peaks.append(
            {
                "sample_index": local_peak,
                "rel_ms": round(local_peak * 1000.0 / sample_rate, 2),
                "boottime_ms": round(boottime_ns / 1_000_000.0, 2),
                "window_rms": round(float(rms[w_idx]), 1),
            }
        )
    return peaks


def analyze_clap_dir(clap_dir: Path, out_frames_dir: Path | None = None) -> dict:
    anchor = json.loads((clap_dir / "audio_anchor.json").read_text())
    audio_info = anchor["audio"]
    first_anchor_ns = audio_info.get("first_frame_boottime_ns")
    sample_rate = int(anchor["sample_rate"])
    channels = int(anchor["channels"])

    pcm_bytes = (clap_dir / "audio.pcm").read_bytes()
    audio_peaks = (
        find_audio_clap_peaks_ms(pcm_bytes, sample_rate, channels, int(first_anchor_ns))
        if first_anchor_ns is not None
        else []
    )

    sensor_rows = [json.loads(line) for line in (clap_dir / "sensor_frames.jsonl").read_text().splitlines() if line.strip()]
    mux_rows = [json.loads(line) for line in (clap_dir / "frames.jsonl").read_text().splitlines() if line.strip()]

    # Декодируем видео в уменьшенную яркость 320x180 для поиска кадров резкого изменения (смыкание ладоней)
    dec = subprocess.run(
        [
            "ffmpeg",
            "-v",
            "error",
            "-i",
            str(clap_dir / "video.mp4"),
            "-vf",
            "scale=320:180",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "pipe:1",
        ],
        check=True,
        capture_output=True,
    )
    frame_size = 320 * 180
    n_frames = len(dec.stdout) // frame_size
    gray = np.frombuffer(dec.stdout, dtype=np.uint8, count=n_frames * frame_size).reshape((n_frames, 180, 320))
    diffs = np.mean(np.abs(np.diff(gray.astype(np.int16), axis=0)), axis=(1, 2)) if n_frames >= 2 else np.array([])

    # Сопоставляем пики аудио и видеоокна вокруг них (±300 мс относительно начала записи)
    t_cam0_ns = sensor_rows[0]["sensor_ts_ns"] if sensor_rows else None
    comparisons = []
    if t_cam0_ns is not None and len(diffs) > 0:
        for p_idx, a_peak in enumerate(audio_peaks):
            # Ожидаемый номер кадра по BOOTTIME
            target_cam_ms = a_peak["boottime_ms"] - (t_cam0_ns / 1_000_000.0)
            center_f = int(round(target_cam_ms / (1000.0 / 60.0)))
            lo_f = max(1, center_f - 20)
            hi_f = min(len(diffs), center_f + 20)
            if hi_f > lo_f:
                best_diff_idx = lo_f + int(np.argmax(diffs[lo_f:hi_f])) + 1
                v_ts_ns = sensor_rows[best_diff_idx]["sensor_ts_ns"] if best_diff_idx < len(sensor_rows) else None
                offset_ms = round(a_peak["boottime_ms"] - (v_ts_ns / 1_000_000.0), 2) if v_ts_ns else None
                comparisons.append(
                    {
                        "clap_index": p_idx,
                        "audio_boottime_ms": a_peak["boottime_ms"],
                        "video_motion_peak_frame": best_diff_idx,
                        "video_sensor_boottime_ms": round(v_ts_ns / 1_000_000.0, 2) if v_ts_ns else None,
                        "audio_minus_video_ms_auto": offset_ms,
                    }
                )
                if out_frames_dir is not None:
                    out_frames_dir.mkdir(parents=True, exist_ok=True)
                    start_f = max(0, best_diff_idx - 5)
                    end_f = min(n_frames - 1, best_diff_idx + 5)
                    subprocess.run(
                        [
                            "ffmpeg",
                            "-v",
                            "error",
                            "-y",
                            "-i",
                            str(clap_dir / "video.mp4"),
                            "-vf",
                            f"select=between(n\\,{start_f}\\,{end_f}),scale=640:360",
                            "-fps_mode",
                            "passthrough",
                            "-start_number",
                            str(start_f),
                            str(out_frames_dir / f"clap{p_idx}_f%04d.png"),
                        ],
                        check=False,
                    )

    return {
        "dir": str(clap_dir),
        "backend": anchor.get("backend"),
        "sensor_frames": len(sensor_rows),
        "mux_frames": len(mux_rows),
        "decoded_frames": n_frames,
        "audio_ts_ok": audio_info.get("ts_ok"),
        "audio_ts_err": audio_info.get("ts_err"),
        "audio_anchor_drift_ms": round(audio_info["anchor_drift_ns"] / 1_000_000.0, 3)
        if audio_info.get("anchor_drift_ns") is not None
        else None,
        "audio_peaks": audio_peaks,
        "comparisons": comparisons,
    }


# --- Selftest --------------------------------------------------------------------


def run_selftest() -> None:
    # 1. Фазовая корреляция: синтетический текстурированный патч со сдвигом (dx=+5.25, dy=-3.50)
    rng = np.random.default_rng(42)
    h, w = 256, 256
    base = rng.normal(0.0, 1.0, (h, w))
    # Сгладим чуть-чуть, чтобы субпиксельный сдвиг был гладким
    f_base = np.fft.rfft2(base)
    ky = np.fft.fftfreq(h)[:, None]
    kx = np.fft.rfftfreq(w)[None, :]
    lpf = np.exp(-20.0 * (kx * kx + ky * ky))
    true_dx, true_dy = 5.25, -3.50
    shift_phase = np.exp(-2j * np.pi * (kx * true_dx + ky * true_dy))
    patch_a = np.fft.irfft2(f_base * lpf, s=(h, w))
    patch_b = np.fft.irfft2(f_base * lpf * shift_phase, s=(h, w))
    dx, dy, peak = phase_correlate_shift(patch_a, patch_b)
    assert abs(dx - true_dx) < 0.15, f"dx={dx} != {true_dx}"
    assert abs(dy - true_dy) < 0.15, f"dy={dy} != {true_dy}"
    assert peak > 0.5, f"low peak={peak}"

    # 2. Интегратор гироскопа: постоянная угловая скорость 0.1 рад/с за 0.02 с -> 0.002 рад
    gt = np.array([1e9, 1.01e9, 1.02e9, 1.03e9])
    gw = np.array([[0.1, -0.2, 0.0]] * 4)
    tx, ty, _ = integrate_gyro_between(gt, gw, 1.005e9, 1.025e9)
    assert abs(tx - 0.002) < 1e-6, f"tx={tx}"
    assert abs(ty - (-0.004)) < 1e-6, f"ty={ty}"

    # 3. 10-бит рампа vs деградация до 8 бит
    w_r, h_r = 2048, 32
    xs = np.floor(np.arange(w_r) * 1023 / (w_r - 1)).astype("<u2")
    y10 = np.broadcast_to(xs, (h_r, w_r)).copy()
    uv_dummy = np.zeros(w_r * h_r // 2, dtype="<u2")
    res10 = check_ramp10_levels(y10.tobytes() + uv_dummy.tobytes(), w_r, h_r)
    assert res10["likely_10bit_preserved"] and res10["unique_levels_single_row"] == 1024, res10
    y8 = ((y10 >> 2) << 2).astype("<u2")
    res8 = check_ramp10_levels(y8.tobytes() + uv_dummy.tobytes(), w_r, h_r)
    assert not res8["likely_10bit_preserved"] and res8["unique_levels_single_row"] <= 256, res8

    # 4. Детектор пика хлопка в PCM с точным временем BOOTTIME
    sr = 48_000
    pcm = np.zeros(sr * 2, dtype=np.int16)
    pcm[24_000 : 24_048] = 20_000  # ровно 0.500 с от начала
    peaks = find_audio_clap_peaks_ms(pcm.tobytes(), sr, 1, 10_000_000_000)
    assert len(peaks) == 1
    assert abs(peaks[0]["boottime_ms"] - 10_500.0) < 2.0, peaks

    print("video_recon_analyze.py selftest: OK (4/4)")


def main() -> int:
    parser = argparse.ArgumentParser(description="Анализатор прогонов видеоразведки")
    parser.add_argument("--selftest", action="store_true")
    sub = parser.add_subparsers(dest="cmd")

    ois_p = sub.add_parser("ois")
    ois_p.add_argument("dir", type=Path)

    codec_p = sub.add_parser("codec")
    codec_p.add_argument("mp4", type=Path)
    codec_p.add_argument("--check-ramp10", action="store_true")

    clap_p = sub.add_parser("clap")
    clap_p.add_argument("dir", type=Path)
    clap_p.add_argument("--out-frames", type=Path, default=None)

    args = parser.parse_args()
    if args.selftest:
        run_selftest()
        return 0
    if args.cmd == "ois":
        print(json.dumps(analyze_ois_dir(args.dir), ensure_ascii=False, indent=2))
        return 0
    if args.cmd == "codec":
        print(json.dumps(analyze_codec_mp4(args.mp4, args.check_ramp10), ensure_ascii=False, indent=2))
        return 0
    if args.cmd == "clap":
        print(json.dumps(analyze_clap_dir(args.dir, args.out_frames), ensure_ascii=False, indent=2))
        return 0
    parser.print_help()
    return 1


if __name__ == "__main__":
    sys.exit(main())
