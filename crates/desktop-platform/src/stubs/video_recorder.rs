//! Запись видео на ПК: приёмник без кодека (`sim-08`).
//!
//! Приёмник стоит за портом записи `shell-contract`: принимает каждый кадр, отданный кодеру, ровно один раз, ведёт
//! шкалу времени файла и пишет в журнал прогона, но ничего не сжимает и файла не создаёт. Взвод, старт, пауза и
//! остановка записи в приложении идут настоящими путями; журнал «чёрный ящик» (`encoder_present`) пишет рендер, как на
//! телефоне. Аппаратный кодер встаёт за этот же порт в `sim-12`.
//!
//! Микрофон источника без звука — [`super::silent_audio`].
//!
//! * [`session`] — сессия записи (то, что на телефоне `MediaCodec` + `MediaMuxer`);
//! * [`intake`] — накопитель кадров и отчёты о записях.

mod intake;
mod session;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind};
use fasticamera::scene_platform::StatvfsFreeSpace;
use raw_series_recorder::FreeSpacePort;
use shell_contract::commands::{CommandOutcome, PlatformCommand};
use shell_contract::event::ShellEvent;
use shell_contract::permission::AudioPermission;
use shell_contract::surface::SurfaceGeneration;
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoOutputTarget, VideoRecorderFailure, VideoRecorderService, VideoRecorderSession,
    VideoRecorderSpec,
};

pub use intake::{ReceivedFrame, RecordingLog, RecordingReport, RecordingState};

use self::intake::FrameIntake;
use self::session::DesktopRecorderSession;
use super::refusal::{CommandRefusals, command_outcome_of};
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Ключ пометки «файл не пишется».
pub const FILE_NOT_WRITTEN_NOTICE_KEY: &str = "recording.file";
/// Текст пометки «файл не пишется».
pub const FILE_NOT_WRITTEN_NOTICE_TEXT: &str =
    "файл не пишется: на ПК нет кодека, кадры записи принимаются и считаются (аппаратный кодер — sim-12)";

/// Первый номер поколения поверхностей кодера: поколения экрана идут с единицы и с этими не пересекаются.
const ENCODER_SURFACE_GENERATION_BASE: u64 = 1_000_000;
/// Где считать свободное место, пока сборка не назвала свою папку: текущая папка процесса.
const DEFAULT_STORAGE_DIRECTORY: &str = ".";

/// Есть ли у настольной сборки источник звука: по нему выдаётся разрешение на микрофон.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Microphone {
    Absent,
    Present,
}

/// Сколько места под запись видит приложение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FreeSpace {
    /// Столько, сколько свободно на диске ПК.
    #[default]
    OfTheDisk,
    /// Всегда столько байт. Для прогонов, которые сравнивают: место на диске меняется само по себе, а приложение по
    /// нему решает, начинать ли запись и сколько минут показать.
    Declared(u64),
}

/// `VideoRecorderService` настольной сборки.
pub struct DesktopVideoRecorder {
    refusals: CommandRefusals,
    notices: Option<NoticeBoard>,
    microphone: Microphone,
    storage_directory: PathBuf,
    free_space: FreeSpace,
    recordings: RecordingLog,
    next_surface_generation: AtomicU64,
}

impl DesktopVideoRecorder {
    /// Приёмник без микрофона и доски пометок; свободное место — по текущей папке процесса.
    pub fn new(refusals: CommandRefusals) -> Self {
        Self {
            refusals,
            notices: None,
            microphone: Microphone::Absent,
            storage_directory: PathBuf::from(DEFAULT_STORAGE_DIRECTORY),
            free_space: FreeSpace::OfTheDisk,
            recordings: RecordingLog::default(),
            next_surface_generation: AtomicU64::new(ENCODER_SURFACE_GENERATION_BASE),
        }
    }

    /// Доска пометок источника: на ней появится «файл не пишется».
    #[must_use]
    pub fn with_notices(mut self, notices: NoticeBoard) -> Self {
        self.notices = Some(notices);
        self
    }

    /// Источник звука есть (вместе с ним сборка ставит настоящую службу захвата): разрешение на микрофон выдано.
    #[must_use]
    pub fn with_microphone(mut self) -> Self {
        self.microphone = Microphone::Present;
        self
    }

    /// Папка данных настольной сборки: по её диску приложение видит настоящее свободное место.
    #[must_use]
    pub fn with_storage_directory(mut self, directory: PathBuf) -> Self {
        self.storage_directory = directory;
        self
    }

