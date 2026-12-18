//! Сквозные хост-тесты продуктового оркестратора видеозаписи (`ProductVideoRecorder`).
//!
//! Проверяют:
//! * полный цикл `Start → Pause → Resume → Stop` с правильным порядком звука (`start` до `open`,
//!   `stop` ПОСЛЕ `finish`), `ForegroundService` (`begin` до `open`, `end` ПОСЛЕ `finish`),
//!   монотонным вычетом паузы и подавлением лишней хаптики (`SuppressedByRecording`);
//! * фото во время видеозаписи (`HEIF` и `JPEG`) с публикацией в `MediaStore` и `0` потерь видео;
//! * аварийное автосохранение `A2` при `ShellEvent::Paused` через [`EventRouter`] + [`VideoInterruptSignal`];
//! * отказ старта при малом свободном месте (`≤ 1 ГиБ`).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use fasticamera::gpu_services::{RenderObservation, RenderStatusSource, ValidationState};
use fasticamera::viewfinder_control::{ControlDelivery, RenderAdjustment, RenderControl};
use render_loop::pacing::{PacingSnapshot, PacingVerdict};
use render_loop::still::StillCommandLog;
use render_loop::thread::{
    AdpfCommandLog, AdpfDiagnostics, BackendHealth, PresentTargetCommandLog, PresentTargetDiagnostics, RenderState,
    RenderStatus, ScreenWakeStatus,
};
use render_loop::viewfinder::{
    DualCamRenderConfig, StabilizationRequest, VideoArmSpec, VideoProbeCommand, VideoProbeCommandKind,
    VideoProbeCommandLog, VideoProbeCommandOutcome, VideoStabilizationAttachConfig, VideoStillCaptureResult,
    VideoStillFormat, VideoStillKind, VideoStillPixels, ViewfinderCommand, ViewfinderCommandLog,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::commands::{CommandOutcome, FrameRate, FrameRateOutcome, ScreenWake, ShellCommands};
use shell_contract::haptics::{
    HapticOutcome, HapticPattern, HapticRealizationKind, HapticRecordingMode, HapticsService,
};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::video_recorder::{
    ForegroundMicUsage, VideoOutputTarget, VideoPauseUpdate, VideoRecorderFailure, VideoRecorderRuntimeState,
    VideoRecorderService, VideoRecorderSession, VideoRecorderSpec, VideoRecorderStats,
};
use video_output::ClockPort;
use video_stabilization::VideoOrientationHint;

pub struct DummyWindow;
impl PlatformWindow for DummyWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }
}

pub fn fake_native_surface(generation: u64) -> NativeSurface {
    NativeSurface::new(SurfaceGeneration::new(generation), Box::new(DummyWindow))
}

pub struct FakeClock(AtomicU64);

impl FakeClock {
    pub fn new(start_ns: i64) -> Self {
        Self(AtomicU64::new(start_ns as u64))
    }

    pub fn advance_ms(&self, ms: u64) {
        self.0.fetch_add(ms * 1_000_000, Ordering::SeqCst);
    }
}

impl ClockPort for FakeClock {
    fn now_boottime(&self) -> BoottimeNanos {
        BoottimeNanos::from_nanos(self.0.load(Ordering::SeqCst) as i64)
    }
}

/// Как фейк отвечает на вопрос «сколько свободного места» (это же — проверка носителя и опрос во время записи).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpaceAnswer {
    /// Отдаёт `free_bytes`.
    Free,
    /// USB OTG выдернули: `VideoRecorderFailure::UsbDisconnected`.
    UsbDetached,
    /// Платформа не смогла ответить (`StatFs` упал).
    PlatformError,
    /// Паника внутри платформы (проверка, что служба не глотает падение потока).
    Panic,
}

