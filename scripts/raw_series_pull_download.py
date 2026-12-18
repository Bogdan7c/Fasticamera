"""Докачиваемое скачивание файлов записи с телефона: поток ``adb exec-out``, суммы CRC32C, ход и скорость.

Почему не ``adb pull``: он не умеет продолжать файл с места обрыва. Здесь каждый файл читается с телефона командой
``tail -c +<смещение+1>`` через ``adb exec-out`` (двоичный поток без перекодировки) и дописывается в ``<имя>.part``.
Инвариант: размер ``.part`` на диске всегда равен числу байтов, принятых из потока подряд с начала файла, поэтому
после обрыва (Ctrl+C, отвал adb, перегрев выключил Wi-Fi-отладку) смещение берётся прямо из размера файла, а стык
не теряет и не дублирует ни байта. Итоговое имя файл получает только после проверки размера и суммы.
"""

from __future__ import annotations

import os
import select
import subprocess
import tempfile
from dataclasses import dataclass
from enum import Enum
from pathlib import Path

from device_thermal_log import AdbResult
from raw_series_pull_common import (
    AdbStreamer,
    ByteSink,
    Clock,
    PullError,
    Reporter,
    format_bytes,
    format_duration,
    format_rate,
)
from raw_series_pull_config import (
    PARTIAL_SUFFIX,
    PROGRESS_INTERVAL_SECONDS,
    STREAM_CHUNK_BYTES,
    STREAM_STALL_TIMEOUT_SECONDS,
)
from raw_series_pull_manifest import FileSeal

# Код «adb не ответил»: как у ``run_adb_subprocess`` в ``device_thermal_log`` при зависании.
EXIT_STALLED = 124
EXIT_ADB_NOT_STARTED = 127

# CRC32C (полином Кастаньоли, отражённый вид) — как в ``raw_series::crc32c``; ``zlib.crc32`` — другой полином.
_CRC32C_POLYNOMIAL_REFLECTED = 0x82F63B78
_CRC32C_INITIAL = 0xFFFFFFFF


def _build_crc32c_table() -> tuple[int, ...]:
    table = []
    for byte_value in range(256):
        remainder = byte_value
        for _ in range(8):
            remainder = (remainder >> 1) ^ _CRC32C_POLYNOMIAL_REFLECTED if remainder & 1 else remainder >> 1
        table.append(remainder)
    return tuple(table)


_CRC32C_TABLE = _build_crc32c_table()


def crc32c_of_file(path: Path) -> str:
    """CRC32C всех байтов файла: восемь цифр ``0-9a-f`` (как в ``files[].crc32c`` манифеста)."""
    state = _CRC32C_INITIAL
    table = _CRC32C_TABLE
    with path.open("rb") as stream:
        while chunk := stream.read(STREAM_CHUNK_BYTES):
            for byte_value in chunk:
                state = table[(state ^ byte_value) & 0xFF] ^ (state >> 8)
    return f"{state ^ 0xFFFFFFFF:08x}"


