"""«Время железа» (sim-11): опоздание ответов видеокарты, их судьба и кадры, пропущенные намеренно.

Записи: ``answers_taken`` (ответы кадра ``source`` дошли до решений начиная с кадра ``taken_on``), ``answer_fate`` (что стало с
каждым ответом), ``white_exchange`` (на каком кадре рендер ответил на вопрос о белой и на каком увидел указание из
ответа) и ``event frame_skipped`` (кадр намеренно не пошёл ни в шаг видео, ни на экран). Набор называет заголовок полем
``pace_records``: без него отсутствие этих записей не значит, что опозданий и пропусков не было.
"""

from __future__ import annotations

from collections import Counter

from flight_recorder_log import Journal, int_field, str_field

ANSWERS_TAKEN_KIND = "answers_taken"
ANSWER_FATE_KIND = "answer_fate"
WHITE_EXCHANGE_KIND = "white_exchange"
# Поле, называющее собственный кадр записи-входа: с этого кадра она действует.
FRAME_FIELD_OF_KIND = {ANSWERS_TAKEN_KIND: "taken_on", WHITE_EXCHANGE_KIND: "seen_on"}
SKIPPED_EVENT = "frame_skipped"
HEADER_FIELD = "pace_records"
# Получатели ответов в записи ``answer_fate``, в порядке вывода.
FATE_FIELDS = ("metering", "alignment", "shadows", "gpu_time")


def answer_delay_frames(journal: Journal) -> Counter[int]:
    """На сколько кадров опоздали ответы: ``taken_on.seq − source.seq`` по записям ``answers_taken``."""
    return _frame_distances(journal, ANSWERS_TAKEN_KIND, "source")


def white_exchange_frames(journal: Journal) -> Counter[int]:
    """Через сколько кадров после ответа о белой рендер увидел указание из него."""
    return _frame_distances(journal, WHITE_EXCHANGE_KIND, "answered_on")


def _frame_distances(journal: Journal, kind: str, from_field: str) -> Counter[int]:
    delays: Counter[int] = Counter()
    for record in journal.records:
        if record.get("k") != kind:
            continue
        source, target = record.get(from_field), record.get(FRAME_FIELD_OF_KIND[kind])
        if not isinstance(source, dict) or not isinstance(target, dict):
            continue
        first, then = int_field(source, "seq"), int_field(target, "seq")
        if first is not None and then is not None:
            delays[then - first] += 1
    return delays


def pace_section(journal: Journal) -> dict | None:
    """Раздел ``pace`` сводки; ``None`` — журнал старой сборки: набора нет и записей тоже."""
    written = int_field(journal.header, HEADER_FIELD)
    delays = answer_delay_frames(journal)
    white = white_exchange_frames(journal)
    fates: dict[str, Counter[str]] = {field: Counter() for field in FATE_FIELDS}
    skipped: Counter[str] = Counter()
    for record in journal.records:
        if record.get("k") == ANSWER_FATE_KIND:
            for field in FATE_FIELDS:
                fates[field][str_field(record, field) or "не назван"] += 1
        elif record.get("k") == "event" and record.get("event") == SKIPPED_EVENT:
            skipped[str_field(record, "reason") or "причина не указана"] += 1
    if written is None and not delays and not white and not skipped and not any(fates.values()):
        return None
    return {
        "written": written,
        "answer_delay_frames": {str(frames): count for frames, count in sorted(delays.items())},
        "white_exchange_frames": {str(frames): count for frames, count in sorted(white.items())},
        "fates": {field: dict(sorted(counts.items())) for field, counts in fates.items() if counts},
        "skipped": dict(sorted(skipped.items())),
    }


def skipped_counts(journal: Journal) -> dict[str, int]:
    """Намеренные пропуски по причинам (для команды ``lost``: они не потери)."""
    section = pace_section(journal)
    return {} if section is None else section["skipped"]


def render_skipped_lost_line(skipped: dict[str, int]) -> list[str]:
    """Строка команды ``lost``; пропусков нет — строки нет."""
    if not skipped:
        return []
    return [f"Пропущено намеренно (frame_skipped): {sum(skipped.values())} ({_counts_text(skipped)}); это не потеря"]


def _counts_text(counts: dict) -> str:
    return ", ".join(f"{name}={count}" for name, count in counts.items()) or "нет"


def render_pace_lines(section: dict | None) -> list[str]:
    """Строки сводки; раздела нет — строк нет (старые журналы выводятся как раньше)."""
    if section is None:
        return []
    delays = ", ".join(f"на {frames} кадр(ов): {count}" for frames, count in section["answer_delay_frames"].items()) or "нет"
    lines = [f"Время железа (набор {section['written'] or 'не назван в заголовке'}): опоздание ответов видеокарты — {delays}"]
    lines.extend(f"  судьба ответа {field}: {_counts_text(counts)}" for field, counts in section["fates"].items())
    white = ", ".join(f"на {frames} кадр(ов): {count}" for frames, count in section["white_exchange_frames"].items()) or "нет"
    lines.append(f"  указание о белой после ответа источника: {white}")
    lines.append(f"  пропущено намеренно (frame_skipped): {_counts_text(section['skipped'])}")
    return lines
