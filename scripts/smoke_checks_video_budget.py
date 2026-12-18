"""Проверки сценария ``video-budget``: отчёт, файл записи (частота по меткам пакетов), строка ``VIDEO_BUDGET_ROW``, уборка.

Сценарий (Rust) сам судит бюджет и потери кадров рендера (``violations`` в отчёте). Здесь, на ПК, добавляется то, что
телефон о своём файле не знает: частота и ровность кадров по меткам времени пакетов ``ffprobe`` (``smoke_video_cadence``).

Режимы приёмки (``plan.acceptance`` отчёта):
* ``enforce`` — частота файла не ниже 99 % плана и ни одного пропавшего кадра, иначе нарушение;
* ``measure_only`` — частота и пропуски только печатаются; нарушение — лишь непригодный файл (нет кадров, не разобран).

В конце ВСЕГДА печатается одна строка ``VIDEO_BUDGET_ROW {json}`` (план, применённые переключатели, частота файла,
потери по причинам, ключевые CPU/GPU p50/p95, обороты потока в секунду, тепло) — её собирают в таблицу сравнения
прогонов. Строка печатается и у проваленного прогона, и у прогона без анализа файла (тогда поле ``file`` объясняет,
почему файла нет).

Разбор файла делает ``post_check`` и кладёт итог в ``result["file_analysis"]``; уборка использует его, а если
``post_check`` не запускался (сценарий провален) — разбирает файл сама, не меняя вердикта.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import tempfile
from collections.abc import Callable
from pathlib import Path

import smoke_checks_raw_scene
from smoke_checks import _report_problem
from smoke_checks_capture_files import query_media_row
from smoke_checks_video_clips import MIME_BY_CONTAINER, FpsPolicy, ToolRunner, inspect_clip_file, parse_plan
from smoke_checks_video_ui import (
    SAFE_VIDEO_URI,
    _check_still,
    _download,
    media_row_problems,
    video_ui_cleanup,
)
from smoke_driver import AdbBytesResult, AdbBytesRunner, AdbRunner, DriverError, run_adb_subprocess
from smoke_dumpsys import CheckOutcome, PostCheck
from smoke_video_cadence import Cadence, PauseAllowance, measure_cadence, video_timestamps

BIG_FILE_TIMEOUT_SECONDS = 900.0
"""Потолок одного вызова adb/ffprobe/ffmpeg над файлом минутной записи 4K60 (сотни МБ). Общие потолки сценария ``video``
(30 с на adb, 120 с на инструмент) рассчитаны на ролики в несколько секунд и на здоровой записи давали бы ложный отказ."""

ROW_PREFIX = "VIDEO_BUDGET_ROW"
REPORT_KIND = "video_budget"
ENFORCE_FPS_RATIO = 0.99
"""Приёмка ``enforce``: частота файла не ниже этой доли плана."""
MAX_REASON_CHARS = 300
"""Сколько символов причины провала кладём в строку-таблицу (строка должна оставаться читаемой)."""

LOSS_CAUSE_FIELDS = (
    "camera_lost_frames",
    "queue_overflow_frames",
    "encoder_busy_frames",
    "encoder_busy_duplicate_frames",
    "encoder_error_frames",
    "render_not_live_frames",
    "source_unavailable_frames",
    "hidden_frames_unfilled",
    "front_duplicate_unwritten",
    "step_submit_failures",
)
"""Раздельные причины потери кадра записи: ровно то, из чего рендер складывает ``frames_lost``. Каждая считает свои
кадры, ни одна не входит в другую (``camera_lost_frames`` — только камера, ``queue_overflow_frames`` — очередь потока
рендера, ``encoder_busy_frames`` — кодер не принимал дольше глубины очереди)."""

LOSS_SERVICE_FIELDS = (
    "frames_composed",
    "before_start_frames",
    "queue_overflow_outside_recording_frames",
    "steps_waited_for_encoder_image",
    "lookahead_frames_discarded",
)
"""Служебные счётчики записи: это факты, а не потери (вне записи, до старта, ожидание кодера). Повторённые кадры
(заполнители, вторая запись кадра фронталки, удержанные кадры, дубли, отданные живым кадрам) — отдельная группа
``repeated_frames``: дубль, уступивший слот живому кадру, не потеря (ни один кадр файла не пропал)."""


def _acceptance_of(report: dict) -> str:
    plan = report.get("plan")
    return plan.get("acceptance", "measure_only") if isinstance(plan, dict) else "measure_only"


def run_big_file_adb_bytes(command: list[str]) -> AdbBytesResult:
    """Скачивание большого файла с телефона: подпроцесс с длинным потолком (по Wi-Fi сотни МБ идут минуты)."""
    try:
        completed = subprocess.run(command, capture_output=True, timeout=BIG_FILE_TIMEOUT_SECONDS, check=False)
    except subprocess.TimeoutExpired as error:
        raise DriverError(f"скачивание зависло (> {BIG_FILE_TIMEOUT_SECONDS:g} с): {' '.join(command)}") from error
    return AdbBytesResult(completed.returncode, completed.stdout, completed.stderr.decode("utf-8", errors="replace"))


def run_big_file_tool(command: list[str]) -> subprocess.CompletedProcess[str]:
    """ffprobe/ffmpeg над большим файлом: длинный потолок; зависание — код 124 с причиной, а не исключение."""
    try:
        return subprocess.run(command, capture_output=True, text=True, timeout=BIG_FILE_TIMEOUT_SECONDS, check=False)
    except subprocess.TimeoutExpired:
        return subprocess.CompletedProcess(
            command, 124, "", f"инструмент завис (> {BIG_FILE_TIMEOUT_SECONDS:g} с): {' '.join(command)}"
        )


def check_video_budget(result: dict) -> list[str]:
    """Отчёт ``video-budget``: вид, шаги пройдены и объяснили себя, ролик с планом, нарушений нет."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    if smoke_checks_raw_scene.is_scene_report(report):
        # Режим RAW-сцены (``--raw-scene on``): файла нет, отчёт другого вида (smoke_checks_raw_scene).
        return smoke_checks_raw_scene.check_raw_scene(result)
    if report.get("kind") != REPORT_KIND:
        return [f"неизвестный kind={report.get('kind')!r}, ожидалось {REPORT_KIND!r}"]
    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария video-budget: {violations!r}")
    steps = report.get("steps")
    if not isinstance(steps, list) or not steps:
        problems.append(f"steps={steps!r}: нет записей шагов")
    else:
        for step in steps:
            if not isinstance(step, dict) or step.get("passed") is not True:
                name = step.get("name") if isinstance(step, dict) else step
                problems.append(f"шаг {name!r} не пройден")
            elif not str(step.get("detail", "")).strip():
                problems.append(f"шаг {step.get('name')!r}: пустой detail (шаг не объяснил, что наблюдал)")
    clip = report.get("clip")
    if not isinstance(clip, dict):
        problems.append("в отчёте нет clip: ролик не записан")
    else:
        _plan, plan_problems = parse_plan(clip.get("expect"))
        problems.extend(f"clip: {item}" for item in plan_problems)
        if report.get("recorded_uris") != [clip.get("uri")]:
            problems.append(f"recorded_uris={report.get('recorded_uris')!r} не совпадает с clip.uri={clip.get('uri')!r}")
    for section in ("losses", "timing", "budget"):
        if not isinstance(report.get(section), dict):
            problems.append(f"в отчёте нет раздела {section}")
    return problems


