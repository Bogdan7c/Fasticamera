//! Накопитель приёмника: каждый кадр записи, поставленный рендером на поверхность кодера, и шкала времени «файла».
//!
//! Как кадр сюда попадает: сессия отдаёт приложению свою поверхность ([`IntakeSurface`]), рендер строит на ней цель
//! кодера и после каждого удачного показа зовёт `PlatformWindow::frame_presented`. Пикселей никто не читает.
//!
//! Инварианты:
//! * кадр принимается ровно один раз: повтор номера показа отбрасывается и считается, дыра в номерах считается;
//! * метки «файла» строго растут (правило продукта, [`VideoSampleClock`]); вынужденный сдвиг считается;
//! * паузу вычитает рендер (метка уже на шкале файла), поэтому накопитель о паузах не знает;
//! * после закрытия отчёт не меняется; кадр после закрытия — дефект, он считается отдельно.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use shell_contract::surface::{PlatformWindow, PresentedFrame};
use video_output::VideoSampleClock;

const LOG_TARGET: &str = "desktop_platform::recorder";
/// Байт на один отсчёт PCM 16 бит: им кодеру AAC отдают звук.
const PCM16_BYTES_PER_SAMPLE: u64 = 2;

/// Принятый кадр записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReceivedFrame {
    /// Номер показа у этого подключения кодера (тот же, что в журнале `encoder_present`).
    pub present_id: u32,
    /// Метка, с которой кадр отдан кодеру: `CLOCK_BOOTTIME` за вычетом пауз, нс.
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
    /// Остановлена штатно.
    Finished,
    /// Прервана: старт не удался или сессия брошена.
    Aborted,
}

/// Что приёмник получил за одну сессию записи.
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
    /// Принятые отсчёты звука на канал (только дорожка AAC: у `.mov` звук идёт мимо сессии, прямо в муксер).
    pub audio_sample_frames: u64,
    pub audio_first_pts_us: Option<i64>,
    pub audio_last_pts_us: Option<i64>,
}

impl RecordingReport {
    /// Длительность по шкале файла: метка последнего кадра, мкс.
    pub fn last_file_pts_us(&self) -> Option<i64> {
        self.frames.last().map(|frame| frame.file_pts_us)
    }

    /// Строка для журнала прогона.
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

#[derive(Debug, Default)]
struct IntakeState {
    report: RecordingReport,
    clock: VideoSampleClock,
    last_present_id: u32,
}

/// Накопитель одной сессии: его делят сессия, поверхность (поток рендера), очередь звука и читатель отчётов.
#[derive(Debug)]
pub(super) struct FrameIntake {
    state: Mutex<IntakeState>,
}

impl FrameIntake {
    pub(super) fn new(width: u32, height: u32, fps: u32) -> Self {
        Self {
            state: Mutex::new(IntakeState {
                report: RecordingReport {
                    width,
                    height,
                    fps,
                    ..RecordingReport::default()
                },
                ..IntakeState::default()
            }),
        }
    }

    fn accept_frame(&self, frame: PresentedFrame) {
        let mut state = self.lock();
        if state.report.state != RecordingState::Open {
            state.report.frames_after_close += 1;
            tracing::warn!(target: LOG_TARGET, present_id = frame.present_id, "кадр записи после закрытия сессии");
            return;
        }
        if frame.present_id <= state.last_present_id {
            state.report.repeated_frames += 1;
            tracing::warn!(target: LOG_TARGET, present_id = frame.present_id, "кадр записи пришёл повторно");
            return;
        }
        // Номера показов начинаются с единицы: всё, что перескочили, до приёмника не дошло.
        state.report.missing_frames += u64::from(frame.present_id - state.last_present_id - 1);
        state.last_present_id = frame.present_id;
        let file_pts_us = state.clock.file_pts_us(frame.pts_ns / 1_000);
        state.report.forced_pts_steps = state.clock.forced_steps();
        state.report.frames.push(ReceivedFrame {
            present_id: frame.present_id,
            pts_ns: frame.pts_ns,
            file_pts_us,
        });
    }

    /// Кусок PCM 16 бит для дорожки AAC: кодировать нечем, считаем отсчёты и границы меток.
    pub(super) fn accept_audio(&self, pcm_bytes: usize, channel_count: u16, pts_us: i64) {
        let mut state = self.lock();
        let bytes_per_sample_frame = PCM16_BYTES_PER_SAMPLE * u64::from(channel_count.max(1));
        state.report.audio_sample_frames += pcm_bytes as u64 / bytes_per_sample_frame;
        state.report.audio_first_pts_us.get_or_insert(pts_us);
        state.report.audio_last_pts_us = Some(pts_us);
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

    fn lock(&self) -> MutexGuard<'_, IntakeState> {
        // Каждое изменение состояния завершено до снятия замка: чужая паника его не портит.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Поверхность кодера без окна: пикселей не читает, о каждом кадре сообщает накопителю.
pub(super) struct IntakeSurface {
    pub(super) intake: Arc<FrameIntake>,
}

impl PlatformWindow for IntakeSurface {
    fn raw_window(&self) -> NonNull<c_void> {
        // ПК-бэкенд строит цель кодера на `VK_EXT_headless_surface` и указатель не разыменовывает.
        NonNull::dangling()
    }

    fn frame_presented(&self, frame: PresentedFrame) {
        self.intake.accept_frame(frame);
    }
}

/// Читающая ручка приёмника: отчёты всех сессий записи этого запуска по порядку открытия.
#[derive(Debug, Clone, Default)]
pub struct RecordingLog {
    sessions: Arc<Mutex<Vec<Arc<FrameIntake>>>>,
}

impl RecordingLog {
    /// Снимок отчётов: идущая запись видна с тем, что принято на этот момент.
    pub fn reports(&self) -> Vec<RecordingReport> {
        self.lock().iter().map(|intake| intake.report()).collect()
    }

    pub(super) fn push(&self, intake: Arc<FrameIntake>) {
        self.lock().push(intake);
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Arc<FrameIntake>>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
