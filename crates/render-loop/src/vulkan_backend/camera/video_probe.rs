//! Контроллер и GPU-приёмник измерительной пробы записи видео 06a внутри сессии камеры.
//!
//! # Архитектура и инварианты
//! * Когда приёмник НЕ подключён (`sink` равен `None`), проба не выделяет ни одного объекта GPU
//!   и не добавляет команд, барьеров или семафоров к кадру видоискателя.
//! * Новый кадр видоискателя после прохода ISP остаётся в `SHADER_READ_ONLY_OPTIMAL` для
//!   `Fragment`: `VideoProbeController` читает то же `ViewfinderImage` во фрагментном компоновщике
//!   цели кодера внутри ТОГО ЖЕ командного буфера показа (`frame.command_buffer()`).
//! * Синхронизация: `acquire_semaphore` кодера ждётся на стадии `COLOR_ATTACHMENT_OUTPUT` в общем
//!   сабмите показа; `render_finished_semaphore` кодера сигналится в конце того же сабмита
//!   (`ALL_COMMANDS`) и передаётся в `vkQueuePresentKHR` кодера только при `SubmitProgress::Submitted`.
//! * Если сабмит сорвался до очереди (`SubmitProgress::NotSubmitted`), вызывается `mark_acquire_tainted`,
//!   и при `Detach` цель ждёт `vkDeviceWaitIdle`, не вешая семафор в воздухе.
//! * Любой сбой кодера (`Busy`, ошибка записи, ошибка `queue_present`) НИКОГДА не ломает живой
//!   экран видоискателя: кадр кодера учитывается в диагностике пропуском (решение V1), экран
//!   продолжает показываться и возвращать лизинги камеры штатно.

use std::collections::VecDeque;

use ash::vk;
use camera_contract::ids::LensFacing;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::swapchain::{DisplayTarget, PresentationSurface};
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderAttachError, VideoEncoderDetachError, VideoEncoderError,
    VideoEncoderSurfaceTarget,
};
use isp_model::image::DisplayGamut;
use isp_model::output::OutputProfile;
use isp_vulkan::video::VideoWarpGrid;
use shell_contract::surface::NativeSurface;
use shell_contract::video_probe::VideoProbeDropReason;

use super::pipelines::CameraPipelines;
use super::pipelines::video_chain::{VideoChainSpec, VideoChainTelemetry};
use super::video_color_view::{encoder_color_mode, output_profile_for_video_mode};
use super::video_pacing::{PacedFrameKind, VideoEncoderPacer};
use super::video_stabilization::{StabilizerDiagnosticsSnapshot, VideoStabilizerRuntime};
use super::video_still::VideoStillCapturer;
use super::viewfinder_stats::ViewfinderStats;
use crate::viewfinder::{
    ActiveWarpGridSlot, AwbFrameIdentity, VideoDenoiseProfile, VideoProbeChainMode, VideoProbeColorMode,
    VideoProbeCommandOutcome, VideoProbeDropEvent, VideoProbeSinkDiagnostics, VideoProbeSubmittedStamp,
    VideoProbeTargetExtent, VideoStillRequest, VideoViewAssistMode,
};

const LOG_TARGET: &str = "fasticamera::render::video_probe";
/// Сколько последних событий отправки/пропуска хранится в снимке диагностики за один опрос.
const MAX_EVENT_HISTORY: usize = 512;

/// Абстракция приёмника кадров видеокодера (боевой Vulkan swapchain или тестовый fake для ПК-стенда).
pub trait VideoProbeSinkBackend: Send {
    fn color_mode(&self) -> VideoProbeColorMode;
    fn target_extent(&self) -> VideoProbeTargetExtent;
    fn display_timing_supported(&self) -> bool;
    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError>;
    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError>;
    /// Записывает композицию с дополнительными параметрами (`blur_radius_px` при холодном переключении `A2`).
    fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        let _ = view;
        self.record_compose(command_buffer, acquired, source, source_window)
    }
    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError>;
    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError>;
    fn mark_acquire_tainted(&mut self);
    fn detach(self: Box<Self>) -> Result<(), String>;
}

