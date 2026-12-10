"""Проверка файлов, записанных smoke-сценарием `video`: что реально лежит в ролике и в фото из записи.

Сценарий (Rust) кладёт в отчёт по каждому ролику ``clips[i] = {uri, expect}``: что ДОЛЖЕН содержать файл по плану записи
(контейнер, кодек, ``pix_fmt``, передаточная характеристика, размер, частота, аудиокодек). Здесь, на ПК, эти ожидания
сверяются с тем, что ``ffprobe`` нашёл в скачанном файле, а ``ffmpeg`` полностью декодирует файл.

Модуль чистый: ``ffprobe``/``ffmpeg`` вызываются через переданный ``run_tool``, разбор — функции над готовым JSON,
поэтому каждая проверка тестируется парой «проходит / не проходит» без телефона.

Почему декодирование идёт с ``-fps_mode passthrough``, а не ``vfr`` (проверено на синтезированном ролике, где два кадра
имеют одинаковый PTS): ``vfr`` молча выбрасывает кадр с повторным временем и предупреждения нет, ``passthrough`` отдаёт
каждый кадр как есть и печатает ``non monotonically increasing dts`` — дефект времени виден. На исправном HEVC-ролике с
B-кадрами ``passthrough`` ничего не печатает, ложных срабатываний нет.
"""

from __future__ import annotations

import enum
import json
import subprocess
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

ToolRunner = Callable[[list[str]], "subprocess.CompletedProcess[str]"]

FPS_TOLERANCE = 0.10
"""Допуск средней частоты файла к плану: датчик отдаёт 59.94/29.97, а старт записи может съесть пару кадров."""



class FpsPolicy(enum.Enum):
    """Кто судит частоту файла.

    ``PLAN_TOLERANCE`` — средняя частота ``ffprobe`` обязана уложиться в план ±10 % (сценарий ``video``).
    ``JUDGED_BY_CALLER`` — частоту файла считает и судит вызывающий (сценарий ``video-budget`` считает её по меткам
    времени пакетов и сам решает, нарушение это или только число в отчёте): здесь частота не проверяется совсем,
    иначе прогон «только измерить» проваливался бы на той самой просадке, которую он и призван показать.
    """

    PLAN_TOLERANCE = "plan_tolerance"
    JUDGED_BY_CALLER = "judged_by_caller"


HDR_TRANSFERS = frozenset({"arib-std-b67", "smpte2084"})
"""Передаточные характеристики HDR (HLG и PQ). ``SDR`` и ``LOG`` их объявлять не вправе."""

QUICKTIME_BRAND = "qt"
"""Главный бренд ``ftyp`` у ``.mov`` (``qt  `` без хвостовых пробелов)."""

MIME_BY_CONTAINER = {"mp4": ("video/mp4",), "mov": ("video/quicktime",)}
EXTENSION_BY_CONTAINER = {"mp4": ".mp4", "mov": ".mov"}
AUDIO_CODECS = frozenset({"aac", "pcm_s24le", "pcm_s16le"})
VIDEO_CODECS = frozenset({"hevc", "h264"})
PIX_FMTS = frozenset({"yuv420p", "yuv420p10le"})
TRANSFERS = frozenset({"sdr", "hlg", "pq", "no_hdr_tag"})
CONTAINERS = frozenset(MIME_BY_CONTAINER)

PROBE_ENTRIES = (
    "format=format_name,duration:format_tags=major_brand"
    ":stream=index,codec_type,codec_name,pix_fmt,color_transfer,width,height,avg_frame_rate,duration"
    ":stream_side_data=rotation"
    ":packet=stream_index,pts_time,dts_time"
)
"""Что просим у ``ffprobe``: формат, дорожки и временные метки каждого пакета (для проверки монотонности)."""


@dataclass(frozen=True)
class ClipPlan:
    """Ожидания к одному ролику (разобранное ``clips[i].expect`` отчёта)."""

    step: str
    container: str
    video_codec: str
    pix_fmt: str
    transfer: str
    width: int
    height: int
    fps: int
    max_fps: int | None
    audio_codec: str

    @property
    def extension(self) -> str:
        return EXTENSION_BY_CONTAINER[self.container]

    @property
    def mimes(self) -> tuple[str, ...]:
        return MIME_BY_CONTAINER[self.container]