def video_budget_notes(result: dict) -> list[str]:
    """Короткая сводка записи (числа сценария; частота файла печатается post-проверкой и строкой ROW)."""
    report = result.get("report")
    if not isinstance(report, dict):
        return []
    if smoke_checks_raw_scene.is_scene_report(report):
        return smoke_checks_raw_scene.raw_scene_notes(result)
    losses = report.get("losses") if isinstance(report.get("losses"), dict) else {}
    budget = report.get("budget") if isinstance(report.get("budget"), dict) else {}
    recording = report.get("recording") if isinstance(report.get("recording"), dict) else {}
    return [
        f"video-budget: записано {recording.get('recorded_ms')} мс, потеряно кадров {losses.get('frames_lost')}, "
        f"GPU на кадр (сумма p95) {budget.get('gpu_per_frame_p95_upper_bound_ms')} мс при бюджете {budget.get('budget_ms')} мс"
    ]


# ---- Файл --------------------------------------------------------------------------------------------------------


def _pause_allowance(report: dict) -> PauseAllowance | None:
    """Пауза записи из плана: сколько заняло действие (по записи сценария), иначе паузы не было."""
    recording = report.get("recording")
    actions = recording.get("actions") if isinstance(recording, dict) else None
    for action in actions or []:
        if isinstance(action, dict) and action.get("action") == "pause_resume":
            took_ms = action.get("took_ms")
            return PauseAllowance(action_seconds=float(took_ms) / 1000.0 if isinstance(took_ms, (int, float)) else 0.0)
    return None


