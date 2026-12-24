//! Продуктовый оркестратор видеозаписи приложения (`ProductVideoRecorder`).
//!
//! D1, пакет P2: взвод видеопути (камера, 3A, OIS, look-ahead, `Dual-Cam`, цепочка рендера) принадлежит
//! [`VideoArming`] и делается ДО записи. Здесь — только запись поверх взведённого пути:
//! * старт = проверка носителя, звук, кодер и `AttachEncoder` (ноль перенастроек камеры, см. `service_start.rs`);
//! * стоп = `DetachEncoder` и ожидание закрытия кодера; взвод превью остаётся (снимается при выходе из `VIDEO`),
//!   кроме разовой записи (QuickTake, сценарии), у которой взвод живёт до стопа;
//! * пауза/продолжение — только окно меток рендера.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::zoom::VideoLensLockPolicy;
use camera_core::CameraHandle;
use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{PausedOffset, RecordBoundary, VideoProbeCommand, VideoViewAssistMode};
use settings_contract::{LockCameraSetting, VideoRecordSoundSetting};
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::clock::BoottimeNanos;
use shell_contract::haptics::HapticsService;
use shell_contract::saf_storage::SafStorageService;
use shell_contract::still_media::ShutterSoundService;
use shell_contract::thermal::ThermalStatus;
use shell_contract::time_source::SharedTimeSource;
use shell_contract::video_recorder::{SystemMuxerAvailability, VideoRecorderService};
use video_contract::{
    AudioDspSettings, AudioLevelSnapshot, AudioRecordingConfig, AudioRouteStatus, LowSpaceWarningThreshold,
    RecordingSpaceEstimate, RecordingState, ResolvedVideoProfile, SpaceStatus, StabilizationSettings,
    StorageDestination, VideoRecordingTelemetry, VideoStopReason, ViewAssistMode,
};
use video_output::{
    CoordinatorAction, CoordinatorError, CoordinatorPhase, PauseOutcome, SavedRecording, StoragePreflightSnapshot,
    VideoEncoderPort, VideoRecordingCoordinator,
};
use video_stabilization::OisCompensationMode;

use frame_journal::record::{ActionRecord, EventRecord};

use super::arming::{ArmOutcome, ArmingTiming, DisarmOutcome, VideoArmFailure, VideoArming};
use super::arming_plan::{ArmLifetime, VideoArmRequest};
use super::audio_pipeline::AudioPipelineSummary;
use super::camera_frames_watch::{CameraFramesWatch, FileWriting, VideoRecordingConfig};
use super::encoder_loss_watch::{EncoderLossWatch, reason_after_detach, stop_reason_for_loss};
use super::encoder_port::{ShellLifecycleGuard, ShellVideoEncoderPort};
use super::journal_labels::stop_reason_label;
use super::lifecycle::VideoInterruptSignal;
use super::pool_demand::VideoPoolPlan;
use super::render_confirm::{EncoderCloseWait, await_encoder_close, mark_encoder_close};
use super::still_worker::{
    VideoStillCaptureOutcome, VideoStillFormatChoice, VideoStillPlatformServices, VideoStillShot, start_video_still,
};
use crate::flight_recorder::RecordingJournal;
use crate::gpu_services::RenderStatusSource;
use crate::viewfinder_control::{ControlDelivery, RenderControl};
use crate::viewfinder_pacing_control::VideoPoolDemandControl;

const LOG_TARGET: &str = "fasticamera::video_recording";
/// Сколько ждать, пока рендер допишет хвост до кадра границы стопа и закроет кодер.
const RENDER_DETACH_TIMEOUT: Duration = Duration::from_secs(3);

/// Почему взвод или снятие превью не выполнены.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PreviewArmError {
    /// Идёт запись: спецификация файла заперта до стопа (решение владельца).
    #[error("идёт запись: взвод превью заперт до стопа")]
    RecordingLocked,
    /// Взвод не удался (всё откатено к базе).
    #[error(transparent)]
    Failed(#[from] VideoArmFailure),
}

