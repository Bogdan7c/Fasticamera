//! Внешний процесс кодера (`ffmpeg`): запуск, перекачка байтов в обе стороны и гарантированная уборка.
//!
//! У каждого процесса три служебных потока. Это «железо», а не участники приложения: в очередь ходов
//! `shell_contract::turns` они не входят.
//!
//! * запись: берёт куски из очереди, пишет в stdin и сразу отпускает память куска;
//! * чтение: отдаёт stdout приёмнику [`PipeSink`], а в конце — чем кончился процесс;
//! * stderr: читается всегда (иначе труба забьётся и кодер встанет), хранится хвост для причины отказа.
//!
//! Инвариант: что бы ни случилось, `Drop` у [`CodecPipe`] и [`ProcessGuard`] убивает процесс и дожидается его —
//! ни работающих, ни зомби-процессов не остаётся.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

const LOG_TARGET: &str = "desktop_platform::recorder";
/// Сколько последних байт stderr попадает в причину отказа.
const STDERR_TAIL_BYTES: usize = 2048;
/// Кусок чтения из труб.
const READ_CHUNK_BYTES: usize = 256 * 1024;
/// Как часто спрашивать, вышел ли процесс, после конца его вывода.
const EXIT_POLL_PAUSE: Duration = Duration::from_millis(2);

/// Процесс кодера и его stderr.
#[derive(Debug)]
pub(super) struct ProcessGuard {
    program: String,
    child: Mutex<Child>,
    stderr_tail: Arc<Mutex<Vec<u8>>>,
    stderr_reader: Mutex<Option<JoinHandle<()>>>,
}

/// Только что запущенный процесс с трубами.
pub(super) struct Spawned {
    pub guard: Arc<ProcessGuard>,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
}

/// Запускает `program` с трубами на всех трёх потоках. `pipe_bytes` — желаемый размер трубы stdin.
pub(super) fn spawn(program: &str, args: &[String], pipe_bytes: u32) -> Result<Spawned, String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => format!("программа {program:?} не найдена"),
            _ => format!("программа {program:?} не запустилась: {error}"),
        })?;
    let (Some(stdin), Some(stdout), Some(stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_and_reap(&mut child);
        return Err(format!("у процесса {program:?} нет труб"));
    };
    enlarge_pipe(&stdin, pipe_bytes);
    let stderr_tail = Arc::new(Mutex::new(Vec::new()));
    let stderr_reader = {
        let tail = Arc::clone(&stderr_tail);
        spawn_thread("desktop-encoder-stderr", move || keep_tail(stderr, &tail))
    };
    let stderr_reader = match stderr_reader {
        Ok(handle) => handle,
        Err(reason) => {
            kill_and_reap(&mut child);
            return Err(reason);
        }
    };
    Ok(Spawned {
        guard: Arc::new(ProcessGuard {
            program: program.to_owned(),
            child: Mutex::new(child),
            stderr_tail,
            stderr_reader: Mutex::new(Some(stderr_reader)),
        }),
        stdin,
        stdout,
    })
}

/// Труба по умолчанию (64 КиБ) на кадр 4K — сотни переключений. Отказ ядра не ошибка: просто медленнее.
fn enlarge_pipe(stdin: &impl AsFd, pipe_bytes: u32) {
    let wanted = usize::try_from(pipe_bytes).unwrap_or(usize::MAX);
    if let Err(error) = rustix::pipe::fcntl_setpipe_size(stdin, wanted) {
        tracing::warn!(target: LOG_TARGET, wanted, %error, "размер трубы кодера не увеличен");
    }
}

fn keep_tail(mut stderr: impl Read, tail: &Mutex<Vec<u8>>) {
    let mut chunk = [0_u8; 4096];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) => return,
            Ok(read) => {
                let mut tail = lock(tail);
                tail.extend_from_slice(&chunk[..read]);
                let excess = tail.len().saturating_sub(STDERR_TAIL_BYTES);
                tail.drain(..excess);
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "stderr кодера не читается");
                return;
            }
        }
    }
}

/// Слова кодера для причины отказа. Причина попадает в журнал прогона, который обязан повторяться побитово,
/// поэтому из неё убрано то, что разное в каждом запуске: адреса объектов в заголовках `[hevc_vaapi @ 0x…]` и
/// обрезанная первая строка заполненного хвоста (в ней может остаться кусок такого адреса).
fn readable_tail(tail: &[u8]) -> String {
    let text = String::from_utf8_lossy(tail);
    let cut_lines = usize::from(tail.len() >= STDERR_TAIL_BYTES);
    let lines: Vec<String> = text
        .lines()
        .skip(cut_lines)
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(without_addresses)
        .collect();
    if lines.is_empty() {
        "stderr пуст".to_owned()
    } else {
        lines.join(" | ")
    }
}