    /// Сколько места видит приложение.
    #[must_use]
    pub fn with_free_space(mut self, free_space: FreeSpace) -> Self {
        self.free_space = free_space;
        self
    }

    /// Отчёты приёмника о записях этого запуска.
    pub fn recording_log(&self) -> RecordingLog {
        self.recordings.clone()
    }

    fn journal(&self) -> &RunJournal {
        self.refusals.journal()
    }

    /// Разрешение на микрофон и соответствующий ему исход для журнала.
    fn audio_permission(&self) -> (AudioPermission, StubOutcome, &'static str) {
        match self.microphone {
            Microphone::Present => (AudioPermission::Granted, StubOutcome::Granted, "звук даёт источник"),
            Microphone::Absent => (AudioPermission::Denied, StubOutcome::Denied, "нет микрофона"),
        }
    }

    fn raise_file_not_written(&self) {
        if let Some(notices) = &self.notices {
            notices.raise(Notice {
                key: NoticeKey::new(FILE_NOT_WRITTEN_NOTICE_KEY),
                kind: NoticeKind::Unavailable,
                text: FILE_NOT_WRITTEN_NOTICE_TEXT.to_owned(),
            });
        }
    }
}

impl VideoRecorderService for DesktopVideoRecorder {
    fn has_audio_permission(&self) -> bool {
        let (permission, journaled, detail) = self.audio_permission();
        self.journal()
            .record(StubService::Permissions, "has_audio_permission", detail, journaled);
        permission == AudioPermission::Granted
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        let (permission, journaled, detail) = self.audio_permission();
        let delivery = self.refusals.send_event(ShellEvent::AudioPermission(permission));
        let outcome = command_outcome_of(delivery);
        let journaled = if outcome == CommandOutcome::Queued {
            journaled
        } else {
            StubOutcome::Failed
        };
        self.journal()
            .record(StubService::Permissions, "request_audio_permission", detail, journaled);
        outcome
    }

    fn available_space_bytes(&self, target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        // Писать нечего, но приложение решает по свободному месту, начинать ли: отдаём настоящее значение диска
        // или объявленное прогоном.
        let wanted = match target {
            VideoOutputTarget::FilePath { path } => Path::new(path).parent().unwrap_or(Path::new("")),
            VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => &self.storage_directory,
        };
        // Папка записи может ещё не существовать: диск тот же, что у ближайшей существующей выше.
        let directory = wanted
            .ancestors()
            .find(|candidate| candidate.is_dir())
            .unwrap_or(Path::new(DEFAULT_STORAGE_DIRECTORY));
        let measured = match self.free_space {
            FreeSpace::OfTheDisk => StatvfsFreeSpace.free_bytes(directory),
            FreeSpace::Declared(bytes) => Ok(bytes),
        };
        let (detail, journaled) = match &measured {
            Ok(bytes) => (format!("{bytes} байт свободно"), StubOutcome::Done),
            Err(error) => (error.message.clone(), StubOutcome::Failed),
        };
        self.journal()
            .record(StubService::VideoRecorder, "available_space_bytes", &detail, journaled);
        measured.map_err(|error| VideoRecorderFailure::Platform { reason: error.message })
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        let intake = Arc::new(FrameIntake::new(spec.width, spec.height, spec.fps));
        let generation = SurfaceGeneration::new(self.next_surface_generation.fetch_add(1, Ordering::Relaxed));
        let opened = DesktopRecorderSession::new(Arc::clone(&intake), self.journal().clone(), generation, spec.audio);
        let detail = format!(
            "{}x{} @ {} кадров/с, дорожка {:?}",
            spec.width, spec.height, spec.fps, spec.audio
        );
        let journaled = if opened.is_ok() {
            StubOutcome::Accepted
        } else {
            StubOutcome::Failed
        };
        self.journal()
            .record(StubService::VideoRecorder, "open", &detail, journaled);
        let session = opened?;
        self.recordings.push(intake);
        self.raise_file_not_written();
        Ok(Box::new(session))
    }

    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        let detail = match mic_usage {
            ForegroundMicUsage::CameraOnly => "только камера",
            ForegroundMicUsage::CameraAndMicrophone => "камера и микрофон",
        };
        self.refusals.refuse(
            StubService::VideoRecorder,
            "start_foreground_service",
            detail,
            PlatformCommand::StartVideoForegroundService,
            "службы переднего плана на ПК нет",
        )
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        self.refusals.refuse(
            StubService::VideoRecorder,
            "stop_foreground_service",
            "",
            PlatformCommand::StopVideoForegroundService,
            "службы переднего плана на ПК нет",
        )
    }
}
