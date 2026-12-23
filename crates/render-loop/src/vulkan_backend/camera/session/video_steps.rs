//! Шаги видео (D1 §3): при взведённом видеопути КАЖДЫЙ кадр камеры — свой сабмит без swapchain.
//!
//! Шаг: (look-ahead стабилизатора) → параметры, белая, AE, импорт и fence кадра → шумодав → VideoFastIsp + варп →
//! (вторая камера) → (запись) копии кадра в кодер → сабмит со своим fence → `queue_present` кодера с меткой.
//! Шаги не зависят от того, рисует ли тик показа: пропуск тика ради схода, пропуск «ничего не изменилось» и
//! таймаут acquire экрана не стоят кодеру ни кадра. Экран компонует новейший выход цепочки на своём тике.
//!
//! Итоги шага (время GPU, статистика AE/AWB, возврат лизингов по завершению) собираются при следующей выдаче
//! его слота — так же, как у слота показа.

use std::time::Instant;

use camera_contract::geometry::PixelSize;
use gpu_vulkan::sync::QueueSubmission;

use raw_frame_stream::{RawFrameLease, ViewfinderPoll};
use shell_contract::clock::MonotonicNanos;

use super::super::continuity::{Composed, Screen};

use super::super::dual_cam::RearStreamActivity;
use super::super::dual_cam::pairing::RearPairing;
use super::super::frame_role::{ViewfinderFrameRole, viewfinder_frame_role};
use super::super::isp_failure_log::FailureReport;
use super::super::journal::loss::zoom_ratio_of;
use super::super::journal::steps::StepJournalFacts;
use super::super::lease::FrameChange;
use super::super::pipelines::step_gpu_timer::StepGpuStage;
use super::super::pipelines::video_chain::pictures::PictureFrame;
use super::super::pipelines::{CameraPipelines, EncoderWrite, IspTarget, NewIspFrame, mirror_of};
use super::super::video_path::encoder_feed::FeedFrame;
use super::super::video_path::state::ArmedPath;
use super::super::video_path::step_budget::{StepLoop, run_within_budget};
use super::super::video_path::step_ring::StepSlot;
use super::super::video_stabilization::{StabilizeIngest, StabilizerFrameMeta};
use super::first_live_frame::FirstLiveFrame;
use super::frame_plans::zoom_view_of;
use super::prepare::build_digital_zoom_warp;
use super::slot::effective_stages;
use super::step_cpu_stages::{StepStage, StepStopwatch};
use super::video_direct_steps::{IspRecording, StepEncoderFinish};
use super::video_pre_isp::{PreIspEncoder, PreIspFrame, StepVisibility};
use super::{CameraSession, Content, LOG_TARGET, Prepared, Recorded};
use crate::path_timing::StepRoute;
use crate::reference_frames::ReferenceKey;
use crate::viewfinder::AwbFrameIdentity;
use frame_journal::record::ActionRecord;

/// Ожидание fence камеры и сигналы — на `ALL_COMMANDS` (приём у внешней очереди не имеет своей стадии).
pub(super) const SYNC_STAGE: ash::vk::PipelineStageFlags2 = ash::vk::PipelineStageFlags2::ALL_COMMANDS;

/// Куда и под каким номером сабмита записывается проход ISP шага.
struct StepIspTarget {
    slot: StepSlot,
    command_buffer: ash::vk::CommandBuffer,
    serial: super::SubmissionSerial,
    /// Пишет ли хвост цепочки кадр ещё и прямо в картинку кодера.
    encoder_write: EncoderWrite,
}

/// Что о кадре нужно записи копий в кодер.
pub(super) struct StepFrame {
    pub(super) identity: AwbFrameIdentity,
    pub(super) feed: FeedFrame,
    /// Решение пар `Dual-Cam` для этого выхода задней (`None` — пар нет).
    pub(super) front: Option<RearPairing>,
    /// Когда кадр камеры пришёл в хаб потока (измеритель «от прихода до постановки в кодер»).
    pub(super) arrived_at: Instant,
}

impl CameraSession {
    /// Нужны ли шаги видео без показа: видеопуть взведён.
    pub(in crate::vulkan_backend) fn video_workload(&self) -> crate::viewfinder::VideoWorkload {
        if self.video_path.is_armed() {
            crate::viewfinder::VideoWorkload::Armed
        } else {
            crate::viewfinder::VideoWorkload::Idle
        }
    }

