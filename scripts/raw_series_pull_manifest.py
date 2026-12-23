"""Разбор манифеста записи (``series.json``): строка таблицы, длина, ожидаемые файлы, суммы. Без ввода-вывода.

Манифест — единственный источник правды о том, что за запись лежит на телефоне; годность целиком решает
``raw-series-check``, а здесь только то, что нужно для таблицы и для докачки (имена файлов и их суммы).
"""

from __future__ import annotations

from dataclasses import dataclass

from raw_series_pull_common import format_duration
from raw_series_pull_config import (
    FORMAT_VERSION_SCENE,
    FORMAT_VERSION_SERIES,
    NO_VALUE_MARK,
    RECORD_KIND_BY_VERSION,
    STATE_ENDED,
    STATE_IN_PROGRESS,
    STATE_TEXT_CLOSED,
    STATE_TEXT_UNFINISHED,
)

# Причины конца сцены (``outcome.ending.kind``) словами для человека.
SCENE_ENDING_TEXT = {
    "stopped": "остановлена",
    "size_limit": "остановлена пределом объёма",
    "out_of_space": "кончилось место на накопителе",
    "write_failed": "накопитель отказал при записи",
    "camera_interrupted": "камера перестала отдавать кадры",
    "recorder_lost": "рекордер потерял кадр",
}
# Подробности причин: поток и причина потери кадра рекордером, причина обрыва камеры.
SCENE_STREAM_TEXT = {"main": "основной поток", "secondary": "вторая камера"}
SKIP_REASON_TEXT = {
    "queue_overflow": "очередь записи переполнена",
    "buffer_read_failed": "буфер кадра не прочитан",
    "write_failed": "запись кадра не удалась",
    "out_of_space": "не хватило места",
}
CAMERA_CAUSE_TEXT = {
    "camera_switched": "смена камеры",
    "stream_restarted": "перезапуск потока",
    "camera_disconnected": "камеру забрало другое приложение или она отключилась",
}
UNKNOWN_MARK = "?"
NANOS_PER_SECOND = 1_000_000_000
MAIN_STREAM = "main"

# Имена файлов кадров-эталонов сцены — как в `raw_series::reference`.
REFERENCE_INDEX_FILE_NAME = "reference-video.frames.jsonl"
REFERENCE_BYTES_FILE_NAME = "reference-video.frames.bin"


@dataclass(frozen=True)
class FileSeal:
    """Печать файла из ``files`` манифеста: длина и CRC32C (восемь цифр ``0-9a-f``)."""

    byte_count: int
    crc32c: str


@dataclass
class SeriesRow:
    """Строка итоговой таблицы по одной записи (серии или сцене)."""

    series_id: str
    kind: str = UNKNOWN_MARK
    state: str = UNKNOWN_MARK
    size: str = UNKNOWN_MARK
    length: str = UNKNOWN_MARK
    frames: str = UNKNOWN_MARK
    skipped: str = UNKNOWN_MARK
    outcome: str = UNKNOWN_MARK
    valid: str = "нет данных"
    transferred: str = "нет"
    deleted_on_phone: str = "нет"
    note: str = ""
    problem: bool = False
    supported: bool = True  # ложь — версия формата неизвестна: запись не переносится и не удаляется
    unfinished: bool = False  # запись ещё пишется или оборвана: решает состояние манифеста, а не текст исхода


def object_or_empty(value: object) -> dict:
    """Вложенный объект манифеста; всё, что не объект JSON (нет поля, число), читается как пустой."""
    return value if isinstance(value, dict) else {}


def list_or_empty(value: object) -> list:
    return value if isinstance(value, list) else []


def describe_scene_ending(ending: dict) -> str:
    """Причина конца закрытой сцены по-русски; подробности (поток, причина) — в скобках, если манифест их хранит."""
    kind = ending.get("kind")
    text = SCENE_ENDING_TEXT.get(kind, f"неизвестная причина конца ({kind})")
    details = describe_ending_details(kind, ending)
    return f"{text} ({details})" if details else text


def describe_ending_details(kind: object, ending: dict) -> str:
    """Подробности причины: у потери рекордера — поток, номер кадра и причина; у отказа накопителя — сообщение."""
    if kind == "write_failed":
        return str(ending.get("message", ""))
    if kind == "camera_interrupted":
        cause = object_or_empty(ending.get("cause"))
        return str(cause.get("message") or CAMERA_CAUSE_TEXT.get(cause.get("kind"), cause.get("kind", "")))
    if kind != "recorder_lost":
        return ""
    stream = SCENE_STREAM_TEXT.get(ending.get("stream"), str(ending.get("stream", UNKNOWN_MARK)))
    sequence = ending.get("sequence")
    frame = f"кадр №{sequence}" if sequence is not None else "кадр не опознан"
    reason = SKIP_REASON_TEXT.get(ending.get("reason"), str(ending.get("reason", UNKNOWN_MARK)))
    return f"{stream}, {frame}: {reason}"