pub struct FakeShellPlatform {
    events: Mutex<Vec<String>>,
    recording_mode: Mutex<HapticRecordingMode>,
    free_bytes: AtomicU64,
    audio_permission: AtomicBool,
    space_answer: Mutex<SpaceAnswer>,
    space_queries: AtomicU64,
    /// Ворота: пока закрыты, опрос места ждёт (так тест держит поток службы «занятым»).
    space_gate_closed: Mutex<bool>,
    space_gate: Condvar,
    /// Все спецификации, с которыми служба открывала кодер, по порядку (план записи глазами платформы).
    opened_specs: Mutex<Vec<VideoRecorderSpec>>,
    /// Отказ ближайшего `open` (кодер не открылся); сбрасывается после срабатывания.
    next_open_failure: Mutex<Option<VideoRecorderFailure>>,
    /// Отказ открытого кодера посреди записи: `poll_state` всех сессий отвечает `Failed` (держится, пока не снят).
    mid_stream_failure: Mutex<Option<VideoRecorderFailure>>,
    /// Приёмник обработанных PCM-чанков внешнего AAC (то, что наш звуковой тракт отдал бы кодеру).
    pcm_sink: Arc<PcmSink>,
}

/// Что дошло до внешнего AAC-кодера: число чанков, пик и громкость последнего чанка (по `i16`-отсчётам).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PcmStats {
    pub chunks: u64,
    /// Наибольший по модулю отсчёт за всё время, доля полной шкалы `i16`.
    pub peak: f64,
    /// Среднеквадратичная громкость ПОСЛЕДНЕГО чанка, доля полной шкалы (установившийся режим фильтров).
    pub last_chunk_rms: f64,
}

/// Приёмник PCM для внешнего AAC: копит [`PcmStats`], ничего не кодирует.
#[derive(Default)]
pub struct PcmSink {
    stats: Mutex<PcmStats>,
}

#[allow(dead_code, reason = "PCM-замеры нужны только стенду настроек видео")]
impl PcmSink {
    pub fn stats(&self) -> PcmStats {
        *self.stats.lock().unwrap()
    }

    pub fn reset(&self) {
        *self.stats.lock().unwrap() = PcmStats::default();
    }
}

impl shell_contract::video_recorder::AudioPcmQueue for PcmSink {
    fn queue_pcm(&self, pcm_i16_le: &[u8], _pts_us: i64) -> Result<(), VideoRecorderFailure> {
        let full_scale = f64::from(i16::MAX) + 1.0;
        let samples: Vec<f64> = pcm_i16_le
            .chunks_exact(2)
            .map(|pair| f64::from(i16::from_le_bytes([pair[0], pair[1]])) / full_scale)
            .collect();
        let mut stats = self.stats.lock().unwrap();
        stats.chunks += 1;
        stats.peak = samples.iter().fold(stats.peak, |peak, sample| peak.max(sample.abs()));
        stats.last_chunk_rms =
            (samples.iter().map(|sample| sample * sample).sum::<f64>() / samples.len().max(1) as f64).sqrt();
        Ok(())
    }

    fn signal_eos(&self) {}
}

