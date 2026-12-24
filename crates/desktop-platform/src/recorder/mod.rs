//! Запись видео на ПК (`sim-12`): за портом `shell-contract` стоит аппаратный кодер — `ffmpeg` отдельным процессом.
//!
//! Путь кадра: рендер отдаёт готовый кадр байтами ([`ReadyFrameReceiver`](shell_contract::ready_frame)) → очередь →
//! stdin `ffmpeg` → поток Annex B → пакеты `VideoEncodedPacket` → муксер приложения пишет файл в черновик, который
//! дала сессия → черновик публикуется жёсткой ссылкой. Звук `.mp4` идёт вторым процессом (PCM → AAC), LPCM `.mov`
//! пишет муксер сам, мимо сессии. Системного муксера на ПК нет: `.mp4` тоже собирает муксер приложения.
//!
//! * [`config`] — настройки кодера;
//! * [`command`] — команды `ffmpeg`; [`probe`] — проба кодера перед записью;
//! * [`process`] — внешний процесс и его трубы;
//! * [`bitstream`], [`adts`] — нарезка потоков кодеров;
//! * [`video_stream`], [`audio_stream`] (и [`pcm_timeline`]) — пакеты и их метки, порядок в пошаговом прогоне;
//! * [`session`] — сессия записи и поверхность кодера; [`report`] — учёт принятого;
//! * [`packet_journal`] — запись `encoder_output` в «чёрный ящик».
//!
//! Микрофон источника без звука — [`crate::stubs::silent_audio`].

mod adts;
mod audio_stream;
mod bitstream;
mod command;
pub mod config;
mod outbox;
mod packet_journal;
mod pcm_timeline;
mod probe;
mod process;
mod report;
mod session;
mod video_stream;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use camera_source::{Notice, NoticeBoard, NoticeKey, NoticeKind};
use fasticamera::scene_platform::StatvfsFreeSpace;
use frame_journal::JournalSink;
use raw_series_recorder::FreeSpacePort;
use shell_contract::commands::{CommandOutcome, PlatformCommand};
use shell_contract::event::ShellEvent;
use shell_contract::permission::AudioPermission;
use shell_contract::ready_frame::{ReadyFrameRequest, WhenBuffersAreTaken};
use shell_contract::surface::SurfaceGeneration;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::turns;
use shell_contract::video_recorder::{
    ForegroundMicUsage, PacketJournalBackend, SystemMuxerAvailability, VideoAudioTrackSpec, VideoOutputTarget,
    VideoRecorderFailure, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec,
};

pub use config::{DesktopRecorderConfig, RecorderConfigError, VideoEncoderChoice};
pub use report::{ReceivedFrame, RecordingLog, RecordingReport, RecordingState};

use self::audio_stream::{AudioStream, AudioTrackFormat};
use self::command::VideoStreamFormat;
use self::packet_journal::{JournalPorts, PacketJournal};
use self::report::Ledger;
use self::session::{DesktopRecorderSession, Intake, Output, PublishedAddress, SessionParts};
use self::video_stream::{Pacing, VideoStream};
use crate::draft_file::DraftFile;
use crate::run_journal::{RunJournal, StubOutcome, StubService};
use crate::stubs::refusal::{CommandRefusals, command_outcome_of};

/// Ключ пометки «кодер не открылся».
pub const ENCODER_NOTICE_KEY: &str = "recording.encoder";
/// Ключ пометки «файл собран своим муксером».
pub const MUXER_NOTICE_KEY: &str = "recording.muxer";
/// Текст пометки «файл собран своим муксером».
pub const MUXER_NOTICE_TEXT: &str = "файл .mp4 собран муксером приложения: системного муксера на ПК нет";

/// Первый номер поколения поверхностей кодера: поколения экрана идут с единицы и с этими не пересекаются.
const ENCODER_SURFACE_GENERATION_BASE: u64 = 1_000_000;
/// Куда служба пишет файлы.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecorderDirectories {
    /// Склад роликов и снимков владельца: сюда идёт кнопка записи. Существующий файл не перезаписывается.
    pub media: PathBuf,
    /// Рабочая папка приложения: относительные пути сценариев считаются от неё (на телефоне — личная папка пакета).
    pub private: PathBuf,
}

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
    config: DesktopRecorderConfig,
    notices: Option<NoticeBoard>,
    microphone: Microphone,
    directories: RecorderDirectories,
    free_space: FreeSpace,
    packet_journal: Option<JournalPorts>,
    recordings: RecordingLog,
    next_surface_generation: AtomicU64,
}