/// Боевой приёмник поверх [`VideoEncoderSurfaceTarget`].
pub(in crate::vulkan_backend) struct VulkanVideoEncoderSink {
    target: VideoEncoderSurfaceTarget,
    color_mode: VideoProbeColorMode,
    target_extent: VideoProbeTargetExtent,
    /// На ПК-стенде (`Headless`) `NativeSurface` удерживается здесь и освобождается только после `detach`.
    _held_surface: Option<NativeSurface>,
}

impl VulkanVideoEncoderSink {
    /// Подключает swapchain видеокодера к `surface`. При ошибке поверхность корректно отпускается.
    pub(in crate::vulkan_backend) fn attach(
        context: &GpuContext,
        presentation: PresentationSurface,
        held_surface: Option<NativeSurface>,
        extent: VideoProbeTargetExtent,
        color_mode: VideoProbeColorMode,
        frame_slots: usize,
    ) -> Result<Box<dyn VideoProbeSinkBackend>, VideoProbeCommandOutcome> {
        let gpu_mode = encoder_color_mode(color_mode);
        let target_extent = vk::Extent2D {
            width: extent.width,
            height: extent.height,
        };
        match VideoEncoderSurfaceTarget::attach(context, presentation, target_extent, gpu_mode, frame_slots) {
            Ok(target) => {
                let info = target.info();
                Ok(Box::new(Self {
                    target,
                    color_mode,
                    target_extent: VideoProbeTargetExtent {
                        width: info.extent.width,
                        height: info.extent.height,
                    },
                    _held_surface: held_surface,
                }))
            }
            Err(VideoEncoderAttachError { error, surface }) => {
                let _ = surface;
                drop(held_surface);
                tracing::warn!(target: LOG_TARGET, %error, "поверхность видеокодера отклонена");
                Err(VideoProbeCommandOutcome::Rejected {
                    reason: error.to_string(),
                })
            }
        }
    }
}

impl VideoProbeSinkBackend for VulkanVideoEncoderSink {
    fn color_mode(&self) -> VideoProbeColorMode {
        self.color_mode
    }

    fn target_extent(&self) -> VideoProbeTargetExtent {
        self.target_extent
    }

    fn display_timing_supported(&self) -> bool {
        self.target.info().display_timing_supported
    }

    fn acquire_nonblocking(&mut self, frame_slot: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        self.target.acquire_nonblocking(frame_slot)
    }

    fn record_compose(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
    ) -> Result<(), GpuError> {
        self.target
            .record_compose(command_buffer, acquired, source, source_window)
    }

    fn record_compose_with_view(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        source: SampledImageView,
        source_window: SourceWindow,
        view: &CompositeViewOptions,
    ) -> Result<(), GpuError> {
        self.target
            .record_compose_with_view(command_buffer, acquired, source, source_window, view)
    }

    fn collect_slot(&mut self, frame_slot: usize) -> Result<(), GpuError> {
        self.target.collect_slot(frame_slot)
    }

    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError> {
        self.target.queue_present(acquired, present_id, sensor_timestamp_ns)
    }

    fn mark_acquire_tainted(&mut self) {
        self.target.mark_acquire_tainted();
    }

    fn detach(self: Box<Self>) -> Result<(), String> {
        let Self {
            target, _held_surface, ..
        } = *self;
        let result = target.detach();
        drop(_held_surface);
        match result {
            Ok(surface) => {
                let _ = surface;
                Ok(())
            }
            Err(VideoEncoderDetachError { error, surface }) => {
                let _ = surface;
                Err(error.to_string())
            }
        }
    }
}

