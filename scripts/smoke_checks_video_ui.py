"""Проверки отчёта, файлов (MediaStore + ffprobe/ffmpeg) и безопасная уборка для smoke-сценария `video`.

Отчёт сценария проверяется ПО СУЩЕСТВУ, а не по счётчикам «7/7»: каждый шаг в ``steps`` обязан иметь ``passed=true`` и
непустое ``detail`` (то, что шаг наблюдал), ролики — ``clips[i].expect`` (план записи), фото из записи — не меньше
одного. ``ffprobe`` и ``ffmpeg`` ОБЯЗАТЕЛЬНЫ: без них проверка роликов — нарушение, а не заметка.

Validation Layers (VVL): ``debug`` — ошибок и предупреждений ровно 0; ``release`` — validation выключена, итог
``not_applicable`` и это явно печатается в пояснениях (молчаливого «прошло» нет).
"""

from __future__ import annotations

import re
import shutil
import subprocess
import tempfile
from collections.abc import Callable
from pathlib import Path

from smoke_checks import _is_number, _report_problem
from smoke_checks_capture_files import MediaRow, query_media_row
from smoke_checks_video_clips import (
    MIME_BY_CONTAINER,
    ClipPlan,
    ToolRunner,
    check_clip_file,
    check_still_file,
    parse_plan,
)
from smoke_driver import (
    AdbBytesRunner,
    AdbRunner,
    DriverError,
    run_adb_subprocess,
    run_adb_subprocess_bytes,
)
from smoke_dumpsys import CheckOutcome, PostCheck

MAX_UI_GPU_TIME_P95_MS = 8.33
EXPECTED_STEPS = 7
"""Шагов в сценарии (``TOTAL_STEPS`` в ``video_ui_smoke.rs``)."""
EXPECTED_CLIPS = 4
"""Роликов в сценарии: ``SDR``, ``LOG + WAV .mov``, переворот в записи, ``Dual-Cam``."""
SAFE_VIDEO_URI = re.compile(r"^content://media/external(?:_primary)?/video/media/[0-9]+$")
SAFE_IMAGE_URI = re.compile(r"^content://media/external(?:_primary)?/images/media/[0-9]+$")
EXPECTED_RELATIVE_PATH = "DCIM/Camera"
STILL_MIMES = ("image/jpeg", "image/heic", "image/heif")
NO_RESULT_ANSWER = "No result found"
TOOL_TIMEOUT_SECONDS = 120.0
VALIDATION_OUTCOMES = ("clean", "violated", "not_applicable")


def run_tool_subprocess(cmd: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, capture_output=True, text=True, timeout=TOOL_TIMEOUT_SECONDS, check=False)


def _steps_problems(report: dict) -> list[str]:
    """Каждый шаг записан, прошёл и объяснил, что наблюдал; число шагов совпадает с ожидаемым."""
    problems: list[str] = []
    passed, total = report.get("steps_passed"), report.get("steps_total")
    if total != EXPECTED_STEPS or passed != total:
        problems.append(f"steps={passed!r}/{total!r}, ожидалось {EXPECTED_STEPS}/{EXPECTED_STEPS}")
    steps = report.get("steps")
    if not isinstance(steps, list) or len(steps) != EXPECTED_STEPS:
        count = len(steps) if isinstance(steps, list) else steps
        return [*problems, f"steps: записей {count!r}, ожидалось {EXPECTED_STEPS}"]
    for index, step in enumerate(steps):
        if not isinstance(step, dict):
            problems.append(f"steps[{index}]={step!r}, ожидался объект")
            continue
        name = step.get("name")
        if step.get("passed") is not True:
            problems.append(f"шаг {name!r}: passed={step.get('passed')!r}, detail={step.get('detail')!r}")
        detail = step.get("detail")
        if not isinstance(detail, str) or not detail.strip():
            problems.append(f"шаг {name!r}: пустой detail — шаг не объяснил, что наблюдал")
    return problems


def _validation_problems(report: dict) -> list[str]:
    """VVL: debug — 0 ошибок и 0 предупреждений; release — явное ``not_applicable`` (а не молчание)."""
    validation, outcome = report.get("validation"), report.get("validation_outcome")
    if outcome not in VALIDATION_OUTCOMES:
        return [f"validation_outcome={outcome!r}, ожидалось одно из {list(VALIDATION_OUTCOMES)}"]
    if not isinstance(validation, dict):
        return [f"validation={validation!r}, ожидался объект"]
    mode = validation.get("mode")
    if mode == "enabled":
        problems = [
            f"validation.{field}={validation.get(field)!r}, ожидалось 0"
            for field in ("errors", "warnings")
            if validation.get(field) != 0
        ]
        if not problems and outcome != "clean":
            problems.append(f"validation_outcome={outcome!r} при чистой validation, ожидалось 'clean'")
        return problems
    if outcome != "not_applicable":
        return [f"validation выключена (mode={mode!r}), а validation_outcome={outcome!r}, ожидалось 'not_applicable'"]
    return []