impl DesktopVideoRecorder {
    /// Служба без микрофона, доски пометок и «чёрного ящика»; файлы — в папках `directories`, свободное место — на их диске.
    pub fn new(refusals: CommandRefusals, config: DesktopRecorderConfig, directories: RecorderDirectories) -> Self {
        Self {
            refusals,
            config,
            notices: None,
            microphone: Microphone::Absent,
            directories,
            free_space: FreeSpace::OfTheDisk,
            packet_journal: None,
            recordings: RecordingLog::default(),
            next_surface_generation: AtomicU64::new(ENCODER_SURFACE_GENERATION_BASE),
        }
    }

    /// Доска пометок источника: на ней видно, почему кодер не открылся.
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

    /// Сколько места видит приложение.
    #[must_use]
    pub fn with_free_space(mut self, free_space: FreeSpace) -> Self {
        self.free_space = free_space;
        self
    }

    /// Куда писать записи `encoder_output` и по каким часам.
    #[must_use]
    pub fn with_packet_journal(mut self, sink: JournalSink, time: SharedTimeSource) -> Self {
        self.packet_journal = Some(JournalPorts { sink, time });
        self
    }

    /// Отчёты о записях этого запуска.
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

    fn notice(&self, key: &str, kind: NoticeKind, text: String) {
        if let Some(notices) = &self.notices {
            notices.raise(Notice {
                key: NoticeKey::new(key),
                kind,
                text,
            });
        }
    }

    /// Открывает кодеры и черновик файла. `Err` — причина отказа человеческими словами; ни файла, ни процессов после
    /// отказа не остаётся.
    fn start_session(&self, spec: &VideoRecorderSpec) -> Result<DesktopRecorderSession, String> {
        let audio_format = match spec.audio {
            VideoAudioTrackSpec::ExternalMovLpcm { .. } => None,
            VideoAudioTrackSpec::ExternalRustMp4Aac {
                sample_rate_hz,
                channel_count,
                bitrate_bps,
            } => Some(AudioTrackFormat {
                sample_rate_hz,
                channel_count,
                bitrate_bps,
            }),
            VideoAudioTrackSpec::Disabled
            | VideoAudioTrackSpec::Aac { .. }
            | VideoAudioTrackSpec::AacExternalPcm { .. } => {
                return Err("дорожка для системного муксера, а его на ПК нет".to_owned());
            }
        };
        let format = VideoStreamFormat::of(spec)?;
        probe::ensure_encodable(&self.config, &format)?;
        let (draft, file) = self.create_draft(&spec.target)?;

        let stepped = turns::driven_by_steps();
        let pacing = |lead: u32| {
            if stepped {
                Pacing::Stepped {
                    lead: u64::from(lead),
                    wait: self.config.packet_wait(),
                }
            } else {
                Pacing::Live
            }
        };
        let video = VideoStream::start(&self.config, &format, pacing(self.config.packet_lead_frames.get()))?;
        let audio = audio_format
            .map(|track| {
                let pacing = pacing(self.config.audio_packet_lead_samples.get());
                AudioStream::start(&self.config, track, pacing).map(Arc::new)
            })
            .transpose()?;

        let ledger = Arc::new(Ledger::new(spec.width, spec.height, spec.fps));
        let intake = Arc::new(Intake {
            ledger: Arc::clone(&ledger),
            video,
            audio,
            request: ReadyFrameRequest {
                pixels: format.pixels(),
                matrix: format.matrix(),
                buffers: self.config.frame_buffers,
                // Живой темп кадры роняет, как телефон; пошаговый прогон ждёт, иначе повтор не сошёлся бы.
                when_taken: if stepped {
                    WhenBuffersAreTaken::WaitAtMost(self.config.buffer_wait())
                } else {
                    WhenBuffersAreTaken::SkipFrame
                },
            },
            width: spec.width,
            height: spec.height,
        });
        self.recordings.push(ledger);
        Ok(DesktopRecorderSession::new(SessionParts {
            intake,
            output: Output { draft, file },
            address: PublishedAddress::of(&spec.target),
            surface_generation: SurfaceGeneration::new(self.next_surface_generation.fetch_add(1, Ordering::Relaxed)),
            audio_channel_count: audio_format.map_or(0, |track| track.channel_count),
            aac_priming_samples: self.config.aac_priming_samples.get(),
            journal: self.journal().clone(),
            packets: PacketJournal::of(self.packet_journal.as_ref(), spec),
        }))
    }

