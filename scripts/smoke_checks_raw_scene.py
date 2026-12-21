"""Проверки сценария ``video-budget`` в режиме RAW-сцены: отчёт, строка ``RAW_SCENE_ROW``, уборка сцены на телефоне.

Когда тумблер «RAW Scene» включён (``--raw-scene on``), сценарий ``video-budget`` снимает СЦЕНУ, а не видеофайл, и его
отчёт имеет вид ``raw_scene`` (Rust: ``crates/fasticamera-app/src/scenario/camera/raw_scene_report.rs``). Видеофайла нет,
поэтому ``ffprobe``/``ffmpeg``-разбор не нужен: частоту и потери сцены телефон читает из манифеста сам и приносит числами.

Что делает модуль:

* ``check_raw_scene`` — отчёт и строка: шаги пройдены, нарушений сценария нет, сцена ЗАКРЫТА, поля строки на месте и
  нужного типа; в режиме ``enforce`` дополнительно: сцена кончилась по плану (стоп или предел объёма), рекордер не
  потерял кадров, разгон кончился, входы для порта на месте (схема журнала 3, записи без дыр в номерах, снимок
  настроек принят, часть ``versions`` есть; подробные нарушения входов называет сам телефон в ``violations``);
* ``build_row``/``format_row`` — одна строка ``RAW_SCENE_ROW {json}`` (не больше 32 КиБ) для таблицы сравнения прогонов;
  печатается и у проваленного прогона;
* ``raw_scene_cleanup`` — удаляет с телефона ТОЛЬКО свою сцену, имя и каталог которой названы в строке, и только если
  сцена закрыта. Не удаляет: при ``--keep-captures``; если сцена не закрыта (идёт или оборвана: её надо разобрать
  руками); если имени нет или оно небезопасно (``..``, ``/``); если каталог не совпадает с ``…/raw-scenes/<имя>``.
  Угадывать путь нельзя: удаляется ровно то, что назвал телефон, и только после проверки.

Режимы приёмки (``plan.acceptance``): ``measure_only`` печатает числа и не судит исход сцены, ``enforce`` судит.
"""

from __future__ import annotations

import json
import re
from pathlib import PurePosixPath

from smoke_checks import _report_problem
from smoke_driver import AdbRunner, DriverError, run_adb_subprocess
from smoke_dumpsys import CheckOutcome, PostCheck

ROW_PREFIX = "RAW_SCENE_ROW"
REPORT_KIND = "raw_scene"
MAX_ROW_BYTES = 32 * 1024
"""Предел строки результата: больше строку не принимает разбор логов."""
MAX_REASON_CHARS = 300
"""Сколько символов причины кладём в строку (строка должна оставаться читаемой)."""

SCENES_DIRECTORY_NAME = "raw-scenes"
"""Имя каталога сцен в ``externalFilesDir`` приложения (его создаёт служба сцен)."""
SCENE_NAME_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
"""Номер сцены (Rust ``SceneId``): начинается с буквы или цифры, дальше буквы, цифры, ``.``, ``_``, ``-``. Точки
допускают ``a..b``, поэтому ``..`` отвергается отдельно."""
SAFE_PATH_PATTERN = re.compile(r"/[A-Za-z0-9._/-]+")
"""Путь, который можно отдать ``adb shell`` без кавычек: ни пробелов, ни метасимволов оболочки."""

PLANNED_ENDINGS = ("stopped", "size_limit")
"""Исходы сцены «по плану»: остановка или предел объёма. Остальное сцену кончило само (место, фон, потеря кадра)."""

LOSS_FIELDS = (
    "camera_lost_frames",
    "recorder_lost_frames",
    "discarded_on_stream_change",
    "frames_without_full_result",
    "pauses",
    "stream_changes",
)


def is_scene_report(report: object) -> bool:
    """Отчёт принадлежит режиму RAW-сцены."""
    return isinstance(report, dict) and report.get("kind") == REPORT_KIND


def _section(value: object, key: str) -> dict:
    inner = value.get(key) if isinstance(value, dict) else None
    return inner if isinstance(inner, dict) else {}


def _acceptance_of(report: dict) -> str:
    plan = report.get("plan")
    return plan.get("acceptance", "measure_only") if isinstance(plan, dict) else "measure_only"


def _compact(values: dict) -> dict:
    return {key: value for key, value in values.items() if value is not None}


