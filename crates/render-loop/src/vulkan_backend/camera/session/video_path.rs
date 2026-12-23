//! Команды видеопути (D1 §2) у `CameraSession`: взвод, снятие, подключение и отключение кодера, пауза.
//!
//! Шаги видео (кадр камеры → свой сабмит) — в `video_steps.rs`; здесь только переходы фаз и их побочные
//! действия: видеоцепочка, стабилизатор, политика видоискателя `EveryFrame`, гироскоп, `View Assist`.

use std::sync::Arc;

use ash::vk;
use camera_contract::frame_passport::RawFramePassport;
use frame_journal::record::FrameLostReason;
use gpu_vulkan::swapchain::DisplayTarget;
use raw_frame_stream::ViewfinderPacing;
use shell_contract::clock::MonotonicNanos;
use shell_contract::video_probe::VideoProbeDropReason;
use video_contract::{StabilizationMode, VideoSourceFrame, chain_extent_for_source_frame};

use super::super::journal::loss::FrameLoss;
use super::super::pipelines::CameraPipelines;
use super::super::pipelines::video_chain::{VideoChainSpec, VideoChainWarpMode};
use super::super::video_path::encoder::EncoderSession;
use super::super::video_path::encoder_feed::EncoderFeed;
use super::super::video_path::look_ahead_discard::not_owed_to_any_file;
use super::super::video_path::preview_scale::choose_preview_scale;
use super::super::video_path::shown_frame_keeper::ShownFrameKeeper;
use super::super::video_path::state::ArmedPath;
use super::super::video_path::step_ring::{STEP_DRAIN_TIMEOUT, StepRing, StepRingRetirement};
use super::super::video_probe::VideoProbeSinkBackend;
use super::super::video_stabilization::{LiveOrientationOutcome, VideoStabilizerRuntime, field_request_for};
use super::super::video_still::StillAbortCause;
use super::{CameraSession, LOG_TARGET};
use crate::video_zoom_plan::ZoomPlanning;
use crate::viewfinder::{
    ActiveWarpGridSlot, DualCamArm, EncoderAttachRequest, PausedOffset, RecordBoundary, StabilizationRequest,
    VideoArmSpec, VideoPathPhase, VideoProbeChainMode, VideoProbeCommandOutcome, VideoSpecMismatch, VideoStillRequest,
    VideoViewAssistMode,
};
use video_stabilization::{ProcessingFieldRequest, VideoOrientationHint};

impl CameraSession {
    /// Часы рендера не прочитались: то, что зависит от времени (шаги видео тика, срок хвоста стопа), отложено.
    /// Сбой не молчаливый — счётчик `video_clock_failures` диагностики.
    pub(in crate::vulkan_backend) fn note_video_clock_failure(&mut self) {
        self.viewfinder.video_probe_mut().note_clock_failure();
    }

    /// Привязывает внешний ящик активной сетки варпа для обратной проекции тап-фокуса.
    pub(in crate::vulkan_backend) fn attach_active_warp_slot(&mut self, slot: ActiveWarpGridSlot) {
        self.video_path.set_active_warp_slot(slot);
    }

    /// Число полос кодера (по две на шаг видео) — для дескрипторов и семафоров цели кодера.
    pub(in crate::vulkan_backend) fn video_encoder_lanes(&self) -> usize {
        self.slot_plan.encoder_lanes()
    }

    /// Взведённая спецификация (если путь взведён).
    pub(in crate::vulkan_backend) fn armed_video_spec(&self) -> Option<VideoArmSpec> {
        self.video_path.armed().map(|armed| armed.spec)
    }

    /// Взводит видеопуть (или перевзводит с новой спецификацией). В записи спецификация заперта — отказ.
    pub(in crate::vulkan_backend) fn arm_video_path(
        &mut self,
        display: &DisplayTarget,
        pipelines: &mut CameraPipelines,
        spec: VideoArmSpec,
    ) -> VideoProbeCommandOutcome {
        // Предыдущее снятие ещё идёт по частям, а новый взвод уже просят: взводу нужна чистая сессия, поэтому
        // снятие доводится здесь с ожиданием. Это единственный блокирующий путь, он считается в диагностике.
        if self.video_path.armed().is_some_and(|armed| armed.teardown.is_some()) {
            self.viewfinder.video_probe_mut().note_teardown_blocking_fallback();
            self.take_down_armed_path(display, pipelines);
        }
        if let Some(armed) = self.video_path.armed() {
            let recording = armed.encoder.is_some();
            if armed.spec == spec {
                return VideoProbeCommandOutcome::Applied;
            }
            // Поворот телефона до записи не стоит пересборки цепочки: «верх» переезжает на лету, траектория и
            // look-ahead живут дальше. Цепочка и спецификация иначе те же — различается только ориентация.
            if armed.spec.differs_only_in_orientation_hint_from(&spec)
                && let Some(orientation) = spec.orientation_hint()
            {
                return self.set_live_orientation(orientation);
            }
            if recording {
                return VideoProbeCommandOutcome::Rejected {
                    reason: "идёт запись: спецификация видеопути заперта до стопа".to_owned(),
                };
            }
            self.take_down_armed_path(display, pipelines);
        }
        self.arm_fresh_video_path(pipelines, spec)
    }