fn without_addresses(line: &str) -> String {
    const MARK: &str = " @ 0x";
    let mut clean = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find(MARK) {
        clean.push_str(&rest[..at]);
        rest = rest[at + MARK.len()..].trim_start_matches(|symbol: char| symbol.is_ascii_hexdigit());
    }
    clean.push_str(rest);
    clean
}

impl ProcessGuard {
    /// Убивает процесс, если он ещё жив.
    pub(super) fn kill(&self) {
        let mut child = lock(&self.child);
        if let Err(error) = child.kill() {
            tracing::warn!(target: LOG_TARGET, %error, "процесс кодера не убит");
        }
    }

    /// Дожидается выхода процесса. `Err` — причина отказа с хвостом stderr.
    pub(super) fn wait(&self) -> Result<(), String> {
        let status = loop {
            // Замок держится только на сам вопрос: `kill` с другого потока обязан проходить.
            let asked = lock(&self.child).try_wait();
            match asked {
                Ok(Some(status)) => break status,
                Ok(None) => std::thread::sleep(EXIT_POLL_PAUSE),
                Err(error) => return Err(format!("{:?} не дождались: {error}", self.program)),
            }
        };
        self.join_stderr();
        if status.success() {
            Ok(())
        } else {
            Err(self.failure(status))
        }
    }

    fn failure(&self, status: ExitStatus) -> String {
        format!(
            "{:?} завершился с ошибкой ({status}): {}",
            self.program,
            self.stderr_tail()
        )
    }

    /// Хвост stderr одной строкой.
    pub(super) fn stderr_tail(&self) -> String {
        readable_tail(&lock(&self.stderr_tail))
    }

    fn join_stderr(&self) {
        let handle = lock(&self.stderr_reader).take();
        if let Some(handle) = handle {
            join(handle);
        }
    }
}

impl Drop for ProcessGuard {
    fn drop(&mut self) {
        let mut child = self.child.lock().unwrap_or_else(PoisonError::into_inner);
        kill_and_reap(&mut child);
        drop(child);
        self.join_stderr();
    }
}

/// Убивает и забирает код выхода. Уже вышедший и забранный процесс эти вызовы переживает без вреда.
fn kill_and_reap(child: &mut Child) {
    if let Err(error) = child.kill() {
        tracing::warn!(target: LOG_TARGET, %error, "процесс кодера не убит");
    }
    if let Err(error) = child.wait() {
        tracing::warn!(target: LOG_TARGET, %error, "процесс кодера не забран");
    }
}

/// Кусок входа кодера. Память освобождается сразу после записи в трубу.
pub(super) trait PipeChunk: Send + 'static {
    fn bytes(&self) -> &[u8];
}

impl PipeChunk for Vec<u8> {
    fn bytes(&self) -> &[u8] {
        self
    }
}

/// Кто разбирает выход кодера.
pub(super) trait PipeSink: Send + 'static {
    /// Очередной кусок stdout. `Err` — поток разобрать нельзя: процесс убивается, это причина отказа.
    fn output(&mut self, bytes: &[u8]) -> Result<(), String>;

    /// Конец: `outcome` — как кончился процесс, `chunks_written` — сколько кусков входа он получил целиком.
    fn end(self, outcome: Result<(), String>, chunks_written: u64);
}

#[derive(Debug, Default)]
struct FeedState {
    /// Вход закрыт нами (конец записи), а не процессом.
    closed: AtomicBool,
    written: AtomicU64,
}

/// Работающий кодер: вход — очередь кусков, выход — приёмник.
#[derive(Debug)]
pub(super) struct CodecPipe<Chunk: PipeChunk> {
    guard: Arc<ProcessGuard>,
    sender: Mutex<Option<Sender<Chunk>>>,
    feed: Arc<FeedState>,
    threads: Vec<JoinHandle<()>>,
}

