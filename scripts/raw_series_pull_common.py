"""Общие мелочи забора записей: ошибка, подписи размеров и времени. Без ввода-вывода."""

from __future__ import annotations

from collections.abc import Callable
from contextlib import AbstractContextManager
from typing import Protocol, runtime_checkable

from device_thermal_log import AdbResult

# Принимает кусок байтов потока: файл, счётчик хода или проверочная подмена.
ByteSink = Callable[[bytes], None]
# Стримит stdout команды adb в ``ByteSink``; в результате stdout пуст, а код и stderr — как у обычного adb.
AdbStreamer = Callable[[list[str], ByteSink], AdbResult]
# Источник байтов одного файла телефона с позиции: (путь на телефоне, смещение с нуля, приёмник) → итог передачи.
# Итог — как у ``AdbStreamer``: код 0 и пустой stderr значат «поток кончился штатно», остальное — обрыв; сколько
# байтов дошло, знает приёмник (загрузчик смотрит на размер ``.part``). Реализации: через adb, прямой TCP и приложение
# по сети (там «путь на телефоне» — адрес ``/v1/scenes/<сцена>/files/<файл>``).
RemoteFileStreamer = Callable[[str, int, ByteSink], AdbResult]
# То же для отрезка: (путь, смещение, сколько байтов, приёмник). Больше запрошенного источник не отдаёт.
RemoteRangeStreamer = Callable[[str, int, int, ByteSink], AdbResult]
Reporter = Callable[[str], None]
Clock = Callable[[], float]


class FileTransport(Protocol):
    """Способ доставки байтов файлов с телефона: выдаёт источник на время одной передачи и умеет всё остановить.

    Загрузчик не знает, adb это, прямой TCP или приложение по сети: ему нужен только ``lease_streamer`` и подпись
    способа для итога. Разные потоки одновременно берут разные источники (у прямого TCP — каждому свой порт, у
    приложения — своё соединение).
    """

    @property
    def label(self) -> str:
        """Подпись способа для итоговой строки скорости: «прямой TCP, 4 потока» или «adb, 1 поток»."""
        ...

    def lease_streamer(self) -> AbstractContextManager[RemoteFileStreamer]:
        """Источник на время одной передачи; по выходу из ``with`` занятое (порт) возвращается."""
        ...

    def cancel(self) -> None:
        """Прервать все идущие передачи (Ctrl+C): они выходят быстро и убирают за собой процессы на телефоне."""
        ...


@runtime_checkable
class RangedFileTransport(FileTransport, Protocol):
    """Способ, который умеет отдать отрезок файла, а не только «с места и до конца».

    Умеет приложение; adb и прямой TCP читают файл командой ``tail`` и останавливаться посреди файла не могут. Для
    такого способа большие файлы качаются частями сразу несколькими потоками (``raw_series_pull_pieces``).
    """

    @property
    def piece_bytes(self) -> int:
        """Файл крупнее этого выгодно резать на части такого размера."""
        ...

    def lease_range_streamer(self) -> AbstractContextManager[RemoteRangeStreamer]:
        """Источник отрезков на время одной передачи; по выходу из ``with`` соединение возвращается."""
        ...


class PullError(RuntimeError):
    """Запись нельзя обработать дальше (причина — в тексте, попадает в таблицу итога)."""


class RecordBeingWritten(PullError):
    """Запись пишется прямо сейчас: файлы не отдаются, перенос её осознанно пропускает (это не проблема)."""


def streams_word(count: int) -> str:
    """«1 поток», «2 потока», «5 потоков» — склонение для подписи способа."""
    if count % 10 == 1 and count % 100 != 11:
        return "поток"
    if count % 10 in (2, 3, 4) and count % 100 not in (12, 13, 14):
        return "потока"
    return "потоков"


def format_bytes(count: float) -> str:
    return f"{count / 1024**3:.2f} ГБ" if count >= 1024**3 else f"{count / 1024**2:.1f} МБ"


def format_rate(bytes_per_second: float) -> str:
    return f"{bytes_per_second / 1024**2:.1f} МБ/с"


def format_duration(seconds: float) -> str:
    """Длительность для человека: «45 с», «3 мин 05 с», «1 ч 02 мин»."""
    whole = max(int(round(seconds)), 0)
    hours, remainder = divmod(whole, 3600)
    minutes, secs = divmod(remainder, 60)
    if hours:
        return f"{hours} ч {minutes:02d} мин"
    if minutes:
        return f"{minutes} мин {secs:02d} с"
    return f"{secs} с"