class TransferProgress:
    """Ход забора одной записи: сколько принято, скорость, оставшееся время; строка не чаще раза в интервал.

    Скорость считается только по байтам, принятым в этом запуске: уже лежавшее на диске (докачка) скорость
    не завышает. Часы и вывод приходят снаружи, чтобы тесты не ждали секунды.
    """

    def __init__(
        self,
        label: str,
        total_bytes: int,
        report: Reporter,
        clock: Clock,
        interval_seconds: float = PROGRESS_INTERVAL_SECONDS,
    ) -> None:
        self._label = label
        self._total_bytes = total_bytes
        self._report = report
        self._clock = clock
        self._interval_seconds = interval_seconds
        self._started_at = clock()
        self._last_report_at = self._started_at
        self._already_on_disk_bytes = 0
        self._received_bytes = 0

    def credit_existing(self, byte_count: int) -> None:
        """Эти байты уже лежат на диске с прошлого запуска: в «сколько готово» входят, в скорость — нет."""
        self._already_on_disk_bytes += byte_count

    def add_received(self, byte_count: int) -> None:
        self._received_bytes += byte_count
        now = self._clock()
        if now - self._last_report_at >= self._interval_seconds:
            self._last_report_at = now
            self._report(self.status_line(now))

    @property
    def received_bytes(self) -> int:
        return self._received_bytes

    def _average_rate(self, now: float) -> float:
        return self._received_bytes / max(now - self._started_at, 1e-6)

    def status_line(self, now: float) -> str:
        done = self._already_on_disk_bytes + self._received_bytes
        percent = 100 * done / self._total_bytes if self._total_bytes else 100.0
        rate = self._average_rate(now)
        remaining = max(self._total_bytes - done, 0)
        eta = f", осталось ~{format_duration(remaining / rate)}" if rate > 0 else ""
        return (
            f"{self._label}: {format_bytes(done)} из {format_bytes(self._total_bytes)} ({percent:.0f}%), "
            f"{format_rate(rate)}{eta}"
        )

    def summary_line(self) -> str:
        """Итог по записи: сколько принято за запуск и средняя скорость (так меряются Wi-Fi и кабель)."""
        elapsed = max(self._clock() - self._started_at, 1e-6)
        return (
            f"{self._label}: принято {format_bytes(self._received_bytes)} за {format_duration(elapsed)}, "
            f"средняя скорость {format_rate(self._received_bytes / elapsed)}"
        )


class FetchKind(Enum):
    """Что пришлось сделать с файлом: различие нужно таблице итога и тестам, а не только «получилось»."""

    ALREADY_COMPLETE = "уже целый"
    DOWNLOADED = "скачан"
    RESUMED = "докачан с места остановки"


@dataclass(frozen=True)
class FetchResult:
    name: str
    kind: FetchKind
    resumed_from_bytes: int = 0


def build_tail_command(serial: str, remote_path: str, offset_bytes: int) -> list[str]:
    """Команда adb: байты файла с позиции ``offset_bytes`` (с нуля) до конца.

    ``tail -c +N`` считает позицию с единицы, отсюда ``+1``: при смещении 0 читается весь файл, при смещении
    ``k`` — первый непринятый байт, без повтора ``k``-го и без пропуска.
    """
    return ["adb", "-s", serial, "exec-out", "tail", "-c", f"+{offset_bytes + 1}", remote_path]


