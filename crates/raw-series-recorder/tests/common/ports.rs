//! Подставные порты платформы и общие мелочи стенда: чтение буфера (с управляемыми сбоями), место, часы,
//! тепло, описания камер, временный каталог.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_contract::ids::CameraId;
use camera_contract::raw_metadata::{CameraDescriptionSource, DescriptionError};
use raw_frame_stream::RawFrameLease;
use raw_series_recorder::{DatePort, FrameBytes, FrameBytesPort, FrameReadFailure, FreeSpaceError, FreeSpacePort};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::thermal::{HeadroomForecast, ThermalHeadroom, ThermalSource, ThermalSourceError, ThermalStatus};
use shell_contract::time_source::{SystemTimeSource, TimeReadError, TimeSource};

use super::camera::{BufferRegistry, ROW_STRIDE_BYTES};

/// Ворота: пока их не откроют, порт чтения стоит. Нужны, чтобы переполнение очереди было точным,
/// а не зависело от скорости машины.
#[derive(Default)]
pub struct ReadGate {
    permits: Mutex<usize>,
    changed: Condvar,
    enabled: AtomicBool,
    /// Сколько чтений сейчас стоят у ворот.
    blocked: AtomicUsize,
}

impl ReadGate {
    /// Включает ворота: каждое чтение ждёт разрешения.
    pub fn close(&self) {
        self.enabled.store(true, Ordering::SeqCst);
    }

    /// Разрешает ещё `reads` чтений.
    pub fn allow(&self, reads: usize) {
        *self.permits.lock().unwrap_or_else(PoisonError::into_inner) += reads;
        self.changed.notify_all();
    }

    /// Сколько чтений сейчас стоят у ворот.
    pub fn blocked_reads(&self) -> usize {
        self.blocked.load(Ordering::SeqCst)
    }

    /// Снимает ворота совсем.
    pub fn open_for_good(&self) {
        self.enabled.store(false, Ordering::SeqCst);
        self.changed.notify_all();
    }

    fn pass(&self) {
        if !self.enabled.load(Ordering::SeqCst) {
            return;
        }
        let mut permits = self.permits.lock().unwrap_or_else(PoisonError::into_inner);
        self.blocked.fetch_add(1, Ordering::SeqCst);
        while *permits == 0 && self.enabled.load(Ordering::SeqCst) {
            permits = self.changed.wait(permits).unwrap_or_else(PoisonError::into_inner);
        }
        self.blocked.fetch_sub(1, Ordering::SeqCst);
        *permits = permits.saturating_sub(1);
    }
}

/// Порт чтения буфера: достаёт байты кадра из реестра, умеет «ломаться» на выбранных кадрах.
pub struct FakeFrameBytes {
    registry: Arc<BufferRegistry>,
    pub gate: Arc<ReadGate>,
    /// Номера кадров потока, чьё чтение завершается ошибкой.
    pub failing_sequences: Arc<Mutex<HashSet<u64>>>,
    pub reads: Arc<AtomicUsize>,
    /// Номер кадра потока, на котором порт паникует (`u64::MAX` — нигде).
    pub panic_on_sequence: Arc<AtomicU64>,
    /// Кадры, на которых порт СНАЧАЛА отдаёт байты замыканию, а потом всё равно возвращает `Err`
    /// (нарушение контракта порта: «записано» и «ошибка» одновременно).
    pub error_after_visit_sequences: Arc<Mutex<HashSet<u64>>>,
    /// Сколько микросекунд «читает» порт каждый кадр (копия из маппинга камеры).
    pub port_delay_micros: Arc<AtomicU64>,
}

impl FakeFrameBytes {
    pub fn new(
        registry: Arc<BufferRegistry>,
        gate: Arc<ReadGate>,
        failing_sequences: Arc<Mutex<HashSet<u64>>>,
        reads: Arc<AtomicUsize>,
        panic_on_sequence: Arc<AtomicU64>,
        error_after_visit_sequences: Arc<Mutex<HashSet<u64>>>,
        port_delay_micros: Arc<AtomicU64>,
    ) -> Self {
        Self {
            registry,
            gate,
            failing_sequences,
            reads,
            panic_on_sequence,
            error_after_visit_sequences,
            port_delay_micros,
        }
    }
}

