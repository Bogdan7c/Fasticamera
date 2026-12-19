"""Смены потока в ``scene-reconcile``: справка «смены камеры» и проверки противоречий журнала, кадров и ``series.json``.

Смена потока (``scene_stream_changed``, разбор — ``flight_recorder_scene_switch``) — ОБЪЯСНЁННЫЙ пропуск: сама по себе она
расхождением не считается, код выхода 0, если других расхождений нет. Проверки (любое нарушение — проблема, код выхода 1):

  1. кадр ``last_seq`` или ``seq`` основного потока из события есть в сцене (иначе журнал назвал записанным кадр, которого нет);
  2. в сцене нет кадра основного потока строго между ``last_seq`` и ``seq`` (иначе «не дождавшийся ответа» кадр записан);
  3. сегменты основного потока ``series.json`` с ``opening.kind = stream_changed`` и события ``scene_stream_changed`` основного
     потока совпадают по числу и по причине (слова причин у них одни: ``camera_switched`` / ``stream_restarted``).

Проверки 1 и 2 касаются только основного потока: индекс кадров сверки — ``main-*.frames.jsonl``, у второй камеры номера свои.
Проверка 3 пропускается, если ``series.json`` нечитаем или в нём нет списка сегментов (как проверка номера сцены).

Старые сцены, снятые до события, имеют сегмент ``stream_changed`` без события: если ``scene_stream_changed`` нет в журнале СОВСЕМ
(ни одного потока), проверка 3 не падает, а печатает справку «журнал снят до события». Если событие есть хоть одно, число смен
основного потока обязано сойтись.
"""

from __future__ import annotations

from dataclasses import dataclass, field

from flight_recorder_log import Journal
from flight_recorder_scene import EVENT_STREAM_CHANGED
from flight_recorder_scene_switch import (
    MAIN_STREAM,
    StreamChange,
    describe_change,
    describe_end,
    stream_changes,
    stream_ends,
)

MANIFEST_NAME = "series.json"
OPENING_STREAM_CHANGED = "stream_changed"
# Сколько номеров кадров печатать в одной проблеме; все номера — в ``--json``.
PROBLEM_NUMBERS_LIMIT = 20


@dataclass
class StreamChangeReconcile:
    """Итог по сменам потока: справка (``changes``, ``ends``, ``notes``) и противоречия (``problems``)."""

    changes: list[dict] = field(default_factory=list)
    ends: list[dict] = field(default_factory=list)
    notes: list[str] = field(default_factory=list)
    problems: list[str] = field(default_factory=list)


def manifest_stream_change_causes(manifest: dict | None) -> list[str | None] | None:
    """Причины сегментов основного потока с ``opening.kind = stream_changed`` по порядку номеров сегментов.

    ``None`` — проверять нечем: манифеста нет или в нём нет списка ``segments``. Сегмент без читаемой причины даёт ``None`` в списке
    (число смен при этом считается)."""
    segments = None if manifest is None else manifest.get("segments")
    if not isinstance(segments, list):
        return None
    changed: list[tuple[int, str | None]] = []
    for segment in segments:
        if not isinstance(segment, dict):
            continue
        identity, opening = segment.get("segment"), segment.get("opening")
        if not isinstance(identity, dict) or not isinstance(opening, dict):
            continue
        if identity.get("stream") != MAIN_STREAM or opening.get("kind") != OPENING_STREAM_CHANGED:
            continue
        number = identity.get("number")
        cause = opening.get("cause")
        cause_kind = cause.get("kind") if isinstance(cause, dict) else None
        changed.append((number if isinstance(number, int) else len(changed), cause_kind if isinstance(cause_kind, str) else None))
    return [cause for _, cause in sorted(changed, key=lambda row: row[0])]


def reconcile_stream_changes(journal: Journal, manifest: dict | None, scene_sequences: set[int]) -> StreamChangeReconcile:
    """Справка по сменам потока и три проверки против кадров сцены (``scene_sequences``) и сегментов манифеста."""
    changes = stream_changes(journal)
    result = StreamChangeReconcile(changes=[change.as_json() for change in changes], ends=[end.as_json() for end in stream_ends(journal)])
    main_changes = [change for change in changes if change.stream == MAIN_STREAM]
    for position, change in enumerate(main_changes, start=1):
        result.problems.extend(_frames_in_scene_problems(position, change, scene_sequences))
    _compare_with_manifest(result, changes, main_changes, manifest)
    return result


