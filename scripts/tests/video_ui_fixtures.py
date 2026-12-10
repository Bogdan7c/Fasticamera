"""Общие фикстуры тестов smoke-сценария `video`: отчёт, планы роликов, ffprobe-JSON и подставные adb/ffprobe."""

from __future__ import annotations

import copy
import json
import subprocess

PACKAGE = "dev.fasticamera"
VIDEO_URIS = [f"content://media/external_primary/video/media/{n}" for n in (101, 102, 103, 104)]
STILL_URIS = ["content://media/external_primary/images/media/201"]
STEP_NAMES = [
    "enter_video_mode",
    "format_popover_4k60",
    "record_sdr_pause_still_zoom",
    "settings_video_log_wav",
    "record_log_wav_mov",
    "front_flip_record_60",
    "dual_cam_pip_record",
]


def plan(step: str, **overrides) -> dict:
    """План ролика по умолчанию: ``SDR`` 4K/60, ``.mp4`` с ``AAC``."""
    base = {
        "step": step,
        "container": "mp4",
        "video_codec": "hevc",
        "pix_fmt": "yuv420p",
        "transfer": "sdr",
        "width": 3840,
        "height": 2160,
        "fps": 60,
        "max_fps": None,
        "audio_codec": "aac",
    }
    base.update(overrides)
    return base


def clip_plans() -> list[dict]:
    """Четыре плана сценария: ``SDR``, ``LOG + WAV .mov``, переворот в записи (60), ``Dual-Cam`` (≤30)."""
    return [
        plan("record_sdr_pause_still_zoom"),
        plan("record_log_wav_mov", container="mov", pix_fmt="yuv420p10le", transfer="no_hdr_tag", audio_codec="pcm_s24le"),
        plan("front_flip_record_60"),
        plan("dual_cam_pip_record", fps=30, max_fps=30),
    ]


def sample_result() -> dict:
    """Исправный результат сценария: все шаги пройдены, VVL чист (debug), 4 ролика, одно фото."""
    return {
        "status": "passed",
        "report": {
            "kind": "video",
            "steps_passed": 7,
            "steps_total": 7,
            "steps": [
                {"name": name, "passed": True, "duration_ms": 900, "detail": f"{name}: наблюдение подтвердило результат"}
                for name in STEP_NAMES
            ],
            "overlay_frames_drawn": 150,
            "overlay_frames_failed": 0,
            "overlay_source_failures": 0,
            "overlay_limit_overflows": 0,
            "ui_gpu_time_p95_ms": 2.1,
            "validation": {"mode": "enabled", "errors": 0, "warnings": 0},
            "validation_outcome": "clean",
            "input_refusals": 0,
            "recorded_uris": list(VIDEO_URIS),
            "still_uris": list(STILL_URIS),
            "clips": [{"uri": uri, "expect": expect} for uri, expect in zip(VIDEO_URIS, clip_plans())],
            "violations": [],
        },
    }


def fresh(result: dict | None = None) -> dict:
    return copy.deepcopy(result if result is not None else sample_result())


def good_probe(expect: dict) -> dict:
    """ffprobe-JSON, в точности отвечающий плану ролика."""
    transfer = {"hlg": "arib-std-b67", "pq": "smpte2084"}.get(expect["transfer"])
    video = {
        "index": 0,
        "codec_type": "video",
        "codec_name": expect["video_codec"],
        "pix_fmt": expect["pix_fmt"],
        "width": expect["width"],
        "height": expect["height"],
        "avg_frame_rate": f"{expect['fps']}/1",
        "duration": "1.500000",
    }
    if transfer is not None:
        video["color_transfer"] = transfer
    return {
        "format": {
            "format_name": "mov,mp4,m4a,3gp,3g2,mj2",
            "duration": "1.5",
            "tags": {"major_brand": "qt  " if expect["container"] == "mov" else "isom"},
        },
        "streams": [video, {"index": 1, "codec_type": "audio", "codec_name": expect["audio_codec"], "duration": "1.5"}],
        "packets": [
            {"stream_index": 0, "pts_time": "0.000", "dts_time": "-0.033"},
            {"stream_index": 0, "pts_time": "0.050", "dts_time": "0.000"},
            {"stream_index": 0, "pts_time": "0.033", "dts_time": "0.016"},
            {"stream_index": 1, "pts_time": "0.000", "dts_time": "0.000"},
            {"stream_index": 1, "pts_time": "0.021", "dts_time": "0.021"},
        ],
    }


