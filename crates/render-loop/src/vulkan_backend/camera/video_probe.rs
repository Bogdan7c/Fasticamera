//! Приёмник видеокодера (трейт для боевого swapchain и тестовых подделок) и накопительная диагностика видеопути.
//!
//! Управление видеопутём (взвод, кодер, пауза, шаги) — в [`super::video_path`]; здесь только то, что переживает
//! снятие взвода: счётчики и события в [`crate::viewfinder::VideoProbeSinkDiagnostics`].

use std::collections::VecDeque;

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderError};
use shell_contract::video_probe::VideoProbeDropReason;

use super::pipelines::video_chain::{VideoChainSpec, VideoChainTelemetry};
use frame_journal::record::{FrameDiscardCause, FrameDiscardPlace};

use super::video_path::encoder_feed::FeedCounters;
use super::video_path::look_ahead_discard::DiscardedLookAheadFrame;
use super::video_stabilization::StabilizerDiagnosticsSnapshot;
use crate::viewfinder::{
    AppliedDisplayRoll, EncoderLoss, NonMonotonicDrops, RecordingStartReport, VideoDenoiseProfile, VideoHorizonFacts,
    VideoPathPhase, VideoProbeChainMode, VideoProbeColorMode, VideoProbeDropEvent, VideoProbeSinkDiagnostics,
    VideoProbeSubmittedStamp, VideoProbeTargetExtent, VideoViewAssistMode, VideoZoomPlanDiagnostics,
};

/// Сколько последних событий отправки/пропуска хранится в снимке диагностики за один опрос.
const MAX_EVENT_HISTORY: usize = 512;