/// Итог остановки записи через [`ProductVideoRecorder`].
#[derive(Debug, Clone, PartialEq)]
pub enum VideoStopOutcome {
    Saved(SavedRecording),
    SavedWithReason {
        saved: SavedRecording,
        reason: VideoStopReason,
    },
    Failed(VideoStopReason),
}

/// Оркестратор продуктовой записи видео в `fasticamera-app`.
pub struct ProductVideoRecorder {
    pub(super) encoder_port: Arc<ShellVideoEncoderPort>,
    pub(super) coordinator: VideoRecordingCoordinator,
    pub(super) render: Arc<dyn RenderControl>,
    /// Взвод видеопути и всё, что он меняет на камере (единственный владелец).
    pub(super) arming: VideoArming,
    /// Источник статуса рендера: подтверждение `AttachEncoder` и ожидание закрытия кодера.
    pub(super) render_status: Option<Arc<dyn RenderStatusSource>>,
    /// Срок жизни взвода текущей записи: разовая запись снимает взвод вместе со стопом.
    pub(super) recording_arm_lifetime: Option<ArmLifetime>,
    /// Геометрия карточки `Dual-Cam`, заданная сценарием для следующего взвода записи.
    pub(super) scenario_dual_cam: Option<super::dual_cam::ScenarioDualCamGeometry>,
    lock_camera: LockCameraSetting,
    pub(super) record_sound: VideoRecordSoundSetting,
    pub(super) stabilization_settings: StabilizationSettings,
    pub(super) shutter_sound: Arc<dyn ShutterSoundService>,
    still_services: Option<VideoStillPlatformServices>,
    pub(super) interrupt_signal: VideoInterruptSignal,
    pub(super) active_extent: Option<(u32, u32)>,
    pub(super) active_orientation_degrees: u32,
    /// Что рендер знает об ориентации «верха» (живая ориентация без перевзвода, см. `live_orientation.rs`).
    pub(super) live_orientation: super::live_orientation::LiveOrientationTracker,
    /// Надзор за потерей кодера рендером: включён с подключения кодера до стопа.
    pub(super) loss_watch: EncoderLossWatch,
    /// Надзор за кадрами камеры: камера, замолчавшая посреди записи, останавливает её с причиной.
    pub(super) frames_watch: CameraFramesWatch,
    /// Часы приложения (те же, что у координатора и рендера): по ним ставятся границы записи и паузы в метках
    /// сенсора и идёт сторож молчащей камеры.
    pub(super) time: SharedTimeSource,
    /// Журнал записи («чёрный ящик»): начало при старте, действия на границах, конец после закрытия файла.
    /// По умолчанию журнала нет; рекордер работает как раньше.
    pub(super) journal: RecordingJournal,
}

impl ProductVideoRecorder {
    pub fn new(
        recorder_service: Arc<dyn VideoRecorderService>,
        haptics: Arc<dyn HapticsService>,
        shutter_sound: Arc<dyn ShutterSoundService>,
        render: Arc<dyn RenderControl>,
        time: SharedTimeSource,
    ) -> Self {
        let encoder_port = Arc::new(ShellVideoEncoderPort::new(Arc::clone(&recorder_service)));
        let guard = Arc::new(ShellLifecycleGuard::new(recorder_service, haptics));
        let coordinator = VideoRecordingCoordinator::new(
            Arc::clone(&encoder_port) as Arc<dyn VideoEncoderPort>,
            Arc::clone(&time),
            guard,
        );
        Self {
            encoder_port,
            coordinator,
            arming: VideoArming::new(Arc::clone(&render)),
            render,
            render_status: None,
            recording_arm_lifetime: None,
            scenario_dual_cam: None,
            lock_camera: LockCameraSetting::Off,
            record_sound: VideoRecordSoundSetting::On,
            stabilization_settings: StabilizationSettings::default(),
            shutter_sound,
            still_services: None,
            interrupt_signal: VideoInterruptSignal::new(),
            active_extent: None,
            active_orientation_degrees: 0,
            live_orientation: Default::default(),
            loss_watch: EncoderLossWatch::default(),
            frames_watch: CameraFramesWatch::new(VideoRecordingConfig::default()),
            time,
            journal: RecordingJournal::off(),
        }
    }

