//! Подключённый кодер взведённого видеопути: приёмник (swapchain кодера), правила кормления и запись копий
//! кадра в командный буфер шага.
//!
//! Любой сбой кодера (`Busy`, ошибка записи, ошибка `queue_present`) НИКОГДА не ломает экран: `Busy` пропускает
//! только этот кадр кодера (счётчик), ошибка переводит запись в состояние сбоя (кадры дальше не шлются), а шаг
//! видео и тик показа живут штатно. Если сабмит шага сорвался до очереди, семафор acquire кодера помечается
//! «испорченным»: при отключении цель ждёт простоя устройства, не вешая семафор в воздухе.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ash::vk;
use gpu_vulkan::compositor::CompositeViewOptions;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::SampledImageView;
use gpu_vulkan::video_encoder_target::{AcquiredEncoderImage, VideoEncoderAcquire, VideoEncoderError};
use shell_contract::time_source::SharedTimeSource;
use shell_contract::video_probe::VideoProbeDropReason;

use super::deferred_present::{DeferredPresent, DeferredPresents};
use super::encoder_feed::{CopyOutcome, EncoderCopy, EncoderFeed, FeedFrame};
use super::image_reservation::{ImageReservation, ImageReservations};
use super::step_ring::StepSlot;
use crate::path_timing::{EncoderAcquireOutcome, PathTimingRecorder};
use crate::vulkan_backend::camera::journal::encoder::{EncoderPresentFacts, SubmitFacts};
use crate::vulkan_backend::camera::journal::loss::{FrameLoss, frame_lost_reason_of};
use crate::vulkan_backend::camera::video_probe::VideoProbeSinkBackend;
use crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats;
use frame_journal::record::{EncoderPresentOutcome, FrameLostReason};

const LOG_TARGET: &str = "fasticamera::render::video_path";

/// Что компоновать в картинку кодера.
#[derive(Clone, Copy)]
pub(in crate::vulkan_backend::camera) enum EncoderSource {
    /// Один слой: выход видеоцепочки (или видоискателя в 06a) с окном и видом (размытие заполнителя).
    Single {
        source: SampledImageView,
        window: SourceWindow,
        view: CompositeViewOptions,
    },
    /// Два слоя `Dual-Cam` PiP в один файл.
    Pip {
        base: PipLayerSource,
        pip: PipLayerSource,
        card: PipCardStyle,
    },
}

/// Копия, на которой сломался кодер: ключи для записи о потере. Отсутствующий ключ — у копии его нет.
#[derive(Debug, Clone, Copy)]
struct FailedCopy {
    pts_ns: i64,
    sequence: Option<u64>,
    /// Метка сенсора своего кадра; у дубля и заполнителя своего кадра нет.
    sensor_ns: Option<i64>,
}

/// Копия кадра, записанная в командный буфер шага и ждущая исхода сабмита.
pub(in crate::vulkan_backend::camera) struct PendingEncoderFrame {
    pub acquired: AcquiredEncoderImage,
    pub pts_ns: i64,
    pub copy: EncoderCopy,
    pub frame: Option<FeedFrame>,
    pub sequence: Option<u64>,
    pub used_pip: bool,
    /// Когда кадр камеры пришёл в хаб потока (для измерителя «от прихода до постановки в кодер»). `None` — копия без
    /// кадра камеры (дубль, заполнитель): в сводки прихода не идёт. Выставляет вызывающий, `record_copy` пишет `None`.
    pub arrived_at: Option<Instant>,
    /// Стадия, на которой GPU ждёт семафор acquire картинки: цветовое вложение для копии проходом переноса,
    /// `COMPUTE_SHADER` для прямой записи ISP ([`direct::DIRECT_WRITE_ACQUIRE_WAIT_STAGE`]).
    pub acquire_wait_stage: vk::PipelineStageFlags2,
}

/// Стадия ожидания семафора acquire для копии, которую пишет проход переноса (растровое цветовое вложение).
pub(in crate::vulkan_backend::camera) const COMPOSE_ACQUIRE_WAIT_STAGE: vk::PipelineStageFlags2 =
    vk::PipelineStageFlags2::COLOR_ATTACHMENT_OUTPUT;