    /// Взвод на сессии без взведённого пути (новая сессия после пересоздания рисовальщика или после снятия).
    pub(in crate::vulkan_backend) fn arm_fresh_video_path(
        &mut self,
        pipelines: &mut CameraPipelines,
        spec: VideoArmSpec,
    ) -> VideoProbeCommandOutcome {
        if let Err(reason) = validate_source_frame(&spec) {
            return VideoProbeCommandOutcome::Rejected { reason };
        }
        let chain_spec = match spec.chain_mode {
            VideoProbeChainMode::UnifiedVideoIsp => chain_spec_of(&spec),
            VideoProbeChainMode::LegacyViewfinderUpscale => None,
        };
        if let Some(chain_spec) = chain_spec
            && let Err(error) = pipelines.activate_video_chain(
                self.slot_plan.total(),
                chain_spec,
                spec.color_mode,
                self.video_path.switches().encoder_write,
                // Размер превью решается один раз на взводе: меняется только размер экрана, а шаги его не пересчитывают.
                choose_preview_scale(
                    self.video_path.switches().preview_scale,
                    chain_spec.target_extent,
                    self.step_display.1,
                ),
            )
        {
            return VideoProbeCommandOutcome::Rejected {
                reason: format!("не удалось запустить видео-ISP 16b: {error}"),
            };
        }
        self.prepare_tail_summary_at_arm(pipelines);
        let stabilizer = match self.build_stabilizer(pipelines, &spec, chain_spec) {
            Ok(stabilizer) => stabilizer,
            Err(reason) => {
                pipelines.deactivate_video_chain();
                return VideoProbeCommandOutcome::Rejected { reason };
            }
        };
        let steps = match StepRing::new(&self.context, self.slot_plan) {
            Ok(steps) => steps,
            Err(error) => {
                pipelines.deactivate_video_chain();
                return VideoProbeCommandOutcome::Rejected {
                    reason: format!("кольцо шагов видео не создано: {error}"),
                };
            }
        };
        if let Some(ring) = stabilizer.as_ref().and_then(VideoStabilizerRuntime::own_gyro_ring) {
            pipelines.set_external_gyro_ring(Some(ring));
        }
        // Каждый кадр камеры — свой шаг видео: очередь видоискателя без заполнения запаса и без потерь.
        let restore_pacing = self.frames.pacing();
        let _switch = self.frames.set_pacing(ViewfinderPacing::EveryFrame);
        // `View Assist` — свойство экрана: переживает перевзвод.
        pipelines.set_video_view_assist(self.video_path.view_assist());
        self.viewfinder
            .video_probe_mut()
            .note_armed(spec.color_mode, chain_spec);
        // Новый взвод — новый покой зума: планы прежнего взвода не переезжают.
        self.frame_plans.clear();
        // Работы прежнего взвода уйти в подсказку системе уже не должны: у нового взвода свой период и свои часы.
        self.video_step_works.clear();
        self.video_path.install(
            ArmedPath {
                spec,
                chain_spec,
                stabilizer,
                steps,
                restore_pacing,
                encoder: None,
                encoder_close: None,
                shown_frame: ShownFrameKeeper::default(),
                teardown: None,
            },
            &mut self.viewfinder,
        );
        // Размер превью виден в отчёте бюджета: по нему на телефоне понятно, какой вариант выбран на этом экране.
        self.viewfinder
            .path_timing()
            .note_applied_preview(applied_preview_label(pipelines.video_applied_preview_scale()));
        // Пары `Dual-Cam` (P3): после установки пути, чтобы действующая конфигурация видела спецификацию.
        self.arm_dual_cam_pairs(&spec);
        self.unchanged.note_scene_changed();
        VideoProbeCommandOutcome::Applied
    }

