//! Подставные накопители кадров: с потолком места, с падающим сбросом, управляемый (задержка, ворота,
//! нехватка места, паника) для проверок конвейера записи.

use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use raw_series::{DurableWrite, FramesWriteMode, WriteAlignment};
use raw_series_recorder::FramesStoragePort;

/// Накопитель с потолком: после лимита байт записи падают с `StorageFull`, как у полного диска.
pub struct LimitedStorage {
    pub limit_bytes: u64,
}

struct LimitedFile {
    file: std::fs::File,
    written: u64,
    limit_bytes: u64,
}

impl Write for LimitedFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        if self.written + buffer.len() as u64 > self.limit_bytes {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        let accepted = self.file.write(buffer)?;
        self.written += accepted as u64;
        Ok(accepted)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Накопитель, который принимает все байты, но «сброс на носитель» у него всегда падает.
pub struct SyncFailingStorage;

struct SyncFailingFile(std::fs::File);

impl Write for SyncFailingFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.0.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl DurableWrite for SyncFailingFile {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        Err(io::Error::other("подставной сбой fsync"))
    }
}

impl FramesStoragePort for SyncFailingStorage {
    fn open_frames_sink(&self, path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Box::new(SyncFailingFile(file)))
    }
}

impl DurableWrite for LimitedFile {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }
}

impl FramesStoragePort for LimitedStorage {
    fn open_frames_sink(&self, path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Box::new(LimitedFile {
            file,
            written: 0,
            limit_bytes: self.limit_bytes,
        }))
    }
}

// ---------------------------------------------------------------- управляемый накопитель

/// Как накопитель ведёт себя на записях.
#[derive(Default)]
pub struct SinkBehavior {
    /// Сколько спать на КАЖДОЙ записи (медленный флеш).
    pub write_delay: Duration,
    /// Записи с этого номера (с нуля) падают `StorageFull`.
    pub full_from_write: Option<usize>,
    /// Запись с этим номером паникует (один раз).
    pub panic_on_write: Option<usize>,
    /// Ворота: пока закрыты, запись стоит (не возвращается).
    pub gate: Option<Arc<WriteGate>>,
}

/// Ворота записи: пока закрыты, запись ждёт; `open` пускает все.
#[derive(Default)]
pub struct WriteGate {
    closed: Mutex<bool>,
    changed: Condvar,
}

impl WriteGate {
    pub fn closed() -> Arc<Self> {
        Arc::new(Self {
            closed: Mutex::new(true),
            changed: Condvar::new(),
        })
    }

    pub fn open(&self) {
        *self.closed.lock().unwrap_or_else(PoisonError::into_inner) = false;
        self.changed.notify_all();
    }

    fn pass(&self) {
        let mut closed = self.closed.lock().unwrap_or_else(PoisonError::into_inner);
        while *closed {
            closed = self.changed.wait(closed).unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Открывает ворота при выходе из области видимости, в том числе при панике теста: иначе запертая
/// запись держала бы поток записи, и падение теста превращалось бы в зависание.
pub struct OpenGateOnDrop(pub Arc<WriteGate>);

impl Drop for OpenGateOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

/// Что наблюдает тест: сколько записей началось и закончилось и когда.
#[derive(Default)]
pub struct SinkProbe {
    pub started: AtomicUsize,
    pub finished: AtomicUsize,
    /// Момент окончания каждой записи.
    pub finish_times: Mutex<Vec<Instant>>,
}

/// Накопитель для проверок конвейера: выровненный по блоку (как `O_DIRECT`), с поведением из [`SinkBehavior`].
pub struct ScriptedStorage {
    pub behavior: Arc<SinkBehavior>,
    pub probe: Arc<SinkProbe>,
}

impl ScriptedStorage {
    pub fn new(behavior: SinkBehavior) -> (Arc<Self>, Arc<SinkProbe>) {
        let probe = Arc::new(SinkProbe::default());
        let storage = Arc::new(Self {
            behavior: Arc::new(behavior),
            probe: Arc::clone(&probe),
        });
        (storage, probe)
    }
}

struct ScriptedFile {
    file: std::fs::File,
    behavior: Arc<SinkBehavior>,
    probe: Arc<SinkProbe>,
}

const SCRIPTED_BLOCK: usize = 4096;

impl Write for ScriptedFile {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let number = self.probe.started.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = &self.behavior.gate {
            gate.pass();
        }
        if !self.behavior.write_delay.is_zero() {
            std::thread::sleep(self.behavior.write_delay);
        }
        if self.behavior.panic_on_write == Some(number) {
            panic!("подставная паника накопителя на записи {number}");
        }
        if self.behavior.full_from_write.is_some_and(|from| number >= from) {
            return Err(io::Error::from(io::ErrorKind::StorageFull));
        }
        // Как `O_DIRECT`: адрес и длина кратны блоку, иначе ядро отвергает запись.
        if !(buffer.as_ptr() as usize).is_multiple_of(SCRIPTED_BLOCK) || !buffer.len().is_multiple_of(SCRIPTED_BLOCK) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        self.file.write_all(buffer)?;
        self.probe.finished.fetch_add(1, Ordering::SeqCst);
        self.probe
            .finish_times
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Instant::now());
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl DurableWrite for ScriptedFile {
    fn sync_to_storage(&mut self) -> io::Result<()> {
        self.file.sync_all()
    }

    fn alignment(&self) -> WriteAlignment {
        WriteAlignment::Block(std::num::NonZeroUsize::new(SCRIPTED_BLOCK).expect("блок"))
    }

    fn write_mode(&self) -> FramesWriteMode {
        FramesWriteMode::Direct
    }
}

impl FramesStoragePort for ScriptedStorage {
    fn open_frames_sink(&self, path: &Path) -> io::Result<Box<dyn DurableWrite + Send>> {
        let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        Ok(Box::new(ScriptedFile {
            file,
            behavior: Arc::clone(&self.behavior),
            probe: Arc::clone(&self.probe),
        }))
    }
}