/// Итог показа копий шага в кодер (после принятого сабмита).
#[derive(Debug, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct PresentReport {
    /// Копий, собранных двухслойной композицией PiP.
    pub pip_presented: u64,
    /// Метки сенсора живых кадров (основные копии), которые реально поставлены в кодер.
    pub written_live_ts: Vec<i64>,
}

/// Подключённый кодер (между `AttachEncoder` и отключением после кадра границы).
pub(in crate::vulkan_backend::camera) struct EncoderSession {
    sink: Box<dyn VideoProbeSinkBackend>,
    feed: EncoderFeed,
    failed: bool,
    next_present_id: u32,
    saw_first_camera_frame: bool,
    /// Шаг последний раз остановился без картинки кодера и с тех пор не двигался: кадры копятся в очереди, а не
    /// теряются в обработке. Вытеснение кадра из очереди в этом состоянии — потеря «кодер занят».
    waiting_for_image: bool,
    /// Картинки принятых сабмитов, чей `vkQueuePresentKHR` ждёт завершения шага на GPU (см. [`DeferredPresents`]).
    deferred_presents: DeferredPresents,
    /// Картинки, полученные до шага (см. [`ImageReservations`]); копия кадра забирает свою.
    reserved_images: ImageReservations,
    /// Измеритель видеопути: попытки acquire, `queue_present`, «от прихода кадра до кодера».
    timing: Arc<PathTimingRecorder>,
    /// Часы порта: `arrived_at` кадра поставил хаб потока по ним, значит и «сколько прошло» считается по ним.
    time: SharedTimeSource,
}

impl EncoderSession {
    /// Новая запись поверх готового приёмника.
    pub(in crate::vulkan_backend::camera) fn new(
        sink: Box<dyn VideoProbeSinkBackend>,
        feed: EncoderFeed,
        time: SharedTimeSource,
    ) -> Self {
        Self {
            sink,
            feed,
            failed: false,
            next_present_id: 1,
            saw_first_camera_frame: false,
            waiting_for_image: false,
            deferred_presents: DeferredPresents::default(),
            reserved_images: ImageReservations::default(),
            timing: Arc::default(),
            time,
        }
    }

    /// Подключает общий измеритель видеопути. Без вызова — собственный (никому не видимый) измеритель.
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn with_timing(mut self, timing: Arc<PathTimingRecorder>) -> Self {
        self.timing = timing;
        self
    }

    /// Сколько прошло с прихода кадра камеры по часам порта.
    fn since_arrival(&self, arrived_at: Instant) -> Duration {
        self.time.instant().saturating_duration_since(arrived_at)
    }

    /// Неблокирующий acquire с замером: успех и «свободной нет» пишутся в РАЗНЫЕ сводки (ошибка — ни в одну).
    pub(super) fn acquire_measured(&mut self, lane: usize) -> Result<VideoEncoderAcquire, VideoEncoderError> {
        let started = Instant::now();
        let acquisition = self.sink.acquire_nonblocking(lane);
        let outcome = match &acquisition {
            Ok(VideoEncoderAcquire::Ready(_)) => Some(EncoderAcquireOutcome::ImageTaken),
            Ok(VideoEncoderAcquire::Busy) => Some(EncoderAcquireOutcome::NoFreeImage),
            Err(_) => None,
        };
        if let Some(outcome) = outcome {
            self.timing.record_encoder_acquire(outcome, started.elapsed());
        }
        acquisition
    }

    /// Правила кормления.
    pub(in crate::vulkan_backend::camera) fn feed(&self) -> &EncoderFeed {
        &self.feed
    }

    /// Правила кормления для изменения (пауза, стоп, план).
    pub(in crate::vulkan_backend::camera) fn feed_mut(&mut self) -> &mut EncoderFeed {
        &mut self.feed
    }

    /// Запись сломана (дальше кадры не шлются, экран жив).
    pub(in crate::vulkan_backend::camera) fn is_failed(&self) -> bool {
        self.failed
    }

    /// Размер картинки кодера.
    pub(in crate::vulkan_backend::camera) fn target_extent(&self) -> vk::Extent2D {
        let extent = self.sink.target_extent();
        vk::Extent2D {
            width: extent.width,
            height: extent.height,
        }
    }