def parse_plan(expect: object) -> tuple[ClipPlan | None, list[str]]:
    """Разбирает ``expect`` из отчёта; неполные или неизвестные значения — явные нарушения, а не молчаливые умолчания."""
    if not isinstance(expect, dict):
        return None, [f"expect={expect!r}, ожидался объект"]
    problems: list[str] = []

    def text(key: str, allowed: frozenset[str]) -> str:
        value = expect.get(key)
        if value not in allowed:
            problems.append(f"expect.{key}={value!r}, допустимо {sorted(allowed)}")
        return str(value)

    def positive(key: str) -> int:
        value = expect.get(key)
        if isinstance(value, bool) or not isinstance(value, int) or value <= 0:
            problems.append(f"expect.{key}={value!r}, ожидалось целое > 0")
            return 0
        return value

    max_fps = expect.get("max_fps")
    if max_fps is not None and (isinstance(max_fps, bool) or not isinstance(max_fps, int) or max_fps <= 0):
        problems.append(f"expect.max_fps={max_fps!r}, ожидалось None или целое > 0")
    step = expect.get("step")
    if not isinstance(step, str) or not step:
        problems.append(f"expect.step={step!r}, ожидалась непустая строка")
    plan = ClipPlan(
        step=str(step),
        container=text("container", CONTAINERS),
        video_codec=text("video_codec", VIDEO_CODECS),
        pix_fmt=text("pix_fmt", PIX_FMTS),
        transfer=text("transfer", TRANSFERS),
        width=positive("width"),
        height=positive("height"),
        fps=positive("fps"),
        max_fps=max_fps if isinstance(max_fps, int) and not isinstance(max_fps, bool) else None,
        audio_codec=text("audio_codec", AUDIO_CODECS),
    )
    return (None, problems) if problems else (plan, [])


def _fps_of(rate: object) -> float | None:
    """``avg_frame_rate`` ffprobe (``60/1``, ``0/0``) → число кадров в секунду."""
    if not isinstance(rate, str) or "/" not in rate:
        return None
    numerator, _, denominator = rate.partition("/")
    try:
        divisor = float(denominator)
        return float(numerator) / divisor if divisor > 0 else None
    except ValueError:
        return None


def _float_or_none(value: object) -> float | None:
    try:
        return float(value)  # type: ignore[arg-type]
    except (TypeError, ValueError):
        return None


def _stream_of(streams: list[dict], codec_type: str) -> dict | None:
    return next((item for item in streams if item.get("codec_type") == codec_type), None)


def container_problems(probe: dict, plan: ClipPlan, label: str) -> list[str]:
    """Контейнер: ``.mov`` обязан иметь бренд QuickTime, ``.mp4`` — любой, кроме него."""
    fmt = probe.get("format") or {}
    brand = str((fmt.get("tags") or {}).get("major_brand", "")).strip()
    if not brand:
        return [f"{label}: у файла нет major_brand в ftyp"]
    is_quicktime = brand == QUICKTIME_BRAND
    if plan.container == "mov" and not is_quicktime:
        return [f"{label}: контейнер .mov ожидал бренд 'qt', получен {brand!r}"]
    if plan.container == "mp4" and is_quicktime:
        return [f"{label}: контейнер .mp4 не должен иметь бренд QuickTime ('qt')"]
    return []


def video_problems(
    video: dict | None, fmt: dict, plan: ClipPlan, label: str, *, fps_policy: FpsPolicy = FpsPolicy.PLAN_TOLERANCE
) -> list[str]:
    """Видеодорожка: кодек, ``pix_fmt``, передаточная характеристика, размер, частота, длительность."""
    if video is None:
        return [f"{label}: в файле нет видеодорожки"]
    problems: list[str] = []
    if video.get("codec_name") != plan.video_codec:
        problems.append(f"{label}: видеокодек {video.get('codec_name')!r}, ожидался {plan.video_codec!r}")
    if video.get("pix_fmt") != plan.pix_fmt:
        problems.append(f"{label}: pix_fmt {video.get('pix_fmt')!r}, ожидался {plan.pix_fmt!r}")
    problems.extend(_transfer_problems(video.get("color_transfer"), plan, label))
    if (video.get("width"), video.get("height")) != (plan.width, plan.height):
        problems.append(
            f"{label}: размер {video.get('width')}x{video.get('height')}, ожидался {plan.width}x{plan.height}"
        )
    if fps_policy is FpsPolicy.PLAN_TOLERANCE:
        problems.extend(_fps_problems(_fps_of(video.get("avg_frame_rate")), plan, label))
    duration = _float_or_none(video.get("duration")) or _float_or_none(fmt.get("duration")) or 0.0
    if duration <= 0.0:
        problems.append(f"{label}: длительность {duration} с, ожидалось > 0")
    return problems


