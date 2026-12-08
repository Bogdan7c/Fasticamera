//! Тактирование видеокодера при смене камер (`A1`, `A2`) и холодных паузах потока.
//!
//! Владелец расписания синтетических кадров во время записи — [`VideoEncoderPacer`]:
//! * при переключении `back ↔ front` (холодное переоткрытие `StreamInactive`, ~0.3–0.4 с) выдаёт
//!   мягко размытый последний кадр на целевом FPS записи, удерживая PTS без скачков и чёрных кадров;
//! * при работе фронтальной камеры на `30 fps` внутри ролика `50/60 fps` (`VD3`, `A1`) повторяет
//!   последний готовый кадр с фазово согласованным `CLOCK_BOOTTIME` PTS, минуя `FusedDenoiser`.

use ash::vk;
use camera_contract::ids::LensFacing;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, VideoEncoderAcquire};
use shell_contract::video_probe::VideoProbeDropReason;

use super::pipelines::CameraPipelines;
use super::video_probe::{PendingEncoderFrame, VideoProbeController};
use super::viewfinder_stats::ViewfinderStats;

const LOG_TARGET: &str = "fasticamera::render::video_pacing";

const NS_PER_SEC: i64 = 1_000_000_000;
const DEFAULT_FPS: u32 = 30;
/// Частота записи, начиная с которой фронтальная `30 fps` дотягивается повтором (`50/60 fps`, но не `24/30`).
const HIGH_FPS_UPSAMPLE_THRESHOLD: u32 = 45;
/// Минимальный шаг монотонного PTS при разной задержке конвейера старой и новой камеры (1 мс).
const MIN_MONO_PTS_STEP_NS: i64 = 1_000_000;
/// Длительность плавного нарастания мягкого размытия во время холодного переоткрытия (120 мс).
const TRANSITION_BLUR_RAMP_NS: i64 = 120_000_000;
/// Максимальный радиус мягкого размытия удержанного кадра в `image_compositor.frag`.
const MAX_TRANSITION_BLUR_PX: f32 = 10.0;
/// Предохранительный предел синтеза удержанных кадров, если новая камера зависла (> 2 с).
const MAX_TRANSITION_HOLD_NS: i64 = 2_000_000_000;
/// Максимальный интервал повтора одного живого кадра фронтальной камеры без свежего кадра (0.5 с).
const MAX_FRONT_UPSAMPLE_GAP_NS: i64 = 500_000_000;

/// Решение тактировщика для тика без нового готового кадра от активной камеры.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::vulkan_backend::camera) enum RepeatFrameDecision {
    /// Пока рано отправлять повторный кадр или активна задняя камера со штатным потоком.
    NotDue,
    /// Переход между камерами (`StreamInactive`): отправить удержанный кадр с мягким размытием.
    EmitHeldTransition { pts_ns: i64, blur_radius_px: f32 },
    /// Фронтальная камера (`30 fps`) внутри записи `50/60 fps`: повторить живой кадр без размытия.
    EmitFrontUpsample { pts_ns: i64 },
}

/// Какой вид отправленного кадра фиксировать в счётчиках диагностики.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum PacedFrameKind {
    Live,
    HeldTransition,
    FrontUpsample,
}

/// Счётчики синтетических кадров за время жизни активного подключения кодера.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct VideoPacingCounters {
    pub front_upsampled_frames: u64,
    pub held_transition_frames: u64,
}

/// Автономный тактировщик кадров видеокодера поверх [`super::video_probe::VideoProbeController`].
#[derive(Debug, Clone)]
pub(in crate::vulkan_backend::camera) struct VideoEncoderPacer {
    target_fps: u32,
    frame_period_ns: i64,
    current_facing: Option<LensFacing>,
    paused: bool,
    paused_offset_ns: i64,
    stream_inactive: bool,
    inactive_since_mono_ns: Option<i64>,
    last_live_pts_ns: Option<i64>,
    last_live_mono_ns: Option<i64>,
    last_emitted_pts_ns: Option<i64>,
    last_emitted_mono_ns: Option<i64>,
    counters: VideoPacingCounters,
}