def _names(items: object) -> list[str]:
    """Имена разделов из списка ``{section, why, detail}``."""
    if not isinstance(items, list):
        return []
    return [str(item.get("section")) for item in items if isinstance(item, dict) and item.get("section")]


# ---- Строка ------------------------------------------------------------------------------------------------------


def _heat_summary(snapshot: object) -> dict | None:
    if not isinstance(snapshot, dict):
        return None
    return _compact({"status": snapshot.get("status"), "headroom": snapshot.get("headroom")}) or None


def _sensor_row(sensor: object) -> dict | None:
    if not isinstance(sensor, dict):
        return None
    return _compact(
        {
            "kind": sensor.get("kind"),
            "samples": sensor.get("samples"),
            "lost_samples": sensor.get("lost_samples"),
            "loss_events": sensor.get("loss_events"),
            "rate_hz": sensor.get("rate_hz"),
            "largest_gap_ms": sensor.get("largest_gap_ms"),
        }
    )


# Фазы стадий рекордера и имена их ключей в отчёте сценария. Строка пишет ТОЛЬКО перечисленное: новый ключ отчёта
# без записи здесь молча не дойдёт до строки (поэтому тест строки проверяет каждый).
STAGE_PHASES = ("stage_frame", "write_blob", "wait_for_cell", "switch_stream")
WRITER_PHASES = (
    "frame_call",
    "frame_bytes_to_storage",
    "frame_other_work",
    "sensor_round",
    "audio_item",
    "control_command",
)
RECORDER_SENSOR_FIELDS = (
    "name",
    "kind",
    "state",
    "samples_recorded",
    "samples_lost",
    "loss_events",
    "samples_rejected",
    "subscription_non_finite",
)
RECORDER_COUNTER_FIELDS = (
    "frames_without_full_result",
    "frames_dropped_while_paused",
    "frames_discarded_on_stream_change",
    "stream_changes",
    "staging_cells_reallocated",
    "sensor_samples_rejected",
    "audio_items_rejected",
    "memory_rows_rejected",
)


def _phases(section: object, names: tuple[str, ...]) -> dict | None:
    """Сводки фаз (count, p50/p95/max/total в мс) из раздела отчёта; фаза без замеров в отчёте отсутствует."""
    if not isinstance(section, dict):
        return None
    return _compact({name: section.get(name) for name in names}) or None


def _recorder_sensor_row(sensor: object) -> dict | None:
    if not isinstance(sensor, dict):
        return None
    return _compact({field: sensor.get(field) for field in RECORDER_SENSOR_FIELDS})


def _recorder_row(recorder: object) -> dict | None:
    """Цена рекордера: фазы стадий (запись байтов кадра на накопитель отдельно от прочей работы писателя), счёт
    датчиков, счётчики, длительность остановки и закрытия. ``None`` — итога закрытия у сценария не было."""
    if not isinstance(recorder, dict):
        return None
    stages = _section(recorder, "stages")
    sensors = [row for row in (_recorder_sensor_row(item) for item in recorder.get("sensors") or []) if row]
    counters = _section(recorder, "counters")
    return _compact(
        {
            "main": _phases(stages.get("main"), STAGE_PHASES),
            "secondary": _phases(stages.get("secondary"), STAGE_PHASES),
            "writer": _phases(stages.get("writer"), WRITER_PHASES),
            "sensors": sensors,
            "counters": _compact({field: counters.get(field) for field in RECORDER_COUNTER_FIELDS}) or None,
            "stop_ms": recorder.get("stop_ms"),
            "finish_ms": recorder.get("finish_ms"),
        }
    )


INPUTS_FIELDS = (
    "journal_schema",
    "input_lines",
    "missing_ordinals",
    "versions_present",
    "settings_snapshot",
    "stabilizer_deliveries_on_scene_frames",
    "main_stream_frames",
    "repeated_at_file_start",
    "inputs_by_kind",
    "problems",
)
"""Поля раздела ``inputs`` отчёта, которые идут в строку: что сцена даёт порту (sim-05)."""
EXPECTED_JOURNAL_SCHEMA = 3
"""Схема журнала со входами для порта (Rust ``frame_journal::JOURNAL_SCHEMA_VERSION``)."""