    /// Тестовый шов: ближайшее снятие видеопути считает GPU занятым (см. `VideoPathController`).
    #[cfg(feature = "fault-injection")]
    pub(in crate::vulkan_backend) fn inject_gpu_busy_at_next_take_down(&mut self) {
        self.video_path.inject_gpu_busy_at_next_take_down();
    }

    /// Тестовый шов: следующий принятый кадр видео не попадает в книгу планов зума (см. `FramePlanBook`).
    #[cfg(feature = "test-support")]
    pub(in crate::vulkan_backend) fn leave_next_video_frame_out_of_plan_book(&mut self) {
        self.frame_plans.leave_next_frame_out();
    }

    /// Снимает взвод. Команда ПРИНИМАЕТСЯ сразу, а само снятие идёт по частям на пробуждениях потока
    /// (`progress_video_teardown`): хвост стопа дописывается обычными шагами, потом шаги видео опрашиваются на простой
    /// без ожидания, и только на подтверждённом простое GPU цепочка уходит (фаза пути становится `Disarmed`).
    /// Поток рендера не спит на хвосте и не ждёт GPU.
    pub(in crate::vulkan_backend) fn disarm_video_path(
        &mut self,
        now: Option<MonotonicNanos>,
    ) -> VideoProbeCommandOutcome {
        // Не взведён, или снятие уже идёт: повторная команда ничего не меняет (отличить это от «не было взвода» приложению
        // не нужно: исход один — после неё путь окажется снят).
        if self.video_path.armed().is_none_or(|armed| armed.teardown.is_some()) {
            return VideoProbeCommandOutcome::NothingToDetach;
        }
        if now.is_none() {
            // Часы нечитаемы: хвост стопа не дождаться, шаги по сроку не двинуть. Явно: сбой часов и таймаут хвоста
            // в счётчиках, а не мгновенный «таймаут от нуля».
            self.viewfinder.video_probe_mut().note_clock_failure();
            if let Some(encoder) = self.video_path.encoder_mut() {
                if encoder.feed_mut().abandon_stop_tail() {
                    self.viewfinder
                        .journal()
                        .event(encoder.feed().stop_tail_facts().into_event());
                }
                self.viewfinder
                    .video_probe_mut()
                    .note_feed_counters(encoder.feed().counters());
            }
        }
        // Подключение кодера принадлежит взведённому пути: снимается путь — подключение отменяется.
        self.cancel_encoder_attach();
        // Граница и идущая сцена принадлежат ему же.
        self.abandon_scene_with_video_path();
        self.begin_video_teardown();
        VideoProbeCommandOutcome::Applied
    }