    /// Часы приложения, по которым идёт запись: ими же пользуется всё, что отмеряет сроки вокруг рекордера.
    pub(crate) fn time(&self) -> &SharedTimeSource {
        &self.time
    }

    /// «Сейчас» на шкале меток сенсора. Отказ чтения не роняет запись: ноль виден в файле и журнале как явный сбой,
    /// причина — в логе.
    pub(super) fn now_boottime(&self) -> BoottimeNanos {
        self.time.boottime().unwrap_or_else(|error| {
            tracing::error!(target: LOG_TARGET, %error, "часы CLOCK_BOOTTIME не прочитаны: граница записи нулевая");
            BoottimeNanos::from_nanos(0)
        })
    }

    /// Задаёт сроки надзора за записью из конфига запуска (`camera.video_recording`).
    #[must_use]
    pub fn with_recording_config(mut self, config: VideoRecordingConfig) -> Self {
        self.frames_watch = CameraFramesWatch::new(config);
        self
    }

    /// Подключает журнал записи («чёрный ящик»). Тот же журнал получает порт кодера (флаг «писать пакеты»).
    #[must_use]
    pub fn with_recording_journal(mut self, journal: RecordingJournal) -> Self {
        self.encoder_port.set_journal(journal.clone());
        self.journal = journal;
        self
    }

    #[must_use]
    pub fn with_camera(mut self, camera: CameraHandle) -> Self {
        self.arming.set_camera(camera);
        self
    }

    /// Подключает управление запасом кадров `look-ahead` пула `RawFrameStream`.
    #[must_use]
    pub fn with_video_pool_demand_control(mut self, control: Arc<dyn VideoPoolDemandControl>) -> Self {
        self.arming.set_pool_demand_control(control);
        self
    }

    /// Подключает потоки кадров сцены: взвод пересобирает поток под тумблер «RAW Scene», если он собран иначе.
    #[must_use]
    pub fn with_scene_stream(mut self, port: Arc<dyn crate::scene_platform::RawSceneStreamPort>) -> Self {
        self.arming.set_scene_stream(port);
        self
    }

    /// Подключает статус рендера: без него итоги взвода и подключения кодера не подтверждаются (сценарии).
    #[must_use]
    pub fn with_render_status(mut self, source: Arc<dyn RenderStatusSource>) -> Self {
        self.arming.set_render_status(Arc::clone(&source));
        self.render_status = Some(source);
        self
    }

    /// Сроки ожидания камеры и рендера при взводе (тесты подставляют короткие).
    #[must_use]
    pub fn with_arming_timing(mut self, timing: ArmingTiming) -> Self {
        self.arming.set_timing(timing);
        self
    }

    /// Задаёт режим учёта OIS задней камеры при активной стабилизации (`HybridWithOis` или `PureGyro`).
    #[must_use]
    pub fn with_ois_mode(mut self, ois_mode: OisCompensationMode) -> Self {
        self.arming.set_rear_ois_mode(ois_mode);
        self
    }

    /// Задаёт план пула из конфигурации запуска: бюджеты задержки стабилизатора (`look-ahead`) и базу потока `PHOTO`.
    /// Без вызова действуют умолчания (`Standard ≈ 67 мс`, `Action`/`Horizon ≈ 133 мс`, поток фото `4:3 @ 60`).
    /// План обязан быть тем же, с которым создан поток кадров (`provision_photo_stream_baseline`).
    #[must_use]
    pub fn with_video_pool_plan(mut self, plan: VideoPoolPlan) -> Self {
        self.arming.set_pool_plan(plan);
        self
    }