def _transfer_problems(transfer: object, plan: ClipPlan, label: str) -> list[str]:
    declared = transfer if isinstance(transfer, str) else None
    if plan.transfer == "hlg":
        return [] if declared == "arib-std-b67" else [f"{label}: transfer {declared!r}, ожидался HLG 'arib-std-b67'"]
    if plan.transfer == "pq":
        return [] if declared == "smpte2084" else [f"{label}: transfer {declared!r}, ожидался PQ 'smpte2084'"]
    if declared in HDR_TRANSFERS:
        return [f"{label}: {plan.transfer} объявил HDR-характеристику {declared!r}"]
    return []


def _fps_problems(avg_fps: float | None, plan: ClipPlan, label: str) -> list[str]:
    if avg_fps is None:
        return [f"{label}: нет средней частоты кадров (avg_frame_rate)"]
    low, high = plan.fps * (1.0 - FPS_TOLERANCE), plan.fps * (1.0 + FPS_TOLERANCE)
    problems: list[str] = []
    if not low <= avg_fps <= high:
        problems.append(f"{label}: средняя частота {avg_fps:.2f} к/с вне плана {plan.fps} ±{FPS_TOLERANCE:.0%}")
    if plan.max_fps is not None and avg_fps > plan.max_fps * (1.0 + FPS_TOLERANCE):
        problems.append(f"{label}: средняя частота {avg_fps:.2f} к/с выше потолка плана {plan.max_fps}")
    return problems


def audio_problems(audio: dict | None, plan: ClipPlan, label: str) -> list[str]:
    """Аудиодорожка обязана быть и иметь кодек плана (``aac`` для ``.mp4``, ``pcm_*`` для ``.mov``)."""
    if audio is None:
        return [f"{label}: в файле нет аудиодорожки"]
    if audio.get("codec_name") != plan.audio_codec:
        return [f"{label}: аудиокодек {audio.get('codec_name')!r}, ожидался {plan.audio_codec!r}"]
    return []


def timestamp_problems(packets: list[dict], streams: list[dict], label: str) -> list[str]:
    """Монотонность времени: ``dts`` пакетов каждой дорожки строго растёт, ``pts`` видео не повторяется."""
    problems: list[str] = []
    codec_of = {item.get("index"): item.get("codec_type") for item in streams}
    last_dts: dict[int, float] = {}
    pts_by_stream: dict[int, list[float]] = {}
    for packet in packets:
        index = packet.get("stream_index")
        dts, pts = _float_or_none(packet.get("dts_time")), _float_or_none(packet.get("pts_time"))
        if not isinstance(index, int):
            continue
        if dts is not None:
            previous = last_dts.get(index)
            if previous is not None and dts <= previous:
                problems.append(f"{label}: дорожка {index} ({codec_of.get(index)}): dts {dts} <= {previous}")
                break
            last_dts[index] = dts
        if pts is not None:
            pts_by_stream.setdefault(index, []).append(pts)
    for index, values in pts_by_stream.items():
        if len(set(values)) != len(values):
            problems.append(f"{label}: дорожка {index} ({codec_of.get(index)}): повторяющееся pts")
    if not packets:
        problems.append(f"{label}: ffprobe не вернул ни одного пакета")
    return problems


def probe_problems(
    probe: dict, plan: ClipPlan, label: str, *, fps_policy: FpsPolicy = FpsPolicy.PLAN_TOLERANCE
) -> list[str]:
    """Все проверки готового ``ffprobe``-JSON против плана ролика."""
    streams = [item for item in probe.get("streams") or [] if isinstance(item, dict)]
    packets = [item for item in probe.get("packets") or [] if isinstance(item, dict)]
    fmt = probe.get("format") or {}
    return [
        *container_problems(probe, plan, label),
        *video_problems(_stream_of(streams, "video"), fmt, plan, label, fps_policy=fps_policy),
        *audio_problems(_stream_of(streams, "audio"), plan, label),
        *timestamp_problems(packets, streams, label),
    ]