def _target_fps(expect: dict) -> int:
    """Частота файла по плану: формат, а при ``Dual-Cam`` — потолок файла."""
    fps = expect.get("fps")
    ceiling = expect.get("max_fps")
    if isinstance(ceiling, int) and not isinstance(ceiling, bool) and isinstance(fps, int):
        return min(fps, ceiling)
    return fps if isinstance(fps, int) else 0


def cadence_problems(cadence: Cadence, acceptance: str) -> list[str]:
    """Нарушения по частоте файла: пустой файл — всегда; частота и пропуски — только при ``enforce``."""
    if cadence.frames < 2 or cadence.fps is None:
        return [f"в файле {cadence.frames} кадров с метками: частоту посчитать нечем"]
    if acceptance != "enforce":
        return []
    problems: list[str] = []
    if cadence.ratio is not None and cadence.ratio < ENFORCE_FPS_RATIO:
        problems.append(
            f"частота файла {cadence.fps:.2f} к/с = {cadence.ratio:.1%} плана {cadence.target_fps} (нужно не меньше {ENFORCE_FPS_RATIO:.0%})"
        )
    if cadence.missing_frames > 0:
        problems.append(
            f"в файле пропало кадров: {cadence.missing_frames} (самый длинный промежуток {cadence.longest_gap_ms:.1f} мс)"
        )
    return problems


def _analyse_clip(
    serial: str,
    report: dict,
    folder: Path,
    package: str | None,
    run_adb: AdbRunner,
    run_adb_bytes: AdbBytesRunner,
    run_tool: ToolRunner,
) -> dict:
    """Скачивает ролик, проверяет его против плана и считает частоту. ``{"problems", "notes", "cadence"|"error"}``."""
    clip = report.get("clip")
    uri = clip.get("uri") if isinstance(clip, dict) else None
    plan, plan_problems = parse_plan(clip.get("expect") if isinstance(clip, dict) else None)
    if not isinstance(uri, str) or SAFE_VIDEO_URI.fullmatch(uri) is None:
        return {"problems": [f"video-budget: небезопасный URI ролика {uri!r}"], "notes": [], "error": "небезопасный URI"}
    if plan is None:
        return {"problems": [f"video-budget: {uri}: {item}" for item in plan_problems], "notes": [], "error": "нет плана"}
    label = f"{plan.step} ({uri})"
    query = query_media_row(serial, uri, run_adb)
    if not query.succeeded:
        reason = f"запрос MediaStore не удался: {query.raw_answer[:160]}"
        return {"problems": [f"{label}: {reason}"], "notes": [], "error": reason}
    problems = media_row_problems(query.row, label, MIME_BY_CONTAINER[plan.container], (plan.extension,), package)
    body = _download(serial, uri, run_adb_bytes)
    if isinstance(body, str):
        return {"problems": [*problems, f"{label}: {body}"], "notes": [], "error": body}
    path = folder / f"clip_0{plan.extension}"
    path.write_bytes(body)
    inspection = inspect_clip_file(path, plan, run_tool, fps_policy=FpsPolicy.JUDGED_BY_CALLER)
    problems.extend(inspection.problems)
    if inspection.probe is None:
        return {"problems": problems, "notes": inspection.notes, "error": "ffprobe не разобрал файл"}
    cadence = measure_cadence(video_timestamps(inspection.probe), _target_fps(clip["expect"]), _pause_allowance(report))
    return {"problems": problems, "notes": inspection.notes, "cadence": cadence}