    /// Поток камеры ушёл: окно заполнителя переворота.
    pub(in crate::vulkan_backend::camera) fn note_stream_inactive(&mut self, now_mono_ns: i64) {
        self.feed.note_stream_inactive(now_mono_ns);
    }

    /// Кадр вытеснен из очереди видоискателя переполнением и до обработки не дошёл. Куда его отнести, решает метка
    /// сенсора относительно записи (`recording_includes`) и состояние кодера:
    /// * вне записи (до старта, после стопа, окно паузы) — не потеря файла, считается отдельно (в журнале всё равно
    ///   называется `queue_overflow`: кадр не дошёл до обработки);
    /// * в записи, пока шаг стоял без картинки кодера, — потеря «кодер занят» (`EncoderBusy`): очередь переполнилась,
    ///   потому что кодер не принимал кадры дольше её глубины;
    /// * в записи иначе — потеря «очередь переполнена» (`ViewfinderOverflow`): отстал поток рендера.
    ///
    /// Потери камеры, которые нёс вытесненный кадр (`camera_lost_before`), — отдельный счёт `CameraLost`.
    pub(in crate::vulkan_backend::camera) fn note_frame_evicted_from_queue(
        &mut self,
        evicted: raw_frame_stream::OverflowedFrame,
        stats: &mut ViewfinderStats,
    ) {
        self.note_camera_lost(evicted.camera_lost_before, stats);
        if !self.owes_file_frame(evicted.sensor_timestamp_ns) {
            stats.video_probe_mut().note_queue_overflow_outside_recording();
            stats.journal().frame_lost(
                FrameLoss::new(FrameLostReason::QueueOverflow)
                    .with_seq(evicted.sequence)
                    .with_sensor_ns(evicted.sensor_timestamp_ns),
            );
            return;
        }
        let reason = if self.waiting_for_image {
            VideoProbeDropReason::EncoderBusy
        } else {
            VideoProbeDropReason::ViewfinderOverflow
        };
        stats
            .video_probe_mut()
            .note_drop(reason, Some(evicted.sensor_timestamp_ns), None);
        // Журнал: полный ключ кадра; потеря камеры (`CameraLost`) сюда не попадает и журналом не отдаётся (её владелец —
        // `raw-frame-stream`).
        if let Some(journal_reason) = frame_lost_reason_of(reason) {
            stats.journal().frame_lost(
                FrameLoss::new(journal_reason)
                    .with_seq(evicted.sequence)
                    .with_sensor_ns(evicted.sensor_timestamp_ns),
            );
        }
    }

    /// Причитается ли файлу кадр с меткой сенсора `sensor_ts`: кодер жив, файл не закрыт и метка лежит внутри записи
    /// (не до старта, не после границы стопа, не в паузе). Кадр, который файлу не причитался, потерей файла не считается.
    pub(in crate::vulkan_backend::camera) fn owes_file_frame(&self, sensor_ts: i64) -> bool {
        !self.failed && !self.feed.is_finished() && self.feed.recording_includes(sensor_ts)
    }

    /// Потери камеры перед кадром (кроме самого первого после подключения) — в события пропусков.
    pub(in crate::vulkan_backend::camera) fn note_camera_lost(&mut self, lost: u64, stats: &mut ViewfinderStats) {
        if self.failed || self.feed.is_finished() {
            return;
        }
        if self.saw_first_camera_frame {
            for _ in 0..lost {
                stats
                    .video_probe_mut()
                    .note_drop(VideoProbeDropReason::CameraLost, None, None);
            }
        }
    }

    /// Пришёл кадр камеры (дальнейшие потери перед кадрами считаются).
    pub(in crate::vulkan_backend::camera) fn note_camera_frame_arrived(&mut self) {
        self.saw_first_camera_frame = true;
    }

    /// Освобождает полосу (сабмит, который её использовал, завершён).
    pub(in crate::vulkan_backend::camera) fn collect_lane(&mut self, lane: usize) {
        if let Err(error) = self.sink.collect_slot(lane) {
            tracing::warn!(target: LOG_TARGET, %error, lane, "полоса кодера не освобождена");
        }
    }

