"""Команда ``pull``: выгрузка журналов (и по желанию видео) с телефона по adb со сверкой размеров.

Ничего на телефоне не удаляется и не меняется (FR19): здесь нет ни одной команды записи на телефон.
Журнал, который пишется прямо сейчас, тоже можно скачать: он читается до обрыва, а размер на ПК
может оказаться больше замеренного до скачивания — это не ошибка, а отдельная пометка.
"""

from __future__ import annotations

import re
import shutil
import subprocess
from collections.abc import Callable
from dataclasses import dataclass
from pathlib import Path

from device_thermal_log import AdbResult, AdbRunner
from flight_recorder_config import JOURNAL_SUBDIRECTORY, JOURNAL_SUFFIX, PHONE_VIDEO_DIRECTORY
from flight_recorder_log import JournalSchemaError, JournalUnreadable, read_journal

# Имена файлов идут в команды оболочки телефона: допускаем только безопасные символы, без путей и кавычек.
SAFE_FILE_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")
INCOMING_DIRECTORY_NAME = ".incoming"

Reporter = Callable[[str], None]


class PullError(RuntimeError):
    """Телефон не отдал список/файл (текст причины идёт в отчёт)."""


@dataclass
class PullRow:
    """Строка итога по одному файлу."""

    name: str
    phone_size: int | None = None
    status: str = ""
    problem: bool = False

    def to_json(self) -> dict:
        return {"name": self.name, "phone_size": self.phone_size, "status": self.status, "problem": self.problem}


def run_adb_subprocess(command: list[str]) -> AdbResult:
    """Без таймаута: видео на гигабайты качается минутами. Нет adb — код 127."""
    try:
        completed = subprocess.run(command, capture_output=True, text=True, errors="replace", check=False)
    except OSError as error:
        return AdbResult(127, "", f"не удалось запустить adb: {error}")
    return AdbResult(completed.returncode, completed.stdout, completed.stderr)


class PhoneFiles:
    """Чтение с телефона. Единственные команды — ``ls``, ``stat``, ``pull``: модифицирующих нет по построению."""

    def __init__(self, run_adb: AdbRunner, serial: str, package: str) -> None:
        self._run_adb = run_adb
        self._serial = serial
        self.journal_directory = f"/sdcard/Android/data/{package}/files/{JOURNAL_SUBDIRECTORY}"

    def _adb(self, *arguments: str) -> AdbResult:
        return self._run_adb(["adb", "-s", self._serial, *arguments])

    def journal_sizes(self) -> dict[str, int]:
        """Журналы на телефоне: имя файла → размер в байтах."""
        listing = self._adb("shell", "ls", "-1", self.journal_directory)
        if listing.returncode != 0:
            raise PullError(
                f"каталога журналов нет или он не читается ({self.journal_directory}): "
                f"{listing.stderr.strip() or listing.stdout.strip()}"
            )
        names = [line.strip() for line in listing.stdout.splitlines() if line.strip().endswith(JOURNAL_SUFFIX)]
        sizes: dict[str, int] = {}
        for name in names:
            if not SAFE_FILE_NAME.fullmatch(name):
                continue  # странное имя не передаём в оболочку телефона
            size = self._file_size(f"{self.journal_directory}/{name}")
            if size is not None:
                sizes[name] = size
        return dict(sorted(sizes.items()))

    def _file_size(self, path: str) -> int | None:
        result = self._adb("shell", "stat", "-c", "%s", path)
        text = result.stdout.strip()
        return int(text) if result.returncode == 0 and text.isdigit() else None

    def video_size(self, file_name: str) -> int | None:
        return self._file_size(f"{PHONE_VIDEO_DIRECTORY}/{file_name}")

    def pull_file(self, phone_path: str, destination: Path) -> None:
        result = self._adb("pull", phone_path, str(destination))
        if result.returncode != 0:
            raise PullError(f"adb pull не удался: {result.stderr.strip() or result.stdout.strip()}")


def _download_checked(phone: PhoneFiles, phone_path: str, phone_size: int, destination: Path) -> str:
    """Качает файл во временный каталог рядом, сверяет размер, кладёт на место. Возвращает пометку для таблицы."""
    incoming = destination.parent / INCOMING_DIRECTORY_NAME
    shutil.rmtree(incoming, ignore_errors=True)  # остаток прерванного прошлого скачивания
    incoming.mkdir(parents=True)
    try:
        phone.pull_file(phone_path, incoming / destination.name)
        local_size = (incoming / destination.name).stat().st_size
        (incoming / destination.name).replace(destination)
    finally:
        shutil.rmtree(incoming, ignore_errors=True)
    if local_size == phone_size:
        return "скачан, размер сошёлся"
    if local_size > phone_size:
        return f"скачан, но на ПК {local_size} Б при замере {phone_size} Б (журнал ещё пишется?)"
    raise PullError(f"размер на ПК {local_size} Б меньше, чем на телефоне ({phone_size} Б): скачивание обрезано")


def _pull_one(phone: PhoneFiles, phone_path: str, name: str, phone_size: int, destination_dir: Path) -> PullRow:
    row = PullRow(name, phone_size)
    destination = destination_dir / name
    if destination.is_file() and destination.stat().st_size == phone_size:
        row.status = "уже на ПК, размер тот же"
        return row
    try:
        row.status = _download_checked(phone, phone_path, phone_size, destination)
    except (PullError, OSError) as error:
        row.status, row.problem = str(error), True
    else:
        row.problem = row.status.startswith("скачан, но")
    return row


def pull_journals(
    phone: PhoneFiles, destination_dir: Path, *, with_video: bool, report: Reporter
) -> list[PullRow]:
    """Скачивает журналы (и видео с тем же именем) в ``destination_dir``; возвращает строки итога."""
    sizes = phone.journal_sizes()
    if not sizes:
        report(f"журналов на телефоне нет ({phone.journal_directory})")
        return []
    destination_dir.mkdir(parents=True, exist_ok=True)
    rows: list[PullRow] = []
    for name, size in sizes.items():
        report(f"{name}: {size} Б")
        row = _pull_one(phone, f"{phone.journal_directory}/{name}", name, size, destination_dir)
        rows.append(row)
        if with_video:
            rows.append(_pull_video_for(phone, destination_dir / name, destination_dir))
    return rows


def _pull_video_for(phone: PhoneFiles, journal_path: Path, destination_dir: Path) -> PullRow:
    """Видео по ``video.file_name`` из заголовка уже скачанного журнала."""
    placeholder = f"видео для {journal_path.name}"
    try:
        video_block = read_journal(journal_path).header.get("video")
    except (JournalUnreadable, JournalSchemaError) as error:
        return PullRow(placeholder, status=f"видео не качалось: журнал не читается ({error})", problem=True)
    file_name = video_block.get("file_name") if isinstance(video_block, dict) else None
    if not isinstance(file_name, str) or not SAFE_FILE_NAME.fullmatch(file_name):
        return PullRow(placeholder, status="видео не качалось: в заголовке нет безопасного video.file_name", problem=True)
    video_size = phone.video_size(file_name)
    if video_size is None:
        return PullRow(file_name, status=f"видео не найдено на телефоне ({PHONE_VIDEO_DIRECTORY}/{file_name})", problem=True)
    return _pull_one(phone, f"{PHONE_VIDEO_DIRECTORY}/{file_name}", file_name, video_size, destination_dir)


def render_pull_text(rows: list[PullRow]) -> str:
    return "\n".join(f"{row.name}: {row.status}{' [ПРОБЛЕМА]' if row.problem else ''}" for row in rows) or "нечего качать"