    /// Живая ориентация телефона во взведённом пути без пересборки (`SetLiveOrientation`). Нет пути или стабилизатора
    /// (ориентации нечего менять) — отказ. В записи ориентация заморожена: исход `DeferredWhileRecording`, значение
    /// запомнено и применится при закрытии кодера.
    pub(in crate::vulkan_backend) fn set_live_orientation(
        &mut self,
        orientation: VideoOrientationHint,
    ) -> VideoProbeCommandOutcome {
        let Some(armed) = self.video_path.armed_mut() else {
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть не взведён: ориентацию менять негде".to_owned(),
            };
        };
        if armed.teardown.is_some() {
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть снимается: ориентация не меняется".to_owned(),
            };
        }
        match armed.set_live_orientation(orientation, &mut self.viewfinder) {
            None => VideoProbeCommandOutcome::Rejected {
                reason: "стабилизации нет: ориентация цепочку не определяет".to_owned(),
            },
            Some(LiveOrientationOutcome::DeferredWhileRecording) => VideoProbeCommandOutcome::DeferredWhileRecording,
            Some(LiveOrientationOutcome::Unchanged | LiveOrientationOutcome::TransitionStarted) => {
                VideoProbeCommandOutcome::Applied
            }
        }
    }

    /// Настройки swapchain кодера из переключателей A/B: число картинок и запрос `STORAGE` для прямой записи.
    pub(in crate::vulkan_backend) fn encoder_surface_policy(
        &self,
    ) -> crate::vulkan_backend::camera::video_encoder_sink::EncoderSurfacePolicy {
        let switches = self.video_path.switches();
        crate::vulkan_backend::camera::video_encoder_sink::EncoderSurfacePolicy {
            image_count: switches.encoder_image_count,
            encoder_write: switches.encoder_write,
            // Суммы кадров ставит владелец конфига бэкенда (сессия камеры о них не знает).
            #[cfg(not(target_os = "android"))]
            frame_sums: None,
        }
    }

    /// Подключает кодер к взведённому пути: формат — из спецификации; несовпадение — отказ без перенастройки.
    /// `file_orientation` уходит в контейнер файла: «верх» стабилизатора замораживается им на всё время записи.
    pub(in crate::vulkan_backend) fn attach_video_encoder(
        &mut self,
        pipelines: &mut CameraPipelines,
        sink: Box<dyn VideoProbeSinkBackend>,
        request_starts_at: RecordBoundary,
        file_orientation: VideoOrientationHint,
    ) -> VideoProbeCommandOutcome {
        let Some(armed) = self.video_path.armed_mut() else {
            let _ = sink.detach();
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть не взведён: сначала Arm".to_owned(),
            };
        };
        if armed.encoder.is_some() {
            let _ = sink.detach();
            return VideoProbeCommandOutcome::AlreadyAttached;
        }
        if armed.teardown.is_some() {
            let _ = sink.detach();
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть снимается: подключить кодер можно после нового Arm".to_owned(),
            };
        }
        let display_timing = sink.display_timing_supported();
        // Факты поверхности кодера (границы числа картинок, usage): раз при подключении, в статус и в журнал.
        if let Some(facts) = sink.surface_facts() {
            if facts.lacks_product_image_reserve() {
                // Не ошибка запуска, но дубль фронталки и заполнитель перехода будут упираться в `Busy`: видно в журнале.
                tracing::warn!(
                    target: LOG_TARGET,
                    min_image_count = facts.min_image_count,
                    max_image_count = facts.max_image_count,
                    granted_image_count = facts.granted_image_count,
                    simultaneously_held = facts.simultaneously_held_images(),
                    "поверхность кодера не даёт запаса картинок продукта: дубли и заполнители будут получать Busy"
                );
            }
            self.viewfinder.path_timing().set_encoder_surface_facts(facts);
        }
        let (file_fps, extent) = (armed.spec.fps, armed.spec.target_extent);
        // Срок хвоста стопа — базовый плюс задержка «взгляда вперёд» ЭТОГО пути (режим и частота камеры): кадр границы
        // выходит из окна стабилизатора не раньше, чем через неё.
        let stop_tail_limit = crate::viewfinder::stop_tail_limit_of_armed_path(&armed.spec);
        // Граница старта пришла от приложения раньше подключения: выходы, ушедшие в превью за это время, в файл не
        // попадут — они учитываются, а действующая граница старта поднимается над ними.
        let (newest_output_ts, gap_frames) = self.video_path.outputs_before_attach(request_starts_at.as_nanos());
        let mut feed = EncoderFeed::new(file_fps, request_starts_at).with_stop_tail_limit(stop_tail_limit);
        feed.note_attached_after_outputs(newest_output_ts, gap_frames);
        let start_report = feed.start_report();
        let path_timing = std::sync::Arc::clone(self.viewfinder.path_timing());
        if let Some(armed) = self.video_path.armed_mut() {
            armed.encoder = Some(EncoderSession::new(sink, feed, Arc::clone(&self.time)).with_timing(path_timing));
            // Заморозка атомарна с подключением: ни одного кадра файла с «верхом», отличным от `file_orientation`.
            armed.freeze_orientation_for_recording(file_orientation, &mut self.viewfinder);
        }
        // Новый файл: ориентация `tkhd` — у камеры, которая сейчас в кадре.
        pipelines.relatch_video_file_orientation();
        let probe = self.viewfinder.video_probe_mut();
        probe.note_encoder_attached(extent, display_timing);
        probe.note_recording_start(start_report);
        VideoProbeCommandOutcome::Applied
    }

    /// Проверяет, что кодер ждёт формат взведённой спецификации (до создания swapchain кодера).
    pub(in crate::vulkan_backend) fn check_encoder_request(
        &self,
        request: &EncoderAttachRequest,
    ) -> Result<VideoArmSpec, VideoProbeCommandOutcome> {
        let Some(armed) = self.video_path.armed() else {
            return Err(VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть не взведён: сначала Arm".to_owned(),
            });
        };
        if armed.encoder.is_some() || self.video_path.is_encoder_attach_in_flight() {
            return Err(VideoProbeCommandOutcome::AlreadyAttached);
        }
        if armed.teardown.is_some() {
            return Err(VideoProbeCommandOutcome::Rejected {
                reason: "видеопуть снимается: подключить кодер можно после нового Arm".to_owned(),
            });
        }
        let armed_format = armed.spec.encoder_format();
        if armed_format != request.expected {
            return Err(VideoProbeCommandOutcome::SpecMismatch(VideoSpecMismatch {
                armed: armed_format,
                requested: request.expected,
            }));
        }
        Ok(armed.spec)
    }

    /// Стоп: кодер пишет до кадра с меткой `>= ends_at` (хвост), потом отключается в шагах видео.
    pub(in crate::vulkan_backend) fn detach_video_encoder(
        &mut self,
        ends_at: RecordBoundary,
        now: Option<MonotonicNanos>,
    ) -> VideoProbeCommandOutcome {
        // Стоп до готовности цели: кодера в видеопути ещё нет, подключение отменяется (итог подключения —
        // `AttachCancelled`), а стопу нечего отключать.
        if self.cancel_encoder_attach() {
            return VideoProbeCommandOutcome::NothingToDetach;
        }
        let Some(encoder) = self.video_path.encoder_mut() else {
            // Кодера нет: либо его и не было, либо его потеряли (пересоздание рисовальщика во время записи) —
            // приложение должно различать, это разные события для файла.
            return match self.viewfinder.video_probe().unacknowledged_encoder_loss() {
                Some(loss) => {
                    self.viewfinder.video_probe_mut().acknowledge_encoder_loss();
                    VideoProbeCommandOutcome::EncoderLost(loss)
                }
                None => VideoProbeCommandOutcome::NothingToDetach,
            };
        };
        match now {
            Some(now) => encoder.feed_mut().request_stop(ends_at, now.as_nanos()),
            None => {
                // Стоп принимается и без часов: срок хвоста стартует с первого прочитанного «сейчас».
                encoder.feed_mut().request_stop_without_clock(ends_at);
                self.viewfinder.video_probe_mut().note_clock_failure();
            }
        }
        self.viewfinder.video_probe_mut().note_stopping();
        VideoProbeCommandOutcome::Applied
    }

    /// Пауза записи: кадры с меткой `>= at` в файл не идут.
    pub(in crate::vulkan_backend) fn pause_video_encoder(&mut self, at: RecordBoundary) -> VideoProbeCommandOutcome {
        let Some(encoder) = self.video_path.encoder_mut() else {
            return self.rejected_without_encoder("нет активной видеозаписи для паузы");
        };
        if encoder.is_failed() {
            return VideoProbeCommandOutcome::Rejected {
                reason: "видеозапись в состоянии сбоя".to_owned(),
            };
        }
        match encoder.feed_mut().pause(at) {
            Ok(()) => {
                let offset = encoder.feed().latest_offset().as_nanos();
                self.viewfinder.video_probe_mut().note_pause_state(true, offset);
                VideoProbeCommandOutcome::Applied
            }
            Err(error) => VideoProbeCommandOutcome::Rejected {
                reason: error.to_string(),
            },
        }
    }

    /// Возобновление: кадры с меткой `>= at` идут со сдвигом `paused_offset`.
    pub(in crate::vulkan_backend) fn resume_video_encoder(
        &mut self,
        at: RecordBoundary,
        paused_offset: PausedOffset,
    ) -> VideoProbeCommandOutcome {
        let Some(encoder) = self.video_path.encoder_mut() else {
            return self.rejected_without_encoder("нет активной видеозаписи для возобновления");
        };
        match encoder.feed_mut().resume(at, paused_offset) {
            Ok(()) => {
                self.viewfinder
                    .video_probe_mut()
                    .note_pause_state(false, paused_offset.as_nanos());
                VideoProbeCommandOutcome::Applied
            }
            Err(error) => VideoProbeCommandOutcome::Rejected {
                reason: error.to_string(),
            },
        }
    }

    /// Ответ команде кодеру, когда кодера нет: потеря кодера (запись оборвана) отличается от обычного отказа.
    fn rejected_without_encoder(&self, reason: &str) -> VideoProbeCommandOutcome {
        match self.viewfinder.video_probe().unacknowledged_encoder_loss() {
            Some(loss) => VideoProbeCommandOutcome::EncoderLost(loss),
            None => VideoProbeCommandOutcome::Rejected {
                reason: reason.to_owned(),
            },
        }
    }

    /// `View Assist` на лету: принимается в любой фазе и переживает перевзвод.
    pub(in crate::vulkan_backend) fn set_video_view_assist(
        &mut self,
        pipelines: &mut CameraPipelines,
        mode: VideoViewAssistMode,
    ) -> VideoProbeCommandOutcome {
        pipelines.set_video_view_assist(mode);
        self.unchanged.note_scene_changed();
        self.video_path.set_view_assist(mode, &mut self.viewfinder);
        VideoProbeCommandOutcome::Applied
    }

    /// Видеофото из живого `VideoFastIsp`.
    pub(in crate::vulkan_backend) fn capture_video_still(
        &mut self,
        pipelines: &CameraPipelines,
        request: VideoStillRequest,
    ) -> VideoProbeCommandOutcome {
        // Приём запроса (выбор кадра, подготовка цели, постановка чтения на GPU) тоже стоит на потоке рендера:
        // он идёт в тот же замер, что и опрос фото, чтобы наихудшая стоимость фото на потоке была видна в сводке.
        let started = std::time::Instant::now();
        let outcome =
            self.video_path
                .capture_video_still(&self.context, &self.time, pipelines, &self.gpu_done, request);
        self.viewfinder.path_timing().record_poll_still(started.elapsed());
        outcome
    }

    /// Кадр камеры не дошёл до выхода цепочки (параметры, геометрия, импорт): в записи — пропуск `RenderNotLive` у
    /// видеопробы. Журнал называет такую потерю всегда («время железа»): порту важно, что кадр не обработан, идёт запись
    /// или нет.
    pub(super) fn note_video_frame_not_live(&mut self, passport: &RawFramePassport) {
        if self.video_path.is_recording() {
            self.viewfinder.video_probe_mut().note_drop(
                VideoProbeDropReason::RenderNotLive,
                Some(passport.sensor_timestamp.as_nanos()),
                Some(passport.sequence.0),
            );
        }
        self.viewfinder.journal().frame_lost(
            FrameLoss::new(FrameLostReason::RenderNotLive)
                .with_seq(passport.sequence.0)
                .with_sensor_ns(passport.sensor_timestamp.as_nanos()),
        );
    }

    /// Уход потока, замеченный шагом видео, ждёт ближайшего тика показа (там начинается удержание).
    pub(super) fn take_pending_stream_inactive(&mut self) -> bool {
        std::mem::replace(&mut self.video_stream_went_inactive, false)
    }

    /// Снятие взвода С ОЖИДАНИЕМ шагов (до `STEP_DRAIN_TIMEOUT`): для вызывающих, которым нужен чистый результат
    /// сразу — перевзвод и закрытие сессии. Поток рендера по команде `Disarm` этим путём не идёт
    /// (см. `disarm_video_path`).
    pub(in crate::vulkan_backend) fn take_down_armed_path(
        &mut self,
        display: &DisplayTarget,
        pipelines: &mut CameraPipelines,
    ) {
        // Сцена живёт на очереди и стабилизаторе взведённого пути: снятие пути её обрывает.
        self.abandon_scene_with_video_path();
        let Some(armed) = self.video_path.armed() else {
            return;
        };
        let steps_idle = armed.steps.drain(STEP_DRAIN_TIMEOUT);
        self.finish_take_down(display, pipelines, steps_idle);
    }

    /// Вторая половина снятия: `steps_idle` — GPU уже закончил шаги (подтверждено ожиданием или опросом).
    pub(super) fn finish_take_down(
        &mut self,
        display: &DisplayTarget,
        pipelines: &mut CameraPipelines,
        steps_idle: bool,
    ) {
        let Some(mut armed) = self.video_path.take_armed() else {
            return;
        };
        self.viewfinder
            .path_timing()
            .note_applied_preview(crate::path_timing::AppliedPreviewScale::NotChosen);
        // Видеофото читает выход цепочки, которую ниже уничтожат: задание в полёте дорабатывает GPU (или получает
        // типизированный отказ), и только потом цепочка уходит. Иначе GPU/validation видят удаление занятого образа.
        self.video_path
            .shutdown_still(steps_idle, StillAbortCause::VideoPathTakenDown);
        if let Some(encoder) = armed.take_encoder(&mut self.viewfinder) {
            encoder.close(steps_idle, &mut self.viewfinder);
            self.viewfinder
                .video_probe_mut()
                .note_encoder_detached(VideoPathPhase::Disarmed);
        }
        if let Some(mut stabilizer) = armed.stabilizer.take() {
            // Кодер уже закрыт: файлу эти кадры не причитаются, но имя у каждого есть.
            let released = stabilizer.abort_and_release();
            self.viewfinder.video_probe_mut().note_lookahead_discarded(
                &not_owed_to_any_file(released),
                frame_journal::record::FrameDiscardCause::PathClosed,
            );
        }
        let _switch = self.frames.set_pacing(armed.restore_pacing);
        self.disarm_dual_cam_pairs();
        pipelines.set_external_gyro_ring(None);
        if steps_idle {
            self.collect_all_steps_after_idle(pipelines, &mut armed);
        } else {
            self.reference.leak_in_flight();
        }
        // Картинок эталонам больше не будет — их буферы не висят в памяти до следующего взвода.
        self.reference.release_pool();
        // Шагов больше не будет: ждущим ответам получателя в видеопути нет («время железа»).
        self.answers.forget_waiting();
        // Шаги и показ могли ещё читать выход цепочки: уничтожать её можно только на простое GPU.
        if steps_idle && self.release_everything_after_gpu_idle(display) {
            pipelines.deactivate_video_chain();
            self.dual_cam.drop_front_ring_gpu_idle();
        } else {
            // Занятый GPU: цепочку нельзя уничтожить, но и оставлять её «активной» без взвода нельзя: видоискатель
            // шёл бы через неё и отказывал на каждом кадре (чёрный экран). Объекты уходят в учтённую утечку.
            if pipelines.retire_video_chain_leaking() {
                self.viewfinder.video_probe_mut().note_video_chain_leaked();
            }
            tracing::error!(
                target: LOG_TARGET,
                "GPU не освободился: видеоцепочка выведена из работы, её объекты оставлены в утечке до закрытия процесса"
            );
        }
        // Кольцо шагов уничтожается только на подтверждённом простое GPU (занятое — учтённая утечка), в том же
        // месте и по тому же правилу, что при закрытии сессии.
        if armed.steps.retire(steps_idle) == StepRingRetirement::LeakedBecauseGpuBusy {
            self.viewfinder.video_probe_mut().note_step_ring_leaked();
        }
        // Выход цепочки больше не изображение видоискателя: до нового кадра — непрерывность без живой картинки.
        self.isp_image_shown = false;
        self.viewfinder.video_probe_mut().note_disarmed();
        self.frame_plans.clear();
        self.unchanged.note_scene_changed();
    }

    /// Ждёт сабмиты показа (шаги уже дождались) и возвращает всё, что держалось до завершения GPU: лизинги,
    /// импорты, семафоры ожидания. `false` — GPU не освободился (ничего не уничтожаем).
    fn release_everything_after_gpu_idle(&mut self, display: &DisplayTarget) -> bool {
        // Тестовый шов: изображает таймаут ожидания сабмитов показа (на ПК-стенде GPU не бывает занят настолько долго).
        if self.video_path.take_injected_gpu_busy_at_take_down() || display.wait_for_submitted_frames().is_err() {
            return false;
        }
        self.tracker.note_gpu_idle();
        let released = self.ledger.release_all_after_gpu_idle();
        self.stats.leases_released_after_idle += released as u64;
        self.importer.release_all_imports_gpu_idle();
        self.waits_in_flight.clear();
        true
    }

    fn build_stabilizer(
        &self,
        pipelines: &CameraPipelines,
        spec: &VideoArmSpec,
        chain_spec: Option<VideoChainSpec>,
    ) -> Result<Option<VideoStabilizerRuntime>, String> {
        let StabilizationRequest::Active(config) = spec.stabilization else {
            return Ok(None);
        };
        let Some(chain_spec) = chain_spec else {
            return Ok(None);
        };
        if config.mode == StabilizationMode::Off {
            return Ok(None);
        }
        let (motion_source, motion_profile) = pipelines.motion_source_and_profile();
        VideoStabilizerRuntime::new(
            config,
            chain_spec,
            motion_source,
            pipelines.denoise_gyro_ring(),
            motion_profile,
            self.video_path.active_warp_slot().clone(),
        )
        .map(|stabilizer| {
            let journal = self.viewfinder.journal();
            // Номер экземпляра выдаёт журнал потока рендера: он растёт с каждым созданным стабилизатором.
            Some(stabilizer.with_journal(
                journal.sink().clone(),
                journal.next_stabilizer_instance(),
                journal.gyro_cursor(),
            ))
        })
        .map_err(|error| format!("не удалось запустить стабилизатор видео: {error}"))
    }
}