/// Абстракция приёмника кадров видеокодера (боевой Vulkan swapchain или тестовый fake для ПК-стенда).
pub trait VideoProbeSinkBackend: Send {
    fn target_extent(&self) -> VideoProbeTargetExtent;
    fn display_timing_supported(&self) -> bool;
    /// Неблокирующий acquire картинки кодера. `lane` — полоса синхронизации (у каждого шага видео их две:
    /// основной кадр и дубль фронтальной камеры), по ней выбираются семафор acquire и набор дескрипторов.
    fn acquire_nonblocking(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError>;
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
    /// Двухслойная композиция `Dual-Cam` PiP в один выходной файл (`Identity`, `PASSTHROUGH`).
    fn record_compose_pip(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        base: PipLayerSource,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        let _ = (command_buffer, acquired, base, pip, pip_card);
        Err(GpuError::InvalidState {
            what: "приёмник видеокодера не поддерживает двухслойную композицию PiP".to_owned(),
        })
    }
    /// Рисует ТОЛЬКО карточку `Dual-Cam` PiP поверх кадра, который прямой записью ISP уже положил в картинку
    /// `acquired` (без копии и без пересчёта основного кадра). Без прямой записи у приёмника — ошибка состояния.
    fn record_pip_card_over(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
        pip: PipLayerSource,
        pip_card: PipCardStyle,
    ) -> Result<(), GpuError> {
        let _ = (command_buffer, acquired, pip, pip_card);
        Err(GpuError::InvalidState {
            what: "приёмник видеокодера не умеет рисовать карточку PiP поверх прямой записи".to_owned(),
        })
    }
    /// Суммы кадров (только ПК, `sim-10`): дописывает в буфер шага копию картинки `acquired` — после всего, что в неё
    /// пишет. Приёмник без настоящей поверхности или без включённых сумм не делает ничего.
    #[cfg(not(target_os = "android"))]
    fn record_frame_sum_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
    ) -> Result<(), GpuError> {
        let _ = (command_buffer, acquired);
        Ok(())
    }
    /// Готовый кадр для приёмника (только ПК, `sim-12`): дописывает в буфер шага перевод картинки `acquired` в байты —
    /// после всего, что в неё пишет. Приёмник, которому кадры байтами не нужны, не делает ничего.
    #[cfg(not(target_os = "android"))]
    fn record_ready_frame(
        &mut self,
        command_buffer: vk::CommandBuffer,
        acquired: AcquiredEncoderImage,
    ) -> Result<(), GpuError> {
        let _ = (command_buffer, acquired);
        Ok(())
    }
    /// Суммы кадров (только ПК): GPU закончил шаг, кадр отдаётся кодеру — считает сумму записанной копии и отдаёт её
    /// приёмнику сумм. `sequence` — номер кадра камеры (`None` у заполнителя).
    #[cfg(not(target_os = "android"))]
    fn report_frame_sum(&mut self, acquired: AcquiredEncoderImage, sequence: Option<u64>, pts_ns: i64) {
        let _ = (acquired, sequence, pts_ns);
    }
    /// Полоса `lane` свободна (сабмит, который её использовал, завершён).
    fn collect_slot(&mut self, lane: usize) -> Result<(), GpuError>;
    fn queue_present(
        &mut self,
        acquired: AcquiredEncoderImage,
        present_id: u32,
        sensor_timestamp_ns: i64,
    ) -> Result<(), VideoEncoderError>;
    fn mark_acquire_tainted(&mut self);
    /// Можно ли писать готовый кадр прямо в картинки приёмника (swapchain создан с `STORAGE`, формат допускает запись
    /// без формата). Тестовые приёмники без настоящей поверхности отвечают `false`: кадр идёт переносом.
    fn supports_direct_write(&self) -> bool {
        false
    }
    /// Отдаёт полученную картинку `acquired` под прямую запись compute. Без [`Self::supports_direct_write`] — ошибка
    /// состояния: вызывающий обязан сперва спросить.
    fn direct_write_image(
        &mut self,
        acquired: AcquiredEncoderImage,
    ) -> Result<gpu_vulkan::video_encoder_target::EncoderDirectImage, GpuError> {
        let _ = acquired;
        Err(GpuError::InvalidState {
            what: "приёмник видеокодера не поддерживает прямую запись в картинку".to_owned(),
        })
    }
    fn detach(self: Box<Self>) -> Result<(), String>;
    /// Факты поверхности кодера для измерителя видеопути: границы числа картинок, поддержанные usage, сколько
    /// картинок выдал драйвер. Тестовые приёмники без настоящей поверхности отвечают `None`.
    fn surface_facts(&self) -> Option<crate::path_timing::EncoderSurfaceFacts> {
        None
    }
    /// Сколько заняли стадии построения цели (для замера подключения кодера). Тестовые приёмники без настоящей
    /// поверхности отвечают `None`.
    fn build_stages(&self) -> Option<crate::path_timing::EncoderTargetBuildStages> {
        None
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
    drops_queue_overflow: u64,
    queue_overflow_outside_recording: u64,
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
    video_processed_extent: Option<VideoProbeTargetExtent>,
    video_zoom_plan: Option<VideoZoomPlanDiagnostics>,
    unified_frames_rendered: u64,
    video_isp_gpu_us_last: Option<u64>,
    paused: bool,
    paused_offset_ns: i64,
    view_assist: VideoViewAssistMode,
    stabilizer: StabilizerDiagnosticsSnapshot,
    phase: VideoPathPhase,
    /// Счётчики кормления прошлых подключений кодера (текущее добавляется в снимке).
    closed_feeds: FeedCounters,
    current_feed: FeedCounters,
    encoder_sessions_closed: u64,
    video_path_builds: u64,
    /// Итог старта текущей (или последней) записи.
    recording_start: Option<RecordingStartReport>,
    /// Кадры look-ahead стабилизатора, сброшенные без выхода (уход потока, снятие взвода).
    lookahead_frames_discarded: u64,
    /// Сколько раз часы рендера не прочитались там, где от них зависят шаги видео или срок хвоста стопа.
    video_clock_failures: u64,
    /// Сабмиты шагов видео, не принятые очередью (кадр возвращён камере, слот кольца жив).
    step_submit_failures: u64,
    /// Шаги видео, отложенные на пробуждение из-за занятых картинок кодера (кадр остался в очереди камеры).
    steps_waited_for_encoder_image: u64,
    /// Кольца шагов видео, оставленные в утечке: GPU не освободился за срок ожидания при снятии.
    step_rings_leaked: u64,
    /// Видеоцепочки, оставленные в утечке: GPU не освободился при снятии, цепочка выведена из работы без уничтожения.
    video_chains_leaked: u64,
    /// Сколько раз снятие взвода пришлось довести с блокирующим ожиданием (перевзвод при незаконченном снятии).
    teardown_blocking_fallbacks: u64,
    /// Сколько раз кодер потерян не по команде стопа (пересоздание рисовальщика во время записи).
    encoders_lost: u64,
    /// Последняя потеря кодера (до нового подключения).
    last_encoder_loss: Option<EncoderLoss>,
    /// Потеря, о которой приложение ещё не узнало ответом на свою команду (`DetachEncoder`, пауза, возобновление).
    unacknowledged_encoder_loss: Option<EncoderLoss>,
    /// Горизонт последнего записанного в цепочку кадра и поворот показа (из телеметрии цепочки и компоновщика).
    horizon: Option<VideoHorizonFacts>,
    display_roll: Option<AppliedDisplayRoll>,
    display_roll_skipped_dual_cam: u64,
    display_roll_rejected: u64,
    /// Приёмник журнала «чёрного ящика»: сбои этой сводки (утечки, срыв сабмита, потеря кодера, сбой часов) уходят в
    /// него в тот же момент, когда считаются. Выключен, пока владелец не подключил настоящий.
    journal: frame_journal::JournalSink,
}

impl VideoProbeStats {
    /// Подключает приёмник журнала (см. поле `journal`).
    pub(super) fn set_journal(&mut self, sink: frame_journal::JournalSink) {
        self.journal = sink;
    }

