//! Учёт того, что получила каждая запись: кадры, звук, чем кончилась.
//!
//! Инварианты:
//! * кадр принимается ровно один раз: повтор номера показа отбрасывается и считается, дыра в номерах считается;
//! * шкала «файла» в отчёте строго растёт (правило продукта, [`VideoSampleClock`]); вынужденный сдвиг считается;
//! * паузу вычитает рендер (метка уже на шкале файла);
//! * после закрытия отчёт не меняется; кадр после закрытия — дефект, он считается отдельно.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use video_output::VideoSampleClock;

const LOG_TARGET: &str = "desktop_platform::recorder";
/// Байт на один отсчёт PCM 16 бит.
const PCM16_BYTES_PER_SAMPLE: u64 = 2;

/// Принятый кадр записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceivedFrame {
    /// Номер показа у этого подключения кодера (тот же, что в журнале `encoder_present`).
    pub present_id: u32,
    /// Метка кадра: `CLOCK_BOOTTIME` за вычетом пауз, нс.
    pub pts_ns: i64,
    /// Метка на шкале файла: от первого кадра, мкс.
    pub file_pts_us: i64,
}

/// Чем кончилась сессия записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecordingState {
    /// Идёт (в том числе на паузе).
    #[default]
    Open,
    /// Файл опубликован.
    Finished,
    /// Прервана: старт не удался, сбой или сессия брошена; файла нет.
    Aborted,
}

/// Что получила одна сессия записи.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RecordingReport {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub state: RecordingState,
    /// Принятые кадры по порядку.
    pub frames: Vec<ReceivedFrame>,
    /// Сколько раз пришёл уже принятый (или более ранний) номер показа.
    pub repeated_frames: u64,
    /// Сколько номеров показа так и не пришло.
    pub missing_frames: u64,
    /// Сколько меток пришлось сдвинуть ради строгого роста шкалы файла.
    pub forced_pts_steps: u64,
    /// Кадры, пришедшие после закрытия сессии.
    pub frames_after_close: u64,
    /// Отсчёты звука на канал, полученные для дорожки AAC (у `.mov` звук идёт мимо сессии, прямо в муксер).
    pub audio_sample_frames: u64,
    pub audio_first_pts_us: Option<i64>,
    pub audio_last_pts_us: Option<i64>,
    /// Опубликованный файл.
    pub published_file: Option<PathBuf>,
}

impl RecordingReport {
    /// Длительность по шкале файла: метка последнего кадра, мкс.
    pub fn last_file_pts_us(&self) -> Option<i64> {
        self.frames.last().map(|frame| frame.file_pts_us)
    }

    /// Строка для журнала прогона. Путей в ней нет: журналы двух прогонов сравниваются.
    pub(super) fn summary(&self) -> String {
        format!(
            "{}x{} @ {}: принято кадров {}, длительность {} мкс, повторов {}, пропусков {}, сдвинутых меток {}, \
             после закрытия {}, отсчётов звука {}",
            self.width,
            self.height,
            self.fps,
            self.frames.len(),
            self.last_file_pts_us().unwrap_or(0),
            self.repeated_frames,
            self.missing_frames,
            self.forced_pts_steps,
            self.frames_after_close,
            self.audio_sample_frames,
        )
    }
}

/// Принять кадр или отбросить.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameDecision {
    Accept,
    /// Повтор или кадр после закрытия: сосчитан, в кодер не идёт.
    Drop,
}

#[derive(Debug, Default)]
struct LedgerState {
    report: RecordingReport,
    clock: VideoSampleClock,
    last_present_id: u32,
}

/// Учёт одной сессии: его делят сессия, поверхность (поток рендера), очередь звука и читатель отчётов.
#[derive(Debug)]
pub(super) struct Ledger {
    state: Mutex<LedgerState>,
}

impl Ledger {
    pub(super) fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            state: Mutex::new(LedgerState {
                report: RecordingReport {
                    width,
                    height,
                    fps,
                    ..RecordingReport::default()
                },
                ..LedgerState::default()
            }),
        }
    }

    pub(super) fn frame(&self, present_id: u32, pts_ns: i64) -> FrameDecision {
        let mut state = self.lock();
        if state.report.state != RecordingState::Open {
            state.report.frames_after_close += 1;
            tracing::warn!(target: LOG_TARGET, present_id, "кадр записи после закрытия сессии");
            return FrameDecision::Drop;
        }
        if present_id <= state.last_present_id {
            state.report.repeated_frames += 1;
            tracing::warn!(target: LOG_TARGET, present_id, "кадр записи пришёл повторно");
            return FrameDecision::Drop;
        }
        // Номера показов начинаются с единицы: всё, что перескочили, до приёмника не дошло.
        state.report.missing_frames += u64::from(present_id - state.last_present_id - 1);
        state.last_present_id = present_id;
        let file_pts_us = state.clock.file_pts_us(pts_ns / 1_000);
        state.report.forced_pts_steps = state.clock.forced_steps();
        state.report.frames.push(ReceivedFrame {
            present_id,
            pts_ns,
            file_pts_us,
        });
        FrameDecision::Accept
    }

    /// Кусок PCM 16 бит для дорожки AAC: считаем отсчёты и границы меток.
    pub(super) fn audio(&self, pcm_bytes: usize, channel_count: u16, pts_us: i64) {
        let mut state = self.lock();
        let bytes_per_sample_frame = PCM16_BYTES_PER_SAMPLE * u64::from(channel_count.max(1));
        state.report.audio_sample_frames += pcm_bytes as u64 / bytes_per_sample_frame;
        state.report.audio_first_pts_us.get_or_insert(pts_us);
        state.report.audio_last_pts_us = Some(pts_us);
    }

    pub(super) fn published(&self, file: PathBuf) {
        self.lock().report.published_file = Some(file);
    }

    /// Закрывает сессию исходом `outcome`. `Some(отчёт)` — закрыл именно этот вызов; повторное закрытие не меняет
    /// ничего (исход первого остаётся).
    pub(super) fn close(&self, outcome: RecordingState) -> Option<RecordingReport> {
        let mut state = self.lock();
        if state.report.state != RecordingState::Open {
            return None;
        }
        state.report.state = outcome;
        Some(state.report.clone())
    }

    pub(super) fn report(&self) -> RecordingReport {
        self.lock().report.clone()
    }

    fn lock(&self) -> MutexGuard<'_, LedgerState> {
        // Каждое изменение состояния завершено до снятия замка: чужая паника его не портит.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Читающая ручка: отчёты всех сессий записи этого запуска по порядку открытия.
#[derive(Debug, Clone, Default)]
pub struct RecordingLog {
    sessions: Arc<Mutex<Vec<Arc<Ledger>>>>,
}

impl RecordingLog {
    /// Снимок отчётов: идущая запись видна с тем, что принято на этот момент.
    pub fn reports(&self) -> Vec<RecordingReport> {
        self.lock().iter().map(|ledger| ledger.report()).collect()
    }

    pub(super) fn push(&self, ledger: Arc<Ledger>) {
        self.lock().push(ledger);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<Ledger>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
