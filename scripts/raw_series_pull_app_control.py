"""Короткие запросы к раздаче приложения: ``/v1/info``, список сцен, манифест, удаление; перевод ошибок сервера.

Один постоянный канал (keep-alive), запросы идут по очереди под замком: управление лёгкое, тяжёлые файлы идут
отдельными соединениями (``raw_series_pull_app_transport``). Любой статус не из 2xx превращается в ``AppReplyError``
с понятным по-русски текстом, ни один не глотается: незнакомый код выводится как есть вместе с сообщением сервера.
"""

from __future__ import annotations

import json
import threading
from dataclasses import dataclass

from raw_series_pull_app_http import (
    AppConnection,
    ConnectionLost,
    Endpoint,
    ProtocolViolation,
    ReplyHead,
)
from raw_series_pull_app_settings import AppTiming
from raw_series_pull_common import Clock, PullError
from raw_series_pull_config import APP_PROTOCOL_VERSION, APP_SERVICE_NAME

INFO_PATH = "/v1/info"
SCENES_PATH = "/v1/scenes"
SCENE_FILES_WAITING = "waiting_for_recording"

# Как человеку объяснить код ошибки сервера (поле ``error`` JSON). Текст сервера дописывается, если он есть.
ERROR_TEXT_BY_CODE = {
    "bad_request": "приложение не поняло запрос",
    "invalid_name": "недопустимое имя сцены или файла",
    "not_found": "приложение не знает такого адреса (версия приложения старше скрипта?)",
    "scene_absent": "такой сцены на телефоне нет (уже удалена?)",
    "file_absent": "такого файла в сцене на телефоне нет",
    "method_not_allowed": "приложение не принимает такой вид запроса",
    "scene_recording": "сцена пишется прямо сейчас: съёмка главнее, повторите после её конца",
    "scene_unfinished": "сцена не закрыта (оборвана): по сети она не удаляется, уберите на телефоне вручную",
    "scene_being_removed": "сцена уже удаляется: подождите и повторите",
    "range_not_satisfiable": "запрошенное место за концом файла (файл на телефоне изменился?)",
    "storage_failure": "сбой накопителя на телефоне",
    "too_many_connections": "приложение занято: слишком много соединений, повторите позже",
}


class AppReplyError(PullError):
    """Приложение ответило ошибкой: ``status`` и ``code`` сохранены, чтобы вызывающий мог на них опереться."""

    def __init__(self, status: int, code: str, text: str) -> None:
        super().__init__(text)
        self.status = status
        self.code = code


@dataclass(frozen=True)
class ServerInfo:
    """Ответ ``/v1/info``: кто это, какой протокол, какой пакет, готова ли отдача файлов."""

    service: str
    protocol: int
    package: str
    device: str
    scene_files: str

    @property
    def is_lan_share(self) -> bool:
        return self.service == APP_SERVICE_NAME

    @property
    def waiting_for_recording(self) -> bool:
        return self.scene_files == SCENE_FILES_WAITING


def parse_info(payload: object) -> ServerInfo | None:
    """``ServerInfo`` из JSON ответа; не объект или нет обязательных полей — ``None`` («это не наша служба»)."""
    if not isinstance(payload, dict):
        return None
    service, protocol = payload.get("service"), payload.get("protocol")
    if not isinstance(service, str) or not isinstance(protocol, int):
        return None
    return ServerInfo(
        service=service,
        protocol=protocol,
        package=str(payload.get("package", "")),
        device=str(payload.get("device", "")),
        scene_files=str(payload.get("scene_files", "")),
    )


def describe_error_reply(status: int, body: bytes) -> AppReplyError:
    """Ошибка сервера: код и сообщение из JSON ``{"error","message"}``; не JSON — статус и начало тела."""
    code, message = "", ""
    try:
        payload = json.loads(body)
        if isinstance(payload, dict):
            code, message = str(payload.get("error", "")), str(payload.get("message", ""))
    except ValueError:
        message = body.decode("utf-8", errors="replace")[:200]
    base = ERROR_TEXT_BY_CODE.get(code)
    if base is None:
        base = f"приложение ответило ошибкой HTTP {status}" + (f" ({code})" if code else "")
    suffix = f": {message}" if message and message not in base else ""
    return AppReplyError(status, code, f"{base}{suffix}")


