"""Команда ``scene-reconcile``: кадры сцены против записей ``camera_frame`` журнала один к одному.

    flight_recorder.py scene-reconcile <журнал> --scene <каталог сцены> [--json]

С чем сверяется что:
  * сцена — номера кадров камеры (поле ``sequence`` строк ``main-*.frames.jsonl``, раздел «индекс кадров» ``FORMAT.md``
    сцены); печать строки (первое поле ``text_crc32c``) инструмент не проверяет, это дело читателя сцены;
  * журнал — записи ``camera_frame`` с ``seq`` от ``first_sequence`` (событие ``scene_started``) до последнего кадра сцены.
    Предыстория (кадры до ``scene_started``) не считается — отбор по номеру, а не по времени записи: кадры между началом
    журнала и первым кадром сцены по времени уже не предыстория, но в сцену не входят.

Верхняя граница — последний кадр сцены или, если дальше есть кадр, названный ``scene_frame_not_recorded`` (его записал
журнал, а рекордер нет), или выброшенный сменой потока (``scene_frames_discarded``), — тот кадр: так потеря видна как
объяснённое расхождение, а не теряется за границей. Сверка идёт по основной камере (``main-*.frames.jsonl``): события
второй камеры (``stream = secondary``, у неё свои номера) основные кадры не объясняют.

Расхождения (любое — код выхода 1; объяснённые отмечены причиной, необъяснённые — нет):
  * кадр есть в сцене, записи ``camera_frame`` нет;
  * запись ``camera_frame`` есть, кадра в сцене нет: причина — ``scene_frame_not_recorded`` на этом кадре (рекордер не записал)
    или ``frame_lost`` с ``reason = camera_lost`` и этим ``seq`` (потеря камеры, номер кадра известен); потери видеопути и
    ``frame_discarded`` рекордер не объясняют (другой потребитель того же кадра, sim-04d);
  * один номер кадра повторяется в сцене или в журнале;
  * кадр назван выброшенным сменой потока, но лежит в сцене (журнал и сцена противоречат друг другу).

Кадры, выброшенные сменой потока (``scene_frames_discarded`` с причиной ``stream_changed``): запись ``camera_frame`` есть,
кадра в сцене нет, и это ОБЪЯСНЁННОЕ расхождение — нормальная смена объектива, сцена на ней продолжается. Оно не даёт код 1
(если других расхождений нет) и печатается справкой, а в ``--json`` лежит в ``discarded_on_stream_change``. Настоящая потеря
рекордера (``scene_frame_not_recorded``) по-прежнему даёт код 1.

Смена потока (``scene_stream_changed``, переворот или объектив посреди сцены): справочный блок «смены камеры» в тексте и ключи
``stream_changes`` / ``stream_ends`` / ``stream_change_notes`` в ``--json``. Это ОБЪЯСНЁННЫЙ пропуск (код 0, если других расхождений нет);
противоречия журнала, кадров сцены и сегментов ``series.json`` дают проблему (код 1): модуль ``flight_recorder_scene_switch_reconcile``.
Номера, не дождавшиеся ответа камеры на стыке, ни в сцене, ни в журнале записей не имеют, поэтому расхождением не считаются.

Кадры, потерянные самой камерой, — не расхождение: их нет ни в сцене, ни в журнале (камера сообщает о них событием
``frame_lost`` с числом ``lost_frames`` и без ``seq``, потому что у потерянных кадров номера нет). Их число печатается справкой.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from pathlib import Path

from flight_recorder_log import Journal, int_field, str_field
from flight_recorder_scene_switch_reconcile import MANIFEST_NAME, reconcile_stream_changes, render_stream_change_block
from flight_recorder_scene import (
    EVENT_FRAMES_DISCARDED,
    EVENT_FRAME_NOT_RECORDED,
    EVENT_STARTED,
    first_scene_event,
    scene_ended_on_discarded,
    scene_events,
    stream_of,
)

MAIN_FRAMES_PATTERN = "main-*.frames.jsonl"
SCENE_MANIFEST_NAME = MANIFEST_NAME
# Слово причины журнала для кадров, выброшенных сменой потока (то же слово несёт сегмент сцены).
STREAM_CHANGED_REASON = "stream_changed"
MAIN_STREAM = "main"
# Причина ``frame_lost``, при которой кадра не было у самой камеры: только она объясняет кадр, которого нет в сцене.
CAMERA_LOST_REASON = "camera_lost"
# Сколько номеров кадров печатать в тексте на одно расхождение; в ``--json`` — все.
TEXT_NUMBERS_LIMIT = 20


class SceneReconcileError(Exception):
    """Сверка невозможна: журнал не сцены или каталог сцены без индекса кадров (код выхода 2)."""


@dataclass(frozen=True)
class SceneFrames:
    """Номера кадров, прочитанные из индексов кадров сцены."""

    sequences: list[int]  # в порядке файлов; повторы сохранены
    problems: list[str]  # нечитаемые строки и т. п.: сверка по ним невозможна


def read_scene_frames(scene_directory: Path) -> SceneFrames:
    """Читает ``main-*.frames.jsonl`` сцены (все сегменты по порядку имён). Печать строки не проверяется."""
    index_files = sorted(scene_directory.glob(MAIN_FRAMES_PATTERN))
    if not index_files:
        raise SceneReconcileError(f"в {scene_directory} нет индекса кадров ({MAIN_FRAMES_PATTERN}): это каталог сцены?")
    sequences: list[int] = []
    problems: list[str] = []
    for index_file in index_files:
        try:
            text = index_file.read_text(encoding="utf-8")
        except OSError as error:
            raise SceneReconcileError(f"{index_file} не читается: {error}") from error
        for number, line in enumerate(text.split("\n"), start=1):
            if not line.strip():
                continue
            sequence = _sequence_of_line(line)
            if sequence is None:
                problems.append(f"{index_file.name}, строка {number}: нет читаемого номера кадра (sequence)")
            else:
                sequences.append(sequence)
    return SceneFrames(sequences, problems)


def _sequence_of_line(line: str) -> int | None:
    """Номер кадра строки индекса; ``None``, если строка не объект JSON или поля нет. Поле ``text_crc32c`` не читается."""
    try:
        row = json.loads(line)
    except json.JSONDecodeError:
        return None
    return int_field(row, "sequence") if isinstance(row, dict) else None


def read_scene_manifest(scene_directory: Path) -> dict | None:
    """``series.json`` сцены как объект; нет файла или он нечитаем — ``None`` (проверки по манифесту пропускаются, а не падают)."""
    try:
        manifest = json.loads((scene_directory / SCENE_MANIFEST_NAME).read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return None
    return manifest if isinstance(manifest, dict) else None


def scene_id_of_manifest(scene_directory: Path) -> str | None:
    """Номер сцены из ``series.json``; нет файла или поле нечитаемо — ``None`` (проверка пропускается, а не падает)."""
    manifest = read_scene_manifest(scene_directory)
    return None if manifest is None else str_field(manifest, "scene_id")


def reconcile_scene(journal: Journal, scene_directory: Path) -> dict:
    """Сверка журнала сцены с кадрами сцены. Результат — словарь (из него делаются и текст, и ``--json``)."""
    if not journal.is_scene:
        raise SceneReconcileError(f"{journal.path} — журнал не сцены (header.mode = {journal.header.get('mode')!r}): сверять нечего")
    scene = read_scene_frames(scene_directory)
    problems = list(scene.problems)
    started = first_scene_event(journal, EVENT_STARTED)
    first_sequence = None if started is None else int_field(started, "first_sequence")
    scene_sequences = sorted(set(scene.sequences))
    if first_sequence is None:
        problems.append(f"в журнале нет события {EVENT_STARTED} с first_sequence: граница начала сцены неизвестна, взят первый кадр сцены")
        first_sequence = scene_sequences[0] if scene_sequences else 0
    unrecorded = _unrecorded_frames(journal)
    discarded = _discarded_frames(journal)
    last_sequence = max([*scene_sequences, *unrecorded, *discarded], default=first_sequence - 1)
    problems.extend(_scene_id_problems(journal, scene_directory))
    problems.extend(_discarded_but_recorded_problems(discarded, set(scene_sequences)))
    stream_changes = reconcile_stream_changes(journal, read_scene_manifest(scene_directory), set(scene_sequences))
    problems.extend(stream_changes.problems)

    journal_sequences = [
        seq
        for record in journal.records
        if record.get("k") == "camera_frame" and (seq := int_field(record, "seq")) is not None and first_sequence <= seq <= last_sequence
    ]
    camera_lost = _camera_lost_frames(journal)
    scene_set, journal_set = set(scene_sequences), set(journal_sequences)
    missing_in_journal = [
        {"seq": seq, "reason": _journal_gap_reason(journal)} for seq in sorted(scene_set - journal_set)
    ]
    absent_from_scene = sorted(journal_set - scene_set)
    # Кадры нормальной смены потока объяснены сполна и расхождением не считаются; остальное — как раньше.
    discarded_on_stream_change = [
        {"seq": seq, "reason": discarded[seq]}
        for seq in absent_from_scene
        if discarded.get(seq) == STREAM_CHANGED_REASON and seq not in unrecorded
    ]
    missing_in_scene = [
        {"seq": seq, "reason": _scene_gap_reason(seq, unrecorded, discarded, camera_lost)}
        for seq in absent_from_scene
        if seq not in {row["seq"] for row in discarded_on_stream_change}
    ]
    duplicates = {
        "scene": _repeated(scene.sequences),
        "journal": _repeated(journal_sequences),
    }
    ok = not problems and not missing_in_journal and not missing_in_scene and not duplicates["scene"] and not duplicates["journal"]
    return {
        "ok": ok,
        "journal": str(journal.path),
        "scene": str(scene_directory),
        "scene_id": journal.scene_id,
        "first_sequence": first_sequence,
        "last_sequence": last_sequence,
        "scene_frames": len(scene.sequences),
        "journal_frames": len(journal_sequences),
        "missing_in_journal": missing_in_journal,
        "missing_in_scene": missing_in_scene,
        "discarded_on_stream_change": discarded_on_stream_change,
        "scene_ended_on_discarded": any(scene_ended_on_discarded(journal, record) for record in scene_events(journal, EVENT_FRAMES_DISCARDED)),
        "duplicates": duplicates,
        "camera_lost_frames": _camera_lost_frame_count(journal),
        "stream_changes": stream_changes.changes,
        "stream_ends": stream_changes.ends,
        "stream_change_notes": stream_changes.notes,
        "problems": problems,
        "warnings": list(journal.warnings),
    }


def _unrecorded_frames(journal: Journal) -> dict[int, str]:
    """Кадры основной камеры, которые рекордер не записал (``scene_frame_not_recorded``): номер → причина."""
    frames: dict[int, str] = {}
    for record in scene_events(journal, EVENT_FRAME_NOT_RECORDED):
        seq = int_field(record, "seq")
        if seq is not None and stream_of(record) == MAIN_STREAM:
            frames[seq] = str_field(record, "reason") or "?"
    return frames


def _discarded_frames(journal: Journal) -> dict[int, str]:
    """Кадры основной камеры, выброшенные сменой потока (``scene_frames_discarded``): номер → причина.

    Событие называет отрезок номеров ``first_seq``..``last_seq``: меток времени у выброшенных кадров рекордер не видит, поэтому
    оно одно на весь отрезок. Номера идут подряд, так что отрезок раскрывается в номера кадров."""
    frames: dict[int, str] = {}
    for record in scene_events(journal, EVENT_FRAMES_DISCARDED):
        first, last = int_field(record, "first_seq"), int_field(record, "last_seq")
        if first is None or last is None or stream_of(record) != MAIN_STREAM:
            continue
        reason = str_field(record, "reason") or "?"
        frames.update({seq: reason for seq in range(first, last + 1)})
    return frames


def _discarded_but_recorded_problems(discarded: dict[int, str], scene_sequences: set[int]) -> list[str]:
    """Журнал назвал кадр выброшенным, а он лежит в сцене: одно из двух неправда."""
    contradicting = sorted(seq for seq in discarded if seq in scene_sequences)
    if not contradicting:
        return []
    shown = ", ".join(str(seq) for seq in contradicting[:TEXT_NUMBERS_LIMIT])
    return [f"кадры названы выброшенными при смене потока ({EVENT_FRAMES_DISCARDED}), но лежат в сцене: {shown}"]


def _camera_lost_frame_count(journal: Journal) -> int:
    """Сколько кадров камера потеряла по ``frame_lost`` (``lost_frames``, без поля — один кадр). Справка: этих кадров нет нигде."""
    return sum(
        int_field(record, "lost_frames") or 1
        for record in journal.records
        if record.get("k") == "event" and record.get("event") == "frame_lost" and record.get("reason") == "camera_lost"
    )


def _camera_lost_frames(journal: Journal) -> set[int]:
    """Номера кадров, которые ПОТЕРЯЛА КАМЕРА и чей ``seq`` журнал знает (``frame_lost`` с ``reason = camera_lost`` и ``seq``).

    Объясняют отсутствие кадра в сцене только потери камеры: кадра не было ни у кого. Потери видеопути (``render_not_live``,
    ``encoder_busy``, ``queue_overflow``…) и выбросы видеопути (``frame_discarded``) рекордер сцены не касаются: рекордер и рендер —
    разные потребители одного кадра, и кадр, который рендер потерял или выбросил, рекордер записать обязан (sim-04d). Настоящая
    потеря камеры обычно ``seq`` не несёт (у потерянного кадра номера нет), так что это множество чаще пусто."""
    return {
        seq
        for record in journal.records
        if record.get("k") == "event"
        and record.get("event") == "frame_lost"
        and record.get("reason") == CAMERA_LOST_REASON
        and (seq := int_field(record, "seq")) is not None
    }


def _scene_gap_reason(seq: int, unrecorded: dict[int, str], discarded: dict[int, str], camera_lost: set[int]) -> str | None:
    """Почему кадр есть в журнале, а в сцене его нет; ``None`` — причины в журнале нет (необъяснённое расхождение)."""
    if seq in unrecorded:
        return f"рекордер не записал кадр: {unrecorded[seq]} (scene_frame_not_recorded)"
    if seq in discarded:
        # Сюда попадают только причины кроме нормальной смены потока: сама смена расхождением не считается.
        return f"рекордер выбросил кадр: {discarded[seq]} ({EVENT_FRAMES_DISCARDED})"
    if seq in camera_lost:
        return "журнал записал потерю этого кадра камерой (frame_lost, reason=camera_lost, с seq)"
    return None


def _journal_gap_reason(journal: Journal) -> str | None:
    """Почему кадр есть в сцене, а записи журнала нет: единственная причина, которую журнал сам называет, — потеря записей."""
    lost = sum(int_field(record, "count") or 0 for record in journal.records if record.get("k") == "event" and record.get("event") == "journal_records_lost")
    return f"журнал сообщил о потере записей: {lost} (journal_records_lost)" if lost else None


def _scene_id_problems(journal: Journal, scene_directory: Path) -> list[str]:
    """Журнал и сцена обязаны называться одним номером (заголовок журнала и ``series.json`` сцены)."""
    manifest_id = scene_id_of_manifest(scene_directory)
    if manifest_id is not None and journal.scene_id is not None and manifest_id != journal.scene_id:
        return [f"номер сцены не совпал: в журнале {journal.scene_id!r}, в {SCENE_MANIFEST_NAME} {manifest_id!r}: журнал от другой сцены"]
    return []


def _repeated(sequences: list[int]) -> list[int]:
    seen: set[int] = set()
    repeated: set[int] = set()
    for seq in sequences:
        (repeated if seq in seen else seen).add(seq)
    return sorted(repeated)


def _numbers_text(rows: list[dict]) -> str:
    shown = ", ".join(str(row["seq"]) for row in rows[:TEXT_NUMBERS_LIMIT])
    return shown + (f" … (ещё {len(rows) - TEXT_NUMBERS_LIMIT}; все — в --json)" if len(rows) > TEXT_NUMBERS_LIMIT else "")


def render_scene_reconcile_text(result: dict) -> str:
    """Текст команды: итог одной строкой, затем расхождения по группам и проблемы."""
    lines = [
        f"Сцена {result['scene_id'] or '?'}: кадров в сцене {result['scene_frames']}, записей camera_frame в журнале "
        f"{result['journal_frames']} (seq {result['first_sequence']}..{result['last_sequence']}; предыстория до scene_started не считается)"
    ]
    if result["ok"]:
        lines.append("Сошлось один к одному.")
    missing_in_journal, missing_in_scene = result["missing_in_journal"], result["missing_in_scene"]
    if missing_in_journal:
        reasons = sorted({row["reason"] for row in missing_in_journal if row["reason"]})
        lines.append(f"РАСХОЖДЕНИЕ: кадры сцены без записи в журнале ({len(missing_in_journal)}): {_numbers_text(missing_in_journal)}")
        lines.extend(f"  причина: {reason}" for reason in reasons)
    if missing_in_scene:
        lines.append(f"РАСХОЖДЕНИЕ: записи журнала без кадра в сцене ({len(missing_in_scene)}):")
        for row in missing_in_scene[:TEXT_NUMBERS_LIMIT]:
            lines.append(f"  seq={row['seq']}: {row['reason'] or 'причины в журнале нет (необъяснённое расхождение)'}")
        if len(missing_in_scene) > TEXT_NUMBERS_LIMIT:
            lines.append(f"  … ещё {len(missing_in_scene) - TEXT_NUMBERS_LIMIT} (все — в --json)")
    for side, label in (("scene", "в сцене"), ("journal", "в журнале")):
        if result["duplicates"][side]:
            lines.append(f"РАСХОЖДЕНИЕ: номера кадров повторяются {label}: {', '.join(str(seq) for seq in result['duplicates'][side][:TEXT_NUMBERS_LIMIT])}")
    dropped = result["discarded_on_stream_change"]
    if dropped:
        lines.append(
            f"Справка: смена потока выбросила {len(dropped)} кадров ({_numbers_text(dropped)}): запись camera_frame есть, кадра в сцене нет, "
            + (
                "и сцена на этом кончилась: рекордер ещё раньше потерял кадр — пропуск назван"
                if result["scene_ended_on_discarded"]
                else "сцена на смене продолжилась — это названный пропуск, а не расхождение"
            )
        )
    if result["camera_lost_frames"]:
        lines.append(f"Справка: камера потеряла {result['camera_lost_frames']} кадров (frame_lost): их нет ни в сцене, ни в журнале, это не расхождение")
    lines.extend(render_stream_change_block(result))
    lines.extend(f"ПРОБЛЕМА: {problem}" for problem in result["problems"])
    lines.extend(f"ВНИМАНИЕ: {warning}" for warning in result["warnings"])
    return "\n".join(lines)
