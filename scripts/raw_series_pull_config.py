"""Параметры забора записей RAW с телефона: пути, коды выхода, интервалы. Ни логики, ни ввода-вывода."""

from __future__ import annotations

import re
from pathlib import Path

# Коды выхода сценария.
EXIT_OK = 0
EXIT_PROBLEMS = 1
EXIT_NO_DEVICE_OR_TOOL = 2
EXIT_USAGE = 64
EXIT_INTERRUPTED = 130  # Ctrl+C: принятый в оболочках код «убит сигналом INT» (128 + 2)

# Обычное приложение: release — ``dev.fasticamera``, debug — ``dev.fasticamera.debug`` (флаг ``--package``).
DEFAULT_PACKAGE = "dev.fasticamera"
# Подкаталоги внутри ``getExternalFilesDir`` приложения. Сцены пишет обычное приложение (формат v2, каталог плоский);
# серии версии 1 писала уже ушедшая сборка REC — их каталог понимаем, если он есть на телефоне.
SCENES_SUBDIRECTORY = "raw-scenes"
LEGACY_SERIES_SUBDIRECTORY = "raw-series"
RECORD_SUBDIRECTORIES = (SCENES_SUBDIRECTORY, LEGACY_SERIES_SUBDIRECTORY)
# Подпись ``ls`` об отсутствующем каталоге: пустой телефон — не ошибка, ошибка — всё остальное.
ADB_MISSING_DIRECTORY_MARKER = "No such file or directory"

DEFAULT_DESTINATION = Path.home() / "fasticamera-captures" / "raw-scenes"

MANIFEST_NAME = "series.json"
# Состояние итога записи, при котором она ещё пишется или оборвана (поле ``outcome.state`` манифеста).
STATE_IN_PROGRESS = "in_progress"
# Состояние итога закрытой сцены; причина конца лежит в ``outcome.ending.kind``.
STATE_ENDED = "ended"
# Версии формата записи (поле ``version`` манифеста) и их названия для таблицы.
FORMAT_VERSION_SERIES = 1
FORMAT_VERSION_SCENE = 2
RECORD_KIND_BY_VERSION = {FORMAT_VERSION_SERIES: "серия", FORMAT_VERSION_SCENE: "сцена"}
# У сцены понятия «пропуск» нет (первая потеря кончает сцену): в колонке пропусков стоит прочерк.
NO_VALUE_MARK = "—"
# Состояние записи для таблицы: закрыта (есть итог) или оборвана/ещё пишется (итога нет).
STATE_TEXT_CLOSED = "закрыта"
STATE_TEXT_UNFINISHED = "оборвана"

# Идентификатор записи и имя файла — часть команды на телефоне (``rm -r``, ``tail``): допускаем только безопасные символы.
SAFE_NAME_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")

# Запас свободного места сверх размера записей: чтобы ПК не упёрся в ноль.
DISK_RESERVE_BYTES = 2 * 1024**3
# Временный каталог внутри места назначения: сюда качаем (по каталогу на запись), и только годное переносим на место.
INCOMING_DIRECTORY_NAME = ".incoming"
# Недокачанный файл живёт под этим суффиксом; итоговое имя он получает только после проверки размера и суммы.
PARTIAL_SUFFIX = ".part"

CHECKER_BINARY_RELATIVE = Path("target/release/raw-series-check")
CHECKER_BUILD_COMMAND = ["cargo", "build", "--release", "-p", "raw-series", "--bin", "raw-series-check"]
# Код ``raw-series-check``: 0 — годна. Остальные (1 — проблемы, 2 — не читается) годными не считаются.
CHECKER_EXIT_USABLE = 0
CHECKER_EXIT_PROBLEMS = 1

# Ход забора: строка не чаще, чем раз в столько секунд (без засорения вывода).
PROGRESS_INTERVAL_SECONDS = 5.0
# Сколько байт читаем из потока adb за раз.
STREAM_CHUNK_BYTES = 1024 * 1024
# Сколько секунд поток adb может молчать, прежде чем считать связь оборванной (Wi-Fi-отладку выключает перегрев).
STREAM_STALL_TIMEOUT_SECONDS = 60.0

# --- Прямой TCP мимо adb (``raw_series_pull_direct``) ---
# Способ доставки байтов: прямой TCP по Wi-Fi или прежний ``adb exec-out``.
TRANSPORT_DIRECT = "direct"
TRANSPORT_ADB = "adb"
# Сколько файлов качается одновременно (у прямого TCP — по порту на каждый поток). Замер 18.12.2026 по Wi-Fi 6:
# 1 поток — 28 МБ/с, 2 — 40, 4 — 42, 8 — 50 (один `toybox nc` не тянет канал, параллельные потоки добирают).
DEFAULT_STREAMS = 8
MIN_STREAMS = 1
MAX_STREAMS = 8
# Первый порт на телефоне; поток номер k слушает порт ``база + k``.
DEFAULT_PORT_BASE = 47100
# Интерфейс Wi-Fi телефона, с которого берётся IPv4.
WIFI_INTERFACE = "wlan0"
# Сколько секунд ждём, пока на телефоне поднимется слушатель, прежде чем считать запуск проваленным.
DIRECT_CONNECT_TIMEOUT_SECONDS = 5.0
# Пауза между попытками подключиться, пока слушатель ещё не поднялся.
DIRECT_CONNECT_RETRY_PAUSE_SECONDS = 0.05
# Один кусок чтения из сокета и буфер приёма ядра (больше буфер — меньше простоев на быстром Wi-Fi 6).
DIRECT_RECEIVE_CHUNK_BYTES = 1024 * 1024
DIRECT_SOCKET_RCVBUF_BYTES = 4 * 1024 * 1024
# Как часто чтение из сокета (и из adb) просыпается проверить «не отменили ли», пока данные не идут.
CANCEL_POLL_SECONDS = 0.5
# Сколько ждём штатного выхода процесса-слушателя после конца потока, прежде чем убить.
LISTENER_EXIT_WAIT_SECONDS = 2.0