def _inputs_row(report: dict) -> dict | None:
    """Раздел входов сцены: ``None`` — отчёт его не содержит (проверка входов не работала)."""
    inputs = report.get("inputs")
    if not isinstance(inputs, dict):
        return None
    return _compact({field: inputs.get(field) for field in INPUTS_FIELDS})


def build_row(result: dict) -> dict:
    """Поля строки ``RAW_SCENE_ROW`` из результата сценария. Поле без данных в строку не пишется (ПК-проверка
    отличает «не прислали» по отсутствию ключа); ``scene_closed`` и ``scene_name`` остаются всегда, даже ``null``."""
    report = result.get("report") if isinstance(result.get("report"), dict) else {}
    scene = _section(report, "scene")
    findings = _section(report, "findings")
    ending = _section(findings, "ending")
    main = _section(findings, "main")
    secondary = _section(findings, "secondary")
    warm_up = _section(findings, "warm_up")
    memory = _section(findings, "memory")
    losses = _section(findings, "losses")
    recording = _section(report, "recording")
    cost = _section(report, "cost")
    heat = _section(report, "heat")
    reason = scene.get("not_closed_reason")
    sensors = [row for row in (_sensor_row(item) for item in findings.get("sensors") or []) if row]
    reset_owners = [
        str(item.get("owner")) for item in memory.get("reset") or [] if isinstance(item, dict) and item.get("owner")
    ]
    row = {
        "status": result.get("status"),
        "acceptance": _acceptance_of(report),
        "plan": report.get("plan"),
        "scene_name": scene.get("name"),
        "scene_directory": scene.get("directory"),
        "scene_closed": scene.get("closed"),
        "scene_not_closed_reason": str(reason)[:MAX_REASON_CHARS] if reason else None,
        "scene_cleanup": result.get("scene_cleanup"),
        "outcome": ending.get("kind"),
        "outcome_detail": ending.get("detail"),
        "stop": recording.get("stop"),
        "recorded_ms": recording.get("recorded_ms"),
        "frames_main": main.get("frames"),
        "frames_secondary": secondary.get("frames", 0) if findings else None,
        "segments_main": main.get("segments"),
        "warm_up_reached": warm_up.get("reached"),
        "warm_up_planned_ms": warm_up.get("planned_ms"),
        "warm_up_end_frame": warm_up.get("end_frame"),
        "useful_frames": main.get("useful_frames"),
        "useful_ms": main.get("useful_ms"),
        "memory_recorded": memory.get("recorded"),
        "memory_reset_owners": reset_owners if memory else None,
        "white_kept": memory.get("white_kept"),
        "losses": {field: losses.get(field) for field in LOSS_FIELDS} if losses else None,
        "cost": {
            "full_result": cost.get("full_result"),
            "hub_locks": cost.get("hub_locks"),
            "hub_locks_secondary": cost.get("hub_locks_secondary"),
            "reader_pool_exhaustions": findings.get("reader_pool_exhaustions"),
            "recorder": _recorder_row(cost.get("recorder")),
            "orientation_rate_hz": cost.get("orientation_rate_hz"),
            "sensors": sensors,
            "unavailable": _names(cost.get("not_captured")),
        },
        "inputs": _inputs_row(report),
        "inputs_error": report.get("inputs_error"),
        "skipped": _names(report.get("skipped")),
        "thermal": _compact({"start": _heat_summary(heat.get("start")), "end": _heat_summary(heat.get("end"))}) or None,
        "warnings": report.get("warnings") or None,
        "violations": report.get("violations") if isinstance(report.get("violations"), list) else None,
    }
    row["cost"] = _compact(row["cost"])  # поле цены без данных не пишется (списки, даже пустые, остаются)
    return _compact(row) | {"scene_closed": scene.get("closed"), "scene_name": scene.get("name")}


def _fit_row(row: dict) -> dict:
    """Строка не больше ``MAX_ROW_BYTES``: при переполнении сперва уходят подробные списки, и это помечено."""
    if len(_dumps(row).encode("utf-8")) <= MAX_ROW_BYTES:
        return row
    slim = {key: value for key, value in row.items() if key not in ("plan", "cost")}
    slim["row_truncated"] = "убраны plan и cost: строка не помещалась в предел"
    return slim


def _dumps(row: dict) -> str:
    return json.dumps(row, ensure_ascii=False, separators=(",", ":"), sort_keys=True)