impl<Chunk: PipeChunk> CodecPipe<Chunk> {
    /// Запускает потоки записи и чтения над уже запущенным процессом.
    pub(super) fn start(spawned: Spawned, sink: impl PipeSink) -> Result<Self, String> {
        let Spawned { guard, stdin, stdout } = spawned;
        let feed = Arc::new(FeedState::default());
        let (sender, chunks) = channel::<Chunk>();
        let writer = {
            let (guard, feed) = (Arc::clone(&guard), Arc::clone(&feed));
            spawn_thread("desktop-encoder-input", move || {
                write_input(&chunks, stdin, &guard, &feed)
            })?
        };
        let reader = {
            let (guard, feed) = (Arc::clone(&guard), Arc::clone(&feed));
            spawn_thread("desktop-encoder-output", move || {
                read_output(stdout, sink, &guard, &feed)
            })?
        };
        Ok(Self {
            guard,
            sender: Mutex::new(Some(sender)),
            feed,
            threads: vec![writer, reader],
        })
    }

    /// Ставит кусок в очередь на запись. После закрытия входа кусок просто отпускается.
    pub(super) fn feed(&self, chunk: Chunk) {
        if let Some(sender) = lock(&self.sender).as_ref()
            && sender.send(chunk).is_err()
        {
            // Поток записи кончается только вместе с очередью; сюда попасть можно лишь после его паники.
            tracing::warn!(target: LOG_TARGET, "поток записи в кодер не принимает куски");
        }
    }

    /// Конец записи: очередь дописывается, stdin закрывается, кодер отдаёт остаток.
    pub(super) fn close_input(&self) {
        let mut sender = lock(&self.sender);
        if sender.is_some() {
            self.feed.closed.store(true, Ordering::Release);
            *sender = None;
        }
    }

    pub(super) fn input_closed(&self) -> bool {
        self.feed.closed.load(Ordering::Acquire)
    }

    /// Убивает процесс: выход оборвётся, приёмник получит конец.
    pub(super) fn kill(&self) {
        self.guard.kill();
    }
}

impl<Chunk: PipeChunk> Drop for CodecPipe<Chunk> {
    fn drop(&mut self) {
        // Сначала убить: иначе поток записи может стоять на полной трубе и не кончиться.
        if !self.threads.iter().all(JoinHandle::is_finished) {
            self.guard.kill();
        }
        *lock(&self.sender) = None;
        for thread in self.threads.drain(..) {
            join(thread);
        }
    }
}

fn write_input<Chunk: PipeChunk>(chunks: &Receiver<Chunk>, stdin: ChildStdin, guard: &ProcessGuard, feed: &FeedState) {
    let mut stdin = Some(stdin);
    for chunk in chunks {
        let Some(pipe) = stdin.as_mut() else {
            // Кодер уже не читает: кусок отпускается, чтобы рендер не остался без буферов.
            continue;
        };
        match pipe.write_all(chunk.bytes()) {
            Ok(()) => {
                feed.written.fetch_add(1, Ordering::AcqRel);
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "кодер не принял кусок входа");
                stdin = None;
                guard.kill();
            }
        }
    }
}

fn read_output(mut stdout: ChildStdout, mut sink: impl PipeSink, guard: &ProcessGuard, feed: &FeedState) {
    let mut chunk = vec![0_u8; READ_CHUNK_BYTES];
    let parsed = loop {
        match stdout.read(&mut chunk) {
            Ok(0) => break Ok(()),
            Ok(read) => {
                if let Err(reason) = sink.output(&chunk[..read]) {
                    break Err(reason);
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => break Err(format!("вывод кодера не читается: {error}")),
        }
    };
    if parsed.is_err() {
        guard.kill();
    }
    // Закрываем свой конец до ожидания: процесс, ещё пишущий в полную трубу, иначе не выйдет.
    drop(stdout);
    let exit = guard.wait();
    let closed_by_us = feed.closed.load(Ordering::Acquire);
    let outcome = parsed.and(exit).and_then(|()| {
        if closed_by_us {
            Ok(())
        } else {
            Err(format!(
                "кодер кончил поток раньше конца записи: {}",
                guard.stderr_tail()
            ))
        }
    });
    sink.end(outcome, feed.written.load(Ordering::Acquire));
}

pub(super) fn spawn_thread(name: &str, body: impl FnOnce() + Send + 'static) -> Result<JoinHandle<()>, String> {
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(body)
        .map_err(|error| format!("поток {name} не запущен: {error}"))
}

pub(super) fn join(thread: JoinHandle<()>) {
    if thread.join().is_err() {
        tracing::error!(target: LOG_TARGET, "служебный поток кодера упал с паникой");
    }
}

fn lock<Value>(mutex: &Mutex<Value>) -> MutexGuard<'_, Value> {
    // Каждое изменение под этими замками завершено до их снятия: чужая паника состояние не портит.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