def _tools_missing(has_ffprobe: bool, has_ffmpeg: bool) -> str | None:
    missing = [name for name, present in (("ffprobe", has_ffprobe), ("ffmpeg", has_ffmpeg)) if not present]
    return f"не найден {', '.join(missing)}: ролик проверить нечем (инструменты обязательны)" if missing else None


def video_budget_post_check(
    serial: str,
    package: str | None = None,
    run_adb: AdbRunner = run_adb_subprocess,
    run_adb_bytes: AdbBytesRunner = run_big_file_adb_bytes,
    run_tool: ToolRunner = run_big_file_tool,
    has_ffprobe: bool | None = None,
    has_ffmpeg: bool | None = None,
    make_temp_dir: Callable[[], str] = lambda: tempfile.mkdtemp(prefix="fasticamera-video-budget-"),
) -> PostCheck:
    """Файл записи против плана и частота по меткам пакетов; фото из записи — как у сценария ``video``."""
    use_ffprobe = shutil.which("ffprobe") is not None if has_ffprobe is None else has_ffprobe
    use_ffmpeg = shutil.which("ffmpeg") is not None if has_ffmpeg is None else has_ffmpeg

    def check(result: dict) -> CheckOutcome:
        report = result.get("report")
        if not isinstance(report, dict):
            return CheckOutcome([])
        if smoke_checks_raw_scene.is_scene_report(report):
            return CheckOutcome([])  # у сцены нет видеофайла: разбирать нечего
        absent = _tools_missing(use_ffprobe, use_ffmpeg)
        if absent is not None:
            return CheckOutcome([f"video-budget: {absent}"])
        folder = Path(make_temp_dir())
        try:
            analysis = _analyse_clip(serial, report, folder, package, run_adb, run_adb_bytes, run_tool)
            result["file_analysis"] = analysis
            problems = list(analysis["problems"])
            notes = list(analysis["notes"])
            cadence = analysis.get("cadence")
            if cadence is not None:
                problems.extend(cadence_problems(cadence, _acceptance_of(report)))
                notes.append(_cadence_note(cadence, _acceptance_of(report)))
            stills = [uri for uri in (report.get("still_uris") or []) if isinstance(uri, str)]
            for index, uri in enumerate(stills):
                problems.extend(_check_still(serial, index, uri, folder, package, run_adb, run_adb_bytes, run_tool))
        except DriverError as err:
            result["file_analysis"] = {"problems": [], "notes": [], "error": f"ошибка adb: {err}"}
            return CheckOutcome([f"video-budget: ошибка adb при проверке файлов: {err}"])
        finally:
            shutil.rmtree(folder, ignore_errors=True)
        return CheckOutcome(problems, notes)

    return check


def _cadence_note(cadence: Cadence, acceptance: str) -> str:
    fps = "нет" if cadence.fps is None else f"{cadence.fps:.2f}"
    pause = "" if cadence.pause_gap_ms is None else f", пауза записи {cadence.pause_gap_ms:.0f} мс исключена"
    return (
        f"video-budget: файл {cadence.frames} кадров, {fps} к/с при плане {cadence.target_fps}, пропало {cadence.missing_frames}, "
        f"самый длинный промежуток {cadence.longest_gap_ms:.1f} мс{pause} [{acceptance}]"
    )


# ---- Строка таблицы ----------------------------------------------------------------------------------------------


def _stat(section: object, key: str, field: str) -> float | None:
    """``section[key][field]`` из отчёта или ``None``."""
    stats = section.get(key) if isinstance(section, dict) else None
    value = stats.get(field) if isinstance(stats, dict) else None
    return value if isinstance(value, (int, float)) and not isinstance(value, bool) else None


def _compact(values: dict) -> dict:
    return {key: value for key, value in values.items() if value is not None}