/// Накопительная диагностика видеопробы (живёт внутри `ViewfinderStats`, поэтому переживает `Detach`).
#[derive(Debug, Default)]
pub(super) struct VideoProbeStats {
    active: bool,
    failed: bool,
    color_mode: Option<VideoProbeColorMode>,
    target_extent: Option<VideoProbeTargetExtent>,
    display_timing_supported: bool,
    frames_composed: u64,
    drops_camera_lost: u64,
    drops_encoder_busy: u64,
    drops_encoder_error: u64,
    drops_render_not_live: u64,
    last_error: Option<String>,
    next_submitted_seq: u64,
    next_drop_seq: u64,
    submitted_stamps: VecDeque<VideoProbeSubmittedStamp>,
    drop_events: VecDeque<VideoProbeDropEvent>,
    chain_mode: Option<VideoProbeChainMode>,
    video_denoise_profile: Option<VideoDenoiseProfile>,
    video_output_extent: Option<VideoProbeTargetExtent>,
    unified_frames_rendered: u64,
    video_isp_gpu_us_last: Option<u64>,
    paused: bool,
    paused_offset_ns: i64,
    view_assist: VideoViewAssistMode,
    stabilizer: StabilizerDiagnosticsSnapshot,
    front_upsampled_frames: u64,
    held_transition_frames: u64,
}

impl VideoProbeStats {
    pub(super) fn note_attached(
        &mut self,
        color_mode: VideoProbeColorMode,
        target_extent: VideoProbeTargetExtent,
        display_timing_supported: bool,
        chain_spec: Option<VideoChainSpec>,
    ) {
        self.active = true;
        self.failed = false;
        self.color_mode = Some(color_mode);
        self.target_extent = Some(target_extent);
        self.display_timing_supported = display_timing_supported;
        self.last_error = None;
        self.paused = false;
        self.paused_offset_ns = 0;
        match chain_spec {
            Some(spec) => {
                self.chain_mode = Some(VideoProbeChainMode::UnifiedVideoIsp);
                self.video_denoise_profile = Some(spec.denoise_profile());
                self.video_output_extent = Some(VideoProbeTargetExtent {
                    width: spec.target_extent.width,
                    height: spec.target_extent.height,
                });
            }
            None => {
                self.chain_mode = Some(VideoProbeChainMode::LegacyViewfinderUpscale);
                self.video_denoise_profile = None;
                self.video_output_extent = None;
            }
        }
    }

    pub(super) fn note_chain_telemetry(&mut self, telemetry: VideoChainTelemetry) {
        self.unified_frames_rendered = telemetry.unified_frames_rendered;
        self.video_isp_gpu_us_last = telemetry.video_isp_gpu_us_last;
    }

    pub(super) fn note_detached(&mut self) {
        self.active = false;
        self.paused = false;
        self.stabilizer.active = false;
        self.stabilizer.buffered_frames = 0;
    }

    pub(super) fn note_pause_state(&mut self, paused: bool, paused_offset_ns: i64) {
        self.paused = paused;
        self.paused_offset_ns = paused_offset_ns;
    }

    pub(super) fn note_view_assist(&mut self, view_assist: VideoViewAssistMode) {
        self.view_assist = view_assist;
    }

    pub(super) fn note_stabilizer(&mut self, snapshot: StabilizerDiagnosticsSnapshot) {
        self.stabilizer = snapshot;
    }

    pub(super) fn note_pacing_counters(&mut self, front_upsampled: u64, held_transition: u64) {
        self.front_upsampled_frames = front_upsampled;
        self.held_transition_frames = held_transition;
    }

    pub(super) fn note_submitted(&mut self, present_id: u32, sensor_timestamp_ns: i64) {
        self.frames_composed += 1;
        self.next_submitted_seq += 1;
        push_bounded(
            &mut self.submitted_stamps,
            VideoProbeSubmittedStamp {
                seq: self.next_submitted_seq,
                present_id,
                sensor_timestamp_ns,
            },
        );
    }

    pub(super) fn note_drop(
        &mut self,
        reason: VideoProbeDropReason,
        sensor_timestamp_ns: Option<i64>,
        sequence: Option<u64>,
    ) {
        match reason {
            VideoProbeDropReason::CameraLost => self.drops_camera_lost += 1,
            VideoProbeDropReason::EncoderBusy => self.drops_encoder_busy += 1,
            VideoProbeDropReason::EncoderError => self.drops_encoder_error += 1,
            VideoProbeDropReason::RenderNotLive | VideoProbeDropReason::ViewfinderOverflow => {
                self.drops_render_not_live += 1;
            }
        }
        self.next_drop_seq += 1;
        push_bounded(
            &mut self.drop_events,
            VideoProbeDropEvent {
                seq: self.next_drop_seq,
                sensor_timestamp_ns,
                sequence,
                reason,
            },
        );
    }