    fn create_draft(&self, target: &VideoOutputTarget) -> Result<(DraftFile, std::fs::File), String> {
        let created = match target {
            VideoOutputTarget::MediaStore {
                display_name,
                relative_path,
                ..
            } => DraftFile::create(&self.directories.media, relative_path, display_name),
            VideoOutputTarget::FilePath { path } => DraftFile::create_at(&self.directories.private.join(path)),
            VideoOutputTarget::SafTree { .. } => return Err("папок SAF на ПК нет".to_owned()),
        };
        created.map_err(|error| format!("черновик ролика не создан: {error}"))
    }

    /// Папка, диск которой спрашивать о свободном месте.
    fn directory_of(&self, target: &VideoOutputTarget) -> Result<PathBuf, String> {
        let wanted = match target {
            VideoOutputTarget::FilePath { path } => {
                let file = self.directories.private.join(path);
                file.parent()
                    .map_or_else(|| self.directories.private.clone(), Path::to_owned)
            }
            VideoOutputTarget::MediaStore { relative_path, .. } => self.directories.media.join(relative_path),
            VideoOutputTarget::SafTree { .. } => return Err("папок SAF на ПК нет".to_owned()),
        };
        // Папка записи может ещё не существовать: диск тот же, что у ближайшей существующей выше.
        Ok(wanted
            .ancestors()
            .find(|candidate| candidate.is_dir())
            .unwrap_or(&self.directories.private)
            .to_owned())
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
        let measured = self.directory_of(target).and_then(|directory| match self.free_space {
            FreeSpace::OfTheDisk => StatvfsFreeSpace.free_bytes(&directory).map_err(|error| error.message),
            FreeSpace::Declared(bytes) => Ok(bytes),
        });
        let (detail, journaled) = match &measured {
            Ok(bytes) => (format!("{bytes} байт свободно"), StubOutcome::Done),
            Err(reason) => (reason.clone(), StubOutcome::Failed),
        };
        self.journal()
            .record(StubService::VideoRecorder, "available_space_bytes", &detail, journaled);
        measured.map_err(|reason| VideoRecorderFailure::Platform { reason })
    }

    fn system_muxer(&self) -> SystemMuxerAvailability {
        SystemMuxerAvailability::Unavailable
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        let detail = format!(
            "{}x{} @ {} кадров/с, {:?} {:?}, дорожка {:?}",
            spec.width, spec.height, spec.fps, spec.codec, spec.color, spec.audio
        );
        match self.start_session(spec) {
            Ok(session) => {
                self.journal()
                    .record(StubService::VideoRecorder, "open", &detail, StubOutcome::Accepted);
                if let Some(notices) = &self.notices {
                    notices.clear(&NoticeKey::new(ENCODER_NOTICE_KEY));
                }
                if spec.packet_journal_backend == PacketJournalBackend::RustMp4 {
                    self.notice(
                        MUXER_NOTICE_KEY,
                        NoticeKind::NotComparable,
                        MUXER_NOTICE_TEXT.to_owned(),
                    );
                }
                Ok(Box::new(session))
            }
            Err(reason) => {
                let detail = format!("{detail}: {reason}");
                self.journal()
                    .record(StubService::VideoRecorder, "open", &detail, StubOutcome::Failed);
                self.notice(ENCODER_NOTICE_KEY, NoticeKind::Unavailable, reason.clone());
                Err(VideoRecorderFailure::EncoderStartFailed { reason })
            }
        }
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