    /// Меняет режим учёта OIS задней камеры перед следующим взводом.
    pub fn set_ois_mode(&mut self, ois_mode: OisCompensationMode) {
        self.arming.set_rear_ois_mode(ois_mode);
    }

    /// Взводит (или перевзводит) превью видео. Во время записи — отказ: спецификация заперта до стопа.
    pub fn arm_preview(&mut self, request: &VideoArmRequest) -> Result<ArmOutcome, PreviewArmError> {
        if self.is_recording_active() {
            return Err(PreviewArmError::RecordingLocked);
        }
        Ok(self.arm_path(request)?)
    }

    /// Снимает взвод превью и возвращает камеру к состоянию до видео. Во время записи — отказ.
    pub fn disarm_preview(&mut self) -> Result<DisarmOutcome, PreviewArmError> {
        if self.is_recording_active() {
            return Err(PreviewArmError::RecordingLocked);
        }
        Ok(self.disarm_path())
    }

    /// Взведено ли превью видео.
    pub fn is_preview_armed(&self) -> bool {
        self.arming.is_armed()
    }

    /// Взведённая спецификация (диагностика и тесты).
    pub fn armed_spec(&self) -> Option<render_loop::viewfinder::VideoArmSpec> {
        self.arming.armed_spec()
    }

    /// Вступила ли потребность пула кадров в силу для текущего потока камеры после последнего взвода: рост без
    /// перезапуска потока (тот же режим, QuickTake) — явное состояние, а не молчание.
    pub fn preview_pool_demand_effect(&self) -> super::arming_pool::PoolDemandEffect {
        self.arming.pool_demand_effect()
    }

    /// Сколько взводов закончилось с ростом потребности пула без перезапуска потока (накопительно).
    pub fn preview_pool_demand_shortfalls(&self) -> u64 {
        self.arming.pool_demand_shortfalls()
    }

    pub(super) fn is_recording_active(&self) -> bool {
        matches!(
            self.coordinator.recording_state(),
            RecordingState::Recording | RecordingState::Paused | RecordingState::Stopping
        )
    }

    pub(super) fn lock_camera_policy(&self) -> VideoLensLockPolicy {
        match self.lock_camera {
            LockCameraSetting::Off => VideoLensLockPolicy::Unlocked,
            LockCameraSetting::On => VideoLensLockPolicy::LockRearLens,
        }
    }

    /// Частота текущего потока камеры (QuickTake пишет с ней); `None` — камера не идёт потоком.
    pub fn current_stream_frame_rate(&self) -> Option<camera_contract::stream::TargetFrameRate> {
        match self.camera()?.status().state {
            camera_core::CameraState::Streaming { stream } => Some(stream.stream.frame_rate),
            _ => None,
        }
    }

    /// Камера, к которой подключён рекордер (её держит владелец взвода).
    pub(super) fn camera(&self) -> Option<&CameraHandle> {
        self.arming.camera()
    }

    /// Включает или выключает блокировку переключения задних камер во время записи (`A3`).
    #[must_use]
    pub fn with_lock_camera(mut self, lock_camera: LockCameraSetting) -> Self {
        self.lock_camera = lock_camera;
        self
    }

    /// Обновляет политику блокировки заднего объектива перед следующим запуском записи.
    pub fn set_lock_camera(&mut self, lock_camera: LockCameraSetting) {
        self.lock_camera = lock_camera;
    }

    /// Включает или отключает системные звуки старта/стопа видеозаписи.
    pub fn set_record_sound(&mut self, record_sound: VideoRecordSoundSetting) {
        self.record_sound = record_sound;
    }

    /// Обновляет настройки стабилизатора (`sensitivity`, `pan_response`) перед следующим запуском записи.
    pub fn set_stabilization_settings(&mut self, settings: StabilizationSettings) {
        self.stabilization_settings = settings;
    }