    pub(super) fn note_failed(&mut self, reason: String) {
        self.failed = true;
        self.active = false;
        self.last_error = Some(reason);
    }

    pub(super) fn snapshot(&self) -> VideoProbeSinkDiagnostics {
        VideoProbeSinkDiagnostics {
            active: self.active,
            failed: self.failed,
            color_mode: self.color_mode,
            target_extent: self.target_extent,
            display_timing_supported: self.display_timing_supported,
            frames_composed: self.frames_composed,
            drops_camera_lost: self.drops_camera_lost,
            drops_encoder_busy: self.drops_encoder_busy,
            drops_encoder_error: self.drops_encoder_error,
            drops_render_not_live: self.drops_render_not_live,
            last_error: self.last_error.clone(),
            submitted_stamps: self.submitted_stamps.iter().copied().collect(),
            drop_events: self.drop_events.iter().copied().collect(),
            chain_mode: self.chain_mode,
            video_denoise_profile: self.video_denoise_profile,
            video_output_extent: self.video_output_extent,
            unified_frames_rendered: self.unified_frames_rendered,
            video_isp_gpu_us_last: self.video_isp_gpu_us_last,
            paused: self.paused,
            paused_offset_ns: self.paused_offset_ns,
            view_assist: self.view_assist,
            stabilization_active: self.stabilizer.active,
            stabilizer_buffered_frames: self.stabilizer.buffered_frames,
            stabilizer_flushed_frames: self.stabilizer.flushed_frames,
            cpu_video_frame_copies: 0,
            stabilizer_degraded_frames: self.stabilizer.degraded_frames,
            front_upsampled_frames: self.front_upsampled_frames,
            held_transition_frames: self.held_transition_frames,
        }
    }
}

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() >= MAX_EVENT_HISTORY {
        let _ = queue.pop_front();
    }
    queue.push_back(item);
}

/// Запись кодера, ожидающая исхода сабмита текущего кадра показа.
pub(in crate::vulkan_backend::camera) struct PendingEncoderFrame {
    pub(in crate::vulkan_backend::camera) acquired: AcquiredEncoderImage,
    pub(in crate::vulkan_backend::camera) effective_timestamp_ns: i64,
    pub(in crate::vulkan_backend::camera) now_mono_ns: i64,
    pub(in crate::vulkan_backend::camera) sequence: Option<u64>,
    pub(in crate::vulkan_backend::camera) kind: PacedFrameKind,
}

/// Управляет подключённым приёмником видеопробы в `CameraSession`.
#[derive(Default)]
pub(in crate::vulkan_backend::camera) struct VideoProbeController {
    pub(super) sink: Option<Box<dyn VideoProbeSinkBackend>>,
    active_chain_spec: Option<VideoChainSpec>,
    pub(super) stabilizer: Option<VideoStabilizerRuntime>,
    pub(super) current_frame_warp: Option<VideoWarpGrid>,
    pub(super) active_warp_slot: ActiveWarpGridSlot,
    pub(super) pacer: VideoEncoderPacer,
    failed: bool,
    paused: bool,
    paused_offset_ns: i64,
    saw_first_camera_frame: bool,
    next_present_id: u32,
    last_identity: Option<AwbFrameIdentity>,
    still_capturer: Option<VideoStillCapturer>,
}

impl VideoProbeController {
    /// Подключён ли уже приёмник видеопробы.
    pub(super) fn is_attached(&self) -> bool {
        self.sink.is_some()
    }

    /// Спецификация активной единой видеоцепочки `16b`, если она включена для текущего приёмника.
    pub(super) fn active_chain_spec(&self) -> Option<VideoChainSpec> {
        self.active_chain_spec
    }