    /// Есть ли работа GPU, завершение которой надо заметить быстро: шаг в полёте или показ картинки кодера, ждущий
    /// конца шага. Пока есть, поток просыпается по короткому сроку опроса и отдаёт кадр кодеру сразу, а не на тике.
    pub(in crate::vulkan_backend) fn video_gpu_watch(&self) -> crate::viewfinder::VideoGpuWatch {
        use crate::viewfinder::VideoGpuWatch;
        let Some(armed) = self.video_path.armed() else {
            return VideoGpuWatch::NothingInFlight;
        };
        let presents_pending = armed
            .encoder
            .as_ref()
            .is_some_and(|encoder| encoder.pending_present_count() > 0);
        if !presents_pending && armed.steps.is_idle() {
            return VideoGpuWatch::NothingInFlight;
        }
        self.watch_for_gpu_work_in_flight()
    }

    /// Как поток узнает о конце работы GPU, которая уже в полёте (шаги видео или кадр экрана с отложенным показом):
    /// событием или, если события недоступны, опросом. Режим мог смениться на ходу (ожидатель остановился): статус
    /// обновляется на том же опросе.
    pub(in crate::vulkan_backend) fn watch_for_gpu_work_in_flight(&self) -> crate::viewfinder::VideoGpuWatch {
        use crate::viewfinder::VideoGpuWatch;
        let mode = self.gpu_done.mode();
        self.viewfinder.path_timing().note_gpu_wake_mode(mode);
        if mode.needs_polling() {
            VideoGpuWatch::WorkInFlightPolled
        } else {
            VideoGpuWatch::WorkInFlightEventDriven
        }
    }

    /// Прогоняет шаги видео для кадров, ждущих в очереди видоискателя (взведённый путь). Вызывается потоком рендера
    /// на каждом пробуждении: по приходу кадра камеры, по сроку опроса GPU, по тику экрана (обёртка с измерением —
    /// `run_video_steps` в `video_step_meter`). Возвращает, сколько кадров лежало в очереди на входе (для
    /// распределения измерителя).
    pub(super) fn run_armed_video_steps(&mut self, pipelines: &mut CameraPipelines, now: MonotonicNanos) -> usize {
        // Видеофото двигается на каждом пробуждении: ему не нужен ни новый кадр камеры, ни освободившийся слот шага.
        self.poll_video_still_measured(pipelines);
        self.collect_finished_steps(pipelines);
        // Завершённые шаги отдают кодеру свои картинки: показ шага, который GPU уже закончил, не ждёт.
        self.present_finished_encoder_steps();
        let queued_at_wake = self.account_queue_state();
        // Кодер закрывается или путь снимается: новые шаги не отправляются, пока кольцо не освободится (поток при этом
        // не спит — каждое пробуждение лишь спрашивает GPU). Кадры ждут в очереди видоискателя.
        if self.video_path.armed().is_some_and(ArmedPath::blocks_new_steps) {
            self.finish_encoder_after_stop(now);
            return queued_at_wake;
        }
        // Поток ушёл, пока запись стояла на паузе, и паузу сняли: зазор с этого момента закрывает заполнитель.
        self.video_path.open_filler_after_pause(now.as_nanos());
        // Стоп принят, поток ушёл: файл дописывается до границы и закрывается сразу (без срока хвоста).
        self.close_stop_when_stream_is_gone(pipelines, now);
        self.run_transition_filler(pipelines, now);
        // `Dual-Cam`: обычно кадры фронталки — до задней (выход задней ищет пару среди уже пришедших). Пока ведёт
        // фронталка (простой задней) — после: вернувшаяся задняя должна успеть вернуть себе ведение, иначе кадр
        // фронталки этого же периода ушёл бы в файл рядом с кадром задней (двойной кадр).
        let front_led_at_wake = self.dual_cam.front_leads();
        if !front_led_at_wake {
            self.run_front_steps(pipelines, now);
        }
        self.run_rear_steps(pipelines, now);
        if front_led_at_wake {
            self.run_front_steps(pipelines, now);
        }
        self.finish_encoder_after_stop(now);
        queued_at_wake
    }