impl Default for VideoEncoderPacer {
    fn default() -> Self {
        Self {
            target_fps: DEFAULT_FPS,
            frame_period_ns: NS_PER_SEC / i64::from(DEFAULT_FPS),
            current_facing: None,
            paused: false,
            paused_offset_ns: 0,
            stream_inactive: false,
            inactive_since_mono_ns: None,
            last_live_pts_ns: None,
            last_live_mono_ns: None,
            last_emitted_pts_ns: None,
            last_emitted_mono_ns: None,
            counters: VideoPacingCounters::default(),
        }
    }
}

impl VideoEncoderPacer {
    /// Сбрасывает расписание при новом подключении или отключении приёмника видеозаписи.
    pub(in crate::vulkan_backend::camera) fn reset(&mut self, target_fps: u32) {
        let effective_fps = if target_fps == 0 { DEFAULT_FPS } else { target_fps };
        *self = Self {
            target_fps: effective_fps,
            frame_period_ns: (NS_PER_SEC / i64::from(effective_fps)).max(MIN_MONO_PTS_STEP_NS),
            ..Self::default()
        };
    }

    /// Фиксирует изменение состояния паузы (`Pause` / `Resume`) и накопленного сдвига времени.
    pub(in crate::vulkan_backend::camera) fn set_paused(&mut self, paused: bool, paused_offset_ns: i64) {
        self.paused = paused;
        self.paused_offset_ns = paused_offset_ns;
        // После паузы ждём свежего живого кадра для нового якоря, сохраняя последний отправленный PTS
        // ради строгой монотонности таймштампов кодера.
        self.last_live_pts_ns = None;
        self.last_live_mono_ns = None;
        self.last_emitted_mono_ns = None;
        self.inactive_since_mono_ns = None;
    }

    /// Обновляет известную сторону камеры при поступлении нового RAW-кадра.
    pub(in crate::vulkan_backend::camera) fn note_camera_facing(&mut self, facing: LensFacing) {
        self.current_facing = Some(facing);
    }

    /// Переключает тактировщик в режим удержания при закрытии старой камеры (`StreamInactive`).
    pub(in crate::vulkan_backend::camera) fn on_stream_inactive(&mut self, now_mono_ns: i64) {
        if !self.stream_inactive {
            self.stream_inactive = true;
            self.inactive_since_mono_ns = Some(now_mono_ns);
        }
    }

    /// Вычисляет фазово-согласованный монотонный PTS для свежего кадра камеры и обновляет якорь.
    pub(in crate::vulkan_backend::camera) fn prepare_live_pts(
        &mut self,
        facing: LensFacing,
        sensor_timestamp_ns: i64,
        now_mono_ns: i64,
    ) -> i64 {
        self.current_facing = Some(facing);
        self.stream_inactive = false;
        self.inactive_since_mono_ns = None;

        let shifted = sensor_timestamp_ns.saturating_sub(self.paused_offset_ns);
        // При разной задержке конвейера старой и новой камеры (напр. back -> front) первый кадр
        // новой камеры может нести sensor_timestamp чуть раньше последнего удержанного — поджимаем вверх.
        let effective_pts = match self.last_emitted_pts_ns {
            Some(prev) if shifted <= prev => prev.saturating_add(MIN_MONO_PTS_STEP_NS),
            _ => shifted,
        };
        self.last_live_pts_ns = Some(effective_pts);
        self.last_live_mono_ns = Some(now_mono_ns);
        effective_pts
    }