    /// Профиль выхода `IspParams` / `VideoFastIsp` для активного видеопотока (`SDR` вне единой цепочки `16b`).
    pub(super) fn active_output_profile(&self, display_gamut: DisplayGamut) -> OutputProfile {
        let active_mode = self
            .active_chain_spec
            .and(self.sink.as_ref().map(|sink| sink.color_mode()));
        output_profile_for_video_mode(active_mode, display_gamut)
    }

    /// Переключает экранный режим `View Assist` без сброса активной видеозаписи.
    pub(super) fn set_view_assist(
        &mut self,
        mode: VideoViewAssistMode,
        stats: &mut ViewfinderStats,
    ) -> VideoProbeCommandOutcome {
        stats.video_probe_mut().note_view_assist(mode);
        VideoProbeCommandOutcome::Applied
    }

    /// Готов ли приёмник принимать новые кадры видоискателя (активен, не сломан и не на паузе).
    pub(super) fn is_ready(&self) -> bool {
        self.sink.is_some() && !self.failed && !self.paused
    }

    /// Фиксирует идентификатор последнего живого кадра видео-ISP для метаданных видеофото (`VD19`).
    pub(super) fn note_live_identity(&mut self, identity: AwbFrameIdentity) {
        self.last_identity = Some(identity);
    }