    /// Немутирующая фоновая проверка доступности носителя и остатка времени записи (`VD15`).
    pub fn preflight_storage_availability(
        &self,
        profile: &ResolvedVideoProfile,
        destination: &StorageDestination,
        warning_threshold: LowSpaceWarningThreshold,
        audio_config: &AudioRecordingConfig,
    ) -> StoragePreflightSnapshot {
        self.coordinator
            .preflight_storage_readonly(profile, destination, warning_threshold, audio_config)
    }

    #[must_use]
    pub fn with_still_services(mut self, services: VideoStillPlatformServices) -> Self {
        self.still_services = Some(services);
        self
    }

    #[must_use]
    pub fn with_interrupt_signal(mut self, signal: VideoInterruptSignal) -> Self {
        self.interrupt_signal = signal;
        self
    }

    #[must_use]
    pub fn with_audio_capture(self, service: Arc<dyn AudioCaptureService>) -> Self {
        self.encoder_port.set_audio_capture(Some(service));
        self
    }

    /// Микрофон для стенда, который сам его не подключает: нужен только там, где системного муксера нет (настольная
    /// сборка) и звук некому писать, кроме приложения. С системным муксером (телефон) ничего не меняет — звук пишет
    /// платформа.
    #[must_use]
    pub fn with_audio_capture_without_system_muxer(self, service: Option<Arc<dyn AudioCaptureService>>) -> Self {
        match service {
            Some(service) if self.encoder_port.system_muxer() == SystemMuxerAvailability::Unavailable => {
                self.with_audio_capture(service)
            }
            Some(_) | None => self,
        }
    }

    #[must_use]
    pub fn with_saf_storage(self, service: Arc<dyn SafStorageService>) -> Self {
        self.encoder_port.set_saf_storage(Some(service));
        self
    }

    pub fn set_audio_clock_offsets_ns(&self, own_dsp_offset_ns: i64, vendor_offset_ns: i64) {
        self.encoder_port
            .set_audio_clock_offsets_ns(own_dsp_offset_ns, vendor_offset_ns);
    }

    pub fn audio_route_status(&self) -> Option<AudioRouteStatus> {
        self.encoder_port.audio_route_status()
    }

    pub fn audio_level_snapshot(&self) -> AudioLevelSnapshot {
        self.encoder_port.audio_level_snapshot()
    }

    pub fn update_dsp_live(&self, dsp: AudioDspSettings) {
        self.encoder_port.update_dsp_live(dsp);
    }

    pub fn last_audio_summary(&self) -> Option<AudioPipelineSummary> {
        self.encoder_port.last_audio_summary()
    }

    pub fn interrupt_signal(&self) -> VideoInterruptSignal {
        self.interrupt_signal.clone()
    }

    pub fn recording_state(&self) -> RecordingState {
        self.coordinator.recording_state()
    }

    pub fn space_status(&self) -> SpaceStatus {
        self.coordinator.space_status()
    }

    pub fn space_estimate(&self) -> Option<RecordingSpaceEstimate> {
        self.coordinator.space_estimate()
    }

    pub fn telemetry(&self) -> VideoRecordingTelemetry {
        self.coordinator.telemetry()
    }

    /// Сбрасывает завершённое состояние в `Idle` перед следующей записью.
    pub fn reset_to_idle(&mut self) -> Result<(), CoordinatorError> {
        self.coordinator.reset_to_idle()
    }

    /// Ставит запись на паузу и отключает отправку кадров в swapchain кодера.
    ///
    /// Атомарно для вызывающего: координатор и рендер либо оба на паузе, либо ни один. Если рендеру команда не
    /// доставлена, пауза координатора откатывается (запись продолжается и в файле, и в состоянии), а ошибка
    /// возвращается наружу.
    pub fn pause(&mut self) -> Result<PauseOutcome, String> {
        let outcome = self.coordinator.pause().map_err(|err| err.to_string())?;
        let at = RecordBoundary::at(self.now_boottime());
        let delivery = self.render.video_probe(VideoProbeCommand::Pause { at });
        if !matches!(delivery, ControlDelivery::Delivered) {
            if let Err(error) = self.coordinator.resume() {
                tracing::error!(target: LOG_TARGET, %error, "откат паузы координатора не удался: состояние записи расходится с рендером");
            }
            return Err(format!("команда Pause не доставлена рендеру: {delivery:?}"));
        }
        self.journal.action(ActionRecord::RecordPause {
            boundary_ns: Some(at.as_nanos()),
        });
        Ok(outcome)
    }

