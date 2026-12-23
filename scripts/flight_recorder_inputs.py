"""Команда ``inputs``: записи-входы журнала по возрастанию сквозного номера ``n`` (sim-05, E133–E136).

    flight_recorder.py inputs <журнал> [--scene КАТАЛОГ_СЦЕНЫ] [--kind ВИД] [--limit N] [--json]

Вход — то, что пришло в приложение снаружи (человек, железо, окружение, время доставки датчиков); перечень видов лежит в
``flight_recorder_input_kinds.json``. Порядок файла журнала — по времени постановки в очередь разных полос, а порядок входов
восстанавливается по ``n`` (E134). Каждая строка отчёта называет:
  * ``n``, время журнала, вид (``k`` или ``k/подвид``);
  * кадр: у ``camera_frame``, ``sensor_delivery`` и ``screen_color`` — их собственный; у действий — поле ``after`` (кадр, который владелец последним
    обработал в момент приёма, E135); у входов без кадра (настройки, вид) — последний ``camera_frame`` с меньшим ``n``
    («после camera_frame seq X»), и пометка, что кадр взят по ``n``;
  * причину: ``journal_file_start`` — состояние в силе, повторённое в начале файла журнала (E136); без причины — обычная команда;
  * короткое содержимое записи;
  * с ``--scene`` — номер кадра в сцене (поле ``index`` строки ``main-*.frames.jsonl``) и часть сцены: разгон или полезная.

Журнал схем 1–2 входов не содержит: команда отвечает «входов в журнале нет (схема N)» и кончает кодом 1 (как команды слоёв,
когда нечего показать).
"""

from __future__ import annotations

import json
from bisect import bisect_left
from collections import Counter
from pathlib import Path

from flight_recorder_input_kinds import InputKindName, input_kind_of, input_kinds
from flight_recorder_inputs_scene import SceneFrameIndex, read_scene_frame_index
from flight_recorder_log import Journal, int_field
from flight_recorder_pace import FRAME_FIELD_OF_KIND

# Источник кадра входа (поле ``frame.source``): откуда инструмент знает, к какому кадру вход относится.
SOURCE_OWN = "own"  # сама запись — кадр (``camera_frame``, ``sensor_delivery``)
SOURCE_AFTER = "after"  # поле ``after`` у записи: назвал владелец
SOURCE_BY_ORDINAL = "by_n"  # поля нет: последний ``camera_frame`` с меньшим ``n``
SOURCE_BEFORE_FIRST_FRAME = "before_first_frame"  # по ``n`` кадров ещё не было
KINDS_WITH_OWN_FRAME = frozenset({"camera_frame", "sensor_delivery", "screen_color"})
# У «времени железа» свой кадр назван полем записи (:data:`FRAME_FIELD_OF_KIND`): с него вход и действует.

# Поля строки, которые в «коротком содержимом» не повторяются: они уже в отдельных колонках отчёта.
SERVICE_FIELDS = frozenset({"k", "t", "n", "after", "cause", "action", "event"})
CONTENT_VALUE_LIMIT = 60
CONTENT_TOTAL_LIMIT = 140
DEFAULT_LIMIT = 40
NO_INPUTS_MESSAGE = "входов в журнале нет (схема {schema})"


class InputsUsageError(ValueError):
    """Неверный ``--kind`` или ``--limit``; ``flight_recorder`` превращает её в код выхода 64."""


def kind_matches(name: InputKindName, wanted: str) -> bool:
    """Подходит ли вид под ``--kind``: полное имя (``action/torch``), ``k`` целиком (``action``) или подвид (``torch``)."""
    return wanted in (name.text, name.kind, name.subkind, name.reason)


def validate_kind_filter(wanted: str | None) -> None:
    """Неизвестный ``--kind`` — ошибка вызова с перечнем известных видов, а не молчаливо пустой ответ."""
    if wanted is None or any(kind_matches(name, wanted) for name in input_kinds()):
        return
    known = ", ".join(sorted(name.text for name in input_kinds()))
    raise InputsUsageError(f"неизвестный вид входа {wanted!r}; известные: {known}")