    /// Готовит картинку кодера для основной копии шага ДО записи шага (`lane` — полоса основной копии слота).
    /// Нужна ли картинка вообще, решают правила кормления: запись в сбое, на паузе или законченная кадров не
    /// принимает. Ошибка acquire здесь не фатальна: шаг идёт, и ту же ошибку честно получит `record_copy` с меткой
    /// кадра.
    pub(in crate::vulkan_backend::camera) fn reserve_image(&mut self, lane: usize) -> ImageReservation {
        if self.failed || self.feed.is_finished() || self.feed.is_paused() {
            self.waiting_for_image = false;
            return ImageReservation::NotNeeded;
        }
        if self.reserved_images.holds(lane) {
            self.waiting_for_image = false;
            return ImageReservation::Reserved;
        }
        match self.acquire_measured(lane) {
            Ok(VideoEncoderAcquire::Ready(image)) => {
                self.reserved_images.hold(lane, image);
                self.waiting_for_image = false;
                ImageReservation::Reserved
            }
            Ok(VideoEncoderAcquire::Busy) => {
                self.waiting_for_image = true;
                ImageReservation::WaitForImage
            }
            Err(error) => {
                self.waiting_for_image = false;
                tracing::warn!(target: LOG_TARGET, %error, lane, "acquire кодера до шага не удался: ошибку учтёт запись копии");
                ImageReservation::NotNeeded
            }
        }
    }

    /// Полоса, на которой лежит неиспользованный резерв: следующий шаг обязан идти в слоте этой полосы и забрать
    /// резерв (см. [`ImageReservations::first_held_primary_lane`]). `None` — резервов нет, слот выбирается по кругу.
    pub(in crate::vulkan_backend::camera) fn reserved_lane(&self) -> Option<usize> {
        self.reserved_images
            .first_held_primary_lane(super::step_ring::ENCODER_LANES_PER_STEP)
    }

    /// Сколько картинок получено заранее и не использовано (в том числе для журнала: состав очереди кодера).
    pub(in crate::vulkan_backend::camera) fn reserved_image_count(&self) -> usize {
        self.reserved_images.held_count()
    }

