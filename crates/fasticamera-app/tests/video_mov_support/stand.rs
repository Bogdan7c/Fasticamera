//! Стенд записи: настоящая видеоцепочка на GPU (RADV, headless) с подставной камерой → настоящий поток кадров с
//! журналом → подача в кодер → подставная сессия кодера → настоящий `MovActiveEncoder` → файл `.mov`, плюс настоящий
//! `JournalService` с записью журнала. Сценарии управляют кадрами камеры, паузами и «занятостью» кодера; стенд только
//! собирает цепочку и доводит её до закрытых файлов.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fasticamera::flight_recorder::MuxPacketJournal;
use fasticamera::video_recording::mov_session::{MovActiveEncoder, MovSessionParams, RustMuxAudioKind};
use frame_journal::record::MuxerBackend;
use render_loop::backend::DisplayBackend as _;
use render_loop::config::{
    DisplayColorConfig, DisplayPresentTiming, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{
    PausedOffset, RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeSinkDiagnostics, VideoProbeTargetExtent,
};
use shell_contract::video_recorder::VideoOutputTarget;
use shell_contract::video_recorder::VideoRecorderSession as _;
use video_contract::{ContainerFormat, VideoCodec, VideoColorProfile, VideoFps};
use video_output::SeekableFdWriter;
use video_output::{ActiveVideoEncoder as _, EncoderFinishStats};

use super::hevc::{CLIP_HEIGHT, CLIP_WIDTH, ClipSize, HevcClip, generate_clip_sized};
use super::journal::{ClosedJournal, JournalMode, StandJournal};
use super::session::PacketsFromEncoderLog;
use super::slow_writer::{SLOW_WRITER_BUFFER_BYTES, SampleStall, SlowSampleWriter, StallProbe};
use crate::video_path_rig::writer_backpressure::UnmergedPacketLimit;
use crate::video_path_rig::{
    EncoderBusyGate, EncoderLog, RecordingSink, RenderWithVideoSteps as _, arm_and_attach_sink, arm_spec,
    stop_and_disarm, wake_until_viewfinder_queue_is_empty,
};
use crate::viewfinder_rig::{ViewfinderBench, flush_encoder_presents, frame_timestamp, neutral_gray, offer, timing};
use fasticamera::flight_recorder::JournalTime;

/// Цель подставного кодера: размер клипа HEVC.
pub const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent {
    width: CLIP_WIDTH,
    height: CLIP_HEIGHT,
};

/// Имя видеофайла записи: журнал называется по нему (`clip.journal.jsonl`).
pub const VIDEO_FILE_NAME: &str = "clip.mov";

/// Срок остановки муксера: в норме остановка занимает миллисекунды, предел только от зависания.
const MUXER_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

static NEXT_SCRATCH_ID: AtomicU64 = AtomicU64::new(0);

/// Каталог сценария: файлы видео и журнала; удаляется вместе с прогоном.
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "fasticamera-mov-e2e-{label}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("каталог сценария создаётся");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("каталог сценария не удалён: {error}");
        }
    }
}

/// Кто занимается показом экрана в сценарии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenLoad {
    /// Обычный экран: показ успевает за кадрами.
    Idle,
    /// Тест держит GPU занятым (`GpuBurner`): показ после `AfterGpuDone` пропускает такты. Импорт кадров без GPU.
    SlowScreen,
}

/// Описание сценария запуска.
#[derive(Debug, Clone, Copy)]
pub struct StandSetup {
    pub label: &'static str,
    pub journal: JournalMode,
    pub frames: usize,
    pub screen: ScreenLoad,
}