    /// Записывает факт успешной постановки кадра в очередь кодера.
    pub(in crate::vulkan_backend::camera) fn note_frame_submitted(
        &mut self,
        pts_ns: i64,
        now_mono_ns: i64,
        kind: PacedFrameKind,
    ) {
        self.last_emitted_pts_ns = Some(pts_ns);
        self.last_emitted_mono_ns = Some(now_mono_ns);
        match kind {
            PacedFrameKind::Live => {}
            PacedFrameKind::HeldTransition => self.counters.held_transition_frames += 1,
            PacedFrameKind::FrontUpsample => self.counters.front_upsampled_frames += 1,
        }
    }

    /// Нужно ли разбудить `UnchangedFrameGate` на текущем тике для синтеза кадра кодеру.
    pub(in crate::vulkan_backend::camera) fn wants_render_tick(&self, now_mono_ns: i64) -> bool {
        self.decide_repeat_frame(now_mono_ns) != RepeatFrameDecision::NotDue
    }

    /// Определяет, пора ли на текущем тике отправить повторный или переходный размытый кадр.
    pub(in crate::vulkan_backend::camera) fn decide_repeat_frame(&self, now_mono_ns: i64) -> RepeatFrameDecision {
        if self.paused {
            return RepeatFrameDecision::NotDue;
        }
        let (Some(live_pts), Some(live_mono), Some(last_emitted_mono)) =
            (self.last_live_pts_ns, self.last_live_mono_ns, self.last_emitted_mono_ns)
        else {
            return RepeatFrameDecision::NotDue;
        };

        // Порог 0.9 от периода убирает пропуск каждого второго кадра при 60 Гц развёртке дисплея.
        let due_threshold = self.frame_period_ns * 9 / 10;
        if now_mono_ns.saturating_sub(last_emitted_mono) < due_threshold {
            return RepeatFrameDecision::NotDue;
        }

        let synthetic_raw = live_pts.saturating_add(now_mono_ns.saturating_sub(live_mono));
        let pts_ns = match self.last_emitted_pts_ns {
            Some(prev) if synthetic_raw <= prev => prev.saturating_add(MIN_MONO_PTS_STEP_NS),
            _ => synthetic_raw,
        };

        if self.stream_inactive {
            let since = self.inactive_since_mono_ns.unwrap_or(now_mono_ns);
            let inactive_elapsed = now_mono_ns.saturating_sub(since);
            if inactive_elapsed > MAX_TRANSITION_HOLD_NS {
                return RepeatFrameDecision::NotDue;
            }
            let t = (inactive_elapsed as f32 / TRANSITION_BLUR_RAMP_NS as f32).clamp(0.0, 1.0);
            let smooth = t * t * (3.0 - 2.0 * t);
            return RepeatFrameDecision::EmitHeldTransition {
                pts_ns,
                blur_radius_px: smooth * MAX_TRANSITION_BLUR_PX,
            };
        }

        if self.current_facing == Some(LensFacing::Front)
            && self.target_fps >= HIGH_FPS_UPSAMPLE_THRESHOLD
            && now_mono_ns.saturating_sub(live_mono) <= MAX_FRONT_UPSAMPLE_GAP_NS
        {
            return RepeatFrameDecision::EmitFrontUpsample { pts_ns };
        }

        RepeatFrameDecision::NotDue
    }

    /// Текущие счётчики повторов фронтальной камеры и переходных кадров.
    pub(in crate::vulkan_backend::camera) fn counters(&self) -> VideoPacingCounters {
        self.counters
    }
}

impl VideoProbeController {
    /// Фиксирует текущую сторону камеры при поступлении нового RAW-кадра.
    pub(super) fn note_camera_facing(&mut self, facing: LensFacing) {
        self.pacer.note_camera_facing(facing);
    }

    /// Переводит тактировщик в режим удержания при закрытии камеры (`StreamInactive`).
    pub(super) fn on_stream_inactive(&mut self, now_mono_ns: i64) {
        if self.is_ready() {
            self.pacer.on_stream_inactive(now_mono_ns);
        }
    }