impl FrameBytesPort for FakeFrameBytes {
    fn with_frame_bytes(
        &self,
        lease: &RawFrameLease,
        visitor: &mut dyn FnMut(FrameBytes<'_>),
    ) -> Result<(), FrameReadFailure> {
        self.gate.pass();
        let delay = self.port_delay_micros.load(Ordering::SeqCst);
        if delay > 0 {
            std::thread::sleep(Duration::from_micros(delay));
        }
        self.reads.fetch_add(1, Ordering::SeqCst);
        let sequence = lease.passport().sequence.0;
        if self.panic_on_sequence.load(Ordering::SeqCst) == sequence {
            panic!("подставная паника порта на кадре {sequence}");
        }
        if self
            .failing_sequences
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&sequence)
        {
            return Err(FrameReadFailure {
                message: format!("подставной сбой чтения кадра {sequence}"),
            });
        }
        let bytes = self.registry.bytes_behind(lease).ok_or_else(|| FrameReadFailure {
            message: "буфер кадра не найден в реестре".to_owned(),
        })?;
        visitor(FrameBytes {
            bytes: &bytes,
            row_stride_bytes: ROW_STRIDE_BYTES,
            width: lease.passport().stream.buffer_size.width,
            height: lease.passport().stream.buffer_size.height,
        });
        if self
            .error_after_visit_sequences
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&sequence)
        {
            return Err(FrameReadFailure {
                message: format!("подставной сбой порта ПОСЛЕ чтения кадра {sequence}"),
            });
        }
        Ok(())
    }
}

pub struct FakeFreeSpace(pub Arc<AtomicU64>);

/// Значение «места» в [`FakeFreeSpace`], при котором порт отвечает ошибкой измерения.
pub const FREE_SPACE_UNMEASURABLE: u64 = u64::MAX;

impl FreeSpacePort for FakeFreeSpace {
    fn free_bytes(&self, _directory: &Path) -> Result<u64, FreeSpaceError> {
        match self.0.load(Ordering::SeqCst) {
            FREE_SPACE_UNMEASURABLE => Err(FreeSpaceError {
                message: "подставной порт места не измерил".to_owned(),
            }),
            bytes => Ok(bytes),
        }
    }
}

/// Дата, которая всегда одна и та же: метка начала сцены известна заранее.
pub struct FixedDate;

pub const CLOCK_BOOTTIME_NANOS: i64 = 9_000_000_000;
pub const CLOCK_UNIX_MILLIS: i64 = 1_795_000_000_000;

impl DatePort for FixedDate {
    fn unix_millis(&self) -> i64 {
        CLOCK_UNIX_MILLIS
    }
}

/// Часы стенда по умолчанию: сроки идут по настоящим часам, а метка `BOOTTIME` начала сцены известна заранее.
#[derive(Debug)]
pub struct FixedBoottimeTime;

impl TimeSource for FixedBoottimeTime {
    fn instant(&self) -> Instant {
        SystemTimeSource.instant()
    }

    fn monotonic(&self) -> Result<MonotonicNanos, TimeReadError> {
        SystemTimeSource.monotonic()
    }

    fn boottime(&self) -> Result<BoottimeNanos, TimeReadError> {
        Ok(BoottimeNanos::from_nanos(CLOCK_BOOTTIME_NANOS))
    }

    fn real_wait(&self, remaining: Duration) -> Duration {
        remaining
    }
}

pub struct CoolPhone;

impl ThermalSource for CoolPhone {
    fn current_status(&self) -> Result<ThermalStatus, ThermalSourceError> {
        Ok(ThermalStatus::Light)
    }

    fn headroom(&self, _forecast: HeadroomForecast) -> ThermalHeadroom {
        ThermalHeadroom::Measured(0.5)
    }
}

/// Описания камер: на каждую камеру — свои байты; камера из списка отказа описания не отдаёт.
#[derive(Default)]
pub struct FakeDescriptions {
    pub refused_cameras: Mutex<HashSet<String>>,
    pub requests: Mutex<Vec<String>>,
}

pub fn description_bytes_of(camera: &str) -> Vec<u8> {
    format!("camera-characteristics-of-{camera}").into_bytes()
}

impl CameraDescriptionSource for FakeDescriptions {
    fn full_description(&self, camera: &CameraId) -> Result<Vec<u8>, DescriptionError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(camera.as_str().to_owned());
        if self
            .refused_cameras
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(camera.as_str())
        {
            return Err(DescriptionError::Unavailable {
                camera: camera.clone(),
                reason: "подставной отказ".to_owned(),
            });
        }
        Ok(description_bytes_of(camera.as_str()))
    }
}

pub struct TestDir(PathBuf);

impl TestDir {
    pub fn new(label: &str) -> Self {
        Self::new_in(&std::env::temp_dir(), label)
    }

    /// Каталог внутри `base`: нужен, когда тесту важна настоящая файловая система (в `/tmp` бывает `tmpfs`).
    pub fn new_in(base: &Path, label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!("raw-series-recorder-{}-{label}-{unique}", std::process::id()));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    /// Каталоги внутри (серии).
    pub fn entries(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.0)
            .expect("прочитать каталог")
            .map(|entry| entry.expect("запись каталога").path())
            .collect()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
