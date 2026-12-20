"""Телефонная сторона забора: где лежат записи, чтение манифестов через adb, выбор записей, удаление.

Модуль владеет путями на телефоне: имя записи и файла проверяется по ``SAFE_NAME_PATTERN`` до того, как попадёт в
команду (``cat``, ``stat``, ``rm -r``), поэтому чужой путь до ``rm -r`` не доходит.
"""

from __future__ import annotations

import json
from collections import Counter
from collections.abc import Sequence
from dataclasses import dataclass

from device_thermal_log import AdbResult, AdbRunner
from raw_series_pull_common import PullError, RecordBeingWritten
from raw_series_pull_config import (
    ADB_MISSING_DIRECTORY_MARKER,
    FORMAT_VERSION_SCENE,
    MANIFEST_NAME,
    RECORD_KIND_BY_VERSION,
    RECORD_SUBDIRECTORIES,
    SAFE_NAME_PATTERN,
    STATE_TEXT_RECORDING,
)
from raw_series_pull_manifest import SeriesRow, apply_manifest_to_row, started_wall_clock_millis
from raw_series_pull_store import PhoneRecordStore, RecordLocation


@dataclass(frozen=True)
class Selection:
    """Что забирать: ``names`` — перечисленные записи, ``last`` — самая поздняя; ни то ни другое — все закрытые."""

    names: Sequence[str] = ()
    last: bool = False


class PhoneRecords:
    """Реализация ``PhoneRecordStore`` через adb: все обращения к записям на телефоне. Владеет путями, чтобы ``rm -r``
    не получил чужой путь."""

    def __init__(self, run_adb: AdbRunner, serial: str, package: str) -> None:
        self._run_adb = run_adb
        self._serial = serial
        self.roots = [f"/sdcard/Android/data/{package}/files/{subdirectory}" for subdirectory in RECORD_SUBDIRECTORIES]

    def _adb(self, *arguments: str) -> AdbResult:
        return self._run_adb(["adb", "-s", self._serial, *arguments])

    def where_description(self) -> str:
        return ", ".join(self.roots)

    def directory_of(self, location: RecordLocation) -> str:
        if not SAFE_NAME_PATTERN.fullmatch(location.record_id):
            raise PullError(f"недопустимое имя записи {location.record_id!r}")
        return f"{location.root}/{location.record_id}"

    def list_locations(self) -> list[RecordLocation]:
        """Записи из обоих каталогов; отсутствующий каталог — не ошибка (на телефоне может быть только один из них)."""
        locations: list[RecordLocation] = []
        for root in self.roots:
            result = self._adb("shell", "ls", "-1", root)
            if result.returncode != 0:
                message = result.stderr.strip() or result.stdout.strip()
                if ADB_MISSING_DIRECTORY_MARKER in message:
                    continue
                raise PullError(f"не удалось прочитать {root}: {message}")
            names = sorted(line.strip() for line in result.stdout.splitlines() if line.strip())
            locations.extend(RecordLocation(name, root) for name in names)
        occurrences = Counter(location.record_id for location in locations)
        duplicated = sorted(record_id for record_id, count in occurrences.items() if count > 1)
        if duplicated:
            raise PullError(f"одно имя записи в двух каталогах телефона: {', '.join(duplicated)}")
        return locations

    def read_manifest(self, location: RecordLocation) -> dict:
        result = self._adb("shell", "cat", f"{self.directory_of(location)}/{MANIFEST_NAME}")
        if result.returncode != 0:
            raise PullError(f"нет {MANIFEST_NAME}: {result.stderr.strip() or result.stdout.strip()}")
        try:
            manifest = json.loads(result.stdout)
        except json.JSONDecodeError as error:
            raise PullError(f"{MANIFEST_NAME} не читается: {error}") from error
        if not isinstance(manifest, dict):
            raise PullError(f"{MANIFEST_NAME} не объект JSON")
        return manifest

    def file_sizes(self, location: RecordLocation) -> dict[str, int]:
        """Размеры файлов каталога записи: имя файла → байты. Файл с небезопасным именем — ошибка (имя уйдёт в команду)."""
        directory = self.directory_of(location)
        result = self._adb("shell", f"stat -c '%s %n' {directory}/*")
        if result.returncode != 0:
            raise PullError(f"не удалось узнать размеры файлов: {result.stderr.strip() or result.stdout.strip()}")
        sizes: dict[str, int] = {}
        for line in result.stdout.splitlines():
            size_text, _, path = line.strip().partition(" ")
            if not (size_text.isdigit() and path):
                continue
            name = path.rsplit("/", 1)[-1]
            if not SAFE_NAME_PATTERN.fullmatch(name):
                raise PullError(f"недопустимое имя файла на телефоне {name!r}")
            sizes[name] = int(size_text)
        if not sizes:
            raise PullError("каталог записи на телефоне пуст")
        return sizes

    def remote_path_of(self, location: RecordLocation, file_name: str) -> str:
        return f"{self.directory_of(location)}/{file_name}"

    def delete(self, location: RecordLocation) -> None:
        result = self._adb("shell", "rm", "-r", self.directory_of(location))
        if result.returncode != 0:
            raise PullError(f"запись перенесена, но удалить на телефоне не удалось: {result.stderr.strip()}")


@dataclass
class InspectedRecord:
    """Запись на телефоне после чтения манифеста: строка таблицы уже заполнена (или помечена проблемой)."""

    location: RecordLocation
    row: SeriesRow
    manifest: dict | None  # ``None`` — манифест не прочитан, причина в ``row.note``
    started_millis: int | None


def inspect_records(phone: PhoneRecordStore) -> list[InspectedRecord]:
    """Читает манифест каждой записи на телефоне. Нечитаемый манифест — проблема этой записи, а не всего забора."""
    inspected: list[InspectedRecord] = []
    for location in phone.list_locations():
        row = SeriesRow(location.record_id)
        try:
            manifest = phone.read_manifest(location)
        except RecordBeingWritten as error:
            # Пишется прямо сейчас: это не проблема записи, а причина её пропустить (строка помечена как «не закрыта»).
            row.kind, row.state, row.outcome = RECORD_KIND_BY_VERSION[FORMAT_VERSION_SCENE], STATE_TEXT_RECORDING, "пишется"
            row.unfinished = True
            row.note = str(error)
            inspected.append(InspectedRecord(location, row, None, None))
            continue
        except PullError as error:
            row.note, row.problem = str(error), True
            inspected.append(InspectedRecord(location, row, None, None))
            continue
        apply_manifest_to_row(row, manifest)
        inspected.append(InspectedRecord(location, row, manifest, started_wall_clock_millis(manifest)))
    return inspected


def select_records(inspected: list[InspectedRecord], selection: Selection) -> list[InspectedRecord]:
    """Применяет выбор: перечисленные имена (любое отсутствующее — ошибка), самая поздняя или все."""
    if selection.names:
        known = {item.location.record_id for item in inspected}
        unknown = [name for name in selection.names if name not in known]
        if unknown:
            raise PullError(f"на телефоне нет записей: {', '.join(unknown)}")
        return [item for item in inspected if item.location.record_id in selection.names]
    if selection.last:
        if not inspected:
            return []
        # Время начала из манифеста; если его нет (манифест не прочитан) — позже по имени.
        return [max(inspected, key=lambda item: (item.started_millis or -1, item.location.record_id))]
    return inspected