impl FakeShellPlatform {
    pub fn new(free_bytes: u64) -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            recording_mode: Mutex::new(HapticRecordingMode::Normal),
            free_bytes: AtomicU64::new(free_bytes),
            audio_permission: AtomicBool::new(true),
            space_answer: Mutex::new(SpaceAnswer::Free),
            space_queries: AtomicU64::new(0),
            space_gate_closed: Mutex::new(false),
            space_gate: Condvar::new(),
            opened_specs: Mutex::new(Vec::new()),
            next_open_failure: Mutex::new(None),
            mid_stream_failure: Mutex::new(None),
            pcm_sink: Arc::new(PcmSink::default()),
        }
    }

    /// Что внешний AAC-кодер получил от нашего звукового тракта.
    #[allow(dead_code, reason = "PCM-замеры нужны только стенду настроек видео")]
    pub fn pcm_stats(&self) -> PcmStats {
        self.pcm_sink.stats()
    }

    /// Начинает счёт PCM заново (следующий ролик меряется отдельно от прежних).
    #[allow(dead_code, reason = "PCM-замеры нужны только стенду настроек видео")]
    pub fn reset_pcm_stats(&self) {
        self.pcm_sink.reset();
    }

    /// Все спецификации, с которыми открывался кодер (по порядку открытий).
    pub fn opened_specs(&self) -> Vec<VideoRecorderSpec> {
        self.opened_specs.lock().unwrap().clone()
    }

    /// Ближайшее открытие кодера завершится этим отказом (один раз).
    #[allow(dead_code, reason = "нужен только тестам сбоев кодера")]
    pub fn fail_next_open(&self, failure: VideoRecorderFailure) {
        *self.next_open_failure.lock().unwrap() = Some(failure);
    }

    /// С этого момента открытые кодеры отвечают отказом посреди записи; `None` снимает отказ.
    #[allow(dead_code, reason = "нужен только тестам сбоев кодера")]
    pub fn set_mid_stream_failure(&self, failure: Option<VideoRecorderFailure>) {
        *self.mid_stream_failure.lock().unwrap() = failure;
    }

    /// Журналирует спецификацию и применяет подготовленный отказ открытия (общий вход обоих `open`).
    pub fn note_open(&self, spec: &VideoRecorderSpec) -> Result<(), VideoRecorderFailure> {
        self.opened_specs.lock().unwrap().push(spec.clone());
        if let Some(failure) = self.next_open_failure.lock().unwrap().take() {
            self.log("encoder:open_failed");
            return Err(failure);
        }
        self.log("encoder:open");
        Ok(())
    }

    #[allow(dead_code, reason = "помощник фейка для стендов с переменным местом")]
    pub fn set_free_bytes(&self, free_bytes: u64) {
        self.free_bytes.store(free_bytes, Ordering::SeqCst);
    }

    pub fn set_space_answer(&self, answer: SpaceAnswer) {
        *self.space_answer.lock().unwrap() = answer;
    }

    /// Сколько раз платформу спросили о свободном месте.
    pub fn space_queries(&self) -> u64 {
        self.space_queries.load(Ordering::SeqCst)
    }

    pub fn close_space_gate(&self) {
        *self.space_gate_closed.lock().unwrap() = true;
    }

    pub fn open_space_gate(&self) {
        *self.space_gate_closed.lock().unwrap() = false;
        self.space_gate.notify_all();
    }

    #[allow(
        clippy::panic,
        reason = "паника фейка — намеренная проверка, что служба видеозаписи её не глотает"
    )]
    fn answer_space_query(&self) -> Result<u64, VideoRecorderFailure> {
        self.space_queries.fetch_add(1, Ordering::SeqCst);
        let closed = self.space_gate_closed.lock().unwrap();
        drop(self.space_gate.wait_while(closed, |closed| *closed).unwrap());
        match *self.space_answer.lock().unwrap() {
            SpaceAnswer::Free => Ok(self.free_bytes.load(Ordering::SeqCst)),
            SpaceAnswer::UsbDetached => Err(VideoRecorderFailure::UsbDisconnected {
                reason: "fake USB detached".to_owned(),
            }),
            SpaceAnswer::PlatformError => Err(VideoRecorderFailure::Platform {
                reason: "fake StatFs failed".to_owned(),
            }),
            SpaceAnswer::Panic => panic!("fake platform panic in available_space_bytes"),
        }
    }

    fn log(&self, msg: impl Into<String>) {
        self.events.lock().unwrap().push(msg.into());
    }

    pub fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }
}

impl ShellCommands for FakeShellPlatform {
    fn request_camera_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn set_preferred_frame_rate(&self, _rate: FrameRate) -> FrameRateOutcome {
        FrameRateOutcome::Applied
    }
    fn open_system_gallery(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn keep_screen_on(&self, wake: ScreenWake) -> CommandOutcome {
        self.log(format!("wake:{wake:?}"));
        CommandOutcome::Queued
    }
}

impl HapticsService for FakeShellPlatform {
    fn play(&self, pattern: HapticPattern) -> HapticOutcome {
        let mode = *self.recording_mode.lock().unwrap();
        if mode == HapticRecordingMode::RecordingActive && pattern == HapticPattern::SelectionTick {
            return HapticOutcome::SuppressedByRecording;
        }
        HapticOutcome::Queued(HapticRealizationKind::Primitive)
    }