def format_row(result: dict) -> str:
    """Одна строка ``RAW_SCENE_ROW {json}`` (компактный JSON без пробелов)."""
    return f"{ROW_PREFIX} {_dumps(_fit_row(build_row(result)))}"


def parse_row(line: str) -> dict:
    """Обратная операция: строка ``RAW_SCENE_ROW {json}`` → словарь. Чужая строка и битый JSON — ``ValueError``."""
    prefix, separator, payload = line.strip().partition(" ")
    if prefix != ROW_PREFIX or not separator:
        raise ValueError(f"строка не начинается с {ROW_PREFIX}: {line[:80]!r}")
    try:
        row = json.loads(payload)
    except json.JSONDecodeError as error:
        raise ValueError(f"{ROW_PREFIX}: не JSON: {error}") from error
    if not isinstance(row, dict):
        raise ValueError(f"{ROW_PREFIX}: ожидался объект, получено {type(row).__name__}")
    return row


# ---- Проверки ----------------------------------------------------------------------------------------------------


def _is_int(value: object) -> bool:
    return isinstance(value, int) and not isinstance(value, bool)


def _is_number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool)


def row_problems(row: dict) -> list[str]:
    """Проверка полей строки: наличие, типы, нарушения, исход ``enforce``."""
    problems: list[str] = []
    closed = row.get("scene_closed")
    if not isinstance(closed, bool):
        return [f"scene_closed={closed!r}: ожидался bool (сцена не названа в отчёте)"]
    if closed is False:
        reason = row.get("scene_not_closed_reason") or "причина не названа"
        problems.append(f"сцена не закрыта (scene_closed=false): {reason}")
        _extend_violations(problems, row)
        return problems
    _expect(problems, row, "scene_name", lambda value: isinstance(value, str) and bool(value), "непустая строка")
    _expect(problems, row, "scene_directory", lambda value: isinstance(value, str) and bool(value), "непустая строка")
    _expect(problems, row, "outcome", lambda value: isinstance(value, str) and bool(value), "строка исхода сцены")
    _expect(problems, row, "frames_main", lambda value: _is_int(value) and value >= 0, "целое >= 0")
    _expect(problems, row, "frames_secondary", lambda value: _is_int(value) and value >= 0, "целое >= 0")
    _expect(problems, row, "warm_up_reached", lambda value: isinstance(value, bool), "bool")
    _expect(problems, row, "recorded_ms", lambda value: _is_int(value) and value >= 0, "целое >= 0")
    _expect(problems, row, "memory_recorded", lambda value: isinstance(value, bool), "bool")
    _expect(problems, row, "white_kept", lambda value: isinstance(value, bool), "bool")
    _expect(problems, row, "memory_reset_owners", lambda value: isinstance(value, list), "список владельцев")
    _expect(problems, row, "skipped", lambda value: isinstance(value, list), "список пропущенного")
    _expect(problems, row, "violations", lambda value: isinstance(value, list), "список нарушений")
    losses = row.get("losses")
    if not isinstance(losses, dict):
        problems.append(f"losses={losses!r}: ожидался объект потерь")
    else:
        for field in LOSS_FIELDS:
            if not (_is_int(losses.get(field)) and losses[field] >= 0):
                problems.append(f"losses.{field}={losses.get(field)!r}: ожидалось целое >= 0")
    cost = row.get("cost")
    if not isinstance(cost, dict):
        problems.append(f"cost={cost!r}: ожидался объект цены")
    else:
        full_result = cost.get("full_result")
        if full_result is not None and not (isinstance(full_result, dict) and _is_int(full_result.get("copies"))):
            problems.append(f"cost.full_result={full_result!r}: ожидался объект со счётом копий")
        if not isinstance(cost.get("sensors"), list):
            problems.append(f"cost.sensors={cost.get('sensors')!r}: ожидался список датчиков")
        if not isinstance(cost.get("unavailable"), list):
            problems.append(f"cost.unavailable={cost.get('unavailable')!r}: недоступное должно быть названо списком")
    problems.extend(_inputs_shape_problems(row))
    _extend_violations(problems, row)
    if row.get("acceptance") == "enforce":
        problems.extend(_enforce_problems(row))
    return problems


def _expect(problems: list[str], row: dict, key: str, accepts, wanted: str) -> None:
    if key not in row:
        problems.append(f"в строке нет поля {key}")
    elif not accepts(row[key]):
        problems.append(f"{key}={row[key]!r}: ожидалось {wanted}")