def build_row(result: dict) -> dict:
    """Поля строки ``VIDEO_BUDGET_ROW`` из результата (и ``file_analysis``, если файл разобран)."""
    report = result.get("report") if isinstance(result.get("report"), dict) else {}
    timing = report.get("timing") if isinstance(report.get("timing"), dict) else {}
    losses = report.get("losses") if isinstance(report.get("losses"), dict) else {}
    budget = report.get("budget") if isinstance(report.get("budget"), dict) else {}
    derived = report.get("derived") if isinstance(report.get("derived"), dict) else {}
    applied = report.get("applied") if isinstance(report.get("applied"), dict) else {}
    heat = report.get("heat") if isinstance(report.get("heat"), dict) else {}
    analysis = result.get("file_analysis") if isinstance(result.get("file_analysis"), dict) else None
    by_cause = {key: losses[key] for key in LOSS_CAUSE_FIELDS if isinstance(losses.get(key), int)}
    service = {key: losses[key] for key in LOSS_SERVICE_FIELDS if isinstance(losses.get(key), int)}
    frames_lost = losses.get("frames_lost")
    # Инвариант: ``frames_lost`` равен сумме раздельных причин (поле, которого рендер не прислал, значит «0»).
    loss_sum_matches = isinstance(frames_lost, int) and frames_lost == sum(by_cause.values())
    if analysis is None:
        file_part: dict = {"error": "файл не анализировался"}
    elif analysis.get("cadence") is not None:
        file_part = analysis["cadence"].as_json()
    else:
        file_part = {"error": str(analysis.get("error", "файл не разобран"))[:MAX_REASON_CHARS]}
    loop = timing.get("loop_cpu")
    step_cpu = timing.get("video_step_cpu")
    step_gpu = timing.get("video_step_gpu")
    display_gpu = timing.get("display_frame_gpu")
    display_cpu = timing.get("display_frame_cpu")
    row = {
        "status": result.get("status"),
        "plan": report.get("plan"),
        "applied": _compact(
            {
                "gpu_work_suppression": applied.get("gpu_work_suppression"),
                "suppression_confirmed": applied.get("suppression_confirmed"),
                "late_latch": applied.get("late_latch"),
                "encoder_operating_rate_percent": applied.get("encoder_operating_rate_percent"),
                "encoder_max_b_frames": applied.get("encoder_max_b_frames"),
                "encoder_muxer_write": applied.get("encoder_muxer_write"),
                "switches": timing.get("switches"),
            }
        ),
        "file": file_part,
        "losses": _compact(
            {
                "frames_lost": losses.get("frames_lost"),
                "faults": losses.get("faults"),
                "by_cause": by_cause or None,
                "service": service or None,
                "repeated_frames": losses.get("repeated_frames") if isinstance(losses.get("repeated_frames"), dict) else None,
                "loss_sum_matches": loss_sum_matches if frames_lost is not None else None,
            }
        ),
        "cpu_gpu_ms": _compact(
            {
                "loop_iteration_p50": _stat(loop, "iteration", "p50_ms"),
                "loop_iteration_p95": _stat(loop, "iteration", "p95_ms"),
                "video_step_cpu_p50": _stat(step_cpu, "step", "p50_ms"),
                "video_step_cpu_p95": _stat(step_cpu, "step", "p95_ms"),
                "video_step_gpu_p50": _stat(step_gpu, "step_total", "p50_ms"),
                "video_step_gpu_p95": _stat(step_gpu, "step_total", "p95_ms"),
                "display_frame_gpu_p95": _stat(display_gpu, "frame_total", "p95_ms"),
                "display_submit_to_present_p95": _stat(display_cpu, "submit_to_present", "p95_ms"),
                "display_queue_present_p95": _stat(display_cpu, "queue_present", "p95_ms"),
                "gpu_per_frame_p95_upper_bound": budget.get("gpu_per_frame_p95_upper_bound_ms"),
                "budget": budget.get("budget_ms"),
            }
        ),
        "rates": _compact(
            {
                "loops_per_s": derived.get("loops_per_s"),
                "video_steps_per_s": derived.get("video_steps_per_s"),
                "sensor_fps": derived.get("sensor_fps"),
                "session_fps": derived.get("session_fps"),
                "recorded_s": derived.get("recorded_s"),
            }
        ),
        "wakes": _compact(
            {
                "wake_reasons": loop.get("wake_reasons") if isinstance(loop, dict) else None,
                "ticks_skipped_previous_present_pending": display_cpu.get("ticks_skipped_previous_present_pending")
                if isinstance(display_cpu, dict)
                else None,
                "ticks_skipped_screen_busy": display_cpu.get("ticks_skipped_screen_busy")
                if isinstance(display_cpu, dict)
                else None,
            }
        ),
        "heat": _compact(
            {
                "start": _heat_summary(heat.get("start")),
                "end": _heat_summary(heat.get("end")),
            }
        ),
    }
    violations = report.get("violations")
    if isinstance(violations, list) and violations:
        row["violations"] = [str(item)[:MAX_REASON_CHARS] for item in violations]
    if result.get("status") != "passed" and isinstance(result.get("error"), str):
        row["error"] = result["error"][:MAX_REASON_CHARS]
    return _compact(row)