    fn set_recording_mode(&self, mode: HapticRecordingMode) {
        *self.recording_mode.lock().unwrap() = mode;
        self.log(format!("haptic_mode:{mode:?}"));
    }

    fn recording_mode(&self) -> HapticRecordingMode {
        *self.recording_mode.lock().unwrap()
    }
}

impl ShutterSoundService for FakeShellPlatform {
    fn play_shutter_sound(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }
    fn play_video_start_sound(&self) -> CommandOutcome {
        self.log("sound:video_start");
        CommandOutcome::Queued
    }
    fn play_video_stop_sound(&self) -> CommandOutcome {
        self.log("sound:video_stop");
        CommandOutcome::Queued
    }
}

pub struct FakeRecorderSession {
    platform: Arc<FakeShellPlatform>,
    spec: VideoRecorderSpec,
    surface_taken: bool,
    paused: bool,
}

impl VideoRecorderSession for FakeRecorderSession {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        if self.surface_taken {
            return None;
        }
        self.surface_taken = true;
        Some(fake_native_surface(1))
    }

    fn set_paused(&mut self, update: VideoPauseUpdate) -> Result<(), VideoRecorderFailure> {
        match update {
            VideoPauseUpdate::Paused => {
                self.paused = true;
                self.platform.log("encoder:pause");
            }
            VideoPauseUpdate::Resumed { total_paused_offset_us } => {
                self.paused = false;
                self.platform.log(format!("encoder:resume:{total_paused_offset_us}"));
            }
        }
        Ok(())
    }

    fn poll_state(&self) -> VideoRecorderRuntimeState {
        if let Some(failure) = self.platform.mid_stream_failure.lock().unwrap().clone() {
            return VideoRecorderRuntimeState::Failed(failure);
        }
        if self.paused {
            VideoRecorderRuntimeState::Paused
        } else {
            VideoRecorderRuntimeState::Running
        }
    }

    fn audio_pcm_queue(&self) -> Option<Arc<dyn shell_contract::video_recorder::AudioPcmQueue>> {
        Some(Arc::clone(&self.platform.pcm_sink) as Arc<dyn shell_contract::video_recorder::AudioPcmQueue>)
    }

    fn finish(self: Box<Self>, _timeout: Duration) -> Result<VideoRecorderStats, VideoRecorderFailure> {
        self.platform.log("encoder:finish");
        Ok(VideoRecorderStats {
            media_uri: Some("content://media/external/video/media/901".to_owned()),
            file_path: match &self.spec.target {
                VideoOutputTarget::FilePath { path } => Some(path.clone()),
                VideoOutputTarget::MediaStore { .. } | VideoOutputTarget::SafTree { .. } => None,
            },
            encoded_video_frames: 120,
            encoded_audio_frames: 90,
            reached_eos: true,
            file_size_bytes: 1_048_576,
            ..VideoRecorderStats::default()
        })
    }

    fn abort(self: Box<Self>) {
        self.platform.log("encoder:abort");
    }
}

impl VideoRecorderService for FakeShellPlatform {
    fn has_audio_permission(&self) -> bool {
        self.audio_permission.load(Ordering::SeqCst)
    }

    fn request_audio_permission(&self) -> CommandOutcome {
        CommandOutcome::Queued
    }

    fn available_space_bytes(&self, _target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        self.answer_space_query()
    }

    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        self.note_open(spec)?;
        Ok(Box::new(FakeRecorderSession {
            platform: Arc::new(FakeShellPlatform::new(self.free_bytes.load(Ordering::SeqCst))),
            spec: spec.clone(),
            surface_taken: false,
            paused: false,
        }))
    }

    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        self.log(format!("fg:start:{mic_usage:?}"));
        CommandOutcome::Queued
    }

    fn stop_foreground_service(&self) -> CommandOutcome {
        self.log("fg:stop");
        CommandOutcome::Queued
    }
}

// Чтобы finish/pause из сессии писались в общий лог, оборачиваем Arc<FakeShellPlatform>.
pub struct RecordingPlatformBridge(pub Arc<FakeShellPlatform>);