def _clips_problems(report: dict) -> list[str]:
    """Ролики: ровно ``EXPECTED_CLIPS``, у каждого осмысленный план, адреса совпадают с журналом записи."""
    uris, clips = report.get("recorded_uris"), report.get("clips")
    if not isinstance(uris, list) or len(uris) != EXPECTED_CLIPS:
        count = len(uris) if isinstance(uris, list) else uris
        return [f"recorded_uris: {count!r}, ожидалось ровно {EXPECTED_CLIPS}"]
    if not isinstance(clips, list) or len(clips) != EXPECTED_CLIPS:
        count = len(clips) if isinstance(clips, list) else clips
        return [f"clips: {count!r}, ожидалось ровно {EXPECTED_CLIPS} (план записи на каждый ролик)"]
    problems: list[str] = []
    for index, clip in enumerate(clips):
        if not isinstance(clip, dict) or clip.get("uri") != uris[index]:
            problems.append(f"clips[{index}].uri не совпадает с recorded_uris[{index}]")
            continue
        _plan, plan_problems = parse_plan(clip.get("expect"))
        problems.extend(f"clips[{index}]: {item}" for item in plan_problems)
    return problems


def check_video_ui(result: dict) -> list[str]:
    """Проверяет JSON-отчёт сценария ``video`` (шаги, GPU-бюджет UI, VVL, ролики, фото из записи)."""
    problems, report = _report_problem(result)
    if problems:
        return problems

    kind = report.get("kind")
    if kind != "video":
        problems.append(f"неизвестный kind={kind!r}, ожидалось 'video'")
        return problems

    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария video: {violations!r}")

    problems.extend(_steps_problems(report))

    if report.get("overlay_frames_drawn", 0) <= 0:
        problems.append(f"overlay_frames_drawn={report.get('overlay_frames_drawn')!r}, ожидалось > 0")
    for err_field in ("overlay_frames_failed", "overlay_source_failures", "overlay_limit_overflows", "input_refusals"):
        val = report.get(err_field)
        if val not in (0, None):
            problems.append(f"{err_field}={val!r}, ожидалось 0")

    p95 = report.get("ui_gpu_time_p95_ms")
    if not _is_number(p95):
        problems.append(f"ui_gpu_time_p95_ms={p95!r}, ожидалось число <= {MAX_UI_GPU_TIME_P95_MS}")
    elif float(p95) > MAX_UI_GPU_TIME_P95_MS:
        problems.append(f"ui_gpu_time_p95_ms={p95:.2f} > {MAX_UI_GPU_TIME_P95_MS}")

    problems.extend(_validation_problems(report))
    problems.extend(_clips_problems(report))

    stills = report.get("still_uris")
    if not isinstance(stills, list) or not stills:
        problems.append(f"still_uris={stills!r}: фото из записи не появилось (ожидалось >= 1)")

    return problems