    /// Нужно ли разбудить `UnchangedFrameGate` ради синтетического переходного/повторного кадра.
    pub(super) fn wants_render_tick(&self, now_mono_ns: i64) -> bool {
        self.is_ready() && self.pacer.wants_render_tick(now_mono_ns)
    }

    /// Переживает ли сейчас тактировщик активную паузу `StreamInactive` основной камеры.
    pub(super) fn is_stream_inactive(&self) -> bool {
        self.is_ready() && self.pacer.stream_inactive
    }

    /// При тике без свежего кадра (пауза `back ↔ front` или `front 30→50/60`) пишет в кодер
    /// удержанный (`blur_radius_px`) или повторный кадр напрямую из [`CameraPipelines::live_video_source`],
    /// не прогоняя его через `FusedDenoiser`.
    pub(super) fn try_record_repeat_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        pipelines: &CameraPipelines,
        now_mono_ns: i64,
        dual_cam: Option<(
            &super::dual_cam::DualCamCoordinator,
            camera_contract::geometry::SensorOrientation,
        )>,
        stats: &mut ViewfinderStats,
    ) -> Option<PendingEncoderFrame> {
        if !self.is_ready() {
            return None;
        }
        let (pts_ns, blur_radius_px, kind) = match self.pacer.decide_repeat_frame(now_mono_ns) {
            RepeatFrameDecision::NotDue => return None,
            RepeatFrameDecision::EmitHeldTransition { pts_ns, blur_radius_px } => {
                (pts_ns, blur_radius_px, PacedFrameKind::HeldTransition)
            }
            RepeatFrameDecision::EmitFrontUpsample { pts_ns } => (pts_ns, 0.0, PacedFrameKind::FrontUpsample),
        };
        if let Some((coordinator, primary_initial)) = dual_cam
            && let Some(sink) = self.sink.as_ref()
            && let Some((base, pip, pip_card)) = coordinator.resolve_encoder_pip(
                pipelines,
                ash::vk::Extent2D {
                    width: sink.target_extent().width,
                    height: sink.target_extent().height,
                },
                primary_initial,
                blur_radius_px,
            )
        {
            return self.acquire_and_compose_pip_encoder(
                command_buffer,
                frame_slot,
                base,
                pip,
                pip_card,
                pts_ns,
                now_mono_ns,
                None,
                kind,
                stats,
            );
        }
        let (source, window) = pipelines.live_video_source()?;
        let view = CompositeViewOptions {
            blur_radius_px,
            ..CompositeViewOptions::PASSTHROUGH
        };
        self.acquire_and_compose_encoder(
            command_buffer,
            frame_slot,
            source,
            window,
            &view,
            pts_ns,
            now_mono_ns,
            None,
            kind,
            stats,
        )
    }

    /// Общий шаг acquire + двухслойной композиции PiP на swapchain видеокодера.
    #[expect(
        clippy::too_many_arguments,
        reason = "единый путь acquire+compose PiP+учёт отказа без дублирования логики"
    )]
    pub(super) fn acquire_and_compose_pip_encoder(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
        effective_timestamp_ns: i64,
        now_mono_ns: i64,
        sequence: Option<u64>,
        kind: PacedFrameKind,
        stats: &mut ViewfinderStats,
    ) -> Option<PendingEncoderFrame> {
        self.acquire_and_record_encoder_with(
            frame_slot,
            effective_timestamp_ns,
            now_mono_ns,
            sequence,
            kind,
            stats,
            "композиции PiP кодера",
            true,
            |sink, acquired| sink.record_compose_pip(command_buffer, acquired, base, pip, pip_card),
        )
    }

    /// Общий шаг acquire + компоновки на swapchain видеокодера с изолированным учётом ошибок.
    #[expect(
        clippy::too_many_arguments,
        reason = "единый путь acquire+compose+учёт отказа для живых, переходных и дотянутых кадров"
    )]
    pub(super) fn acquire_and_compose_encoder(
        &mut self,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
        source: SampledImageView,
        window: SourceWindow,
        view: &CompositeViewOptions,
        effective_timestamp_ns: i64,
        now_mono_ns: i64,
        sequence: Option<u64>,
        kind: PacedFrameKind,
        stats: &mut ViewfinderStats,
    ) -> Option<PendingEncoderFrame> {
        self.acquire_and_record_encoder_with(
            frame_slot,
            effective_timestamp_ns,
            now_mono_ns,
            sequence,
            kind,
            stats,
            "композиции кодера",
            false,
            |sink, acquired| sink.record_compose_with_view(command_buffer, acquired, source, window, view),
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "общий каркас acquire + record + isolate error для single-layer и PiP путей"
    )]
    fn acquire_and_record_encoder_with(
        &mut self,
        frame_slot: usize,
        effective_timestamp_ns: i64,
        now_mono_ns: i64,
        sequence: Option<u64>,
        kind: PacedFrameKind,
        stats: &mut ViewfinderStats,
        error_context: &str,
        used_pip: bool,
        record: impl FnOnce(
            &mut dyn super::video_probe::VideoProbeSinkBackend,
            AcquiredEncoderImage,
        ) -> Result<(), gpu_vulkan::error::GpuError>,
    ) -> Option<PendingEncoderFrame> {
        let sink = self.sink.as_mut()?;
        match sink.acquire_nonblocking(frame_slot) {
            Ok(VideoEncoderAcquire::Busy) => {
                stats.video_probe_mut().note_drop(
                    VideoProbeDropReason::EncoderBusy,
                    Some(effective_timestamp_ns),
                    sequence,
                );
                None
            }
            Ok(VideoEncoderAcquire::Ready(acquired)) => {
                if let Err(error) = record(sink.as_mut(), acquired) {
                    tracing::error!(target: LOG_TARGET, %error, "ошибка записи {error_context}");
                    // Семафор acquire не пойдёт в `vkQueueSubmit2`, если мы его не добавим — помечаем.
                    sink.mark_acquire_tainted();
                    self.fail_stream(
                        format!("ошибка {error_context}: {error}"),
                        Some(effective_timestamp_ns),
                        sequence,
                        stats,
                    );
                    None
                } else {
                    Some(PendingEncoderFrame {
                        acquired,
                        effective_timestamp_ns,
                        now_mono_ns,
                        sequence,
                        kind,
                        used_pip,
                    })
                }
            }
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "ошибка acquire картинки видеокодера");
                self.fail_stream(
                    format!("ошибка acquire кодера: {error}"),
                    Some(effective_timestamp_ns),
                    sequence,
                    stats,
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_30_fps_inside_60_fps_upsamples_monotonically_without_blur() {
        let mut pacer = VideoEncoderPacer::default();
        pacer.reset(60);

        // Кадр #1 фронтальной камеры в t = 100 мс (сенсор отстаёт на 30 мс -> 70 мс).
        let t0_mono = 100_000_000;
        let pts0 = pacer.prepare_live_pts(LensFacing::Front, 70_000_000, t0_mono);
        pacer.note_frame_submitted(pts0, t0_mono, PacedFrameKind::Live);
        assert_eq!(pts0, 70_000_000);

        // Тик дисплея через 8.3 мс (120 Гц) — ещё рано.
        assert_eq!(
            pacer.decide_repeat_frame(t0_mono + 8_333_333),
            RepeatFrameDecision::NotDue
        );

        // Тик через 16.67 мс — пора дотянуть повтор фронтального кадра до 60 fps.
        let t1_mono = t0_mono + 16_666_667;
        assert_eq!(
            pacer.decide_repeat_frame(t1_mono),
            RepeatFrameDecision::EmitFrontUpsample {
                pts_ns: 70_000_000 + 16_666_667,
            }
        );
        pacer.note_frame_submitted(70_000_000 + 16_666_667, t1_mono, PacedFrameKind::FrontUpsample);
        assert!(!pacer.wants_render_tick(t1_mono));

        // Живой кадр #2 через 33.33 мс (сенсор = 103.33 мс) ложится строго после повтора на ~16.67 мс.
        let t2_mono = t0_mono + 33_333_334;
        let pts2 = pacer.prepare_live_pts(LensFacing::Front, 103_333_334, t2_mono);
        assert!(pts2 > 70_000_000 + 16_666_667);
        assert_eq!(pacer.counters().front_upsampled_frames, 1);
    }

    #[test]
    fn front_24_or_30_fps_recording_never_synthesizes_upsamples() {
        for fps in [24_u32, 30] {
            let mut pacer = VideoEncoderPacer::default();
            pacer.reset(fps);
            let t0 = 10_000_000;
            let pts0 = pacer.prepare_live_pts(LensFacing::Front, 5_000_000, t0);
            pacer.note_frame_submitted(pts0, t0, PacedFrameKind::Live);
            assert_eq!(
                pacer.decide_repeat_frame(t0 + 50_000_000),
                RepeatFrameDecision::NotDue,
                "нельзя дотягивать фронт при записи {fps} fps"
            );
        }
    }

    #[test]
    fn cold_reopen_emits_smooth_blurred_held_frames_and_clamps_first_live_pts() {
        let mut pacer = VideoEncoderPacer::default();
        pacer.reset(60);

        let t0 = 1_000_000_000;
        let pts0 = pacer.prepare_live_pts(LensFacing::Back, 980_000_000, t0);
        pacer.note_frame_submitted(pts0, t0, PacedFrameKind::Live);

        // Началось переключение back -> front (~300 мс пауза).
        let inactive_at = t0 + 10_000_000;
        pacer.on_stream_inactive(inactive_at);

        let mut prev_blur = -1.0_f32;
        let mut prev_pts = pts0;
        for step in 1..=10 {
            let tick_mono = inactive_at + step * 20_000_000;
            match pacer.decide_repeat_frame(tick_mono) {
                RepeatFrameDecision::EmitHeldTransition { pts_ns, blur_radius_px } => {
                    assert!(pts_ns > prev_pts, "PTS должен строго расти на шаге {step}");
                    assert!(
                        blur_radius_px >= prev_blur,
                        "размытие должно монотонно расти до максимума"
                    );
                    prev_pts = pts_ns;
                    prev_blur = blur_radius_px;
                    pacer.note_frame_submitted(pts_ns, tick_mono, PacedFrameKind::HeldTransition);
                }
                other => panic!("ожидали EmitHeldTransition на шаге {step}, получили {other:?}"),
            }
        }
        assert!((prev_blur - MAX_TRANSITION_BLUR_PX).abs() < 1e-4);

        // Новая камера пришла с чуть более старой фазой sensor_timestamp (< prev_pts): зажимаем вверх.
        let reopen_mono = inactive_at + 220_000_000;
        let first_front_pts = pacer.prepare_live_pts(LensFacing::Front, prev_pts - 5_000_000, reopen_mono);
        assert!(first_front_pts > prev_pts);
        assert_eq!(pacer.counters().held_transition_frames, 10);
    }

    #[test]
    fn warm_standby_switch_on_back_never_emits_repeat_or_blur() {
        let mut pacer = VideoEncoderPacer::default();
        pacer.reset(60);
        let t0 = 500_000_000;
        let pts0 = pacer.prepare_live_pts(LensFacing::Back, 470_000_000, t0);
        pacer.note_frame_submitted(pts0, t0, PacedFrameKind::Live);
        // При тёплом переключении на задней камере StreamInactive не наступает -> повторов нет.
        assert_eq!(pacer.decide_repeat_frame(t0 + 20_000_000), RepeatFrameDecision::NotDue);
    }
}