/// Проверка спецификации взвода: размер выхода цепочки вычислим, а окно файла внутри кадра фото возможно только на
/// единой цепочке без стабилизации и без второй камеры (варп стабилизации и композиция `Dual-Cam` считают кадр
/// цепочки кадром файла). Нарушение — явный отказ взвода, а не молчаливо кривой файл или тихий откат на старый путь.
fn validate_source_frame(spec: &VideoArmSpec) -> Result<(), String> {
    if spec.chain_mode == VideoProbeChainMode::UnifiedVideoIsp && chain_extent_of(spec).is_none() {
        return Err(format!(
            "размер выхода видеоцепочки для файла {}x{} и кадра {:?} не определён",
            spec.target_extent.width, spec.target_extent.height, spec.source_frame
        ));
    }
    if spec.source_frame == VideoSourceFrame::MatchesFile {
        return Ok(());
    }
    if spec.chain_mode != VideoProbeChainMode::UnifiedVideoIsp {
        return Err("окно файла внутри кадра фото требует единой видеоцепочки".to_owned());
    }
    let stab_enabled =
        matches!(spec.stabilization, StabilizationRequest::Active(config) if config.mode != StabilizationMode::Off);
    if stab_enabled || !matches!(spec.dual_cam, DualCamArm::Off) {
        return Err("окно файла внутри кадра фото несовместимо со стабилизацией и Dual-Cam".to_owned());
    }
    Ok(())
}