    /// Возобновляет запись со сдвигом таймштампов `CLOCK_BOOTTIME` на суммарную паузу. Атомарно так же, как
    /// [`Self::pause`]: при недоставленной команде рендеру координатор возвращается на паузу.
    pub fn resume(&mut self) -> Result<PauseOutcome, String> {
        let outcome = self.coordinator.resume().map_err(|err| err.to_string())?;
        let paused_offset_ns = match outcome.render {
            video_output::RenderPauseDirective::Resume { paused_offset_ns } => paused_offset_ns,
            video_output::RenderPauseDirective::Pause => 0,
        };
        let at = RecordBoundary::at(self.now_boottime());
        let delivery = self.render.video_probe(VideoProbeCommand::Resume {
            at,
            paused_offset: PausedOffset::from_nanos(paused_offset_ns),
        });
        if !matches!(delivery, ControlDelivery::Delivered) {
            // Рендер остался на паузе — координатор возвращается на неё же: запись честно на паузе везде.
            if let Err(error) = self.coordinator.pause() {
                tracing::error!(target: LOG_TARGET, %error, "откат возобновления координатора не удался: состояние записи расходится с рендером");
            }
            return Err(format!("команда Resume не доставлена рендерам: {delivery:?}"));
        }
        self.journal.action(ActionRecord::RecordResume {
            boundary_ns: Some(at.as_nanos()),
        });
        Ok(outcome)
    }

    /// Сообщает, подключена ли к оркестратору активная камера (без раскрытия `CameraHandle` наружу).
    pub fn has_camera(&self) -> bool {
        self.camera().is_some()
    }

    /// Переключает режим фонарика видео на подключённой камере (`A1` / `VD19`).
    pub fn set_video_torch(&self, mode: camera_contract::flash::VideoTorchMode) -> Result<(), String> {
        let Some(camera) = self.camera() else {
            return Err("камера не подключена к ProductVideoRecorder".to_owned());
        };
        camera
            .set_video_torch_mode(mode)
            .map(|_| ())
            .map_err(|err| format!("не удалось переключить фонарик видео: {err:?}"))
    }

    /// Переключает экранный `View Assist` на лету без второго прохода ISP и без перезапуска кодера.
    pub fn set_view_assist(&self, mode: ViewAssistMode) -> Result<(), String> {
        let render_mode = match mode {
            ViewAssistMode::FlatLog => VideoViewAssistMode::FlatLog,
            ViewAssistMode::Rec709Preview => VideoViewAssistMode::Rec709Preview,
        };
        let delivery = self.render.video_probe(VideoProbeCommand::SetViewAssist(render_mode));
        if !matches!(delivery, ControlDelivery::Delivered) {
            return Err(format!("команда SetViewAssist не доставлена рендеру: {delivery:?}"));
        }
        Ok(())
    }

    /// Запускает неблокирующее фото во время записи видео (`VD19` / A1).
    pub fn trigger_video_still(
        &self,
        format: VideoStillFormatChoice,
    ) -> Result<std::sync::mpsc::Receiver<Result<VideoStillCaptureOutcome, String>>, String> {
        let Some(services) = &self.still_services else {
            return Err("сервисы сохранения видеофото не подключены".to_owned());
        };
        let Some((width, height)) = self.active_extent else {
            return Err("видеозапись неактивна".to_owned());
        };
        let shot = VideoStillShot {
            width,
            height,
            rotation_degrees: self.active_orientation_degrees,
            // Срок снимка рендер считает по своим часам, поэтому момент нажатия берётся у тех же часов приложения.
            requested_at: self.time.instant(),
        };
        let started = start_video_still(services, &self.render, format, shot);
        // Фото во время записи принято в работу: действие человека пишет владелец записи.
        if started.is_ok() {
            self.journal.action(ActionRecord::PhotoInRecording);
        }
        started
    }