    /// Acquire картинки кодера без ожидания и запись компоновки в `command_buffer`. `Busy` — пропуск этой копии
    /// (счётчик), ошибка — сбой записи. `None` — копии нет.
    #[expect(
        clippy::too_many_arguments,
        reason = "одна копия кадра: куда (буфер, полоса), что (источник), с какой меткой и учёт"
    )]
    pub(in crate::vulkan_backend::camera) fn record_copy(
        &mut self,
        command_buffer: vk::CommandBuffer,
        lane: usize,
        source: &EncoderSource,
        copy: EncoderCopy,
        frame: Option<FeedFrame>,
        pts_ns: i64,
        sequence: Option<u64>,
        now_mono_ns: i64,
        stats: &mut ViewfinderStats,
    ) -> Option<PendingEncoderFrame> {
        if self.failed {
            return None;
        }
        // Картинка, взятая до шага, идёт первой: на её полосе семафор acquire уже сигналит, второй acquire нельзя.
        let acquisition = match self.reserved_images.take(lane) {
            Some(image) => Ok(VideoEncoderAcquire::Ready(image)),
            None => self.acquire_measured(lane),
        };
        match acquisition {
            Ok(VideoEncoderAcquire::Busy) => {
                // Журнал: подача отброшена кодером. Ключ берётся ДО `commit` (он двигает правила кормления).
                stats
                    .journal()
                    .encoder_submit_busy(SubmitFacts::of_copy(&self.feed, copy, frame, sequence, pts_ns));
                self.feed.commit(frame, copy, pts_ns, CopyOutcome::Busy, now_mono_ns);
                if copy != EncoderCopy::FrontDuplicate {
                    stats
                        .video_probe_mut()
                        .note_drop(VideoProbeDropReason::EncoderBusy, Some(pts_ns), sequence);
                }
                stats.video_probe_mut().note_feed_counters(self.feed.counters());
                None
            }
            Ok(VideoEncoderAcquire::Ready(acquired)) => {
                let recorded = match source {
                    EncoderSource::Single { source, window, view } => {
                        self.sink
                            .record_compose_with_view(command_buffer, acquired, *source, *window, view)
                    }
                    EncoderSource::Pip { base, pip, card } => {
                        self.sink
                            .record_compose_pip(command_buffer, acquired, *base, *pip, *card)
                    }
                };
                match recorded {
                    Ok(()) => Some(PendingEncoderFrame {
                        acquired,
                        pts_ns,
                        copy,
                        frame,
                        sequence,
                        used_pip: matches!(source, EncoderSource::Pip { .. }),
                        arrived_at: None,
                        acquire_wait_stage: COMPOSE_ACQUIRE_WAIT_STAGE,
                    }),
                    Err(error) => {
                        // Семафор acquire не пойдёт в сабмит шага: помечаем, чтобы отключение дождалось простоя.
                        self.sink.mark_acquire_tainted();
                        self.fail(
                            format!("ошибка компоновки кадра кодера: {error}"),
                            FailedCopy {
                                pts_ns,
                                sequence,
                                sensor_ns: frame.map(|frame| frame.sensor_ts_ns),
                            },
                            stats,
                        );
                        None
                    }
                }
            }
            Err(error) => {
                let failed = FailedCopy {
                    pts_ns,
                    sequence,
                    sensor_ns: frame.map(|frame| frame.sensor_ts_ns),
                };
                self.fail(format!("ошибка acquire кодера: {error}"), failed, stats);
                None
            }
        }
    }

    /// Сабмит шага `step` принят: копии поставлены в кодер. Учёт правил кормления и номер показа делаются СЕЙЧАС,
    /// потому что планирование следующего кадра читает итог предыдущего; событие пробы «кадр поставлен»
    /// (`frames_composed`, метка `present_id`) пишется в момент настоящего показа. Сам `vkQueuePresentKHR`
    /// откладывается до завершения шага на GPU ([`Self::present_finished_steps`]): окно кодера ждёт fence
    /// предыдущей картинки прямо внутри показа, и показ сразу после сабмита останавливает поток рендера (подробнее
    /// в [`DeferredPresents`]). Итог — число копий PiP и метки живых кадров, поставленных в кодер (ошибка показа
    /// позже переведёт запись в сбой, а не потеряет учёт молча).
    pub(in crate::vulkan_backend::camera) fn present_submitted(
        &mut self,
        step: StepSlot,
        pending: Vec<PendingEncoderFrame>,
        now_mono_ns: i64,
        stats: &mut ViewfinderStats,
    ) -> PresentReport {
        let mut report = PresentReport::default();
        for frame in pending {
            let present_id = self.next_present_id;
            self.next_present_id = self.next_present_id.checked_add(1).unwrap_or(1);
            // Журнал: подача принята под номером показа `present_id`. Ключ берётся ДО `commit` (он двигает правила
            // кормления, а дубль и заполнитель называют кадр по последнему записанному).
            let submit = SubmitFacts::of_copy(&self.feed, frame.copy, frame.frame, frame.sequence, frame.pts_ns);
            stats.journal().encoder_submit_queued(submit, present_id);
            self.feed
                .commit(frame.frame, frame.copy, frame.pts_ns, CopyOutcome::Queued, now_mono_ns);
            report.pip_presented += u64::from(frame.used_pip);
            if let Some(arrived_at) = frame.arrived_at {
                self.timing
                    .record_arrival_to_encoder_submit(self.since_arrival(arrived_at));
            }
            if let (EncoderCopy::Primary, Some(live)) = (frame.copy, frame.frame) {
                report.written_live_ts.push(live.sensor_ts_ns);
            }
            self.deferred_presents.push(DeferredPresent {
                step_index: step.index,
                acquired: frame.acquired,
                present_id,
                pts_ns: frame.pts_ns,
                sequence: frame.sequence,
                arrived_at: frame.arrived_at,
                submit,
            });
        }
        stats.video_probe_mut().note_feed_counters(self.feed.counters());
        stats.video_probe_mut().note_recording_start(self.feed.start_report());
        report
    }

    /// Показывает картинки шагов, которые GPU уже закончил (`is_step_done(номер шага)` отвечает без ожидания).
    /// Показ завершённого шага ничего не ждёт внутри окна кодера, поэтому вызов не останавливает поток рендера.
    pub(in crate::vulkan_backend::camera) fn present_finished_steps(
        &mut self,
        mut is_step_done: impl FnMut(usize) -> bool,
        stats: &mut ViewfinderStats,
    ) {
        while let Some(ready) = self.deferred_presents.pop_ready(&mut is_step_done) {
            self.present_now(ready, stats);
        }
    }

    /// Только ПК: дописывает в буфер шага всё, что читает готовые картинки подач `pending`, — копии для сумм кадров
    /// и перевод в байты для приёмника готовых кадров. Зовётся после всего, что пишет в картинки (компоновка, прямая
    /// запись ISP, карточка PiP), и до сабмита.
    #[cfg(not(target_os = "android"))]
    pub(in crate::vulkan_backend::camera) fn record_picture_readers(
        &mut self,
        command_buffer: vk::CommandBuffer,
        pending: &[PendingEncoderFrame],
        stats: &mut ViewfinderStats,
    ) {
        for frame in pending {
            if let Err(error) = self.sink.record_frame_sum_copy(command_buffer, frame.acquired) {
                // Кадр важнее суммы: он уходит кодеру как обычно, отсутствие суммы видно приёмнику и в логе.
                tracing::error!(target: "fasticamera::render::video_path", %error, "копия кадра кодера для суммы не записана");
            }
            if let Err(error) = self.sink.record_ready_frame(command_buffer, frame.acquired) {
                // Без перевода приёмнику нечего отдать: это сбой записи, а не один потерянный кадр.
                self.sink.mark_acquire_tainted();
                self.fail(
                    format!("перевод готового кадра не записан: {error}"),
                    FailedCopy {
                        pts_ns: frame.pts_ns,
                        sequence: frame.sequence,
                        sensor_ns: frame.frame.map(|live| live.sensor_ts_ns),
                    },
                    stats,
                );
            }
        }
    }

    /// Сколько показов ждёт завершения своих шагов.
    pub(in crate::vulkan_backend::camera) fn pending_present_count(&self) -> usize {
        self.deferred_presents.len()
    }

    /// Показ, который так и не был вызван (запись в сбое или кодер закрывается без простоя GPU): картинка не
    /// показывается, а её семафор остаётся «висящим», поэтому приёмник помечается и отключение дождётся простоя
    /// устройства. Журнал получает явный `failed` (на каждую принятую подачу — ровно один `encoder_present`).
    fn skip_present(&mut self, present: &DeferredPresent, stats: &ViewfinderStats) {
        self.sink.mark_acquire_tainted();
        stats.journal().encoder_present(EncoderPresentFacts {
            submit: present.submit,
            present_id: present.present_id,
            outcome: EncoderPresentOutcome::Failed,
            call: Duration::ZERO,
            in_flight_after: self.deferred_presents.len(),
        });
    }

    /// Вызов `vkQueuePresentKHR` одной картинки. После сбоя записи картинка не показывается (см. [`Self::skip_present`]).
    fn present_now(&mut self, present: DeferredPresent, stats: &mut ViewfinderStats) {
        if self.failed {
            self.skip_present(&present, stats);
            return;
        }
        // Шаг завершён на GPU (иначе показ не вызывался бы): копия картинки готова, сумма считается до отдачи кадра.
        #[cfg(not(target_os = "android"))]
        self.sink
            .report_frame_sum(present.acquired, present.sequence, present.pts_ns);
        let present_started = Instant::now();
        let shown = self
            .sink
            .queue_present(present.acquired, present.present_id, present.pts_ns);
        // Один замер — два потребителя: гистограмма диагностики и запись журнала получают одно и то же число (E21).
        let present_call = present_started.elapsed();
        self.timing.record_encoder_queue_present(present_call);
        stats.journal().encoder_present(EncoderPresentFacts {
            submit: present.submit,
            present_id: present.present_id,
            outcome: if shown.is_ok() {
                EncoderPresentOutcome::Presented
            } else {
                EncoderPresentOutcome::Failed
            },
            call: present_call,
            in_flight_after: self.deferred_presents.len(),
        });
        if shown.is_ok() {
            if let Some(arrived_at) = present.arrived_at {
                self.timing
                    .record_arrival_to_encoder_present(self.since_arrival(arrived_at));
            }
            stats
                .video_probe_mut()
                .note_submitted(present.present_id, present.pts_ns);
        }
        if let Err(error) = shown {
            tracing::error!(target: LOG_TARGET, %error, present_id = present.present_id, "ошибка показа кадра видеокодера");
            self.sink.mark_acquire_tainted();
            self.fail(
                format!("vkQueuePresentKHR кодера: {error}"),
                FailedCopy {
                    pts_ns: present.pts_ns,
                    sequence: present.sequence,
                    // Номер в ключе подачи есть только у копии своего кадра: у дубля и заполнителя метка сенсора там
                    // чужая (последнего записанного).
                    sensor_ns: present.submit.seq.map(|_| present.submit.sensor_ns),
                },
                stats,
            );
        }
    }

    /// Сабмит шага не дошёл до очереди: семафоры acquire не потреблены GPU — запись в сбой.
    pub(in crate::vulkan_backend::camera) fn on_step_not_submitted(
        &mut self,
        pending: Vec<PendingEncoderFrame>,
        stats: &mut ViewfinderStats,
    ) {
        if let Some(first) = pending.first() {
            self.sink.mark_acquire_tainted();
            self.fail(
                "сабмит шага видео не дошёл до очереди Vulkan".to_owned(),
                FailedCopy {
                    pts_ns: first.pts_ns,
                    sequence: first.sequence,
                    sensor_ns: first.frame.map(|frame| frame.sensor_ts_ns),
                },
                stats,
            );
        }
    }

    /// Отпускает приёмник: `gpu_idle` — GPU закончил все сабмиты, читавшие его картинки; иначе приёмник
    /// намеренно оставляется в учтённой утечке (уничтожать занятый swapchain нельзя).
    pub(in crate::vulkan_backend::camera) fn close(mut self, gpu_idle: bool, stats: &mut ViewfinderStats) {
        // Оставшиеся отложенные показы: GPU простаивает — кадры уходят в кодер (последние кадры записи), иначе их
        // шаги могут ещё работать и показывать нельзя (приёмник и так остаётся в утечке).
        while let Some(rest) = self.deferred_presents.pop_any() {
            if gpu_idle {
                self.present_now(rest, stats);
            } else {
                self.skip_present(&rest, stats);
            }
        }
        // Не использованные заранее картинки: их семафоры acquire сигналят, и потребить их некому.
        if self.reserved_images.clear() > 0 {
            self.sink.mark_acquire_tainted();
        }
        // Ждущий дубль фронтальной камеры, которому не будет следующего кадра, считается.
        self.feed.finish();
        stats.video_probe_mut().note_feed_counters(self.feed.counters());
        if gpu_idle {
            if let Err(error) = self.sink.detach() {
                tracing::warn!(target: LOG_TARGET, %error, "ошибка отсоединения цели видеокодера");
                stats.video_probe_mut().note_failed(error);
            }
        } else {
            tracing::error!(target: LOG_TARGET, "GPU не освободился до отключения кодера: приёмник оставлен в утечке");
            stats
                .video_probe_mut()
                .note_failed("GPU не освободился до отключения кодера".to_owned());
            std::mem::forget(self.sink);
        }
    }

    fn fail(&mut self, reason: String, failed: FailedCopy, stats: &mut ViewfinderStats) {
        self.failed = true;
        stats
            .video_probe_mut()
            .note_drop(VideoProbeDropReason::EncoderError, Some(failed.pts_ns), failed.sequence);
        // Журнал: кадр с этой меткой файла потерян сбоем кодера.
        let mut loss = FrameLoss::new(FrameLostReason::EncoderError).with_pts_ns(failed.pts_ns);
        if let Some(seq) = failed.sequence {
            loss = loss.with_seq(seq);
        }
        if let Some(sensor_ns) = failed.sensor_ns {
            loss = loss.with_sensor_ns(sensor_ns);
        }
        stats.journal().frame_lost(loss);
        stats.video_probe_mut().note_failed(reason);
    }
}

/// Записывает компоновку `Single` без отдельного вида (обычный кадр, не заполнитель).
pub(in crate::vulkan_backend::camera) fn passthrough_source(
    source: SampledImageView,
    window: SourceWindow,
) -> EncoderSource {
    EncoderSource::Single {
        source,
        window,
        view: CompositeViewOptions::PASSTHROUGH,
    }
}

#[path = "encoder_direct.rs"]
pub(in crate::vulkan_backend::camera) mod direct;

#[cfg(test)]
#[path = "encoder_present_tests.rs"]
mod present_tests;

#[cfg(test)]
#[path = "encoder_journal_tests.rs"]
mod journal_tests;