def build_inputs_report(journal: Journal, scene_directory: Path | None, wanted_kind: str | None, limit: int) -> dict:
    """Отчёт о входах журнала. ``limit = 0`` — все. Схема 1–2 — отчёт с ``available = False`` и пояснением."""
    if limit < 0:
        raise InputsUsageError("--limit не может быть отрицательным")
    validate_kind_filter(wanted_kind)
    report: dict = {
        "file": str(journal.path),
        "schema": journal.schema,
        "available": journal.has_ordinals_and_inputs,
        "problems": [],
        "warnings": list(journal.warnings),
        "scene": None,
        "total_inputs": 0,
        "by_kind": {},
        "matched": 0,
        "shown": 0,
        "inputs": [],
    }
    if not journal.has_ordinals_and_inputs:
        report["problems"].append(NO_INPUTS_MESSAGE.format(schema=journal.schema))
        return report
    scene = None if scene_directory is None else read_scene_frame_index(journal, scene_directory)
    if scene is not None:
        report["scene"] = {"directory": str(scene_directory), "frames": scene.frame_count, "warm_up": scene.warm_up.to_json()}
    entries, without_ordinal = _input_entries(journal)
    if without_ordinal:
        report["warnings"].append(f"входов без номера n: {without_ordinal}, пропущены (в журнале схемы 3 номер обязан быть)")
    camera_frames = _camera_frames_by_ordinal(journal)
    report["total_inputs"] = len(entries)
    report["by_kind"] = dict(sorted(Counter(name.text for _, name, _ in entries).items()))
    matched = [entry for entry in entries if wanted_kind is None or kind_matches(entry[1], wanted_kind)]
    shown = matched if limit == 0 else matched[:limit]
    report["matched"] = len(matched)
    report["shown"] = len(shown)
    report["inputs"] = [_describe_input(journal, ordinal, name, record, camera_frames, scene) for ordinal, name, record in shown]
    return report


def _input_entries(journal: Journal) -> tuple[list[tuple[int, InputKindName, dict]], int]:
    """Входы журнала ``(n, вид, запись)`` по возрастанию ``n`` и число входов без ``n``."""
    entries: list[tuple[int, InputKindName, dict]] = []
    without_ordinal = 0
    for record in journal.records:
        name = input_kind_of(record)
        if name is None:
            continue
        ordinal = int_field(record, "n")
        if ordinal is None:
            without_ordinal += 1
        else:
            entries.append((ordinal, name, record))
    entries.sort(key=lambda entry: entry[0])
    return entries, without_ordinal


def _camera_frames_by_ordinal(journal: Journal) -> list[tuple[int, dict]]:
    """Записи ``camera_frame`` с ``n`` по возрастанию ``n``: по ним входу без кадра ищется «последний кадр до него»."""
    frames = [(ordinal, record) for record in journal.records if record.get("k") == "camera_frame" and (ordinal := int_field(record, "n")) is not None]
    frames.sort(key=lambda item: item[0])
    return frames


def _describe_input(
    journal: Journal, ordinal: int, name: InputKindName, record: dict, camera_frames: list[tuple[int, dict]], scene: SceneFrameIndex | None
) -> dict:
    frame = _frame_of_input(ordinal, name, record, camera_frames, scene)
    return {
        "n": ordinal,
        "t": record["t"],
        "journal_seconds": journal.journal_seconds(record["t"]),
        "kind": name.text,
        "frame": frame,
        "cause": record.get("cause") if isinstance(record.get("cause"), str) else None,
        "content": _short_content(record),
        "scene": _scene_place(frame, scene),
    }


def _scene_place(frame: dict, scene: SceneFrameIndex | None) -> dict | None:
    """Место входа в сцене: по номеру кадра камеры, а без него — по метке сенсора (между кадрами, до или после сцены)."""
    if scene is None:
        return None
    if frame["seq"] is not None:
        return scene.locate(frame["seq"])
    if frame["sensor_ns"] is not None:
        return scene.locate_by_time(frame["sensor_ns"])
    return None


def _frame_of_input(ordinal: int, name: InputKindName, record: dict, camera_frames: list[tuple[int, dict]], scene: SceneFrameIndex | None) -> dict:
    """Кадр входа: ``{seq, sensor_ns, frame_number, source}``. Что неизвестно — ``None``; источник говорит, откуда ответ."""
    own_field = FRAME_FIELD_OF_KIND.get(name.kind)
    if own_field is not None and isinstance(own := record.get(own_field), dict):
        return _frame(SOURCE_OWN, int_field(own, "seq"), int_field(own, "sensor_ns"), None, scene)
    # Событие, входящее в перечень по причине (потеря из очереди), само называет потерянный кадр.
    if name.kind in KINDS_WITH_OWN_FRAME or (name.reason is not None and int_field(record, "sensor_ns") is not None):
        return _frame(SOURCE_OWN, int_field(record, "seq"), int_field(record, "sensor_ns"), None, scene)
    anchor = record.get("after")
    if isinstance(anchor, dict) and int_field(anchor, "sensor_ns") is not None:
        return _frame(SOURCE_AFTER, int_field(anchor, "seq"), int_field(anchor, "sensor_ns"), int_field(anchor, "frame_number"), scene)
    position = bisect_left(camera_frames, ordinal, key=lambda item: item[0])  # кадры с n меньше n входа лежат левее
    if position == 0:
        return _frame(SOURCE_BEFORE_FIRST_FRAME, None, None, None, scene)
    previous = camera_frames[position - 1][1]
    return _frame(SOURCE_BY_ORDINAL, int_field(previous, "seq"), int_field(previous, "sensor_ns"), None, scene)