    /// Периодический опрос состояния рендера, прерываний (`A2`), здоровья кодера, места (`A4`) и тепла (`VD2`).
    pub fn poll_tick(&mut self, thermal: ThermalStatus, render_status: Option<&RenderStatus>) -> CoordinatorAction {
        let action = self.poll_tick_unjournaled(thermal, render_status);
        // Автостоп (потеря кодера, прерывание, нагрев, место) пишет тот, кто его решил: рекордер на выходе опроса.
        if let CoordinatorAction::NeedFinalize(reason) = &action {
            self.journal.event(EventRecord::AutoStop {
                reason: stop_reason_label(reason),
            });
        }
        action
    }

    fn poll_tick_unjournaled(
        &mut self,
        thermal: ThermalStatus,
        render_status: Option<&RenderStatus>,
    ) -> CoordinatorAction {
        if let Some(status) = render_status
            && let Some(vf) = status.backend.viewfinder.as_ref()
        {
            self.coordinator.note_render_stats(
                vf.video_probe.frames_composed,
                vf.video_probe.drops_camera_lost,
                vf.video_probe.drops_encoder_busy,
                0,
            );
            self.coordinator
                .note_front_doubled_frames(vf.video_probe.front_doubled_frames);
            // Рендер потерял кодер не по стопу: файл оборван, запись обязана закончиться с причиной.
            if let Some(reason) = self.loss_watch.loss_since_attach(&vf.video_probe) {
                return CoordinatorAction::NeedFinalize(reason);
            }
            let writing = match self.coordinator.recording_state() {
                RecordingState::Paused => FileWriting::Paused,
                _ => FileWriting::Running,
            };
            let now = self.now_boottime();
            if let Some(reason) = self.frames_watch.check(now, vf.counters.frames_processed, writing) {
                tracing::error!(target: LOG_TARGET, ?reason, "запись останавливается: камера перестала отдавать кадры");
                return CoordinatorAction::NeedFinalize(reason);
            }
        }
        if let Some(interrupt_reason) = self.interrupt_signal.take() {
            return CoordinatorAction::NeedFinalize(interrupt_reason);
        }
        self.coordinator.poll_tick(thermal)
    }

    /// Стоп записи: `DetachEncoder` с границей стопа, ожидание закрытия кодера, финализация файла и звук стопа.
    ///
    /// Взвод превью видео НЕ снимается (превью = следующая запись, без перенастройки камеры), кроме разовой
    /// записи (QuickTake, сценарии): у неё взвод живёт до стопа и снимается здесь, возвращая превью фото.
    pub fn stop_and_finalize(
        &mut self,
        reason: VideoStopReason,
        render_status_source: &dyn RenderStatusSource,
        timeout: Duration,
    ) -> Result<VideoStopOutcome, String> {
        self.loss_watch.end();
        self.frames_watch.end();
        let lost_at_detach = self.detach_encoder_and_wait(render_status_source);
        let reason = reason_after_detach(reason, lost_at_detach);
        self.active_extent = None;
        self.tell_camera_recording_stopped();
        let one_shot_arm = self.recording_arm_lifetime.take() == Some(ArmLifetime::UntilRecordingStops);

        // Файл важнее камеры: сначала финализация (кодер уже отключён, хвост дописан), и только потом возврат
        // камеры к базе. Возврат ждёт подтверждения рендера (до 2 с), режима камеры и 3A (до 3 с каждый) — файл не
        // должен висеть незакрытым всё это время.
        let finalized = self
            .coordinator
            .finalize_after_render_detach(reason, timeout)
            .cloned()
            .map_err(|err| err.to_string());
        // Файл закрыт, все пакеты записаны (поток муксера дождались в финализации): журнал записи закрывается.
        self.journal.end();
        // Звук остановки играется СТРОГО ПОСЛЕ закрытия аудио/видео муксера, чтобы никогда не попасть в файл.
        let outcome = finalized.map(|phase| self.stop_outcome_for(phase));

        if one_shot_arm {
            // Разовая запись (QuickTake, сценарии): путь снимается и при сбое финализации тоже — иначе превью
            // осталось бы взведённым под запись, которой уже нет.
            self.disarm_path().log_if_incomplete("конец разовой записи");
        }
        outcome
    }