def row_text(uri: str, *, name: str, mime: str, relative_path: str = "DCIM/Camera/", pending: int = 0, owner: str = PACKAGE) -> str:
    return (
        f"Row: 0 _display_name={name}, mime_type={mime}, width=3840, height=2160, "
        f"relative_path={relative_path}, is_pending={pending}, owner_package_name={owner}\n"
    )


def default_rows(result: dict) -> dict[str, str]:
    """Верные строки MediaStore для всех адресов результата (имя и MIME по контейнеру плана)."""
    rows: dict[str, str] = {}
    for clip in result["report"]["clips"]:
        mov = clip["expect"]["container"] == "mov"
        rows[clip["uri"]] = row_text(
            clip["uri"],
            name="VID_1.mov" if mov else "VID_1.mp4",
            mime="video/quicktime" if mov else "video/mp4",
        )
    for uri in result["report"]["still_uris"]:
        rows[uri] = row_text(uri, name="IMG_1.jpg", mime="image/jpeg")
    return rows


class FakeDevice:
    """Подставные adb (``content query/delete/read``) и ffprobe/ffmpeg для post-проверки и уборки."""

    def __init__(self, result: dict) -> None:
        self.rows = default_rows(result)
        self.probes: dict[str, dict] = {}
        for index, clip in enumerate(result["report"]["clips"]):
            self.probes[f"clip_{index}.{clip['expect']['container']}"] = good_probe(clip["expect"])
        self.decode_stderr: dict[str, str] = {}
        self.read_failures: set[str] = set()
        self.delete_failures: set[str] = set()
        self.deleted: list[str] = []
        self.tool_calls: list[list[str]] = []

    def adb(self, cmd: list[str]) -> subprocess.CompletedProcess[str]:
        uri = cmd[cmd.index("--uri") + 1] if "--uri" in cmd else ""
        if "query" in cmd:
            if uri not in self.rows:
                return subprocess.CompletedProcess(cmd, 0, stdout="No result found.\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout=self.rows[uri], stderr="")
        if "delete" in cmd:
            if uri in self.delete_failures:
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="permission denied")
            self.deleted.append(uri)
            return subprocess.CompletedProcess(cmd, 0, stdout="", stderr="")
        return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="unexpected")

    def adb_bytes(self, cmd: list[str]) -> subprocess.CompletedProcess[bytes]:
        uri = cmd[cmd.index("--uri") + 1]
        if uri in self.read_failures:
            return subprocess.CompletedProcess(cmd, 1, stdout=b"", stderr=b"denied")
        return subprocess.CompletedProcess(cmd, 0, stdout=b"file-bytes", stderr=b"")

    def tool(self, cmd: list[str]) -> subprocess.CompletedProcess[str]:
        self.tool_calls.append(cmd)
        name = cmd[-1].rsplit("/", 1)[-1] if cmd[0] == "ffprobe" else next(
            (part.rsplit("/", 1)[-1] for part in cmd if "/clip_" in part or "/still_" in part), ""
        )
        if cmd[0] == "ffprobe":
            return subprocess.CompletedProcess(cmd, 0, stdout=json.dumps(self.probes[name]), stderr="")
        return subprocess.CompletedProcess(cmd, 0, stdout="", stderr=self.decode_stderr.get(name, ""))
