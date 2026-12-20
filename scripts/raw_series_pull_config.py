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
STATE_TEXT_RECORDING = "пишется"

# Идентификатор записи и имя файла — часть команды на телефоне (``rm -r``, ``tail``): допускаем только безопасные символы.
SAFE_NAME_PATTERN = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")

# Запас свободного места сверх размера записей: чтобы ПК не упёрся в ноль.
DISK_RESERVE_BYTES = 2 * 1024**3
# Временный каталог внутри места назначения: сюда качаем (по каталогу на запись), и только годное переносим на место.
INCOMING_DIRECTORY_NAME = ".incoming"
# Недокачанный файл живёт под этим суффиксом; итоговое имя он получает только после проверки размера и суммы.
PARTIAL_SUFFIX = ".part"

CHECKER_BINARY_RELATIVE = Path("target/release/raw-series-check")
# Бинарь счёта CRC32C (шаг 3): собирается той же командой, лежит рядом с проверяющим.
CRC_BINARY_NAME = "raw-series-crc32c"
CHECKER_BUILD_COMMAND = [
    "cargo", "build", "--release", "-p", "raw-series", "--bin", "raw-series-check", "--bin", CRC_BINARY_NAME,
]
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
# Раздача сцен самим приложением по сети (``/v1``, без adb) и «сам выбрать»: приложение раздаёт — оно, иначе прежний путь.
TRANSPORT_APP = "app"
TRANSPORT_AUTO = "auto"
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

# --- Приложение раздаёт сцены по сети (``raw_series_pull_app_*``, протокол v1) ---
# Порты 47100–47107 заняты прежним способом ``direct`` (nc), раздача приложения — на 47110.
APP_DEFAULT_PORT = 47110
APP_SERVICE_NAME = "fasticamera-lan-share"
APP_PROTOCOL_VERSION = 1
# Сколько ждём ответа на короткий запрос (список сцен, манифест, удаление, /v1/info).
APP_CONTROL_TIMEOUT_SECONDS = 10.0
# Сколько ждём подключения и ответа ``/v1/info`` при проверке «тот ли это телефон».
APP_IDENTIFY_TIMEOUT_SECONDS = 1.5
# Поток файла молчит дольше этого — спрашиваем ``/v1/info`` (идёт съёмка или связь умерла).
APP_STREAM_SILENCE_SECONDS = 10.0
# Ответ ``/v1/info`` при молчании потоков общий на все потоки и живёт столько секунд: сервер видит один опрос, а не по одному на поток.
APP_INFO_CACHE_SECONDS = 1.0
# Сколько после обрыва пробуем переподключиться и продолжить с принятого места; потом честная ошибка.
APP_RECONNECT_WINDOW_SECONDS = 30.0
APP_RECONNECT_PAUSE_SECONDS = 0.5
# Как часто чтение просыпается проверить отмену (Ctrl+C) и молчание.
APP_POLL_SECONDS = 0.5
APP_RECEIVE_CHUNK_BYTES = 1024 * 1024
APP_SOCKET_RCVBUF_BYTES = 4 * 1024 * 1024
# Файл крупнее этого качается частями такого размера из общей очереди потоков (``raw_series_pull_pieces``). Последнюю
# часть дотягивает один поток: 32 МиБ на 20 МБ/с — полторы секунды, а не минута, как с целым файлом в 2 ГБ.
APP_PIECE_BYTES = 32 * 1024 * 1024
# Предел размера строк ответа (заголовки) и короткого тела (JSON, манифест): больше — это не наш сервер.
APP_HEADER_LIMIT_BYTES = 64 * 1024
APP_BODY_LIMIT_BYTES = 16 * 1024 * 1024

# --- Поиск телефона в сети (``raw_series_pull_app_discovery``) ---
# Файрвол ПК режет входящие, поэтому никакого broadcast/mDNS: только исходящие TCP по частной подсети ПК.
DISCOVERY_CONNECT_TIMEOUT_SECONDS = 1.5
DISCOVERY_TOTAL_SECONDS = 4.0
# Подсети крупнее /22 не перебираем (больше 1022 адресов не влезет в срок).
DISCOVERY_SHORTEST_PREFIX = 22
# Сколько сокетов открыто разом: подсеть /22 (1022 адреса) проверяется ОДНОЙ волной за срок подключения. Если лимит
# файлов процесса меньше, пачка уменьшается под него (см. ``PhoneFinder``), а причина «не найден» честно говорит, сколько проверено.
DISCOVERY_BATCH_SIZE = 1100
DISCOVERY_SPARE_FILE_DESCRIPTORS = 128
# Интерфейсы, у которых подсеть не «домашняя сеть»: туннели, контейнеры, мосты виртуалок, loopback.
DISCOVERY_SKIPPED_INTERFACE_PREFIXES = ("lo", "tailscale", "docker", "veth", "br-", "virbr", "zt", "wg")
DISCOVERY_IP_COMMAND = ["ip", "-j", "-4", "addr"]
REMEMBERED_PHONE_FILE = Path.home() / ".cache" / "fasticamera" / "lan-share-phone.json"

# --- Замер потолка канала (``probe``) ---
PROBE_DEFAULT_SECONDS = 8.0
PROBE_DEFAULT_STREAMS = 4
PROBE_WARMUP_SECONDS = 1.0
PROBE_BUCKET_SECONDS = 1.0