impl VideoRecorderService for RecordingPlatformBridge {
    fn has_audio_permission(&self) -> bool {
        self.0.has_audio_permission()
    }
    fn request_audio_permission(&self) -> CommandOutcome {
        self.0.request_audio_permission()
    }
    fn available_space_bytes(&self, target: &VideoOutputTarget) -> Result<u64, VideoRecorderFailure> {
        self.0.available_space_bytes(target)
    }
    fn open(&self, spec: &VideoRecorderSpec) -> Result<Box<dyn VideoRecorderSession>, VideoRecorderFailure> {
        self.0.note_open(spec)?;
        Ok(Box::new(FakeRecorderSession {
            platform: Arc::clone(&self.0),
            spec: spec.clone(),
            surface_taken: false,
            paused: false,
        }))
    }
    fn start_foreground_service(&self, mic_usage: ForegroundMicUsage) -> CommandOutcome {
        self.0.start_foreground_service(mic_usage)
    }
    fn stop_foreground_service(&self) -> CommandOutcome {
        self.0.stop_foreground_service()
    }
}

pub struct FakeRender {
    pub log: Arc<FakeShellPlatform>,
    pub status: Mutex<RenderStatus>,
    pub last_attach_stabilization: Mutex<Option<Option<VideoStabilizationAttachConfig>>>,
    /// Отказ ДОСТАВКИ взвода (`RenderGone`): поток рендера пропал.
    pub reject_attach: AtomicBool,
    /// Подключение кодера принято, но итога нет (цель ещё строится на служебном потоке рендера): журнал не пишется.
    pub unanswered_attach: AtomicBool,
    /// Отказ ИСПОЛНЕНИЯ взвода: команда доставлена, рендер записал `Rejected` в журнал (как настоящий).
    pub reject_arm_outcome: AtomicBool,
    pub dual_cam_configs: Mutex<Vec<DualCamRenderConfig>>,
    /// Все команды видеопути по порядку (для проверок «старт шлёт только AttachEncoder»).
    pub video_commands: Mutex<Vec<VideoProbeCommandKind>>,
    /// Спецификации всех взводов по порядку.
    pub armed_specs: Mutex<Vec<VideoArmSpec>>,
    /// Все живые ориентации (`SetLiveOrientation`) по порядку с исходом, который фейк записал в журнал рендера:
    /// `Applied` в покое, `DeferredWhileRecording` при подключённом кодере, `Rejected` без пути или стабилизации.
    pub live_orientations: Mutex<Vec<(VideoOrientationHint, VideoProbeCommandOutcome)>>,
    /// `file_orientation` каждого `AttachEncoder` по порядку (то, чем рендер замораживает «верх» на запись).
    pub attach_file_orientations: Mutex<Vec<VideoOrientationHint>>,
    /// Подключён ли кодер (рендер откладывает живую ориентацию, пока он подключён).
    encoder_attached: AtomicBool,
    /// Спецификация сейчас взведённого пути (`None` — путь снят): от неё зависит ответ на живую ориентацию.
    armed_now: Mutex<Option<VideoArmSpec>>,
    /// Вид команды, которую рендер «не принимает» (`RenderGone` при доставке): поток рендера пропал на этой команде.
    undeliverable_kind: Mutex<Option<VideoProbeCommandKind>>,
    /// Ворота команды видеопути: пока закрыты, поток службы ждёт внутри этой команды (тест держит его «занятым»).
    /// `Some(вид)` — ворота закрыты на команде такого вида.
    gate_closed_on: Mutex<Option<VideoProbeCommandKind>>,
    gate: Condvar,
    /// Сколько команд дошло до закрытых ворот (в том числе ждёт у них).
    gate_arrivals: AtomicU64,
    /// Фаза видеопута и скриптованные ответы (асинхронный `Disarm`, потеря кодера): см. `render_path_phase`.
    pub(crate) path_phase: render_path_phase::PathPhaseScript,
}