def _heat_summary(snapshot: object) -> dict | None:
    if not isinstance(snapshot, dict):
        return None
    return _compact({"status": snapshot.get("status"), "headroom": snapshot.get("headroom")}) or None


def format_row(result: dict) -> str:
    """Одна строка ``VIDEO_BUDGET_ROW {json}`` (компактный JSON без пробелов)."""
    return f"{ROW_PREFIX} {json.dumps(build_row(result), ensure_ascii=False, separators=(',', ':'), sort_keys=True)}"


# ---- Уборка ------------------------------------------------------------------------------------------------------


def video_budget_cleanup(
    serial: str,
    keep: bool,
    package: str,
    run_adb: AdbRunner = run_adb_subprocess,
    run_adb_bytes: AdbBytesRunner = run_big_file_adb_bytes,
    run_tool: ToolRunner = run_big_file_tool,
    has_ffprobe: bool | None = None,
    has_ffmpeg: bool | None = None,
    make_temp_dir: Callable[[], str] = lambda: tempfile.mkdtemp(prefix="fasticamera-video-budget-"),
) -> PostCheck:
    """Печатает строку ``VIDEO_BUDGET_ROW`` и удаляет свои файлы (если не ``--keep-captures``).

    Файл разбирается здесь, только если ``post_check`` не запускался (провальный прогон): частота нужна и в строке
    проваленного прогона. Сбой такого разбора вердикта не меняет: причина попадает в поле ``file.error`` строки.
    """
    use_ffprobe = shutil.which("ffprobe") is not None if has_ffprobe is None else has_ffprobe
    use_ffmpeg = shutil.which("ffmpeg") is not None if has_ffmpeg is None else has_ffmpeg
    delete_files = video_ui_cleanup(serial, keep, package, run_adb)
    delete_scene = smoke_checks_raw_scene.raw_scene_cleanup(serial, keep, run_adb)

    def cleanup(result: dict) -> CheckOutcome:
        report = result.get("report")
        if not isinstance(report, dict):
            return CheckOutcome([])
        if smoke_checks_raw_scene.is_scene_report(report):
            return delete_scene(result)  # сцена: удаляется только своя закрытая сцена, строка RAW_SCENE_ROW
        if "file_analysis" not in result and isinstance(report.get("clip"), dict):
            _analyse_for_row(result, report, serial, package, run_adb, run_adb_bytes, run_tool, use_ffprobe, use_ffmpeg, make_temp_dir)
        deleted = delete_files(result)
        return CheckOutcome(deleted.problems, [*deleted.notes, format_row(result)])

    return cleanup


def _analyse_for_row(
    result: dict,
    report: dict,
    serial: str,
    package: str | None,
    run_adb: AdbRunner,
    run_adb_bytes: AdbBytesRunner,
    run_tool: ToolRunner,
    use_ffprobe: bool,
    use_ffmpeg: bool,
    make_temp_dir: Callable[[], str],
) -> None:
    """Разбор файла ТОЛЬКО для строки таблицы: любые сбои оседают в ``file_analysis.error``."""
    absent = _tools_missing(use_ffprobe, use_ffmpeg)
    if absent is not None:
        result["file_analysis"] = {"problems": [], "notes": [], "error": absent}
        return
    folder = Path(make_temp_dir())
    try:
        result["file_analysis"] = _analyse_clip(serial, report, folder, package, run_adb, run_adb_bytes, run_tool)
    except DriverError as err:
        result["file_analysis"] = {"problems": [], "notes": [], "error": f"ошибка adb: {err}"}
    finally:
        shutil.rmtree(folder, ignore_errors=True)