fn bench_config(display_present: DisplayPresentTiming) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        video_path_ab: VideoPathAbConfig {
            display_present,
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

/// Единая видеоцепочка: картинка «для показа» знает, какой кадр камеры в ней лежит.
fn unified_spec(extent: VideoProbeTargetExtent) -> VideoArmSpec {
    arm_spec(
        extent,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

/// Итог закрытой записи: оба файла готовы, видеоцепочка остановлена.
pub struct RecordingRun {
    /// `(present_id, pts_ns)` каждого кадра, принятого подставным кодером, по порядку показов.
    pub presented: Vec<(u32, i64)>,
    /// Счётчики видеопробы на конец записи (потери, компоновки).
    pub probe: VideoProbeSinkDiagnostics,
    /// Итог остановки муксера.
    pub mux_stats: EncoderFinishStats,
    pub video_path: PathBuf,
    /// Закрытый журнал; `None` у выключенного журнала.
    pub journal: Option<ClosedJournal>,
    pub journal_directory: PathBuf,
    /// Клип, которым кормили муксер: размер пакета в журнале (`size_bytes`) — размер ЕГО кадра в Annex B.
    pub clip: Arc<HevcClip>,
    _scratch: Scratch,
}

impl RecordingRun {
    /// Числа, которые обязаны совпасть у запусков с включённым и выключенным журналом.
    pub fn deterministic_counters(&self) -> [u64; 6] {
        [
            self.probe.frames_composed,
            self.probe.drops_camera_lost,
            self.probe.drops_queue_overflow,
            self.probe.drops_encoder_busy,
            self.probe.drops_render_not_live,
            self.probe.drops_encoder_error,
        ]
    }
}

/// Окно паузы сценария: кадры `first_paused..first_after` приходят, но в файл не идут.
#[derive(Debug, Clone, Copy)]
pub struct PauseWindow {
    pub first_paused: usize,
    pub first_after: usize,
}

/// Что в стенде можно менять сверх сценария: размер цепочки и слои журнала. Умолчание — как у прежних сценариев.
#[derive(Debug, Clone, Copy)]
pub struct StandVariant {
    /// Размер клипа, он же цель кодера и выход цепочки.
    pub clip: ClipSize,
    /// Слои журнала, включённые на старте записи.
    pub layers: frame_journal::LayerSet,
    /// Сторона сетки зон сводок.
    pub grid_side: frame_journal::SummaryGridSide,
}

impl Default for StandVariant {
    fn default() -> Self {
        Self {
            clip: ClipSize::DEFAULT,
            layers: frame_journal::LayerSet::empty(),
            grid_side: frame_journal::SummaryGridSide::DEFAULT,
        }
    }
}

/// Что стенд делает с записью пакетов в файл.
#[derive(Debug, Clone, Copy, Default)]
pub enum StorageBehaviour {
    /// Обычный файл через штатный `MovActiveEncoder::start`.
    #[default]
    Normal,
    /// Файл через медленного писателя: одна запись сэмпла зависает (`MovActiveEncoder::start_with_writer`).
    SlowSample(SampleStall),
    /// Тот же путь и тот же писатель с мелким буфером, но запись не зависает: контрольный прогон, где от сценария с
    /// зависанием отличается только сама задержка.
    SampleWriterWithoutStall,
}

/// Когда подставной кодер отвечает «занят» из-за записи.
#[derive(Debug, Clone, Copy, Default)]
pub enum EncoderBackpressure {
    /// Не отвечает: «занят» бывает только по сценарию теста (ворота).
    #[default]
    Off,
    /// «Занят», пока неслитых пакетов (выдано кодером, не забрано потоком записи) больше `max_unmerged_packets`.
    WhenWriterFallsBehind { max_unmerged_packets: usize },
}

/// Запись пакетов сверх обычного сценария: поведение файла и обратное давление на кодер.
#[derive(Debug, Clone, Copy, Default)]
pub struct WriterSetup {
    pub storage: StorageBehaviour,
    pub backpressure: EncoderBackpressure,
}

/// Запускает муксер поверх файла сессии через [`SlowSampleWriter`] (`stall = None` — без задержки). Ручка наблюдения за
/// зависанием кладётся в `stall_probe`.
fn start_through_sample_writer(
    mut session: PacketsFromEncoderLog,
    stall: Option<SampleStall>,
    params: MovSessionParams,
    stall_probe: &mut Option<StallProbe>,
) -> Result<MovActiveEncoder, video_output::VideoEncoderPortError> {
    let output_file = session
        .take_mov_output_file()
        .expect("сессия стенда отдаёт выходной файл");
    let probe = StallProbe::default();
    *stall_probe = Some(probe.clone());
    MovActiveEncoder::start_with_writer(
        Box::new(session),
        SeekableFdWriter::with_capacity(
            SLOW_WRITER_BUFFER_BYTES,
            SlowSampleWriter::new(output_file, stall, probe),
        ),
        params,
        None,
        Arc::new(Mutex::new(None)),
    )
}

/// Собранная цепочка записи.
pub struct MovStand {
    pub bench: ViewfinderBench,
    pub log: Arc<Mutex<EncoderLog>>,
    pub busy_gate: EncoderBusyGate,
    encoder: Box<MovActiveEncoder>,
    journal: StandJournal,
    scratch: Scratch,
    video_path: PathBuf,
    clip: Arc<HevcClip>,
    stall_probe: Option<StallProbe>,
    next_wake: u64,
    pub total_frames: usize,
}

impl MovStand {
    /// Собирает и запускает запись. `None` — GPU осознанно пропущен (рядом выведена строка `SKIP`).
    pub fn start(setup: StandSetup) -> Option<Self> {
        Self::start_with(setup, StandVariant::default())
    }

    /// То же с размером цепочки и слоями журнала по `variant`.
    pub fn start_with(setup: StandSetup, variant: StandVariant) -> Option<Self> {
        Self::start_with_writer(setup, variant, WriterSetup::default())
    }

    /// То же, плюс поведение записи пакетов в файл и обратное давление записи на кодер по `writer`.
    pub fn start_with_writer(setup: StandSetup, variant: StandVariant, writer: WriterSetup) -> Option<Self> {
        let scratch = Scratch::new(setup.label);
        let clip: Arc<HevcClip> =
            Arc::new(generate_clip_sized(scratch.path(), variant.clip).expect("HEVC-клип для стенда"));
        let encoder_extent = VideoProbeTargetExtent {
            width: variant.clip.width,
            height: variant.clip.height,
        };
        let journal_directory = scratch.path().join("flight-recorder");
        let journal = StandJournal::with_layers(&journal_directory, setup.journal, variant.layers, variant.grid_side);
        let sink = journal.sink();

        let (display_present, scene) = match setup.screen {
            ScreenLoad::Idle => (DisplayPresentTiming::default(), neutral_gray()),
            ScreenLoad::SlowScreen => (DisplayPresentTiming::AfterGpuDone, neutral_gray()),
        };
        let config = bench_config(display_present);
        let bench = match setup.screen {
            ScreenLoad::Idle => ViewfinderBench::start_with_journal(&config, scene, setup.frames, sink.clone()),
            ScreenLoad::SlowScreen => {
                ViewfinderBench::start_with_prebuilt_import_and_journal(&config, scene, setup.frames, sink.clone())
            }
        };
        let Some(mut bench) = bench else {
            eprintln!("SKIP: нет GPU (сценарий `{}`)", setup.label);
            return None;
        };
        // Журнал потока кадров подключает владелец потока (в продукте — `raw_stream_wiring`): до первого кадра.
        assert_eq!(
            bench.stream.attach_journal(sink.clone()),
            raw_frame_stream::JournalAttachment::Attached,
            "журнал потока кадров подключился"
        );
        // Запись журнала начинается ДО первого кадра: в предысторию ничего не попадает.
        journal.begin_mov_recording(VIDEO_FILE_NAME, 60.0, variant.clip);

        let (recording_sink, log) = RecordingSink::new(bench.backend.context(), encoder_extent, Vec::new());
        let busy_gate = recording_sink.busy_gate();
        let video_path = scratch.path().join(VIDEO_FILE_NAME);
        let session = PacketsFromEncoderLog::new(Arc::clone(&clip), Arc::clone(&log), video_path.clone())
            .with_drain_journal(sink.clone());
        let recording_sink = match writer.backpressure {
            EncoderBackpressure::Off => recording_sink,
            EncoderBackpressure::WhenWriterFallsBehind { max_unmerged_packets } => recording_sink
                .with_writer_backpressure(UnmergedPacketLimit::new(max_unmerged_packets, session.packets_taken())),
        };
        let params = MovSessionParams {
            container: ContainerFormat::Mov,
            target: VideoOutputTarget::FilePath {
                path: video_path.to_string_lossy().into_owned(),
            },
            codec: VideoCodec::Hevc,
            width: variant.clip.width,
            height: variant.clip.height,
            fps: 60,
            orientation_hint_degrees: 0,
            color: VideoColorProfile::Sdr8Rec709,
            hdr_peak_nits: 1000,
            sample_rate_hz: 48_000,
            channel_count: 2,
            audio_kind: RustMuxAudioKind::None,
            packet_journal: MuxPacketJournal::new(sink, MuxerBackend::RustMov, JournalTime::default()),
        };
        let mut stall_probe = None;
        let encoder = match writer.storage {
            StorageBehaviour::Normal => {
                MovActiveEncoder::start(Box::new(session), params, None, Arc::new(Mutex::new(None)))
            }
            StorageBehaviour::SlowSample(stall) => {
                start_through_sample_writer(session, Some(stall), params, &mut stall_probe)
            }
            StorageBehaviour::SampleWriterWithoutStall => {
                start_through_sample_writer(session, None, params, &mut stall_probe)
            }
        }
        .expect("муксер .mov запустился");
        arm_and_attach_sink(
            &mut bench.backend,
            unified_spec(encoder_extent),
            Box::new(recording_sink),
            RecordBoundary::from_nanos(frame_timestamp(0)),
        );
        Some(Self {
            bench,
            log,
            busy_gate,
            encoder: Box::new(encoder),
            journal,
            scratch,
            video_path,
            clip,
            stall_probe,
            next_wake: 0,
            total_frames: setup.frames,
        })
    }

    /// Наблюдение за зависшей записью; `None` — сценарий без медленной записи.
    pub fn stall_probe(&self) -> Option<&StallProbe> {
        self.stall_probe.as_ref()
    }

    /// Камера присылает кадр `index` (метка сенсора — функция номера; номер кадра камеры — `index + 1`).
    pub fn camera_delivers(&self, index: usize) {
        offer(
            &self.bench.stream,
            self.bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("индекс") + 1,
            &self.bench.returned,
        );
    }

    /// Одно пробуждение потока: шаги видео и кадр показа.
    pub fn wake(&mut self) {
        self.bench.backend.render_with_video_steps(timing(self.next_wake));
        self.next_wake += 1;
    }

    /// Пробуждение и ожидание, пока поток разберёт очередь до конца («поток успевает» = очередь пуста).
    pub fn wake_and_catch_up(&mut self) {
        self.wake();
        let Self { bench, next_wake, .. } = self;
        wake_until_viewfinder_queue_is_empty(&bench.stream, || {
            bench.backend.render_with_video_steps(timing(*next_wake));
            *next_wake += 1;
        });
    }

    /// Пауза записи с границей на кадре `index`.
    pub fn pause_at_frame(&mut self, index: usize) {
        let at = RecordBoundary::from_nanos(frame_timestamp(index));
        assert_eq!(
            self.bench
                .backend
                .apply_video_probe_command(VideoProbeCommand::Pause { at }),
            VideoProbeCommandOutcome::Applied
        );
    }

    /// Возобновление с кадра `index`: сдвиг ровно на окно паузы (кадры `paused_from..index`).
    pub fn resume_at_frame(&mut self, index: usize, paused_from: usize) {
        let at = RecordBoundary::from_nanos(frame_timestamp(index));
        let paused_offset = PausedOffset::from_nanos(frame_timestamp(index) - frame_timestamp(paused_from));
        assert_eq!(
            self.bench
                .backend
                .apply_video_probe_command(VideoProbeCommand::Resume { at, paused_offset }),
            VideoProbeCommandOutcome::Applied
        );
    }

    /// Дописывает запись: GPU доделывает отправленное и кодер получает последние картинки, видеоцепочка
    /// останавливается, закрываются файл `.mov` и журнал. Лишнего тика экрана не делает: иначе последний кадр был
    /// бы показан дважды, и инструмент справедливо назвал бы это повтором кадра.
    pub fn finish_steady(mut self) -> RecordingRun {
        flush_encoder_presents(&mut self.bench.backend, frame_timestamp(self.total_frames));
        self.close()
    }

    /// Закрывает запись без дополнительных пробуждений (сценарий уже довёл кадры до кодера сам).
    pub fn close(mut self) -> RecordingRun {
        let probe = self
            .bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("диагностика видоискателя")
            .video_probe;
        stop_and_disarm(
            &mut self.bench.backend,
            RecordBoundary::from_nanos(frame_timestamp(self.total_frames - 1)),
        );
        self.bench.finish();
        // Показы кодера закончились: муксер дочитывает пакеты и закрывает файл.
        let presented = self.log.lock().expect("журнал кодера").presented.clone();
        let mux_stats = self.encoder.finish(MUXER_FINISH_TIMEOUT).expect("муксер закрыл файл");
        // Журнал закрывается ПОСЛЕ файла: последние записи пакетов уже в очереди.
        let journal = self.journal.end_recording();
        RecordingRun {
            presented,
            probe,
            mux_stats,
            video_path: self.video_path,
            journal,
            journal_directory: self.journal.directory().to_path_buf(),
            clip: self.clip,
            _scratch: self.scratch,
        }
    }
}
