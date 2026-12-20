"""Контракт «записи на телефоне»: что забору нужно знать о хранилище записей, не зная, как оно устроено.

Забор (``SeriesTransfer``, ``run_list``, выбор записей) работает только с этим контрактом. Реализаций две:
``PhoneRecords`` (``raw_series_pull_phone``) читает записи через adb, ``AppRecords`` (``raw_series_pull_app_records``)
спрашивает приложение по сети (``/v1/scenes``). Какой именно способ доставки байтов ему подставят, контракту
безразлично: путь к файлу — непрозрачная строка, которую понимает только ``FileTransport`` того же способа.
"""

from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol


@dataclass(frozen=True)
class RecordLocation:
    """Где запись лежит у хранилища: корень (``raw-scenes`` или ``raw-series``) и имя записи."""

    record_id: str
    root: str


class PhoneRecordStore(Protocol):
    """Записи на телефоне: список, манифест, размеры файлов, путь файла для передачи и удаление.

    Ошибки — ``PullError`` с понятным по-русски текстом (в таблицу итога идёт он). Особый случай — запись, которая
    пишется прямо сейчас: ``read_manifest`` и ``file_sizes`` поднимают ``RecordBeingWritten``, и забор её осознанно
    пропускает, а не считает проблемой.
    """

    def where_description(self) -> str:
        """Где ищем записи, для строки «на телефоне нет записей (…)»."""
        ...

    def list_locations(self) -> list[RecordLocation]:
        """Все записи хранилища; отсутствующий каталог — не ошибка (пустой список)."""
        ...

    def read_manifest(self, location: RecordLocation) -> dict:
        """Содержимое ``series.json`` записи как объект JSON."""
        ...

    def file_sizes(self, location: RecordLocation) -> dict[str, int]:
        """Размеры файлов записи: имя → байты. Пустая запись — ошибка."""
        ...

    def remote_path_of(self, location: RecordLocation, file_name: str) -> str:
        """Непрозрачный путь файла для ``FileTransport`` этого же способа."""
        ...

    def delete(self, location: RecordLocation) -> None:
        """Удалить запись на телефоне; отказ — ``PullError`` («перенесена, но не удалена»)."""
        ...