    /// Ставит приёмник видеокодера на паузу без отсоединения swapchain и без счёта пропусков.
    pub(super) fn pause(&mut self, stats: &mut ViewfinderStats) -> VideoProbeCommandOutcome {
        if self.sink.is_none() || self.failed {
            return VideoProbeCommandOutcome::Rejected {
                reason: "нет активной видеозаписи для паузы".to_owned(),
            };
        }
        if self.paused {
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеозапись уже на паузе".to_owned(),
            };
        }
        self.paused = true;
        self.pacer.set_paused(true, self.paused_offset_ns);
        stats.video_probe_mut().note_pause_state(true, self.paused_offset_ns);
        VideoProbeCommandOutcome::Applied
    }

    /// Возобновляет отправку кадров видеокодеру, вычитая накопленный `paused_offset_ns` из меток времени.
    pub(super) fn resume(&mut self, paused_offset_ns: i64, stats: &mut ViewfinderStats) -> VideoProbeCommandOutcome {
        if self.sink.is_none() || self.failed {
            return VideoProbeCommandOutcome::Rejected {
                reason: "нет активной видеозаписи для возобновления".to_owned(),
            };
        }
        if !self.paused {
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеозапись не находится на паузе".to_owned(),
            };
        }
        if paused_offset_ns < self.paused_offset_ns {
            return VideoProbeCommandOutcome::Rejected {
                reason: format!(
                    "накопленный сдвиг паузы {paused_offset_ns} нс меньше прежнего {}",
                    self.paused_offset_ns
                ),
            };
        }
        self.paused = false;
        self.paused_offset_ns = paused_offset_ns;
        self.pacer.set_paused(false, paused_offset_ns);
        stats.video_probe_mut().note_pause_state(false, paused_offset_ns);
        VideoProbeCommandOutcome::Applied
    }

    /// Запускает неблокирующий захват фото во время записи видео из активного `VideoFastIsp`.
    pub(super) fn capture_video_still(
        &mut self,
        context: &GpuContext,
        pipelines: &CameraPipelines,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        if self.still_capturer.is_none() {
            match VideoStillCapturer::new(context) {
                Ok(capturer) => self.still_capturer = Some(capturer),
                Err(reason) => {
                    let _ = request.responder.send(Err(reason.clone()));
                    return VideoProbeCommandOutcome::Rejected { reason };
                }
            }
        }
        let Some(capturer) = self.still_capturer.as_mut() else {
            return VideoProbeCommandOutcome::Rejected {
                reason: "захватчик видеофото недоступен".to_owned(),
            };
        };
        capturer.start_capture(pipelines, self.last_identity, request)
    }

    /// Подключает готовый `sink`; отклоняет повторное подключение без потери текущего.
    pub(super) fn attach_sink(
        &mut self,
        sink: Box<dyn VideoProbeSinkBackend>,
        chain_spec: Option<VideoChainSpec>,
        stats: &mut ViewfinderStats,
    ) -> VideoProbeCommandOutcome {
        if self.sink.is_some() {
            // При повторном подключении входящий приёмник нужно корректно разобрать.
            let _ = sink.detach();
            return VideoProbeCommandOutcome::AlreadyAttached;
        }
        self.failed = false;
        self.paused = false;
        self.paused_offset_ns = 0;
        self.saw_first_camera_frame = false;
        self.next_present_id = 1;
        self.active_chain_spec = chain_spec;
        self.pacer.reset(chain_spec.map_or(30, |spec| spec.fps));
        stats.video_probe_mut().note_attached(
            sink.color_mode(),
            sink.target_extent(),
            sink.display_timing_supported(),
            chain_spec,
        );
        stats.video_probe_mut().note_pacing_counters(0, 0);
        self.sink = Some(sink);
        VideoProbeCommandOutcome::Applied
    }

    /// Отсоединяет приёмник, предварительно дождавшись окончания сабмитов цели показа.
    pub(super) fn detach(&mut self, display: &DisplayTarget, stats: &mut ViewfinderStats) -> VideoProbeCommandOutcome {
        let Some(sink) = self.sink.take() else {
            return VideoProbeCommandOutcome::NothingToDetach;
        };
        let gpu_wait = display.wait_for_submitted_frames();
        self.failed = false;
        self.paused = false;
        self.paused_offset_ns = 0;
        self.saw_first_camera_frame = false;
        self.active_chain_spec = None;
        self.pacer.reset(30);
        stats.video_probe_mut().note_detached();
        match gpu_wait {
            Ok(()) => {
                if let Err(error) = sink.detach() {
                    tracing::warn!(target: LOG_TARGET, %error, "ошибка отсоединения цели видеокодера");
                    stats.video_probe_mut().note_failed(error);
                }
            }
            Err(error) => {
                // Сабмиты экрана ещё могли ссылаться на компоновщик или картинки кодера: намеренно
                // не уничтожаем swapchain, как требует правило безопасности Vulkan.
                tracing::error!(
                    target: LOG_TARGET,
                    %error,
                    "GPU не освободился до detach видеокодера: приёмник оставлен в утечке"
                );
                stats.video_probe_mut().note_failed(error.to_string());
                std::mem::forget(sink);
            }
        }
        VideoProbeCommandOutcome::Applied
    }

    /// Учитывает потери камеры перед новым кадром (кроме самого первого после `Attach`).
    pub(super) fn note_camera_frame_arrival(&mut self, lost_before: u64, stats: &mut ViewfinderStats) {
        if !self.is_ready() {
            return;
        }
        if self.saw_first_camera_frame && lost_before > 0 {
            for _ in 0..lost_before {
                stats
                    .video_probe_mut()
                    .note_drop(VideoProbeDropReason::CameraLost, None, None);
            }
        }
        self.saw_first_camera_frame = true;
    }

    /// Учитывает новый кадр камеры, который не попал на вход кодера из-за неготовности видоискателя.
    pub(super) fn note_render_not_live(
        &mut self,
        sensor_timestamp_ns: Option<i64>,
        sequence: Option<u64>,
        stats: &mut ViewfinderStats,
    ) {
        if self.is_ready() {
            stats
                .video_probe_mut()
                .note_drop(VideoProbeDropReason::RenderNotLive, sensor_timestamp_ns, sequence);
        }
    }

    /// Подтверждает прохождение fence слота `frame_slot` для внутреннего компоновщика кодера
    /// и опрашивает незавершённую работу видеофото.
    pub(super) fn collect_slot(&mut self, frame_slot: usize) {
        if let Some(sink) = self.sink.as_mut()
            && let Err(error) = sink.collect_slot(frame_slot)
        {
            tracing::warn!(target: LOG_TARGET, %error, frame_slot, "ошибка освобождения слота видеокодера");
        }
        if let Some(capturer) = self.still_capturer.as_mut() {
            capturer.poll();
        }
    }

    /// Пытается получить картинку swapchain кодера и записать в `command_buffer` композицию
    /// свежего `VideoOutputImage`/`ViewfinderImage`. Любой отказ изолируется от экрана.
    #[expect(
        clippy::too_many_arguments,
        reason = "единый вход записи живого кадра кодера с учётом pacing и активной стороны"
    )]
    pub(super) fn try_record_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        pipelines: &CameraPipelines,
        identity: AwbFrameIdentity,
        facing: LensFacing,
        now_mono_ns: i64,
        stats: &mut ViewfinderStats,
    ) -> Option<PendingEncoderFrame> {
        if !self.is_ready() {
            return None;
        }
        let Some((source, window)) = pipelines.live_video_source() else {
            self.note_render_not_live(Some(identity.sensor_timestamp_nanos), Some(identity.sequence), stats);
            return None;
        };
        let effective_pts_ns = self
            .pacer
            .prepare_live_pts(facing, identity.sensor_timestamp_nanos, now_mono_ns);
        self.acquire_and_compose_encoder(
            command_buffer,
            frame_slot,
            source,
            window,
            &CompositeViewOptions::PASSTHROUGH,
            effective_pts_ns,
            now_mono_ns,
            Some(identity.sequence),
            PacedFrameKind::Live,
            stats,
        )
    }

    /// Сабмит кадра показа сорвался до очереди: семафор acquire кодера не потреблён GPU.
    pub(super) fn on_submit_not_submitted(&mut self, pending: PendingEncoderFrame, stats: &mut ViewfinderStats) {
        if let Some(sink) = self.sink.as_mut() {
            sink.mark_acquire_tainted();
        }
        self.fail_stream(
            "сабмит кадра показа не дошёл до очереди Vulkan".to_owned(),
            Some(pending.effective_timestamp_ns),
            pending.sequence,
            stats,
        );
    }

    /// Сабмит кадра показа принят очередью: ставим кадр кодера на показ с `SENSOR_TIMESTAMP`.
    pub(super) fn on_submit_succeeded(&mut self, pending: PendingEncoderFrame, stats: &mut ViewfinderStats) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        let present_id = self.next_present_id;
        self.next_present_id = self.next_present_id.checked_add(1).unwrap_or(1);
        let ts_ns = pending.effective_timestamp_ns;
        match sink.queue_present(pending.acquired, present_id, ts_ns) {
            Ok(()) => {
                self.pacer
                    .note_frame_submitted(ts_ns, pending.now_mono_ns, pending.kind);
                let counters = self.pacer.counters();
                let vp_stats = stats.video_probe_mut();
                vp_stats.note_submitted(present_id, ts_ns);
                vp_stats.note_pacing_counters(counters.front_upsampled_frames, counters.held_transition_frames);
            }
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, present_id, "ошибка показа кадра видеокодера");
                sink.mark_acquire_tainted();
                self.fail_stream(
                    format!("vkQueuePresentKHR кодера: {error}"),
                    Some(ts_ns),
                    pending.sequence,
                    stats,
                );
            }
        }
    }

    /// Освобождает или намеренно оставляет приёмник в утечке при закрытии `CameraSession`.
    pub(super) fn shutdown(mut self, gpu_idle: bool, stats: &mut ViewfinderStats) {
        if let Some(capturer) = self.still_capturer.take() {
            capturer.shutdown(gpu_idle);
        }
        self.abort_stabilizer_queue(stats);
        self.stabilizer = None;
        let Some(sink) = self.sink.take() else {
            return;
        };
        stats.video_probe_mut().note_detached();
        if gpu_idle {
            if let Err(error) = sink.detach() {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка detach видеокодера при shutdown");
                stats.video_probe_mut().note_failed(error);
            }
        } else {
            std::mem::forget(sink);
        }
    }

    pub(super) fn fail_stream(
        &mut self,
        reason: String,
        sensor_timestamp_ns: Option<i64>,
        sequence: Option<u64>,
        stats: &mut ViewfinderStats,
    ) {
        self.failed = true;
        stats
            .video_probe_mut()
            .note_drop(VideoProbeDropReason::EncoderError, sensor_timestamp_ns, sequence);
        stats.video_probe_mut().note_failed(reason);
    }
}

#[cfg(test)]
#[path = "video_probe_tests.rs"]
mod tests;