def _extend_violations(problems: list[str], row: dict) -> None:
    violations = row.get("violations")
    if isinstance(violations, list) and violations:
        problems.append(f"нарушения сценария video-budget (RAW-сцена): {violations!r}")


def _inputs_shape_problems(row: dict) -> list[str]:
    """Раздел входов строки: если он есть, поля нужного вида (без раздела — ничего: ``enforce`` потребует его сам)."""
    inputs = row.get("inputs")
    if inputs is None:
        return []
    if not isinstance(inputs, dict):
        return [f"inputs={inputs!r}: ожидался объект входов сцены"]
    problems: list[str] = []
    for field in ("input_lines", "missing_ordinals", "main_stream_frames", "stabilizer_deliveries_on_scene_frames"):
        if not (_is_int(inputs.get(field)) and inputs[field] >= 0):
            problems.append(f"inputs.{field}={inputs.get(field)!r}: ожидалось целое >= 0")
    if not isinstance(inputs.get("versions_present"), bool):
        problems.append(f"inputs.versions_present={inputs.get('versions_present')!r}: ожидался bool")
    if not isinstance(inputs.get("problems"), list):
        problems.append(f"inputs.problems={inputs.get('problems')!r}: ожидался список нарушений входов")
    return problems


def _inputs_enforce_problems(row: dict) -> list[str]:
    """Приёмка входов: сцена даёт порту схему 3, входы без дыр, снимок настроек и версии."""
    if row.get("inputs_error"):
        return [f"enforce: читатель входов не открыл закрытую сцену: {row['inputs_error']}"]
    inputs = row.get("inputs")
    if not isinstance(inputs, dict):
        return ["enforce: в отчёте нет раздела inputs (проверка входов сцены не работала)"]
    problems: list[str] = []
    if inputs.get("journal_schema") != EXPECTED_JOURNAL_SCHEMA:
        problems.append(f"enforce: схема журнала {inputs.get('journal_schema')!r}, ожидалась {EXPECTED_JOURNAL_SCHEMA}")
    lines = inputs.get("input_lines")
    if not (_is_int(lines) and lines > 0):
        problems.append(f"enforce: во входах сцены нет записей (input_lines={lines!r})")
    if inputs.get("missing_ordinals") != 0:
        problems.append(f"enforce: в номерах журнала дыры: пропущено {inputs.get('missing_ordinals')!r}")
    if inputs.get("versions_present") is not True:
        problems.append("enforce: в сцене нет части versions")
    if inputs.get("settings_snapshot") not in ("matches_journal_state", "nothing_to_compare"):
        problems.append(f"enforce: снимок настроек сцены не принят: {inputs.get('settings_snapshot')!r}")
    return problems


def _enforce_problems(row: dict) -> list[str]:
    """Приёмка ``enforce``: исход по плану, рекордер без потерь, разгон кончился."""
    problems: list[str] = []
    outcome = row.get("outcome")
    if outcome not in PLANNED_ENDINGS:
        problems.append(f"enforce: сцена кончилась не по плану: {outcome!r} ({row.get('outcome_detail')!r})")
    losses = row.get("losses") if isinstance(row.get("losses"), dict) else {}
    lost = losses.get("recorder_lost_frames")
    if _is_int(lost) and lost > 0:
        problems.append(f"enforce: рекордер потерял кадров посреди потока: {lost}")
    if row.get("warm_up_reached") is not True:
        problems.append("enforce: разгон не кончился до конца сцены, полезной части нет")
    problems.extend(_inputs_enforce_problems(row))
    return problems


def check_raw_scene(result: dict) -> list[str]:
    """Отчёт ``video-budget`` в режиме сцены: вид, шаги, поля строки, нарушения, исход ``enforce``."""
    problems, report = _report_problem(result)
    if problems:
        return problems
    if not is_scene_report(report):
        return [f"неизвестный kind={report.get('kind')!r}, ожидалось {REPORT_KIND!r}"]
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
    problems.extend(row_problems(build_row(result)))
    return problems