impl FakeRender {
    pub fn new(log: Arc<FakeShellPlatform>) -> Self {
        let status = RenderStatus {
            state: RenderState::Presenting,
            generation: Some(SurfaceGeneration::new(1)),
            frames_presented: 60,
            acquire_timeouts: 0,
            ticks_skipped_unchanged: 0,
            recreations: 0,
            surfaces_attached: 1,
            releases_confirmed: 0,
            last_release_latency: None,
            stale_changes: 0,
            backend_errors: 0,
            last_backend_error: None,
            pacing: PacingSnapshot {
                intervals: 60,
                histogram: [0, 60, 0, 0, 0, 0, 0, 0],
                misses: 0,
                miss_ratio: 0.0,
                observed_span: Duration::from_secs(1),
                timing_gaps: 0,
                frames_covered: 61,
                rejected_out_of_order: 0,
                verdict: PacingVerdict::Passed,
            },
            pacing_refresh_period: Duration::from_secs_f64(1.0 / 60.0),
            display: None,
            backend: BackendHealth {
                live_objects: 0,
                live_objects_by_kind: Default::default(),
                validation_errors: 0,
                validation_warnings: 0,
                detach_failures: 0,
                known_deviations: Default::default(),
                camera: None,
                viewfinder: None,
                still: None,
            },
            frame_rate_request: None,
            screen_wake: ScreenWakeStatus {
                requested: ScreenWake::AllowSleep,
                last_outcome: None,
                commands_sent: 0,
            },
            fault: None,
            recent_presentations: Vec::new(),
            present_target: PresentTargetDiagnostics::default(),
            present_target_commands: PresentTargetCommandLog::default(),
            viewfinder_commands: ViewfinderCommandLog::default(),
            still_commands: StillCommandLog::default(),
            adpf: AdpfDiagnostics::default(),
            adpf_commands: AdpfCommandLog::default(),
            video_probe_commands: VideoProbeCommandLog::default(),
            video_path_timing: Default::default(),
        };
        Self {
            log,
            status: Mutex::new(status),
            last_attach_stabilization: Mutex::new(None),
            reject_attach: AtomicBool::new(false),
            unanswered_attach: AtomicBool::new(false),
            reject_arm_outcome: AtomicBool::new(false),
            dual_cam_configs: Mutex::new(Vec::new()),
            video_commands: Mutex::new(Vec::new()),
            armed_specs: Mutex::new(Vec::new()),
            live_orientations: Mutex::new(Vec::new()),
            attach_file_orientations: Mutex::new(Vec::new()),
            encoder_attached: AtomicBool::new(false),
            armed_now: Mutex::new(None),
            undeliverable_kind: Mutex::new(None),
            gate_closed_on: Mutex::new(None),
            gate: Condvar::new(),
            gate_arrivals: AtomicU64::new(0),
            path_phase: render_path_phase::PathPhaseScript::default(),
        }
    }

    /// Команды этого вида перестают доставляться рендеру (`None` — снова доставляются).
    pub fn make_undeliverable(&self, kind: Option<VideoProbeCommandKind>) {
        *self.undeliverable_kind.lock().unwrap() = kind;
    }
}

impl FakeRender {
    /// Сколько команд вида `kind` дошло до рендера.
    pub fn video_command_count(&self, kind: VideoProbeCommandKind) -> usize {
        self.video_commands
            .lock()
            .unwrap()
            .iter()
            .filter(|seen| **seen == kind)
            .count()
    }

    /// Команды видеопути после отметки `from` (индекс в журнале).
    pub fn video_commands_since(&self, from: usize) -> Vec<VideoProbeCommandKind> {
        self.video_commands.lock().unwrap()[from..].to_vec()
    }

    /// Текущая длина журнала команд видеопути.
    pub fn video_command_mark(&self) -> usize {
        self.video_commands.lock().unwrap().len()
    }

    /// Закрывает ворота на командах вида `kind`: служба застрянет внутри такой команды, пока ворота не откроют.
    pub fn close_gate_on(&self, kind: VideoProbeCommandKind) {
        *self.gate_closed_on.lock().unwrap() = Some(kind);
    }

    /// Открывает ворота: застрявшие команды идут дальше.
    pub fn open_gate(&self) {
        *self.gate_closed_on.lock().unwrap() = None;
        self.gate.notify_all();
    }