class AppControl:
    """Запросы управления к приложению по одному постоянному соединению; безопасен для вызова из нескольких потоков."""

    def __init__(self, endpoint: Endpoint, timing: AppTiming, clock: Clock) -> None:
        self._timing = timing
        self._clock = clock
        self._connection = AppConnection(endpoint, timing.control_timeout_seconds, timing.poll_seconds)
        self._lock = threading.Lock()

    @property
    def endpoint(self) -> Endpoint:
        return self._connection.endpoint

    def get_json(self, path: str) -> object:
        body = self._call("GET", path)
        try:
            return json.loads(body)
        except ValueError as error:
            raise PullError(f"ответ приложения на {path} не JSON: {error}") from error

    def delete(self, path: str) -> object:
        body = self._call("DELETE", path)
        try:
            return json.loads(body)
        except ValueError as error:
            raise PullError(f"ответ приложения на удаление не JSON: {error}") from error

    def close(self) -> None:
        with self._lock:
            self._connection.close()

    def _call(self, method: str, path: str) -> bytes:
        """Запрос и целое тело ответа 2xx; иначе ``AppReplyError``/``PullError`` с причиной."""
        with self._lock:
            try:
                head, body = self._exchange_retrying_stale_connection(method, path)
            except ProtocolViolation as error:
                self._connection.close()
                raise PullError(f"приложение ответило не по протоколу ({error})") from error
            except ConnectionLost as error:
                # Телефон пропал посреди запроса: это не ошибка диска ПК (``OSError``), а потеря связи с понятным текстом.
                raise PullError(f"связь с приложением потеряна на {method} {path}: {error}") from error
        if not 200 <= head.status < 300:
            raise describe_error_reply(head.status, body)
        return body

    def _exchange_retrying_stale_connection(self, method: str, path: str) -> tuple[ReplyHead, bytes]:
        """Обмен; если простаивавшее соединение оказалось закрыто сервером — один раз на свежем."""
        reused = self._connection.is_open
        try:
            return self._exchange(method, path)
        except ConnectionLost:
            if not reused:
                raise
            return self._exchange(method, path)

    def _exchange(self, method: str, path: str) -> tuple[ReplyHead, bytes]:
        timeout = self._timing.control_timeout_seconds
        self._connection.send_request(method, path)
        started = self._clock()
        head = self._connection.try_read_head()
        while head is None:
            if self._clock() - started > timeout:
                self._connection.close()
                raise ConnectionLost(f"приложение не ответило на {method} {path} за {timeout:g} с")
            head = self._connection.try_read_head()
        return head, self._connection.read_small_body(head, timeout, self._clock)


def try_fetch_info(endpoint: Endpoint, timeout_seconds: float, poll_seconds: float, clock: Clock) -> ServerInfo | None:
    """``/v1/info`` отдельным (новым) соединением; любой сбой — ``None`` (адрес молчит или это не наша служба)."""
    connection = AppConnection(endpoint, timeout_seconds, poll_seconds)
    try:
        connection.send_request("GET", INFO_PATH, {"Connection": "close"})
        started = clock()
        head = connection.try_read_head()
        while head is None:
            if clock() - started > timeout_seconds:
                return None
            head = connection.try_read_head()
        if head.status != 200:
            return None
        return parse_info(json.loads(connection.read_small_body(head, timeout_seconds, clock)))
    except (OSError, ProtocolViolation, ValueError):
        return None
    finally:
        connection.close()


def protocol_mismatch_text(info: ServerInfo) -> str:
    return f"версия протокола у приложения {info.protocol}, скрипт понимает {APP_PROTOCOL_VERSION}: обновите скрипт или приложение"