def _frame(source: str, seq: int | None, sensor_ns: int | None, frame_number: int | None, scene: SceneFrameIndex | None) -> dict:
    """Кадр входа; нет ``seq``, но есть время сенсора и сцена — номер кадра берётся из индекса сцены по времени сенсора."""
    if seq is None and sensor_ns is not None and scene is not None:
        seq = scene.sequence_of_sensor_ns(sensor_ns)
    return {"seq": seq, "sensor_ns": sensor_ns, "frame_number": frame_number, "source": source}


def _short_content(record: dict) -> str:
    """Поля записи, кроме служебных, одной короткой строкой ``ключ=значение``; длинные значения обрезаны."""
    parts = []
    for key, value in record.items():
        if key in SERVICE_FIELDS:
            continue
        shown = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, separators=(",", ":"))
        if len(shown) > CONTENT_VALUE_LIMIT:
            shown = shown[: CONTENT_VALUE_LIMIT - 1] + "…"
        parts.append(f"{key}={shown}")
    text = " ".join(parts)
    return text if len(text) <= CONTENT_TOTAL_LIMIT else text[: CONTENT_TOTAL_LIMIT - 1] + "…"


# ---- текст ----


def render_inputs_text(report: dict) -> str:
    """Текст отчёта: заголовок со счётом, затем по строке на вход."""
    if not report["available"]:
        return NO_INPUTS_MESSAGE.format(schema=report["schema"])
    lines = [f"Входов в журнале: {report['total_inputs']} ({_counts_text(report['by_kind'])}); показано {report['shown']} из {report['matched']}"]
    scene = report["scene"]
    if scene is not None:
        lines.append(_scene_line(scene))
    lines.extend(_input_line(entry, scene is not None) for entry in report["inputs"])
    if report["shown"] < report["matched"]:
        lines.append(f"... показано {report['shown']} из {report['matched']} (--limit 0 — все, --kind — один вид)")
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in report["warnings"])
    return "\n".join(lines)


def _counts_text(counts: dict[str, int]) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def _scene_line(scene: dict) -> str:
    warm_up = scene["warm_up"]
    if warm_up["end_sequence"] is not None:
        boundary = f"полезная часть с кадра seq={warm_up['end_sequence']}"
    elif warm_up["never_ended"]:
        boundary = "разгон не кончился (в сцене один разгон)"
    else:
        boundary = "граница разгона неизвестна"
    return f"Сцена {scene['directory']}: кадров {scene['frames']}; {boundary} (источник: {warm_up['source']})"


def _input_line(entry: dict, with_scene: bool) -> str:
    seconds = entry["journal_seconds"]
    parts = [f"n={entry['n']}", "j ?" if seconds is None else f"j{seconds:+.3f}s", entry["kind"], _frame_text(entry["frame"])]
    if with_scene:
        parts.append(_scene_text(entry["scene"]))
    if entry["cause"] is not None:
        parts.append(f"причина: {entry['cause']}")
    if entry["content"]:
        parts.append(entry["content"])
    return " | ".join(parts)


def _frame_text(frame: dict) -> str:
    seq, source = frame["seq"], frame["source"]
    if source == SOURCE_OWN:
        return f"кадр seq={'?' if seq is None else seq}"
    if source == SOURCE_AFTER:
        return f"после кадра seq={'?' if seq is None else seq} sensor_ns={frame['sensor_ns']}"
    if source == SOURCE_BY_ORDINAL:
        return f"после camera_frame seq={'?' if seq is None else seq} (по n)"
    return "до первого кадра (по n)"


def _scene_text(scene: dict | None) -> str:
    if scene is None:
        return "сцена: кадр неизвестен"
    if scene.get("between"):
        previous_index, next_index = scene["between"]
        return f"сцена: кадра нет, по метке между №{previous_index} и №{next_index} — действует с №{next_index}"
    if scene["scene_index"] is None:
        return f"сцена: кадра нет ({scene['part']})"
    return f"сцена: кадр №{scene['scene_index']} ({scene['part']})"