def scene_length_text(manifest: dict) -> str:
    """Длина сцены в секундах по меткам кадров основного потока; паузы между непрерывными потоками не считаются.

    У оборванной сцены списка сегментов в манифесте нет, и длина неизвестна.
    """
    spans_by_run: dict[object, tuple[int, int]] = {}
    for segment in list_or_empty(manifest.get("segments")):
        segment = object_or_empty(segment)
        span = segment.get("span")
        if object_or_empty(segment.get("segment")).get("stream") != MAIN_STREAM or not isinstance(span, dict):
            continue
        first, last = span.get("first_timestamp"), span.get("last_timestamp")
        if not isinstance(first, int) or not isinstance(last, int):
            continue
        run = segment.get("run")
        known_first, known_last = spans_by_run.get(run, (first, last))
        spans_by_run[run] = (min(first, known_first), max(last, known_last))
    if not spans_by_run:
        return UNKNOWN_MARK
    total_nanos = sum(last - first for first, last in spans_by_run.values())
    return format_duration(total_nanos / NANOS_PER_SECOND)


def apply_series_manifest(row: SeriesRow, manifest: dict) -> None:
    """Серия (версия 1): кадров, пропусков по причинам, исход как в манифесте."""
    counters = object_or_empty(manifest.get("counters"))
    row.frames = str(counters.get("written", UNKNOWN_MARK))
    skipped = counters.get("skipped", {})
    row.skipped = str(sum(skipped.values())) if isinstance(skipped, dict) else UNKNOWN_MARK
    row.outcome = str(object_or_empty(manifest.get("outcome")).get("state", UNKNOWN_MARK))
    row.length = NO_VALUE_MARK  # серия — короткая пачка кадров, понятия длины в секундах у неё нет


def apply_scene_manifest(row: SeriesRow, manifest: dict) -> None:
    """Сцена (версия 2): кадров, длина, причина конца словами, потери камеры (если были); пропусков у сцены нет."""
    counters = object_or_empty(manifest.get("counters"))
    row.frames = str(counters.get("written", UNKNOWN_MARK))
    row.skipped = NO_VALUE_MARK
    row.length = scene_length_text(manifest)
    outcome = object_or_empty(manifest.get("outcome"))
    state = outcome.get("state", UNKNOWN_MARK)
    row.outcome = describe_scene_ending(object_or_empty(outcome.get("ending"))) if state == STATE_ENDED else str(state)
    camera_lost = counters.get("camera_lost_frames", 0)
    if camera_lost:
        row.outcome += f"; потери камеры: {camera_lost}"


def apply_manifest_to_row(row: SeriesRow, manifest: dict) -> None:
    """Достаёт из манифеста поля для таблицы; по ``version`` выбирает разбор серии или сцены.

    Неизвестная версия — не догадка о формате, а честный отказ: запись помечается неподдержанной и проблемной.
    """
    version = manifest.get("version")
    row.kind = RECORD_KIND_BY_VERSION.get(version, f"версия {version}")
    row.unfinished = object_or_empty(manifest.get("outcome")).get("state") == STATE_IN_PROGRESS
    row.state = STATE_TEXT_UNFINISHED if row.unfinished else STATE_TEXT_CLOSED
    if version == FORMAT_VERSION_SERIES:
        apply_series_manifest(row, manifest)
    elif version == FORMAT_VERSION_SCENE:
        apply_scene_manifest(row, manifest)
    else:
        # Где у неизвестной версии лежит исход, не известно: судить о ней нечем.
        row.supported, row.problem = False, True
        row.state = UNKNOWN_MARK
        row.outcome = f"версия {version} не поддерживается этим сценарием"


def started_wall_clock_millis(manifest: dict) -> int | None:
    """Когда началась запись (стенные часы, мс от эпохи): по нему выбирается «последняя». Нет — ``None``."""
    millis = object_or_empty(manifest.get("started")).get("wall_clock_millis")
    return millis if isinstance(millis, int) else None


def file_seals(manifest: dict) -> dict[str, FileSeal]:
    """Печати из ``files`` манифеста: имя файла → длина и сумма. Битые записи списка пропускаются (их проверит бинарь)."""
    seals: dict[str, FileSeal] = {}
    for entry in list_or_empty(manifest.get("files")):
        entry = object_or_empty(entry)
        name, byte_count, crc32c = entry.get("name"), entry.get("bytes"), entry.get("crc32c")
        if isinstance(name, str) and isinstance(byte_count, int) and isinstance(crc32c, str):
            seals[name] = FileSeal(byte_count, crc32c)
    return seals


def expected_file_names(manifest: dict) -> list[str]:
    """Файлы, которые манифест обещает в каталоге: печати из ``files`` и файлы кадров сегментов.

    Забирается весь каталог телефона (список файлов не зашит в сценарий), а этот список нужен, чтобы заметить
    запись, у которой на телефоне чего-то не хватает, ДО скачивания и до удаления.
    """
    names = list(file_seals(manifest))
    for segment in list_or_empty(manifest.get("segments")):
        identity = object_or_empty(object_or_empty(segment).get("segment"))
        stream, number = identity.get("stream"), identity.get("number")
        if isinstance(stream, str) and isinstance(number, int):
            names.append(f"{stream}-{number:04d}.frames.bin")
    # Кадры-эталоны (FR124): манифест печатает только их индекс, байты лежат рядом.
    if REFERENCE_INDEX_FILE_NAME in names:
        names.append(REFERENCE_BYTES_FILE_NAME)
    return names