def raw_scene_notes(result: dict) -> list[str]:
    """Короткая сводка сцены (подробности — в строке ``RAW_SCENE_ROW``)."""
    report = result.get("report")
    if not is_scene_report(report):
        return []
    row = build_row(result)
    losses = row.get("losses") if isinstance(row.get("losses"), dict) else {}
    return [
        f"video-budget (RAW-сцена): {row.get('scene_name')} закрыта={row.get('scene_closed')}, исход {row.get('outcome')}, "
        f"кадров {row.get('frames_main')}+{row.get('frames_secondary')}, полезно {row.get('useful_ms')} мс, "
        f"потери рекордера {losses.get('recorder_lost_frames')}"
    ]


# ---- Уборка ------------------------------------------------------------------------------------------------------


class SceneDeletion:
    """Решение об уборке: что удалить (``path``) либо почему не удалять (``why_not``); ``alarming`` — отказ из-за
    небезопасных данных строки (это нарушение, а не штатный пропуск)."""

    def __init__(self, path: str | None, why_not: str | None, alarming: bool = False) -> None:
        self.path = path
        self.why_not = why_not
        self.alarming = alarming


def decide_deletion(report: dict, keep: bool) -> SceneDeletion:
    """Чистое решение: можно ли удалять сцену, названную в отчёте, и по какому пути.

    Удаляется только закрытая сцена с безопасным именем и каталогом ``…/raw-scenes/<имя>``; всё остальное — отказ с
    причиной. Путь НЕ достраивается по догадке: берётся из отчёта и сверяется с именем.
    """
    scene = _section(report, "scene")
    name = scene.get("name")
    directory = scene.get("directory")
    if keep:
        return SceneDeletion(None, f"оставлена (--keep-captures): {directory or name or 'сцена не названа'}")
    if scene.get("closed") is not True:
        return SceneDeletion(None, "не удалена: сцена не закрыта (идёт или оборвана), разберите её руками")
    if not isinstance(name, str) or not name:
        return SceneDeletion(None, "не удалена: в отчёте нет имени сцены")
    if (
        SCENE_NAME_PATTERN.fullmatch(name) is None
        or ".." in name
        or "/" in name
    ):
        return SceneDeletion(None, f"не удалена: небезопасное имя сцены {name!r}", alarming=True)
    if not isinstance(directory, str) or SAFE_PATH_PATTERN.fullmatch(directory) is None or ".." in directory:
        return SceneDeletion(None, f"не удалена: небезопасный каталог сцены {directory!r}", alarming=True)
    path = PurePosixPath(directory)
    if path.name != name or path.parent.name != SCENES_DIRECTORY_NAME or not path.is_absolute():
        return SceneDeletion(
            None,
            f"не удалена: каталог {directory!r} не совпадает с …/{SCENES_DIRECTORY_NAME}/{name}",
            alarming=True,
        )
    return SceneDeletion(directory, None)


def raw_scene_cleanup(serial: str, keep: bool, run_adb: AdbRunner = run_adb_subprocess) -> PostCheck:
    """Удаляет СВОЮ сцену с телефона (``adb shell rm -rf <каталог из строки>``) и печатает строку ``RAW_SCENE_ROW``."""

    def cleanup(result: dict) -> CheckOutcome:
        report = result.get("report")
        if not is_scene_report(report):
            return CheckOutcome([])
        decision = decide_deletion(report, keep)
        problems: list[str] = []
        notes: list[str] = []
        if decision.path is None:
            result["scene_cleanup"] = decision.why_not
            notes.append(f"raw-scene: сцена {decision.why_not}")
            if decision.alarming:
                problems.append(f"raw-scene: {decision.why_not}")
        else:
            try:
                answer = run_adb(["adb", "-s", serial, "shell", "rm", "-rf", decision.path])
            except DriverError as error:
                result["scene_cleanup"] = f"не удалена: ошибка adb: {error}"
                problems.append(f"raw-scene: сцена {decision.path} не удалена: ошибка adb: {error}")
            else:
                if answer.returncode == 0:
                    result["scene_cleanup"] = "deleted"
                    notes.append(f"raw-scene: сцена удалена с телефона: {decision.path}")
                else:
                    detail = (answer.stderr or answer.stdout).strip()[:120]
                    result["scene_cleanup"] = f"не удалена: rm вернул {answer.returncode}"
                    problems.append(
                        f"raw-scene: rm -rf {decision.path} не удался (rc={answer.returncode}): {detail}"
                    )
        notes.append(format_row(result))
        return CheckOutcome(problems, notes)

    return cleanup