    /// Событие сбоя без полей в журнал: общий путь счётчиков ниже.
    fn journal_event(&self, event: frame_journal::record::EventRecord) {
        super::journal::loss::emit_event(&self.journal, event);
    }

    /// Видеопуть взведён: режим цепочки и выход по спецификации (кодера ещё нет).
    pub(super) fn note_armed(&mut self, color_mode: VideoProbeColorMode, chain_spec: Option<VideoChainSpec>) {
        self.phase = VideoPathPhase::Armed;
        self.video_path_builds += 1;
        // Область обработки известна только по плану кадра (зависит от сенсора): до первого кадра её нет.
        self.video_processed_extent = None;
        self.video_zoom_plan = None;
        self.color_mode = Some(color_mode);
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

    /// Область обработки видео по плану только что подготовленного кадра (пиксели сенсора, ячейки `2×2` × 2).
    pub(super) fn note_processed_area(&mut self, width: u32, height: u32) {
        self.video_processed_extent = Some(VideoProbeTargetExtent { width, height });
    }

    /// План по зуму, с которым обработан последний кадр (диагностика `P1b`).
    pub(super) fn note_zoom_plan(&mut self, plan: VideoZoomPlanDiagnostics) {
        self.video_zoom_plan = Some(plan);
    }

    /// Взвод снят.
    pub(super) fn note_disarmed(&mut self) {
        self.phase = VideoPathPhase::Disarmed;
        self.video_processed_extent = None;
        self.video_zoom_plan = None;
        self.stabilizer.active = false;
        self.stabilizer.buffered_frames = 0;
    }

    /// Кодер подключён к взведённой цепочке.
    pub(super) fn note_encoder_attached(
        &mut self,
        target_extent: VideoProbeTargetExtent,
        display_timing_supported: bool,
    ) {
        self.phase = VideoPathPhase::Recording;
        self.active = true;
        self.failed = false;
        self.target_extent = Some(target_extent);
        self.display_timing_supported = display_timing_supported;
        self.last_error = None;
        self.paused = false;
        self.paused_offset_ns = 0;
        self.current_feed = FeedCounters::default();
        self.recording_start = None;
        // Новая запись: прежняя потеря кодера больше не относится к текущему файлу.
        self.last_encoder_loss = None;
        self.unacknowledged_encoder_loss = None;
    }

    /// Снятие взвода довели с ожиданием: поток рендера на это время заблокирован (единственный такой путь).
    pub(super) fn note_teardown_blocking_fallback(&mut self) {
        self.journal_event(frame_journal::record::EventRecord::TeardownBlockingFallback);
        self.teardown_blocking_fallbacks += 1;
    }

    /// Кодер потерян не по команде стопа: файл оборван. Потеря видна в диагностике и ответе на следующую команду
    /// кодеру (см. [`Self::unacknowledged_encoder_loss`]), а не сливается с обычным отсоединением.
    pub(super) fn note_encoder_lost(&mut self, loss: EncoderLoss) {
        self.journal_event(frame_journal::record::EventRecord::EncoderLost);
        self.encoders_lost += 1;
        self.last_encoder_loss = Some(loss);
        self.unacknowledged_encoder_loss = Some(loss);
    }

    /// Потеря кодера, о которой приложение ещё не узнало (не сбрасывает её).
    pub(super) fn unacknowledged_encoder_loss(&self) -> Option<EncoderLoss> {
        self.unacknowledged_encoder_loss
    }

    /// Приложение узнало о потере ответом на `DetachEncoder`: дальнейшие `DetachEncoder` — обычное `NothingToDetach`.
    pub(super) fn acknowledge_encoder_loss(&mut self) {
        self.unacknowledged_encoder_loss = None;
    }

    /// Окно look-ahead сброшено: `frames` не станут выходами цепочки. Счётчик `lookahead_frames_discarded` растёт на
    /// все кадры. Кадр, который причитался файлу, — потеря файла (`RenderNotLive` в диагностике). Журнал получает
    /// `frame_discarded` с ключом КАЖДОГО кадра, при записи и без неё (RAW-сцена, превью): кадр между `camera_frame` и
    /// `video_step` больше не исчезает без имени.
    pub(super) fn note_lookahead_discarded(&mut self, frames: &[DiscardedLookAheadFrame], cause: FrameDiscardCause) {
        self.lookahead_frames_discarded += u64::try_from(frames.len()).unwrap_or(u64::MAX);
        for frame in frames {
            if frame.owed_to_file {
                self.note_drop(
                    VideoProbeDropReason::RenderNotLive,
                    Some(frame.key.sensor_ns),
                    Some(frame.key.seq),
                );
            }
            super::journal::loss::emit_event(
                &self.journal,
                frame_journal::record::EventRecord::frame_discarded(
                    frame.key.seq,
                    frame.key.sensor_ns,
                    FrameDiscardPlace::StabilizerLookAhead,
                    cause,
                ),
            );
        }
    }

    /// Сабмит шага видео не принят очередью (кадр возвращён камере, слот кольца остался рабочим).
    pub(super) fn note_step_submit_failure(&mut self) {
        self.journal_event(frame_journal::record::EventRecord::StepSubmitFailed);
        self.step_submit_failures += 1;
    }

    /// Шаг видео отложен: у кодера нет свободной картинки, кадр остаётся в очереди камеры.
    pub(super) fn note_step_waited_for_encoder_image(&mut self) {
        self.steps_waited_for_encoder_image += 1;
    }

    /// Кольцо шагов оставлено в учтённой утечке (GPU не освободился: уничтожить fence и пул под ним нельзя).
    pub(super) fn note_step_ring_leaked(&mut self) {
        self.journal_event(frame_journal::record::EventRecord::StepRingLeaked);
        self.step_rings_leaked += 1;
    }

    /// Видеоцепочка выведена из работы и оставлена в учтённой утечке (GPU не освободился: уничтожить её под ним нельзя).
    pub(super) fn note_video_chain_leaked(&mut self) {
        self.journal_event(frame_journal::record::EventRecord::VideoChainLeaked);
        self.video_chains_leaked += 1;
    }

    /// Часы рендера не прочитались (шаги тика отложены либо срок хвоста стопа запущен лениво).
    pub(super) fn note_clock_failure(&mut self) {
        self.journal_event(frame_journal::record::EventRecord::VideoClockFailed);
        self.video_clock_failures += 1;
    }

    /// Итог старта записи (после подключения и после каждого записанного первого кадра).
    pub(super) fn note_recording_start(&mut self, report: RecordingStartReport) {
        self.recording_start = Some(report);
    }

    /// Стоп принят: дописывается хвост до кадра границы.
    pub(super) fn note_stopping(&mut self) {
        if self.active {
            self.phase = VideoPathPhase::StoppingAtBoundary;
        }
    }

    /// Кодер отключён (swapchain отпущен или оставлен в учтённой утечке).
    pub(super) fn note_encoder_detached(&mut self, phase_after: VideoPathPhase) {
        self.active = false;
        self.paused = false;
        self.phase = phase_after;
        self.encoder_sessions_closed += 1;
        accumulate(&mut self.closed_feeds, self.current_feed);
        self.current_feed = FeedCounters::default();
    }

    pub(super) fn note_chain_telemetry(&mut self, telemetry: VideoChainTelemetry) {
        self.unified_frames_rendered = telemetry.unified_frames_rendered;
        self.video_isp_gpu_us_last = telemetry.video_isp_gpu_us_last;
        self.horizon = telemetry.horizon;
        self.display_roll_rejected = telemetry.display_rolls_rejected;
    }

    /// Поворот показа, реально отданный компоновщику последним, и счётчик показов `Dual-Cam` без поворота.
    pub(super) fn note_display_roll(&mut self, applied: Option<AppliedDisplayRoll>, skipped_dual_cam: u64) {
        self.display_roll = applied;
        self.display_roll_skipped_dual_cam = skipped_dual_cam;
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

    /// Счётчики кормления текущего подключения кодера (снимок целиком).
    pub(super) fn note_feed_counters(&mut self, counters: FeedCounters) {
        self.current_feed = counters;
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

    /// Кадр вытеснен из очереди видоискателя вне записи (до старта, после стопа, окно паузы): потерей файла не
    /// считается, но и не пропадает из учёта.
    pub(in crate::vulkan_backend::camera) fn note_queue_overflow_outside_recording(&mut self) {
        self.queue_overflow_outside_recording += 1;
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
            VideoProbeDropReason::ViewfinderOverflow => self.drops_queue_overflow += 1,
            VideoProbeDropReason::RenderNotLive => self.drops_render_not_live += 1,
            // Немонотонные кадры считаются по причинам в счётчиках кормления; здесь только событие.
            VideoProbeDropReason::NonMonotonic => {}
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
        let mut feed = self.closed_feeds;
        accumulate(&mut feed, self.current_feed);
        VideoProbeSinkDiagnostics {
            active: self.active,
            failed: self.failed,
            color_mode: self.color_mode,
            target_extent: self.target_extent,
            display_timing_supported: self.display_timing_supported,
            frames_composed: self.frames_composed,
            drops_camera_lost: self.drops_camera_lost,
            drops_encoder_busy: self.drops_encoder_busy,
            drops_queue_overflow: self.drops_queue_overflow,
            queue_overflow_outside_recording: self.queue_overflow_outside_recording,
            drops_encoder_error: self.drops_encoder_error,
            drops_render_not_live: self.drops_render_not_live,
            last_error: self.last_error.clone(),
            submitted_stamps: self.submitted_stamps.iter().copied().collect(),
            drop_events: self.drop_events.iter().copied().collect(),
            chain_mode: self.chain_mode,
            video_denoise_profile: self.video_denoise_profile,
            video_output_extent: self.video_output_extent,
            video_processed_extent: self.video_processed_extent,
            video_zoom_plan: self.video_zoom_plan,
            unified_frames_rendered: self.unified_frames_rendered,
            video_isp_gpu_us_last: self.video_isp_gpu_us_last,
            paused: self.paused,
            paused_offset_ns: self.paused_offset_ns,
            view_assist: self.view_assist,
            stabilization_active: self.stabilizer.active,
            stabilizer_buffered_frames: self.stabilizer.buffered_frames,
            cpu_video_frame_copies: 0,
            stabilizer_degraded_frames: self.stabilizer.degraded_frames,
            stabilizer_health: self.stabilizer.health,
            front_doubled_frames: feed.front_doubled_frames,
            held_transition_frames: feed.held_transition_frames,
            phase: self.phase,
            non_monotonic_dropped: feed.non_monotonic,
            encoder_busy_duplicate: feed.encoder_busy_duplicate,
            stop_tail_timeouts: feed.stop_tail_timeouts,
            encoder_sessions_closed: self.encoder_sessions_closed,
            video_path_builds: self.video_path_builds,
            paused_window_frames: feed.paused_window_frames,
            recording_start: self.recording_start,
            source_unavailable_frames: feed.source_unavailable,
            before_start_frames: feed.before_start_frames,
            lookahead_frames_discarded: self.lookahead_frames_discarded,
            video_clock_failures: self.video_clock_failures,
            step_submit_failures: self.step_submit_failures,
            steps_waited_for_encoder_image: self.steps_waited_for_encoder_image,
            step_rings_leaked: self.step_rings_leaked,
            video_chains_leaked: self.video_chains_leaked,
            front_duplicate_collided: feed.front_duplicate_collided,
            front_duplicate_unwritten: feed.front_duplicate_unwritten,
            hidden_frame_fillers: feed.hidden_frame_fillers,
            hidden_frames_unfilled: feed.hidden_frames_unfilled,
            teardown_blocking_fallbacks: self.teardown_blocking_fallbacks,
            encoders_lost: self.encoders_lost,
            last_encoder_loss: self.last_encoder_loss,
            horizon: self.horizon,
            display_roll: self.display_roll,
            display_roll_skipped_dual_cam: self.display_roll_skipped_dual_cam,
            display_roll_rejected: self.display_roll_rejected,
            stabilizer_orientation: self.stabilizer.active.then_some(self.stabilizer.orientation),
            orientation_frozen: self.stabilizer.active && self.stabilizer.orientation_frozen,
            live_orientation_transitions: self.stabilizer.live_orientation_transitions,
            live_orientation_deferred_while_recording: self.stabilizer.live_orientation_deferred_while_recording,
        }
    }
}

/// Складывает счётчики кормления (диагностика — за жизнь бэкенда, а не одного подключения).
fn accumulate(total: &mut FeedCounters, more: FeedCounters) {
    total.front_doubled_frames += more.front_doubled_frames;
    total.held_transition_frames += more.held_transition_frames;
    total.non_monotonic = NonMonotonicDrops {
        lens_switch: total.non_monotonic.lens_switch + more.non_monotonic.lens_switch,
        flip: total.non_monotonic.flip + more.non_monotonic.flip,
        resume: total.non_monotonic.resume + more.non_monotonic.resume,
    };
    total.paused_window_frames += more.paused_window_frames;
    total.encoder_busy += more.encoder_busy;
    total.encoder_busy_duplicate += more.encoder_busy_duplicate;
    total.stop_tail_timeouts += more.stop_tail_timeouts;
    total.source_unavailable += more.source_unavailable;
    total.before_start_frames += more.before_start_frames;
    total.front_duplicate_collided += more.front_duplicate_collided;
    total.front_duplicate_unwritten += more.front_duplicate_unwritten;
    total.hidden_frame_fillers += more.hidden_frame_fillers;
    total.hidden_frames_unfilled += more.hidden_frames_unfilled;
}

fn push_bounded<T>(queue: &mut VecDeque<T>, item: T) {
    if queue.len() >= MAX_EVENT_HISTORY {
        let _ = queue.pop_front();
    }
    queue.push_back(item);
}