    /// Шаги задней камеры: пока в очереди есть кадр, свободен слот GPU и есть картинка кодера — шаг. Верхняя граница
    /// (`video_steps.max_steps_per_wake`) нужна лишь на случай отставания: экран и команды не должны голодать. Кадры
    /// сверх границы, без слота или без картинки кодера ждут в очереди (она с потерями только при переполнении, и
    /// потеря считается раздельно).
    fn run_rear_steps(&mut self, pipelines: &mut CameraPipelines, now: MonotonicNanos) {
        let step_budget = self.video_path.switches().max_steps_per_wake;
        run_within_budget(step_budget, || {
            #[cfg(not(target_os = "android"))]
            self.settle_steps_before_next(pipelines);
            self.present_finished_encoder_steps();
            // Заполнитель перехода дописывает зазор ДО выбора места: он и кадр делят одно кольцо шагов.
            match self.close_filler_gap_before_first_live_frame(pipelines, now) {
                FirstLiveFrame::StepMayFollow => {}
                FirstLiveFrame::NotArrivedYet => return StepLoop::Done,
                FirstLiveFrame::StreamGone => {
                    self.on_video_stream_inactive(now);
                    return StepLoop::Done;
                }
            }
            let slot = match self.video_path.armed().map(|armed| armed.try_next_step_slot()) {
                Some(Ok(Some(slot))) => slot,
                // Все слоты в полёте: кадры подождут в очереди видоискателя до следующего пробуждения.
                Some(Ok(None)) | None => return StepLoop::Done,
                Some(Err(error)) => {
                    tracing::warn!(target: LOG_TARGET, %error, "состояние слота шага видео не прочитано");
                    return StepLoop::Done;
                }
            };
            // Кодеру нечего принять: кадр остаётся в очереди и ждёт, ISP не тратится впустую (см. `image_reservation`).
            if self.step_waits_for_encoder_image(slot) {
                return StepLoop::Done;
            }
            match self.frames.poll_for_vsync(self.time.instant()) {
                ViewfinderPoll::NewFrame(lease) => {
                    self.run_step_for_frame(pipelines, slot, lease, now);
                    StepLoop::Next
                }
                ViewfinderPoll::NoNewFrame => StepLoop::Done,
                ViewfinderPoll::StreamInactive => {
                    self.on_video_stream_inactive(now);
                    StepLoop::Done
                }
            }
        });
    }

    /// Поток камеры ушёл во взведённом пути (переворот): прежний поток забывается, кодер начинает заполнитель,
    /// ближайший тик показа узнаёт событие `Inactive` (удержание).
    fn on_video_stream_inactive(&mut self, now: MonotonicNanos) {
        if self.video_path.is_stream_inactive() {
            return;
        }
        self.forget_inactive_stream();
        self.video_path.note_stream_inactive(now.as_nanos());
        self.viewfinder.journal().action(ActionRecord::CameraStreamInactive);
        // `Dual-Cam`: на время простоя задней ведёт фронталка.
        self.dual_cam.note_rear_stream(RearStreamActivity::Inactive);
        self.video_stream_went_inactive = true;
    }