    /// Закрывает ворота на команде `Pause`.
    pub fn close_pause_gate(&self) {
        self.close_gate_on(VideoProbeCommandKind::Pause);
    }

    /// Открывает ворота (то же, что [`Self::open_gate`]).
    pub fn open_pause_gate(&self) {
        self.open_gate();
    }

    /// Сколько команд дошло до закрытых ворот (в том числе ждёт у них).
    pub fn gate_arrivals(&self) -> u64 {
        self.gate_arrivals.load(Ordering::SeqCst)
    }

    /// Сколько раз команда дошла до закрытых ворот (для `Pause` — прежнее имя).
    pub fn pause_arrivals(&self) -> u64 {
        self.gate_arrivals()
    }

    /// Ждёт у закрытых ворот, если они закрыты на этом виде команд (без блокировки статуса рендера: его читают
    /// другие потоки).
    fn wait_at_gate(&self, kind: VideoProbeCommandKind) {
        let mut closed_on = self.gate_closed_on.lock().unwrap();
        if *closed_on != Some(kind) {
            return;
        }
        self.gate_arrivals.fetch_add(1, Ordering::SeqCst);
        while *closed_on == Some(kind) {
            closed_on = self.gate.wait(closed_on).unwrap();
        }
    }
}

impl RenderControl for FakeRender {
    fn adjust(&self, adjustment: RenderAdjustment) -> ControlDelivery {
        if let RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(cfg)) = adjustment {
            self.dual_cam_configs.lock().unwrap().push(cfg);
        }
        ControlDelivery::Delivered
    }
    fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }
    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        if *self.undeliverable_kind.lock().unwrap() == Some(command.kind()) {
            return ControlDelivery::RenderGone;
        }
        self.wait_at_gate(command.kind());
        let mut status = self.status.lock().unwrap();
        let kind = command.kind();
        self.video_commands.lock().unwrap().push(kind);
        match command {
            VideoProbeCommand::Arm(spec) => {
                let stabilization = match spec.stabilization {
                    StabilizationRequest::Off => None,
                    StabilizationRequest::Active(config) => Some(config),
                };
                *self.last_attach_stabilization.lock().unwrap() = Some(stabilization);
                if self.reject_attach.load(Ordering::SeqCst) {
                    return ControlDelivery::RenderGone;
                }
                if self.reject_arm_outcome.load(Ordering::SeqCst) {
                    status.video_probe_commands.note(
                        kind,
                        VideoProbeCommandOutcome::Rejected {
                            reason: "фейк: рендер отказал во взводе".to_owned(),
                        },
                    );
                    return ControlDelivery::Delivered;
                }
                self.armed_specs.lock().unwrap().push(spec);
                *self.armed_now.lock().unwrap() = Some(spec);
                self.log.log("render:arm");
            }
            VideoProbeCommand::AttachEncoder(request) => {
                self.log.log("render:attach");
                self.attach_file_orientations
                    .lock()
                    .unwrap()
                    .push(request.file_orientation);
                self.encoder_attached.store(true, Ordering::SeqCst);
                if self.unanswered_attach.load(Ordering::SeqCst) {
                    return ControlDelivery::Delivered;
                }
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.active = true;
                }
            }
            VideoProbeCommand::DetachEncoder { .. } => {
                self.log.log("render:detach");
                self.encoder_attached.store(false, Ordering::SeqCst);
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.active = false;
                }
            }
            VideoProbeCommand::SetLiveOrientation(orientation) => {
                // Как настоящий рендер: без взведённого пути со стабилизацией — отказ, в записи — «отложено».
                let outcome = match *self.armed_now.lock().unwrap() {
                    Some(spec) if spec.orientation_hint().is_some() => {
                        if self.encoder_attached.load(Ordering::SeqCst) {
                            VideoProbeCommandOutcome::DeferredWhileRecording
                        } else {
                            VideoProbeCommandOutcome::Applied
                        }
                    }
                    Some(_) | None => VideoProbeCommandOutcome::Rejected {
                        reason: "фейк: пути со стабилизацией нет".to_owned(),
                    },
                };
                self.log.log(format!("render:live_orientation:{orientation:?}"));
                self.live_orientations
                    .lock()
                    .unwrap()
                    .push((orientation, outcome.clone()));
                status.video_probe_commands.note(kind, outcome);
                return ControlDelivery::Delivered;
            }
            VideoProbeCommand::Disarm => {
                self.log.log("render:disarm");
                self.path_phase.note_disarm_issued();
                *self.armed_now.lock().unwrap() = None;
            }
            VideoProbeCommand::Pause { .. } => {
                self.log.log("render:pause");
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.paused = true;
                }
            }
            VideoProbeCommand::Resume { paused_offset, .. } => {
                let paused_offset_ns = paused_offset.as_nanos();
                self.log.log(format!("render:resume:{paused_offset_ns}"));
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.paused = false;
                    vf.video_probe.paused_offset_ns = paused_offset_ns;
                }
            }
            VideoProbeCommand::SetViewAssist(mode) => {
                self.log.log(format!("render:view_assist:{mode:?}"));
                if let Some(vf) = status.backend.viewfinder.as_mut() {
                    vf.video_probe.view_assist = mode;
                }
            }
            VideoProbeCommand::CaptureVideoStill(req) => {
                self.log.log("render:capture_still");
                let kind_out = match req.format {
                    VideoStillFormat::Heif { .. } => VideoStillKind::Heif,
                    VideoStillFormat::Jpeg => VideoStillKind::Jpeg,
                };
                let _ = req.responder.send(Ok(VideoStillCaptureResult {
                    kind: kind_out,
                    width: 1920,
                    height: 1080,
                    pixels: if kind_out == VideoStillKind::Jpeg {
                        VideoStillPixels::owned_rgba8(1920, 1080, vec![200_u8; 1920 * 1080 * 4]).expect("размер кадра")
                    } else {
                        VideoStillPixels::InEncoderSurface
                    },
                    sensor_timestamp_nanos: 5_000_000_000,
                    sequence: 77,
                }));
            }
            // Границы RAW-сцены этот стенд не моделирует (связь с ответами рендера проверяет `scene_render_link`, а саму
            // границу — рендер в `vulkan_scene_boundary`): подделка принимает команду и записывает «принято».
            VideoProbeCommand::SceneBoundary { .. } | VideoProbeCommand::SceneFinished { .. } => {}
        }
        let outcome = self
            .path_phase
            .scripted_outcome(kind)
            .unwrap_or(VideoProbeCommandOutcome::Applied);
        status.video_probe_commands.note(kind, outcome);
        ControlDelivery::Delivered
    }
}