def run_probe(path: Path, run_tool: ToolRunner) -> tuple[dict | None, str | None]:
    """``ffprobe`` файла → ``(JSON, None)`` или ``(None, причина)``."""
    result = run_tool(["ffprobe", "-v", "error", "-show_entries", PROBE_ENTRIES, "-of", "json", str(path)])
    if result.returncode != 0:
        return None, f"ffprobe не разобрал {path.name}: {result.stderr.strip()[:160]}"
    try:
        parsed = json.loads(result.stdout)
    except json.JSONDecodeError:
        return None, f"ffprobe вернул не JSON для {path.name}"
    return (parsed, None) if isinstance(parsed, dict) else (None, f"ffprobe вернул не объект для {path.name}")


def decode_problems(path: Path, run_tool: ToolRunner, label: str) -> list[str]:
    """Полное декодирование: любая ошибка (код возврата или текст в stderr) — нарушение.

    Шкала времени на выходе — микросекунды (как `mdhd` наших файлов), а не `1/fps` по умолчанию: на сетке
    кадра два законных сэмпла ближе периода (дубль фронталки, рывок задней камеры) сливаются в одну ячейку,
    и ffmpeg ругается «non monotonically increasing dts», хотя метки в файле строго растут."""
    result = run_tool(
        [
            "ffmpeg",
            "-v",
            "error",
            "-i",
            str(path),
            "-fps_mode",
            "passthrough",
            "-enc_time_base",
            "1:1000000",
            "-f",
            "null",
            "-",
        ]
    )
    if result.returncode != 0 or result.stderr.strip():
        return [f"{label}: ffmpeg decode: {result.stderr.strip()[:160] or f'код {result.returncode}'}"]
    return []


@dataclass(frozen=True)
class ClipInspection:
    """Итог проверки одного ролика: нарушения, пояснения и сырой ``ffprobe``-JSON (``None`` — файл не разобран)."""

    problems: list[str]
    notes: list[str]
    probe: dict | None


def inspect_clip_file(
    path: Path, plan: ClipPlan, run_tool: ToolRunner, *, fps_policy: FpsPolicy = FpsPolicy.PLAN_TOLERANCE
) -> ClipInspection:
    """Ролик целиком: ffprobe против плана + полное декодирование; ``ffprobe``-JSON отдаётся вызывающему.

    ``check_clip_file`` — та же проверка без JSON; сценарий ``video-budget`` берёт отсюда метки времени пакетов.
    """
    label = f"{plan.step} ({path.name})"
    probe, failure = run_probe(path, run_tool)
    if probe is None:
        return ClipInspection([f"{label}: {failure}"], [], None)
    problems = probe_problems(probe, plan, label, fps_policy=fps_policy)
    problems.extend(decode_problems(path, run_tool, label))
    video = _stream_of([item for item in probe.get("streams") or [] if isinstance(item, dict)], "video") or {}
    note = (
        f"{label}: {plan.container} {video.get('codec_name')} {video.get('pix_fmt')} "
        f"{video.get('width')}x{video.get('height')} @{_fps_of(video.get('avg_frame_rate'))} к/с, "
        f"transfer={video.get('color_transfer')}"
    )
    return ClipInspection(problems, [note], probe)


def check_clip_file(path: Path, plan: ClipPlan, run_tool: ToolRunner) -> tuple[list[str], list[str]]:
    """Ролик целиком: ffprobe против плана + полное декодирование. Возвращает ``(нарушения, пояснения)``."""
    inspection = inspect_clip_file(path, plan, run_tool)
    return inspection.problems, inspection.notes


def check_still_file(path: Path, mime_type: str | None, run_tool: ToolRunner) -> list[str]:
    """Фото из записи декодируется: ``JPEG`` — ``ffmpeg``, ``HEIC`` — ``heif-info`` (``ffmpeg`` HEIC не гарантирует)."""
    label = f"фото {path.name}"
    if mime_type in ("image/heic", "image/heif"):
        result = run_tool(["heif-info", str(path)])
        if result.returncode != 0:
            return [f"{label}: heif-info не разобрал файл: {(result.stderr or result.stdout).strip()[:160]}"]
        return []
    if mime_type != "image/jpeg":
        return [f"{label}: неожиданный MIME {mime_type!r}, ожидалось image/jpeg или image/heic"]
    result = run_tool(["ffmpeg", "-v", "error", "-i", str(path), "-frames:v", "1", "-f", "null", "-"])
    if result.returncode != 0 or result.stderr.strip():
        return [f"{label}: ffmpeg decode: {result.stderr.strip()[:160] or f'код {result.returncode}'}"]
    return []