    /// Один кадр камеры: look-ahead, затем шаг видео.
    fn run_step_for_frame(
        &mut self,
        pipelines: &mut CameraPipelines,
        slot: StepSlot,
        lease: RawFrameLease,
        now: MonotonicNanos,
    ) {
        let role = viewfinder_frame_role(lease.passport());
        if !role.is_shown() {
            // Кадр серии с брекетингом или разовый кадр со вспышкой: не видео (как у видоискателя).
            self.journal_skipped_frame(lease.passport(), role);
            lease.release_unused();
            match role {
                ViewfinderFrameRole::Bracket => self.viewfinder.counters_mut().bracket_frames_skipped += 1,
                ViewfinderFrameRole::FlashStill => self.viewfinder.counters_mut().flash_frames_skipped += 1,
                ViewfinderFrameRole::Shown => {}
            }
            return;
        }
        let lost_before = lease.camera_loss_before().lost_frames();
        self.video_path.note_stream_active();
        self.dual_cam.note_rear_stream(RearStreamActivity::Active {
            first_rear_ts_ns: lease.passport().sensor_timestamp.as_nanos(),
        });
        if let Some(encoder) = self.video_path.encoder_mut() {
            encoder.note_camera_lost(lost_before, &mut self.viewfinder);
            encoder.note_camera_frame_arrived();
        }
        let passport = lease.passport();
        let framed = self.settings.crop.framed_for(&passport.stream.camera);
        let valid_area = passport.stream.valid_area;
        let screen_crop_rect = framed.crop.resolve(valid_area).unwrap_or(valid_area);
        // Журнал: применённое кадрирование (зум) — запись только при изменении.
        self.viewfinder
            .journal_mut()
            .note_zoom_applied(zoom_ratio_of(valid_area, screen_crop_rect));
        // Граница RAW-сцены: первый кадр с номером не меньше `S` начинает память приёма заново ДО плана зума и подачи
        // стабилизатору; хозяин отсчётов гироскопа сообщается стабилизатору перед каждой подачей. Стоит ДО
        // ветки отладочного пути 06a: граница срабатывает и на нём.
        self.scene_on_frame_received(lease.passport());
        let Some(chain_spec) = self.video_path.active_chain_spec() else {
            // Отладочный путь 06a: без варпа и стабилизации.
            self.video_path.set_current_frame_warp(None);
            self.record_and_submit_step(pipelines, slot, lease, now);
            return;
        };
        let stabilized = self.video_path.is_stabilizer_active();
        // Окно файла: полный угол обзора — прямоугольник кадрирования приложения как есть; «точка в точку»
        // (`4K` на `50/60 к/с`) — окно ровно в пиксели файла, масштаб варпа `1:1`. Формула окна — у владельца
        // (`FramingPolicy`), здесь она лишь применена к прямоугольнику зума. Со стабилизацией окно ведёт стабилизатор.
        let file_window = if stabilized {
            screen_crop_rect
        } else {
            chain_spec.field_request.framing.window_in(
                screen_crop_rect,
                valid_area,
                PixelSize::new(chain_spec.target_extent.width, chain_spec.target_extent.height),
            )
        };
        // План по зуму выбирается ОДИН раз, при приёме кадра, и едет с кадром до выдачи (через `look-ahead`): граница
        // окна стабилизатора и сетка шумодава берут один и тот же план.
        let frame_plan = self.frame_plans.select_at_ingest(
            chain_spec,
            u64::try_from(passport.sensor_timestamp.as_nanos()).unwrap_or(0),
            zoom_view_of(&framed.crop, valid_area, file_window),
            valid_area,
            passport.stream.sensor_orientation,
        );
        let plan_source_crop = match frame_plan {
            Ok(selected) => Some(selected.plan.source_crop),
            Err(error) => {
                tracing::warn!(target: "render_loop::video_zoom_plan", %error, "план кадра не построен: окно ограничено всей областью");
                None
            }
        };
        if stabilized {
            let meta = StabilizerFrameMeta::from_passport(
                passport,
                self.facing_of_camera(&passport.stream.camera),
                screen_crop_rect,
                chain_spec.target_extent,
                plan_source_crop,
            );
            match self
                .video_path
                .ingest_for_stabilization(lease, &meta, &mut self.viewfinder)
            {
                // Кадр в look-ahead: выход появится, когда наберётся окно (он не потерян).
                StabilizeIngest::Buffering => {}
                StabilizeIngest::Ready {
                    lease,
                    warp_grid,
                    horizon,
                } => {
                    self.video_path.set_current_frame_stabilized(warp_grid, horizon);
                    self.record_and_submit_step(pipelines, slot, lease, now);
                }
            }
        } else {
            let zoom_warp = build_digital_zoom_warp(valid_area, file_window, chain_spec.target_extent);
            self.video_path.set_current_frame_warp(zoom_warp);
            self.record_and_submit_step(pipelines, slot, lease, now);
        }
    }