def _numbers_text(numbers: list[int]) -> str:
    shown = ", ".join(str(number) for number in numbers[:PROBLEM_NUMBERS_LIMIT])
    return shown + (f" … (ещё {len(numbers) - PROBLEM_NUMBERS_LIMIT})" if len(numbers) > PROBLEM_NUMBERS_LIMIT else "")


def _frames_in_scene_problems(position: int, change: StreamChange, scene_sequences: set[int]) -> list[str]:
    """Проверки 1 и 2 для одной смены основного потока."""
    problems: list[str] = []
    for name, number in (("last_seq", change.last_seq), ("seq", change.seq)):
        if number is not None and number not in scene_sequences:
            problems.append(f"смена потока №{position} (основной): кадр {name}={number} из события {EVENT_STREAM_CHANGED} отсутствует в сцене")
    if change.last_seq is not None and change.seq is not None:
        between = sorted(number for number in scene_sequences if change.last_seq < number < change.seq)
        if between:
            problems.append(
                f"смена потока №{position} (основной): в сцене есть кадры строго между last_seq={change.last_seq} и seq={change.seq}: "
                f"{_numbers_text(between)}; по событию там кадров быть не должно"
            )
    return problems


def _compare_with_manifest(result: StreamChangeReconcile, changes: list[StreamChange], main_changes: list[StreamChange], manifest: dict | None) -> None:
    """Проверка 3: сегменты ``stream_changed`` основного потока в ``series.json`` против событий основного потока."""
    segment_causes = manifest_stream_change_causes(manifest)
    if segment_causes is None:
        if changes:
            result.notes.append(f"число и причины смен основного потока в {MANIFEST_NAME} не сверены: файл не читается или в нём нет списка сегментов")
        return
    if not changes:
        if segment_causes:
            result.notes.append(
                f"журнал снят до события {EVENT_STREAM_CHANGED}: в {MANIFEST_NAME} смен основного потока {len(segment_causes)}, события в журнале нет, "
                "число и причины сверить нечем"
            )
        return
    event_causes = [change.cause for change in main_changes]
    if len(segment_causes) != len(event_causes):
        result.problems.append(
            f"число смен основного потока не совпало: в {MANIFEST_NAME} сегментов {OPENING_STREAM_CHANGED} {len(segment_causes)} "
            f"(причины: {_causes_text(segment_causes)}), в журнале событий {EVENT_STREAM_CHANGED} {len(event_causes)} (причины: {_causes_text(event_causes)})"
        )
        return
    for position, (in_manifest, in_journal) in enumerate(zip(segment_causes, event_causes), start=1):
        if in_manifest != in_journal:
            result.problems.append(f"причина смены основного потока №{position} не совпала: в {MANIFEST_NAME} {in_manifest!r}, в журнале {in_journal!r}")


def _causes_text(causes: list[str | None]) -> str:
    return ", ".join("н/д" if cause is None else cause for cause in causes) or "нет"


def render_stream_change_block(result: dict) -> list[str]:
    """Справочный блок «смены камеры» текста ``scene-reconcile``. Нет ни смен, ни концов, ни справок — пусто (старый вывод)."""
    changes, ends, notes = result["stream_changes"], result["stream_ends"], result["stream_change_notes"]
    lines: list[str] = []
    if changes:
        lines.append(f"Справка: смены камеры посреди сцены ({len(changes)}) — названный пропуск, а не расхождение:")
        lines.extend(f"  {position}) {describe_change(entry)}" for position, entry in enumerate(changes, start=1))
        for position, entry in enumerate(changes, start=1):
            if entry["unanswered_frames"]:
                lines.append(f"  {position}) номера, не дождавшиеся ответа камеры (записи camera_frame по ним нет): {_numbers_text(entry['unanswered_numbers'])}")
    if ends:
        lines.append(f"Справка: потоки, кончившиеся посреди сцены ({len(ends)}):")
        lines.extend(f"  {describe_end(entry)}" for entry in ends)
    lines.extend(f"Справка: {note}" for note in notes)
    return lines
