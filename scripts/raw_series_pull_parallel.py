"""Параллельное скачивание файлов одной записи: общая очередь задач, большие файлы первыми, ошибка одного не рвёт остальные.

Задача — это файл целиком или часть большого файла. На части режется только то, что способ доставки умеет отдать
отрезком (``RangedFileTransport``): тогда все потоки заняты до последних секунд, а не ждут самый медленный файл.
"""

from __future__ import annotations

import threading
from collections.abc import Callable
from concurrent.futures import Future, ThreadPoolExecutor, as_completed
from dataclasses import dataclass

from raw_series_pull_common import FileTransport, PullError, RangedFileTransport
from raw_series_pull_download import FetchKind, FetchResult, ResumableFileDownloader
from raw_series_pull_manifest import FileSeal
from raw_series_pull_pieces import PendingPiece, PiecedFile


@dataclass(frozen=True)
class FileJob:
    """Один файл записи: где он на телефоне, как называется, сколько весит и какая у него печать из манифеста."""

    remote_path: str
    name: str
    size: int
    seal: FileSeal | None


def order_largest_first(jobs: list[FileJob]) -> list[FileJob]:
    """Большие файлы раздаются работникам первыми: так хвост из мелочи не держит один поток, пока остальные простаивают."""
    return sorted(jobs, key=lambda job: (-job.size, job.name))


class _FileRun:
    """Загрузка одного файла в пуле: одна задача или по задаче на часть; итог — результат либо первая ошибка.

    Файл завершает (проверяет и переименовывает) тот поток, чья задача оказалась последней. После первой ошибки
    оставшиеся части этого файла не запрашиваются: телефон пропал, и сотни частей ждали бы его по очереди зря.
    """

    def __init__(self, downloader: ResumableFileDownloader, transport: FileTransport, job: FileJob) -> None:
        self._downloader = downloader
        self._transport = transport
        self._job = job
        self._lock = threading.Lock()
        self._unfinished_pieces = 0
        self.result: FetchResult | None = None
        self.failure: Exception | None = None

    def tasks(self) -> list[Callable[[], None]]:
        """Задачи этого файла по порядку; пусто — всё уже ясно (файл целый или его нельзя подготовить)."""
        if not isinstance(self._transport, RangedFileTransport) or self._job.size <= self._transport.piece_bytes:
            return [self._fetch_whole]
        try:
            return self._piece_tasks(self._transport)
        except Exception as error:  # диск ПК: остальные файлы качаются, ошибка поднимется в конце
            self.failure = error
            return []

    def _fetch_whole(self) -> None:
        try:
            self.result = self._downloader.fetch(self._job.remote_path, self._job.name, self._job.size, self._job.seal)
        except Exception as error:
            self.failure = error

    def _piece_tasks(self, transport: RangedFileTransport) -> list[Callable[[], None]]:
        pieced = self._downloader.open_pieces(self._job.name, self._job.size, self._job.seal, transport.piece_bytes)
        if pieced is None:
            self.result = FetchResult(self._job.name, FetchKind.ALREADY_COMPLETE)
            return []
        resumed_from = pieced.received_bytes
        pending = pieced.pending()
        if not pending:  # прошлый запуск принял всё, но не успел проверить
            return [lambda: self._finish_pieces(pieced, resumed_from)]
        self._unfinished_pieces = len(pending)
        return [self._piece_task(transport, pieced, piece, resumed_from) for piece in pending]

    def _piece_task(
        self, transport: RangedFileTransport, pieced: PiecedFile, piece: PendingPiece, resumed_from: int
    ) -> Callable[[], None]:
        def run() -> None:
            if self.failure is None:
                try:
                    self._downloader.fetch_piece(transport, self._job.remote_path, pieced, piece)
                except Exception as error:
                    with self._lock:
                        self.failure = self.failure or error
            with self._lock:
                self._unfinished_pieces -= 1
                is_last = self._unfinished_pieces == 0
            if is_last and self.failure is None:
                self._finish_pieces(pieced, resumed_from)

        return run

    def _finish_pieces(self, pieced: PiecedFile, resumed_from: int) -> None:
        try:
            self.result = self._downloader.finish_pieces(pieced, resumed_from, self._job.seal)
        except Exception as error:
            self.failure = error


def fetch_files_in_parallel(
    downloader: ResumableFileDownloader, jobs: list[FileJob], streams: int, transport: FileTransport
) -> list[FetchResult]:
    """Скачивает все файлы пулом из ``streams`` потоков и возвращает результаты в порядке раздачи (большие первыми).

    Ошибка одного файла (``PullError``) не останавливает остальные: дожидаемся всех, принятое сохраняется, после
    чего поднимается первая ошибка. Любая другая ошибка (диск ПК) поднимается так же после ожидания остальных.
    Ctrl+C и прочие ``BaseException``: передачи отменяются через ``transport.cancel()``, ожидающие задачи снимаются
    с очереди, принятое остаётся на диске для докачки.
    """
    runs = [_FileRun(downloader, transport, job) for job in order_largest_first(jobs)]
    tasks = [task for run in runs for task in run.tasks()]
    if tasks:
        _run_all(tasks, max(1, min(streams, len(tasks))), transport)
    return _results_or_raise_first_error(runs)


def _run_all(tasks: list[Callable[[], None]], workers: int, transport: FileTransport) -> None:
    """Прогоняет задачи пулом. Обычные ошибки задачи хранят сами, наружу выходят только Ctrl+C и подобное."""
    executor = ThreadPoolExecutor(max_workers=workers, thread_name_prefix="pull")
    try:
        futures: list[Future[None]] = [executor.submit(task) for task in tasks]
        for future in as_completed(futures):
            failure = future.exception()
            if failure is not None:
                raise failure  # Ctrl+C и подобное: не ждём остальных, а отменяем их ниже
    except BaseException:
        transport.cancel()  # Ctrl+C: активные передачи выходят за доли секунды и убирают слушателей на телефоне
        executor.shutdown(wait=True, cancel_futures=True)
        raise
    executor.shutdown(wait=True)


def _results_or_raise_first_error(runs: list[_FileRun]) -> list[FetchResult]:
    failures = [run.failure for run in runs if run.failure is not None]
    if not failures:
        return [run.result for run in runs if run.result is not None]
    first = failures[0]
    if isinstance(first, PullError) and len(failures) > 1:
        raise PullError(f"{first} (файлов с ошибкой: {len(failures)}, остальные скачаны или сохранены в .part)") from first
    raise first