impl FakeRender {
    /// Рендер сейчас держит подключённый кодер (после `AttachEncoder` и до `DetachEncoder`).
    pub fn encoder_is_attached(&self) -> bool {
        self.encoder_attached.load(Ordering::SeqCst)
    }
}

impl RenderStatusSource for FakeRender {
    fn observe(&self) -> RenderObservation {
        let mut status = self.status.lock().unwrap().clone();
        self.path_phase
            .publish_into(&mut status, &self.video_commands.lock().unwrap());
        RenderObservation::Live {
            status: Box::new(status),
            validation: ValidationState::Disabled,
        }
    }

    fn horizon_facts_board(&self) -> render_loop::viewfinder::HorizonFactsBoard {
        self.path_phase.horizon_board()
    }
}

// Фейки платформы фото (`MediaStore`, `HEIF`, `JPEG`) живут в своём модуле, а адреса прежние.
// Файл общий для нескольких тестовых крейтов (`#[path]`), поэтому подмодуль подключён явным путём.
#[path = "render_path_phase.rs"]
mod render_path_phase;
#[allow(unused_imports, reason = "общий файл: не каждый тестовый крейт скриптует фазу пути")]
pub use render_path_phase::DisarmCompletion;
#[path = "still_fakes.rs"]
mod still_fakes;
#[allow(unused_imports, reason = "стенд настроек видео фейк фото не использует")]
pub use still_fakes::FakeStillPlatform;