/// Размер выхода цепочки для спецификации (`None` — для такого источника кадра размер файла недопустим).
fn chain_extent_of(spec: &VideoArmSpec) -> Option<vk::Extent2D> {
    chain_extent_for_source_frame(spec.target_extent.width, spec.target_extent.height, spec.source_frame)
        .map(|(width, height)| vk::Extent2D { width, height })
}

/// Что задаёт поле обработки: режим живой стабилизации взвода (без неё — окно 1.0× без запаса).
fn field_request_of(spec: &VideoArmSpec) -> ProcessingFieldRequest {
    match spec.stabilization {
        StabilizationRequest::Active(config) if config.mode != StabilizationMode::Off => {
            field_request_for(&config, spec.framing)
        }
        StabilizationRequest::Active(_) | StabilizationRequest::Off => ProcessingFieldRequest {
            framing: spec.framing,
            ..ProcessingFieldRequest::UNSTABILIZED
        },
    }
}

/// Спецификация единой видеоцепочки из спецификации взвода. Размер выхода выведен из `source_frame`; допустимость
/// спецификации проверила [`validate_source_frame`], для `MatchesFile` размер — ровно размер файла.
fn chain_spec_of(spec: &VideoArmSpec) -> Option<VideoChainSpec> {
    let stab_enabled =
        matches!(spec.stabilization, StabilizationRequest::Active(config) if config.mode != StabilizationMode::Off);
    Some(VideoChainSpec {
        target_extent: chain_extent_of(spec)?,
        fps: spec.fps.as_u32(),
        stab_margin_cells: vk::Extent2D {
            width: spec.stab_margin_cells.width,
            height: spec.stab_margin_cells.height,
        },
        field_request: field_request_of(spec),
        warp_mode: if stab_enabled {
            VideoChainWarpMode::Enabled
        } else {
            VideoChainWarpMode::Disabled
        },
        // Кадр фото (QuickTake из PHOTO) зумом файла не управляется: чёткие планы только для обычного VIDEO.
        zoom_planning: if spec.source_frame == VideoSourceFrame::MatchesFile {
            ZoomPlanning::SharpOnSettle
        } else {
            ZoomPlanning::WideOnly
        },
    })
}

/// Размер превью для отчёта бюджета (`NotChosen` — прямых шагов в цепочке нет).
fn applied_preview_label(
    scale: Option<isp_vulkan::video::VideoPreviewScale>,
) -> crate::path_timing::AppliedPreviewScale {
    use crate::path_timing::AppliedPreviewScale;
    use isp_vulkan::video::VideoPreviewScale;
    match scale {
        None => AppliedPreviewScale::NotChosen,
        Some(VideoPreviewScale::Full) => AppliedPreviewScale::Full,
        Some(VideoPreviewScale::Half) => AppliedPreviewScale::Half,
    }
}