    /// Итог остановки по фазе координатора после финализации; звук стопа — только для сохранённого файла.
    fn stop_outcome_for(&self, phase: CoordinatorPhase) -> VideoStopOutcome {
        match phase {
            CoordinatorPhase::Saved(saved) => {
                self.play_stop_sound_if_enabled();
                VideoStopOutcome::Saved(saved)
            }
            CoordinatorPhase::SavedWithReason { saved, reason } => {
                self.play_stop_sound_if_enabled();
                VideoStopOutcome::SavedWithReason { saved, reason }
            }
            CoordinatorPhase::Failed(reason) => VideoStopOutcome::Failed(reason),
            other => VideoStopOutcome::Failed(VideoStopReason::EncoderOrMuxerError {
                detail: format!("неожиданная фаза после финализации: {other:?}"),
            }),
        }
    }

    fn play_stop_sound_if_enabled(&self) {
        if self.record_sound == VideoRecordSoundSetting::On {
            let _ = self.shutter_sound.play_video_stop_sound();
        }
    }

    /// Отключает кодер границей «сейчас» и ждёт, пока рендер допишет хвост и закроет подключение. `Some(причина)` —
    /// рендер потерял кодер ещё до стопа (файл оборван): запись обязана закончиться этой причиной.
    fn detach_encoder_and_wait(&self, render_status_source: &dyn RenderStatusSource) -> Option<VideoStopReason> {
        let mark = mark_encoder_close(render_status_source);
        // Граница стопа — момент нажатия в `CLOCK_BOOTTIME`: рендер дописывает хвост до кадра границы.
        let ends_at = RecordBoundary::at(self.now_boottime());
        let delivery = self.render.video_probe(VideoProbeCommand::DetachEncoder { ends_at });
        if !matches!(delivery, ControlDelivery::Delivered) {
            tracing::warn!(target: LOG_TARGET, ?delivery, "отключение кодера не доставлено рендеру");
            return None;
        }
        self.journal.action(ActionRecord::RecordStop {
            boundary_ns: Some(ends_at.as_nanos()),
        });
        match await_encoder_close(render_status_source, mark, RENDER_DETACH_TIMEOUT) {
            EncoderCloseWait::Closed | EncoderCloseWait::DetachHandled => {}
            EncoderCloseWait::StatusUnavailable => {
                tracing::warn!(target: LOG_TARGET, "статуса рендера нет: закрытие кодера не подтверждено");
            }
            EncoderCloseWait::EncoderLost { loss } => {
                tracing::error!(target: LOG_TARGET, ?loss, "на стопе кодера уже не было: рендер потерял его раньше, файл оборван");
                return Some(stop_reason_for_loss(loss));
            }
            EncoderCloseWait::TimedOut => {
                tracing::error!(target: LOG_TARGET, timeout = ?RENDER_DETACH_TIMEOUT, "рендер не закрыл кодер за срок: финализация всё равно");
            }
        }
        None
    }
}

/// Отказ отправки команды камере не глотается молча: громко в журнал (запись продолжается).
pub(super) fn log_camera_send<T>(command: &'static str, sent: Result<T, camera_core::command::CommandRejected>) {
    if let Err(error) = sent {
        tracing::warn!(target: LOG_TARGET, command, %error, "движок камеры не принял команду");
    }
}