class ResumableFileDownloader:
    """Скачивает файлы одной записи в каталог ``local_directory``; владеет правилами ``.part``, смещения и сверки."""

    def __init__(self, stream_adb: AdbStreamer, serial: str, local_directory: Path, progress: TransferProgress) -> None:
        self._stream_adb = stream_adb
        self._serial = serial
        self._local_directory = local_directory
        self._progress = progress

    def fetch(self, remote_path: str, name: str, remote_size: int, seal: FileSeal | None) -> FetchResult:
        """Приводит файл на ПК к виду телефона: пропускает целый, докачивает частичный, иначе качает с нуля.

        ``seal`` — печать из манифеста (если файл в ней есть): после скачивания сверяется CRC32C.
        """
        final_path = self._local_directory / name
        part_path = self._local_directory / (name + PARTIAL_SUFFIX)
        if final_path.exists():
            if self._is_intact(final_path, remote_size, seal):
                self._progress.credit_existing(remote_size)
                return FetchResult(name, FetchKind.ALREADY_COMPLETE)
            final_path.unlink()  # лежит под итоговым именем, но не сходится: качаем заново, как будто его нет
        resumed_from = self._usable_partial_size(part_path, remote_size)
        self._progress.credit_existing(resumed_from)
        if resumed_from < remote_size:
            self._stream_into(part_path, remote_path, name, resumed_from, remote_size)
        self._verify_partial(part_path, name, remote_size, seal)
        os.replace(part_path, final_path)
        return FetchResult(name, FetchKind.RESUMED if resumed_from else FetchKind.DOWNLOADED, resumed_from)

    def _usable_partial_size(self, part_path: Path, remote_size: int) -> int:
        """Сколько байтов уже принято. Недокачка длиннее файла на телефоне — мусор: стираем, начинаем с нуля."""
        if not part_path.exists():
            part_path.touch()  # пустой файл нужен и для пустого файла телефона
            return 0
        have = part_path.stat().st_size
        if have > remote_size:
            part_path.write_bytes(b"")
            return 0
        return have

    def _stream_into(self, part_path: Path, remote_path: str, name: str, offset_bytes: int, remote_size: int) -> None:
        command = build_tail_command(self._serial, remote_path, offset_bytes)
        with part_path.open("ab") as part_file:

            def write_chunk(chunk: bytes) -> None:
                part_file.write(chunk)
                self._progress.add_received(len(chunk))

            result = self._stream_adb(command, write_chunk)
        received_total = part_path.stat().st_size
        if received_total < remote_size:
            reason = result.stderr.strip() or f"код {result.returncode}"
            raise PullError(
                f"{name}: связь оборвалась на {received_total} из {remote_size} Б ({reason}); "
                "скачанное сохранено, повторите ту же команду — докачает с этого места"
            )

    def _verify_partial(self, part_path: Path, name: str, remote_size: int, seal: FileSeal | None) -> None:
        """Размер и (если есть печать) сумма: расхождение — файл стирается, чтобы не докачивать порчу."""
        actual = part_path.stat().st_size
        if actual != remote_size:
            part_path.unlink()
            raise PullError(f"{name}: принято {actual} Б, а на телефоне {remote_size} Б; файл стёрт, повторите команду")
        if seal is not None and not self._matches_seal(part_path, seal):
            part_path.unlink()
            raise PullError(f"{name}: сумма CRC32C не сошлась с манифестом; файл стёрт, повторите команду")

    def _is_intact(self, path: Path, remote_size: int, seal: FileSeal | None) -> bool:
        return path.stat().st_size == remote_size and (seal is None or self._matches_seal(path, seal))

    @staticmethod
    def _matches_seal(path: Path, seal: FileSeal) -> bool:
        return path.stat().st_size == seal.byte_count and crc32c_of_file(path) == seal.crc32c


def stream_adb_subprocess(
    command: list[str], sink: ByteSink, stall_timeout_seconds: float = STREAM_STALL_TIMEOUT_SECONDS
) -> AdbResult:
    """Настоящий стример: stdout команды отдаётся в ``sink`` кусками по мере прихода.

    Молчание дольше ``stall_timeout_seconds`` — обрыв (код 124): иначе отвалившаяся Wi-Fi-отладка вешает сценарий
    навсегда. Процесс убивается при любом выходе, включая Ctrl+C; принятое ``sink`` уже получил.
    """
    try:
        with tempfile.TemporaryFile() as stderr_file:
            with subprocess.Popen(command, stdout=subprocess.PIPE, stderr=stderr_file) as process:
                try:
                    stalled = _pump_until_end_or_stall(process, sink, stall_timeout_seconds)
                finally:
                    if process.poll() is None:
                        process.kill()  # выход из ``with`` дождётся завершения и закроет поток
            stderr_file.seek(0)
            stderr_text = stderr_file.read().decode(errors="replace")
    except OSError as error:
        return AdbResult(EXIT_ADB_NOT_STARTED, "", f"не удалось запустить adb: {error}")
    if stalled:
        return AdbResult(EXIT_STALLED, "", f"adb не отдавал данные {stall_timeout_seconds:g} с")
    return AdbResult(process.returncode, "", stderr_text)


def _pump_until_end_or_stall(process: subprocess.Popen, sink: ByteSink, stall_timeout_seconds: float) -> bool:
    """Читает stdout до конца потока. ``True`` — поток замолчал дольше срока."""
    descriptor = process.stdout.fileno()
    while True:
        readable, _, _ = select.select([descriptor], [], [], stall_timeout_seconds)
        if not readable:
            return True
        chunk = os.read(descriptor, STREAM_CHUNK_BYTES)
        if not chunk:
            return False
        sink(chunk)
