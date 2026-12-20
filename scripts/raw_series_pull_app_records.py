"""Записи на телефоне через приложение: ``PhoneRecordStore`` поверх ``/v1/scenes``, файла ``series.json`` и ``DELETE``.

Приложение раздаёт только сцены (формат v2), поэтому у всех записей один корень — ``raw-scenes``. Состояния сцены
из списка: ``closed`` (закрыта), ``unfinished`` (оборвана; файлы есть, удаляться по сети не будет) и ``recording``
(пишется сейчас: файлов нет, и забор её пропускает как «пишется», а не как проблему).

Список запоминается при ``list_locations``: размеры закрытой сцены не меняются, лишние запросы за ними не нужны.
"""

from __future__ import annotations

import json
from dataclasses import dataclass
from typing import Protocol
from urllib.parse import quote

from raw_series_pull_app_control import SCENES_PATH, AppControl, AppReplyError
from raw_series_pull_common import PullError, RecordBeingWritten
from raw_series_pull_config import MANIFEST_NAME, SAFE_NAME_PATTERN, SCENES_SUBDIRECTORY
from raw_series_pull_store import RecordLocation

STATE_RECORDING = "recording"
KNOWN_STATES = ("closed", "unfinished", STATE_RECORDING)
SCENE_RECORDING_TEXT = "пишется сейчас: файлы не отдаются, пока идёт съёмка; заберите после её конца"


class WholeFileReader(Protocol):
    """Читает файл телефона целиком в память (манифест): тело замирает на время съёмки, читатель умеет ждать."""

    def read_whole_file(self, remote_path: str) -> bytes: ...


@dataclass(frozen=True)
class _SceneEntry:
    """Сцена из ответа ``/v1/scenes``: состояние и размеры файлов."""

    state: str
    file_sizes: dict[str, int]


def _parse_scene_entry(raw_scene: object) -> tuple[str, _SceneEntry]:
    """Одна сцена списка; неверный вид — ``PullError`` (список приложения читаем строго: от него зависит удаление)."""
    if not isinstance(raw_scene, dict):
        raise PullError("приложение прислало сцену в непонятном виде")
    scene_id, state, raw_files = raw_scene.get("id"), raw_scene.get("state"), raw_scene.get("files")
    if not isinstance(scene_id, str) or not SAFE_NAME_PATTERN.fullmatch(scene_id):
        raise PullError(f"приложение прислало недопустимое имя сцены {scene_id!r}")
    if state not in KNOWN_STATES or not isinstance(raw_files, list):
        raise PullError(f"сцена {scene_id}: непонятное состояние {state!r} (версия приложения новее скрипта?)")
    sizes: dict[str, int] = {}
    for raw_file in raw_files:
        name = raw_file.get("name") if isinstance(raw_file, dict) else None
        size = raw_file.get("bytes") if isinstance(raw_file, dict) else None
        if not isinstance(name, str) or not SAFE_NAME_PATTERN.fullmatch(name) or not isinstance(size, int) or size < 0:
            raise PullError(f"сцена {scene_id}: недопустимый файл в списке приложения {name!r}")
        sizes[name] = size
    return scene_id, _SceneEntry(state, sizes)


class AppRecords:
    """``PhoneRecordStore`` через приложение. Имя сцены и файла проверяется до того, как попадёт в адрес запроса."""

    def __init__(self, control: AppControl, reader: WholeFileReader) -> None:
        self._control = control
        self._reader = reader
        self._catalog: dict[str, _SceneEntry] = {}

    def where_description(self) -> str:
        return f"приложение {self._control.endpoint}"

    def list_locations(self) -> list[RecordLocation]:
        payload = self._control.get_json(SCENES_PATH)
        raw_scenes = payload.get("scenes") if isinstance(payload, dict) else None
        if not isinstance(raw_scenes, list):
            raise PullError("приложение прислало список сцен в непонятном виде")
        self._catalog = dict(_parse_scene_entry(raw_scene) for raw_scene in raw_scenes)
        return [RecordLocation(scene_id, SCENES_SUBDIRECTORY) for scene_id in sorted(self._catalog)]

    def read_manifest(self, location: RecordLocation) -> dict:
        entry = self._entry_of(location)
        if entry.state == STATE_RECORDING:
            raise RecordBeingWritten(SCENE_RECORDING_TEXT)
        if MANIFEST_NAME not in entry.file_sizes:
            raise PullError(f"нет {MANIFEST_NAME}")
        try:
            body = self._reader.read_whole_file(self.remote_path_of(location, MANIFEST_NAME))
        except AppReplyError as error:
            if error.code == "scene_recording":  # сцена начала писаться между списком и запросом
                raise RecordBeingWritten(SCENE_RECORDING_TEXT) from error
            raise
        try:
            manifest = json.loads(body)
        except ValueError as error:
            raise PullError(f"{MANIFEST_NAME} не читается: {error}") from error
        if not isinstance(manifest, dict):
            raise PullError(f"{MANIFEST_NAME} не объект JSON")
        return manifest

    def file_sizes(self, location: RecordLocation) -> dict[str, int]:
        entry = self._entry_of(location)
        if entry.state == STATE_RECORDING:
            raise RecordBeingWritten(SCENE_RECORDING_TEXT)
        if not entry.file_sizes:
            raise PullError("каталог записи на телефоне пуст")
        return dict(entry.file_sizes)

    def remote_path_of(self, location: RecordLocation, file_name: str) -> str:
        self._check_name(location.record_id, "записи")
        self._check_name(file_name, "файла")
        return f"{SCENES_PATH}/{quote(location.record_id)}/files/{quote(file_name)}"

    def delete(self, location: RecordLocation) -> None:
        self._check_name(location.record_id, "записи")
        try:
            self._control.delete(f"{SCENES_PATH}/{quote(location.record_id)}")
        except PullError as error:  # и ответ-ошибка приложения, и потеря связи: запись уже на ПК, не удалена только на телефоне
            raise PullError(f"запись перенесена, но удалить на телефоне не удалось: {error}") from error

    def _entry_of(self, location: RecordLocation) -> _SceneEntry:
        if location.record_id not in self._catalog:
            self.list_locations()  # каталог мог устареть (сцену создали после списка)
        entry = self._catalog.get(location.record_id)
        if entry is None:
            raise PullError(f"приложение не знает сцены {location.record_id}")
        return entry

    @staticmethod
    def _check_name(name: str, what: str) -> None:
        if not SAFE_NAME_PATTERN.fullmatch(name):
            raise PullError(f"недопустимое имя {what} {name!r}")
