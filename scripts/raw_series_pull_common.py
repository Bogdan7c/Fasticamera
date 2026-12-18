"""Общие мелочи забора записей: ошибка, подписи размеров и времени. Без ввода-вывода."""

from __future__ import annotations

from collections.abc import Callable

from device_thermal_log import AdbResult

# Принимает кусок байтов потока: файл, счётчик хода или проверочная подмена.
ByteSink = Callable[[bytes], None]
# Стримит stdout команды adb в ``ByteSink``; в результате stdout пуст, а код и stderr — как у обычного adb.
AdbStreamer = Callable[[list[str], ByteSink], AdbResult]
Reporter = Callable[[str], None]
Clock = Callable[[], float]


class PullError(RuntimeError):
    """Запись нельзя обработать дальше (причина — в тексте, попадает в таблицу итога)."""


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