    /// Запись и сабмит шага для кадра, вышедшего из look-ahead (обёртка с измерением — `record_and_submit_step`
    /// в `video_step_meter`). Возвращает факты шага для журнала, если шаг дошёл до исхода сабмита; `None` — кадр
    /// не подготовлен или запись шага не началась (кадр возвращён нетронутым, шага как такового не было).
    /// `stopwatch` — секундомер стадий процессора (слой «Скорость и кодер», границы — `step_cpu_stages`); стадию
    /// `Finish` закрывает вызывающий.
    pub(super) fn record_and_submit_step_stages(
        &mut self,
        pipelines: &mut CameraPipelines,
        slot: StepSlot,
        lease: RawFrameLease,
        now: MonotonicNanos,
        stopwatch: &mut StepStopwatch,
    ) -> Option<StepJournalFacts> {
        // Темп «как на телефоне»: сначала слоты, чей срок наступил к этому кадру; свой слот — в любом случае.
        #[cfg(not(target_os = "android"))]
        self.collect_scheduled_steps(pipelines, lease.passport().sensor_timestamp.as_nanos());
        self.collect_step_slot_if_due(pipelines, slot);
        stopwatch.lap(StepStage::Collect);
        let facing = self.facing_of_camera(&lease.passport().stream.camera);
        let serial = self.tracker.next_serial();
        let (color_space, display_logical) = self.step_display;
        // Граница RAW-сцены: память выдачи (шумодав, AE, расписание замеров) сбрасывается ДО решений этого кадра.
        self.scene_before_frame_processing(pipelines, lease.passport());
        let prepared = self.prepare_isp_new(lease, serial, color_space, display_logical, now);
        let Prepared {
            content,
            new_lease,
            camera_wait,
            transition,
            ..
        } = prepared;
        let (Content::IspNew { identity, geometry, .. }, Some(lease), Some(camera_wait), Some(transition)) =
            (&content, new_lease, camera_wait, transition)
        else {
            // Кадр не подготовлен (параметры, геометрия, импорт): лизинг уже возвращён, пропуск учтён в `prepare`.
            self.video_path.set_current_frame_warp(None);
            return None;
        };
        let identity = *identity;
        let frame_orientation = geometry.sensor_orientation;
        let arrived_at = lease.arrived_at();
        stopwatch.lap(StepStage::Prepare);
        let command_buffer = match self.video_path.armed_mut().map(|armed| armed.steps.begin(slot)) {
            Some(Ok(command_buffer)) => command_buffer,
            Some(Err(error)) => {
                tracing::warn!(target: LOG_TARGET, %error, "запись шага видео не начата: кадр возвращён нетронутым");
                self.note_video_frame_not_live(lease.passport());
                lease.release_unused();
                return None;
            }
            None => {
                lease.release_unused();
                return None;
            }
        };
        // Метки GPU стадий шага: от начала записи до конца копии в кодер (см. `pipelines::step_gpu_timer`).
        pipelines.begin_step_gpu_timing(command_buffer, slot.resource_slot);
        self.sync_and_prepare_denoise(pipelines, &content, Some(&lease));
        if let Some(held) = transition.plan.begins_hold
            && let Err(error) = pipelines.hold_live_image(held)
        {
            tracing::warn!(target: LOG_TARGET, %error, "удержание без картинки: кадры будут чёрными");
            self.viewfinder.continuity_mut().counters_mut().holds_without_image += 1;
        }
        let gyro_ring = pipelines.denoise_gyro_ring();
        self.video_path.sync_stabilizer_gyro_ring(gyro_ring);
        stopwatch.lap(StepStage::Record);
        // Копии, которым нужна картинка ДО перезаписи выхода цепочки этим шагом: дубль прошлого кадра фронтальной
        // камеры и заполнитель вместо кадра, который экран прячет (в файле нет кадров, которых не видит экран).
        let step_feed = FeedFrame {
            sensor_ts_ns: identity.sensor_timestamp_nanos,
            facing,
            stream: self.stream_generation.0,
        };
        let visibility = match transition.plan.screen {
            Screen::Live => StepVisibility::Shown,
            Screen::Held | Screen::Black => StepVisibility::HiddenByScreen,
        };
        let pre_isp = self.record_encoder_before_isp(
            pipelines,
            command_buffer,
            slot,
            PreIspFrame {
                feed: step_feed,
                sequence: identity.sequence,
                visibility,
            },
            now,
        );
        let PreIspEncoder { mut pending, live_plan } = pre_isp;
        // Маршрут кадра файла решается ДО ISP: от него зависит, куда пишет хвост цепочки (в картинку кодера или в выход).
        let encoder_write = self.choose_step_encoder_write(
            pipelines,
            slot,
            frame_orientation,
            identity.sensor_timestamp_nanos,
            live_plan.as_ref(),
        );
        stopwatch.lap(StepStage::Encoder);
        let isp_result = self.record_step_isp(
            pipelines,
            StepIspTarget {
                slot,
                command_buffer,
                serial,
                encoder_write: encoder_write.isp_write(),
            },
            &content,
            &transition,
        );
        self.video_path.set_current_frame_warp(None);
        let processed = isp_result.is_ok();
        if let Err(error) = &isp_result {
            // Счётчик считает каждый шаг, а журнал — по смене причины (см. `RepeatedFailureGate`).
            let report = self
                .viewfinder
                .note_isp_record_failure(error.to_string(), Instant::now());
            if let FailureReport::Log { suppressed_since_last } = report {
                tracing::warn!(
                    target: LOG_TARGET,
                    %error,
                    suppressed_since_last,
                    "шаг видео: ISP не записан, кадр возвращён камере"
                );
            }
            self.note_video_frame_not_live(lease.passport());
        } else {
            self.viewfinder.note_isp_recorded();
        }
        let (secondary, front) =
            self.record_step_secondary(serial, command_buffer, slot, identity.sensor_timestamp_nanos);
        stopwatch.lap(StepStage::Record);
        let step_frame = StepFrame {
            identity,
            feed: step_feed,
            front,
            arrived_at,
        };
        if processed {
            self.video_path.note_live_identity(identity);
            // Картинка «для показа» теперь содержит этот кадр (по порядку отправок: экран спросит об этом на тике).
            pipelines.stamp_video_display_frame(PictureFrame {
                sequence: identity.sequence,
                sensor_timestamp_ns: identity.sensor_timestamp_nanos,
            });
        }
        let encoder_outcome = self.finish_step_encoder_write(
            pipelines,
            StepEncoderFinish {
                command_buffer,
                slot,
                write: encoder_write,
                isp: if processed {
                    IspRecording::Recorded
                } else {
                    IspRecording::Failed
                },
                frame: &step_frame,
                live_plan,
                now,
            },
        );
        if !encoder_outcome.recorded.is_empty() && encoder_outcome.route != StepRoute::Direct {
            pipelines.mark_step_gpu_stage(command_buffer, slot.resource_slot, StepGpuStage::EncoderCopy);
        }
        let step_route = encoder_outcome.route;
        pending.extend(encoder_outcome.recorded);
        stopwatch.lap(StepStage::Encoder);
        pipelines.end_step_gpu_timing();
        let composed = match (transition.plan.screen, processed) {
            (Screen::Live, true) => Composed::Live,
            (Screen::Held, _) => Composed::Held,
            (Screen::Live, false) | (Screen::Black, _) => Composed::Black,
        };
        let key = ReferenceKey {
            sequence: identity.sequence,
            sensor_ns: identity.sensor_timestamp_nanos,
        };
        self.record_reference_copy(pipelines, slot.resource_slot, command_buffer, key, composed);
        let report = self.commit_transition(pipelines, now, &transition, composed, processed);
        if processed {
            // Выходная картинка цепочки теперь — этот кадр; из неё в файл можно писать, только если его показал экран.
            self.video_path.note_output_visibility(composed == Composed::Live);
        }

        let wants_export = (self.ledger.needs_release_fence(FrameChange::Consume)
            || self.dual_cam.needs_release_fence(&secondary))
            && self.recovery.can_export();
        #[cfg(not(target_os = "android"))]
        if let Some(encoder) = self.video_path.encoder_mut() {
            encoder.record_frame_sum_copies(command_buffer, &pending);
        }
        let mut submission = QueueSubmission::new().wait_for_imported_fence(&camera_wait, SYNC_STAGE);
        if let Some(secondary_wait) = secondary.wait_semaphore() {
            submission = submission.wait_for_imported_fence(secondary_wait, SYNC_STAGE);
        }
        for frame in &pending {
            submission = submission
                .wait_binary_handle(frame.acquired.acquire_semaphore, frame.acquire_wait_stage)
                .signal_binary_handle(frame.acquired.render_finished_semaphore, SYNC_STAGE);
        }
        if wants_export {
            submission = submission.signal_for_export(&self.export, SYNC_STAGE);
        }
        // Переход и сборка сабмита — неразмеченная склейка: круг `Submit` начинается прямо перед `vkQueueSubmit`.
        stopwatch.skip_unmarked();
        let armed = self.video_path.armed_mut()?;
        let submitted = armed.steps.submit(slot, submission, &self.gpu_done);
        stopwatch.lap(StepStage::Submit);
        match submitted {
            Ok(mut work) => {
                self.video_path.note_step_submitted();
                // Маршрут считается по принятому сабмиту: отвергнутый шаг в статистику «прямой/через цепочку» не попадает.
                self.viewfinder.path_timing().note_encoder_route(step_route);
                let exported = work
                    .take_release_signal()
                    .map(gpu_vulkan::sync::PendingReleaseSignal::export);
                self.tracker.note_submitted(slot.resource_slot, serial);
                self.note_slot_frame_index(slot.resource_slot, None);
                self.waits_in_flight.push((serial, camera_wait));
                self.note_submitted_viewfinder(
                    slot.resource_slot,
                    &content,
                    Recorded::IspNew {
                        processed,
                        shown: processed,
                    },
                );
                self.finish_denoise_submitted_in_step(pipelines, slot, identity);
                self.note_transition_presented(now, &transition, report, false);
                self.ledger.commit_submitted(FrameChange::Consume, Some(lease), serial);
                self.dual_cam.on_submit_succeeded(secondary, serial);
                if let Some(export_result) = exported {
                    self.finish_release_export(export_result, serial);
                }
                if processed {
                    self.isp_image_shown = true;
                }
                if let Some(armed) = self.video_path.armed_mut() {
                    // Копия показанного кадра (если была в этом шаге) выполнится; новый показанный кадр устарит прежний.
                    armed.shown_frame.commit();
                    if processed && composed == Composed::Live {
                        armed.shown_frame.forget_shown_frame();
                    }
                }
                // Новый выход цепочки — экрану есть что показать (тик не пропускается как «без изменений»).
                self.unchanged.note_scene_changed();
                let _presented = self.present_step_encoder_frames(slot, pending, now);
                Some(StepJournalFacts::submitted(identity, slot, step_route, processed))
            }
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "сабмит шага видео не принят: кадр возвращён нетронутым");
                self.viewfinder.video_probe_mut().note_step_submit_failure();
                lease.release_unused();
                drop(camera_wait);
                self.reference.discard_unsubmitted(slot.resource_slot);
                if let Err(error) = pipelines.note_frame_not_submitted(slot.resource_slot) {
                    tracing::warn!(target: LOG_TARGET, %error, "рендер UI не принял отказ шага");
                }
                self.note_denoise_not_submitted(pipelines);
                self.note_slot_frame(slot.resource_slot, None);
                self.isp_image_shown = false;
                if let Some(encoder) = self.video_path.encoder_mut() {
                    encoder.on_step_not_submitted(pending, &mut self.viewfinder);
                }
                self.dual_cam.on_submit_not_submitted(slot.resource_slot, secondary);
                if let Some(armed) = self.video_path.armed_mut() {
                    armed.shown_frame.rollback();
                }
                Some(StepJournalFacts::submit_failed(identity, slot, step_route))
            }
        }
    }

    /// Проход ISP/видеоцепочки шага в его слот ресурсов.
    fn record_step_isp(
        &mut self,
        pipelines: &mut CameraPipelines,
        target: StepIspTarget,
        content: &Content,
        transition: &super::transition::TransitionFrame,
    ) -> Result<(), isp_vulkan::viewfinder::ViewfinderError> {
        let StepIspTarget {
            slot,
            command_buffer,
            serial,
            encoder_write,
        } = target;
        let Content::IspNew {
            source,
            geometry,
            preview_plan,
            identity,
            statistics,
            ..
        } = content
        else {
            return Ok(());
        };
        let tail_summary = self.plan_step_tail_summary(pipelines);
        let Some(params) = self.params.current() else {
            return Err(isp_vulkan::viewfinder::ViewfinderError::InvalidConfig {
                what: "кадр шага видео без параметров ISP".to_owned(),
            });
        };
        let (color_space, _) = self.step_display;
        let result = pipelines.record_video_step(
            &IspTarget {
                command_buffer,
                display_color_space: color_space,
                ring_slot: slot.resource_slot,
                encoder_write,
                tail_summary,
                front_levels: self.plan_step_front_levels(),
                denoise_journal: self.plan_step_denoise_journal(),
            },
            &NewIspFrame {
                submission: gpu_vulkan::backdrop::SubmissionSerial(serial.0),
                source,
                params,
                geometry: *geometry,
                stages: effective_stages(self.settings.stages, statistics.gpu),
                mosaic_path: self.settings.mosaic_path,
                denoise_mode: self.settings.effective_denoise_mode(),
                preview_plan: *preview_plan,
                stream: self.stream_generation,
                frame_number: identity.sequence,
                show: transition.show(),
                mirror: transition
                    .picture
                    .map_or(Default::default(), |picture| mirror_of(picture.mirror)),
                warp_grid: self.video_path.current_frame_warp(),
                horizon: self.video_path.current_frame_horizon(),
            },
        );
        self.viewfinder.note_pipeline_variants(pipelines.isp().variant_stats());
        self.report_front_levels_failure(pipelines);
        self.report_denoise_summaries_failure(pipelines);
        result
    }

    /// Итоги завершённых шагов (статистика AE/AWB, время GPU, возврат лизингов) без ожидания GPU.
    pub(super) fn collect_finished_steps(&mut self, pipelines: &mut CameraPipelines) {
        let finished = self
            .video_path
            .armed()
            .map(|armed| armed.steps.finished_awaiting_collect())
            .unwrap_or_default();
        for slot in finished {
            // Придержанный расписанием слот собирается только перед своим кадром (`collect_scheduled_steps`).
            #[cfg(not(target_os = "android"))]
            if self.answers.holds(slot.resource_slot, self.stream_generation) {
                continue;
            }
            self.collect_step_slot_if_due(pipelines, slot);
        }
    }

    /// Собирает итоги слота шага, если он отправлял работу (слот свободен — fence сигнален).
    pub(super) fn collect_step_slot_if_due(&mut self, pipelines: &mut CameraPipelines, slot: StepSlot) {
        if !self.take_step_collect_due(slot) {
            return;
        }
        let completed = self.tracker.note_slot_acquired(slot.resource_slot);
        self.retire_completed_work(completed);
        self.collect_slot(pipelines, slot.resource_slot, None);
        self.reference.collect(slot.resource_slot);
        self.note_slot_frame_index(slot.resource_slot, None);
        self.collect_step_encoder_lanes(slot);
    }

    /// То же для шага заполнителя: проходы не писались, но слот мог раньше нести кадр — без конвейера собирать
    /// нечего, кроме полос кодера и учёта завершения.
    pub(super) fn collect_step_slot_if_due_without_pipelines(&mut self, slot: StepSlot) {
        if !self.take_step_collect_due(slot) {
            return;
        }
        let completed = self.tracker.note_slot_acquired(slot.resource_slot);
        self.retire_completed_work(completed);
        self.reference.collect(slot.resource_slot);
        self.collect_step_encoder_lanes(slot);
    }

    /// После простоя GPU (снятие взвода): итоги всех слотов шагов.
    pub(super) fn collect_all_steps_after_idle(&mut self, pipelines: &mut CameraPipelines, armed: &mut ArmedPath) {
        for slot in armed.steps.finished_awaiting_collect() {
            if armed.steps.take_collect_due(slot) {
                self.collect_slot(pipelines, slot.resource_slot, None);
                self.note_slot_frame_index(slot.resource_slot, None);
            }
        }
        self.reference.collect_all();
    }

    fn take_step_collect_due(&mut self, slot: StepSlot) -> bool {
        self.video_path
            .armed_mut()
            .is_some_and(|armed| armed.steps.take_collect_due(slot))
    }

    fn collect_step_encoder_lanes(&mut self, slot: StepSlot) {
        if let Some(encoder) = self.video_path.encoder_mut() {
            for lane in slot.encoder_lanes() {
                encoder.collect_lane(lane);
            }
        }
    }

    /// Читает состояние очереди `EveryFrame` на входе в пробуждение: глубину (для измерителя) и кадры, вытесненные
    /// переполнением. Вытесненный кадр потерян не камерой, а очередью: каждый кадр идёт в учёт кодера по метке сенсора
    /// и причине (см. `EncoderSession::note_frame_evicted_from_queue`), потери камеры перед ним — отдельным счётом.
    /// Без кодера (взвод без записи) вытеснение считается вне записи.
    fn account_queue_state(&mut self) -> usize {
        let queue = self.frames.take_queue_state();
        self.viewfinder
            .path_timing()
            .note_queue_overflow_frames(u64::try_from(queue.overflowed.len()).unwrap_or(u64::MAX));
        // Журнал запоминает глубину очереди этого пробуждения для записей `video_step_cpu` (только наблюдение).
        self.viewfinder
            .journal_mut()
            .note_queue_depth_at_wake(queue.queued_frames);
        for evicted in queue.overflowed {
            match self.video_path.encoder_mut() {
                Some(encoder) => encoder.note_frame_evicted_from_queue(evicted, &mut self.viewfinder),
                // Без кодера: счёт «вне записи» и названная в журнале потеря (см. `scene_overflow`).
                None => self.note_overflow_without_encoder(&evicted),
            }
        }
        queue.queued_frames
    }
}