def video_ui_notes(result: dict) -> list[str]:
    """Короткая сводка сценария ``video``, включая явный итог VVL (``release`` — «не применимо»)."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    uris = report.get("recorded_uris") or []
    stills = report.get("still_uris") or []
    notes = [
        f"video: steps={report.get('steps_passed')}/{report.get('steps_total')}, "
        f"ui_gpu_p95={report.get('ui_gpu_time_p95_ms')}ms, "
        f"clips={len(uris)}, stills={len(stills)}"
    ]
    if report.get("validation_outcome") == "not_applicable":
        notes.append("video: VVL не применимо (release-сборка, validation выключена): проверка validation НЕ выполнялась")
    else:
        validation = report.get("validation") or {}
        notes.append(
            f"video: VVL {report.get('validation_outcome')}: ошибок {validation.get('errors')}, "
            f"предупреждений {validation.get('warnings')}"
        )
    return notes


# ---- MediaStore ------------------------------------------------------------------------------------------------


def media_row_problems(row: MediaRow | None, label: str, mimes: tuple[str, ...], extensions: tuple[str, ...], package: str | None) -> list[str]:
    """Строка MediaStore файла: запись завершена, лежит в ``DCIM/Camera``, верный MIME/расширение, владелец наш."""
    if row is None:
        return [f"{label}: в MediaStore нет строки адреса"]
    problems: list[str] = []
    if row.is_pending != 0:
        problems.append(f"{label}: is_pending={row.is_pending!r}, ожидалось 0 (запись не завершена)")
    if row.relative_path is None or row.relative_path.rstrip("/") != EXPECTED_RELATIVE_PATH:
        problems.append(f"{label}: relative_path={row.relative_path!r}, ожидалось {EXPECTED_RELATIVE_PATH}/")
    if row.mime_type not in mimes:
        problems.append(f"{label}: MIME {row.mime_type!r}, ожидалось одно из {list(mimes)}")
    name = (row.display_name or "").lower()
    if not name.endswith(extensions):
        problems.append(f"{label}: имя {row.display_name!r}, ожидалось расширение {list(extensions)}")
    if package is not None and row.owner_package_name != package:
        problems.append(f"{label}: владелец {row.owner_package_name!r}, ожидался {package!r}")
    return problems


def _download(serial: str, uri: str, run_adb_bytes: AdbBytesRunner) -> bytes | str:
    """Файл по адресу: байты или текст причины."""
    pulled = run_adb_bytes(["adb", "-s", serial, "exec-out", "content", "read", "--uri", uri])
    if pulled.returncode != 0 or not pulled.stdout:
        return f"content read {uri} не удался (rc={pulled.returncode}, байт={len(pulled.stdout)})"
    return pulled.stdout


def _check_clip(
    serial: str,
    index: int,
    clip: dict,
    folder: Path,
    package: str | None,
    run_adb: AdbRunner,
    run_adb_bytes: AdbBytesRunner,
    run_tool: ToolRunner,
) -> tuple[list[str], list[str]]:
    uri = clip.get("uri")
    plan, plan_problems = parse_plan(clip.get("expect"))
    if not isinstance(uri, str) or SAFE_VIDEO_URI.fullmatch(uri) is None:
        return [f"video: небезопасный URI ролика {uri!r}"], []
    if plan is None:
        return [f"video: {uri}: {item}" for item in plan_problems], []
    label = f"{plan.step} ({uri})"
    query = query_media_row(serial, uri, run_adb)
    if not query.succeeded:
        return [f"{label}: запрос MediaStore не удался: {query.raw_answer[:160]}"], []
    problems = media_row_problems(query.row, label, MIME_BY_CONTAINER[plan.container], (plan.extension,), package)
    body = _download(serial, uri, run_adb_bytes)
    if isinstance(body, str):
        return [*problems, f"{label}: {body}"], []
    path = folder / f"clip_{index}{plan.extension}"
    path.write_bytes(body)
    file_problems, notes = check_clip_file(path, plan, run_tool)
    return [*problems, *file_problems], notes


def _check_still(
    serial: str,
    index: int,
    uri: str,
    folder: Path,
    package: str | None,
    run_adb: AdbRunner,
    run_adb_bytes: AdbBytesRunner,
    run_tool: ToolRunner,
) -> list[str]:
    if SAFE_IMAGE_URI.fullmatch(uri) is None:
        return [f"video: небезопасный URI фото {uri!r}"]
    label = f"фото ({uri})"
    query = query_media_row(serial, uri, run_adb)
    if not query.succeeded:
        return [f"{label}: запрос MediaStore не удался: {query.raw_answer[:160]}"]
    problems = media_row_problems(query.row, label, STILL_MIMES, (".jpg", ".jpeg", ".heic", ".heif"), package)
    body = _download(serial, uri, run_adb_bytes)
    if isinstance(body, str):
        return [*problems, f"{label}: {body}"]
    path = folder / f"still_{index}"
    path.write_bytes(body)
    mime = query.row.mime_type if query.row is not None else None
    return [*problems, *check_still_file(path, mime, run_tool)]


def video_ui_post_check(
    serial: str,
    package: str | None = None,
    run_adb: AdbRunner = run_adb_subprocess,
    run_adb_bytes: AdbBytesRunner = run_adb_subprocess_bytes,
    run_tool: ToolRunner = run_tool_subprocess,
    has_ffprobe: bool | None = None,
    has_ffmpeg: bool | None = None,
    make_temp_dir: Callable[[], str] = lambda: tempfile.mkdtemp(prefix="fasticamera-video-ui-"),
) -> PostCheck:
    """Проверяет файлы прогона: строку MediaStore, ``ffprobe`` против плана ролика, полное декодирование, фото.

    ``ffprobe`` и ``ffmpeg`` обязательны: без них проверка не может ничего подтвердить, и это нарушение.
    """
    use_ffprobe = shutil.which("ffprobe") is not None if has_ffprobe is None else has_ffprobe
    use_ffmpeg = shutil.which("ffmpeg") is not None if has_ffmpeg is None else has_ffmpeg

    def check(result: dict) -> CheckOutcome:
        report = result.get("report")
        if not isinstance(report, dict):
            return CheckOutcome([])
        missing = [name for name, present in (("ffprobe", use_ffprobe), ("ffmpeg", use_ffmpeg)) if not present]
        if missing:
            return CheckOutcome([f"video: не найден {', '.join(missing)}: ролики проверить нечем (инструменты обязательны)"])
        clips = [clip for clip in (report.get("clips") or []) if isinstance(clip, dict)]
        if not clips:
            return CheckOutcome(["video: в отчёте нет clips для проверки файлов"])

        folder = Path(make_temp_dir())
        problems: list[str] = []
        notes: list[str] = []
        try:
            for index, clip in enumerate(clips):
                clip_problems, clip_notes = _check_clip(serial, index, clip, folder, package, run_adb, run_adb_bytes, run_tool)
                problems.extend(clip_problems)
                notes.extend(clip_notes)
            stills = [uri for uri in (report.get("still_uris") or []) if isinstance(uri, str)]
            for index, uri in enumerate(stills):
                problems.extend(_check_still(serial, index, uri, folder, package, run_adb, run_adb_bytes, run_tool))
            notes.append(f"video: проверено роликов {len(clips)}, фото {len(stills)}")
        except DriverError as err:
            problems.append(f"video: ошибка adb при проверке файлов: {err}")
        finally:
            shutil.rmtree(folder, ignore_errors=True)
        return CheckOutcome(problems, notes)

    return check


# ---- Уборка ----------------------------------------------------------------------------------------------------


def _query_owner_and_path(serial: str, uri: str, run_adb: AdbRunner) -> tuple[MediaRow | None, str | None]:
    """Строка файла или причина, почему её нет (запрос не удался / строки нет)."""
    query = query_media_row(serial, uri, run_adb)
    if not query.succeeded:
        return None, f"запрос MediaStore не удался: {query.raw_answer[:120]}"
    if query.row is None:
        return None, "строки MediaStore уже нет"
    return query.row, None


def video_ui_cleanup(serial: str, keep: bool, package: str, run_adb: AdbRunner = run_adb_subprocess) -> PostCheck:
    """Удаляет с телефона только свои ролики и фото из записи (если не передан ``--keep-captures``).

    Файл удаляется, лишь если адрес безопасен, владелец — наш пакет и он лежит в ``DCIM/Camera``. Сбой удаления или
    проверки владельца — НАРУШЕНИЕ (на телефоне остался мусор), а не молчаливый пропуск.
    """

    def cleanup(result: dict) -> CheckOutcome:
        report = result.get("report")
        if not isinstance(report, dict):
            return CheckOutcome([])
        videos = [u for u in (report.get("recorded_uris") or []) if isinstance(u, str)]
        stills = [u for u in (report.get("still_uris") or []) if isinstance(u, str)]
        targets = [(u, SAFE_VIDEO_URI) for u in videos] + [(u, SAFE_IMAGE_URI) for u in stills]
        if not targets:
            return CheckOutcome([])
        if keep:
            return CheckOutcome([], [f"video: файлы оставлены (--keep-captures): {', '.join(u for u, _ in targets)}"])

        deleted = 0
        problems: list[str] = []
        notes: list[str] = []
        for uri, pattern in targets:
            if pattern.fullmatch(uri) is None:
                problems.append(f"video: небезопасный URI {uri!r} не удалён")
                continue
            row, why_missing = _query_owner_and_path(serial, uri, run_adb)
            if row is None:
                # Строки уже нет — удалять нечего; не удавшийся запрос — настоящая проблема.
                (notes if why_missing == "строки MediaStore уже нет" else problems).append(f"video: {uri}: {why_missing}")
                continue
            rel = (row.relative_path or "").rstrip("/")
            if row.owner_package_name != package or rel != EXPECTED_RELATIVE_PATH:
                problems.append(f"video: не удалён чужой файл {uri} (owner={row.owner_package_name!r}, rel={rel!r})")
                continue
            res = run_adb(["adb", "-s", serial, "shell", "content", "delete", "--uri", uri])
            if res.returncode == 0:
                deleted += 1
            else:
                problems.append(f"video: content delete {uri} не удался (rc={res.returncode}): {(res.stderr or res.stdout).strip()[:120]}")
        notes.insert(0, f"video: удалено тестовых файлов {deleted} из {len(targets)}")
        return CheckOutcome(problems, notes)

    return cleanup
