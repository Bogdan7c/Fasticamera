//! Синхронные пары `Dual-Cam` во взведённом видеопути (пакет P3) у [`DualCamCoordinator`].
//!
//! Пока путь взведён с `Dual-Cam`, кадры фронталки идут через свою очередь без потерь (`EveryFrame`), каждый —
//! своим шагом `SecondaryIspChain` с копией выхода в кольцо ([`super::front_ring`]); выход задней берёт кадр
//! фронталки по правилам [`FrontPairing`]. Тик показа фронталку не опрашивает: экран показывает ячейку
//! последней пары.

use std::time::Instant;

use gpu_vulkan::hardware_buffer_cache::SubmissionSerial;
use gpu_vulkan::swapchain::DisplayColorSpace;
use isp_model::color::chromaticity::Chromaticity;
use isp_model::output::OutputProfile;
use raw_frame_stream::{ViewfinderPacing, ViewfinderPoll};
use video_contract::VideoFps;

use super::pairing::{FrontPairing, FrontSlot, LeadDestination, LeadFrame, PairingCounters, RearPairing};
use super::{DualCamCoordinator, LOG_TARGET, PendingSecondaryFrame, PreparedSecondary};
use crate::viewfinder::DualCamPairingDiagnostics;

/// Запас ячеек кольца сверх глубины look-ahead: ячейка показываемой пары, кадр в полёте и один кадр разброса
/// прихода фронталки относительно задней.
const RING_MARGIN_SLOTS: usize = 3;

/// Состояние синхронных пар одного взвода.
pub(super) struct PairedFronts {
    pairing: FrontPairing,
    ring_slots: usize,
    /// Политика очереди фронталки до взвода (возвращается при снятии).
    restore_pacing: ViewfinderPacing,
    /// Кадры фронталки, не дошедшие до кольца (переполнение очереди — рендер стоял — или кольцо занято очередью
    /// ведения): в пару не попали, считаются пропуском.
    queue_overflow: u64,
}

/// Что дал опрос очереди фронталки для её шага.
pub(in crate::vulkan_backend::camera) enum FrontStepPoll {
    /// Новый кадр подготовлен к своему шагу.
    Frame(Box<PendingSecondaryFrame>),
    /// Кадр пришёл, но не подготовлен (отказ учтён в `secondary_frame_failures`, лизинг возвращён): опросить дальше.
    Failed,
    /// Очередь пуста (или пары выключены).
    Empty,
    /// Поток фронталки ушёл: ячейки кольца забыты.
    StreamEnded,
}

/// Какой кадр фронталки ложится в кадр кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum EncoderFront {
    /// Самый свежий выход цепочки (невзведённый путь и заполнитель переворота).
    Latest,
    /// Ячейка кольца (кадр в паре или ведущий кадр фронталки).
    Retained(FrontSlot),
}

impl DualCamCoordinator {
    /// Взвод видеопути с `Dual-Cam`: очередь фронталки без потерь и кольцо под look-ahead `look_ahead_frames`.
    /// Повторный вызов (перевзвод) начинает пары заново, накопленные счётчики сохраняются.
    pub(in crate::vulkan_backend::camera) fn activate_paired_fronts(
        &mut self,
        fps: VideoFps,
        look_ahead_frames: usize,
    ) {
        let restore_pacing = match self.paired.take() {
            Some(previous) => self.retire_paired(previous),
            None => self
                .frames
                .as_ref()
                .map_or(ViewfinderPacing::default(), |frames| frames.pacing()),
        };
        if let Some(frames) = self.frames.as_ref() {
            let _switch = frames.set_pacing(ViewfinderPacing::EveryFrame);
        }
        let ring_slots = look_ahead_frames + RING_MARGIN_SLOTS;
        self.paired = Some(PairedFronts {
            pairing: FrontPairing::new(fps, ring_slots),
            ring_slots,
            restore_pacing,
            queue_overflow: 0,
        });
    }

    /// Снятие взвода: очередь фронталки возвращается к прежней политике, ячейки кольца забываются.
    pub(in crate::vulkan_backend::camera) fn deactivate_paired_fronts(&mut self) {
        if let Some(previous) = self.paired.take() {
            let restore = self.retire_paired(previous);
            if let Some(frames) = self.frames.as_ref() {
                let _switch = frames.set_pacing(restore);
            }
        }
    }

    /// Идут ли синхронные пары: путь взведён с `Dual-Cam`, режим включён и поток фронталки подключён.
    pub(in crate::vulkan_backend::camera) fn paired_fronts_active(&self) -> bool {
        self.paired.is_some() && self.config.enabled && self.frames.is_some()
    }

    /// Ведёт ли сейчас фронталка (простой задней): заполнитель переворота в это время не пишет.
    pub(in crate::vulkan_backend::camera) fn front_leads(&self) -> bool {
        self.paired_fronts_active() && self.paired.as_ref().is_some_and(|paired| paired.pairing.front_leads())
    }

    /// Следующий кадр очереди фронталки для её собственного шага.
    pub(in crate::vulkan_backend::camera) fn poll_front_step(
        &mut self,
        serial: SubmissionSerial,
        display_color_space: DisplayColorSpace,
        output_profile: OutputProfile,
        fallback_white: Chromaticity,
        gpu_idle: bool,
    ) -> FrontStepPoll {
        if !self.paired_fronts_active() {
            return FrontStepPoll::Empty;
        }
        let Some(frames) = self.frames.as_ref() else {
            return FrontStepPoll::Empty;
        };
        let overflowed = frames.take_overflow_count();
        let update = frames.poll_for_vsync(Instant::now());
        if let Some(paired) = self.paired.as_mut() {
            paired.queue_overflow += overflowed;
        }
        match update {
            ViewfinderPoll::NewFrame(lease) => {
                match self.prepare_new_lease(
                    lease,
                    serial,
                    display_color_space,
                    output_profile,
                    fallback_white,
                    gpu_idle,
                ) {
                    PreparedSecondary::NewFrame(pending) => FrontStepPoll::Frame(pending),
                    _ => FrontStepPoll::Failed,
                }
            }
            ViewfinderPoll::NoNewFrame => FrontStepPoll::Empty,
            ViewfinderPoll::StreamInactive => {
                self.reset_stream_state();
                if let Some(chain) = self.isp_chain.as_mut() {
                    chain.invalidate_stream();
                    chain.forget_retained();
                }
                if let Some(paired) = self.paired.as_mut() {
                    paired.pairing.note_front_stream_ended();
                }
                FrontStepPoll::StreamEnded
            }
        }
    }

    /// Записывает шаг фронталки: `SecondaryIspChain` и копию выхода в ячейку кольца, затем отмечает кадр в правилах
    /// пар и забирает кадры очереди ведения (не больше `max_lead_frames`), которые этот же шаг пишет в файл.
    /// `None` — шаг не записан (отказ учтён): кадр вернётся камере вызывающим через
    /// [`Self::on_submit_not_submitted`]. Сабмит записанного шага не принят — [`Self::front_step_not_submitted`].
    pub(in crate::vulkan_backend::camera) fn record_front_step(
        &mut self,
        command_buffer: ash::vk::CommandBuffer,
        resource_slot: usize,
        pending: &PendingSecondaryFrame,
        max_lead_frames: usize,
        lead_destination: LeadDestination,
    ) -> Option<RecordedFront> {
        let (ring_slots, free_slot) = {
            let paired = self.paired.as_ref()?;
            (paired.ring_slots, paired.pairing.slot_for_next_front())
        };
        let Some(slot) = free_slot else {
            // Все ячейки ждут записи ведущими: кадр не во что сохранить — пропуск (учтён).
            if let Some(paired) = self.paired.as_mut() {
                paired.queue_overflow += 1;
            }
            return None;
        };
        let context = self.context.clone();
        let chain = self.isp_chain.as_mut()?;
        if let Err(error) = chain.ensure_retained_ring(&context, ring_slots) {
            tracing::warn!(target: LOG_TARGET, %error, "кольцо кадров фронталки недоступно");
            self.diagnostics.secondary_frame_failures += 1;
            return None;
        }
        if !self.record_secondary_isp(command_buffer, resource_slot, pending) {
            return None;
        }
        let chain = self.isp_chain.as_mut()?;
        if let Err(error) = chain.retain_output(command_buffer, slot) {
            tracing::warn!(target: LOG_TARGET, %error, "кадр фронталки не сохранён в кольце");
            self.diagnostics.secondary_frame_failures += 1;
            return None;
        }
        let paired = self.paired.as_mut()?;
        paired.pairing.note_front_output(slot, pending.sensor_ts_ns());
        let lead = paired.pairing.take_lead_frames(max_lead_frames, lead_destination);
        Some(RecordedFront { slot, lead })
    }

    /// Сабмит записанного шага фронталки не принят: GPU не скопировал кадр в ячейку — кадр забывается (пропуск),
    /// раскладка ячейки возвращается к прежней.
    pub(in crate::vulkan_backend::camera) fn front_step_not_submitted(&mut self, slot: FrontSlot) {
        if let Some(paired) = self.paired.as_mut() {
            paired.pairing.forget_unsubmitted_front(slot);
        }
        if let Some(chain) = self.isp_chain.as_mut() {
            chain.rollback_retained(slot);
        }
    }

    /// Итог записи ведущих кадров шага: поставленные в кодер (`written_ts` — их метки сенсора) считаются записанными
    /// ведущими, остальные — отдельно (`lead_frames_unwritten`). Счёт идёт по факту записи, не по выдаче шагу.
    pub(in crate::vulkan_backend::camera) fn note_lead_outcomes(&mut self, lead: &[LeadFrame], written_ts: &[i64]) {
        let Some(paired) = self.paired.as_mut() else {
            return;
        };
        for frame in lead {
            if written_ts.contains(&frame.front_ts_ns) {
                paired.pairing.note_lead_written(*frame);
            } else {
                paired.pairing.note_lead_unwritten(*frame);
            }
        }
    }

    /// Пара для выхода задней с меткой `rear_ts_ns` (`None` — пары выключены: одна камера или старый путь).
    pub(in crate::vulkan_backend::camera) fn pair_rear_output(&mut self, rear_ts_ns: i64) -> Option<RearPairing> {
        if !self.paired_fronts_active() {
            return None;
        }
        self.paired
            .as_mut()
            .map(|paired| paired.pairing.pair_for_rear(rear_ts_ns))
    }

    /// Выход задней с меткой `rear_ts_ns` в файл не пойдёт, потому что метку заняли кадры фронталки (`Superseded`).
    /// Без пар — всегда `false`. Не меняет состояние пар (в отличие от [`Self::pair_rear_output`]).
    pub(in crate::vulkan_backend::camera) fn rear_output_is_superseded(&self, rear_ts_ns: i64) -> bool {
        self.paired_fronts_active()
            && self
                .paired
                .as_ref()
                .is_some_and(|paired| paired.pairing.is_rear_superseded(rear_ts_ns))
    }

    /// Поток задней ушёл / вернулся во взведённом пути.
    pub(in crate::vulkan_backend::camera) fn note_rear_stream(&mut self, activity: RearStreamActivity) {
        if let Some(paired) = self.paired.as_mut() {
            match activity {
                RearStreamActivity::Inactive => paired.pairing.note_rear_stream_inactive(),
                RearStreamActivity::Active { first_rear_ts_ns } => {
                    paired.pairing.note_rear_stream_active(first_rear_ts_ns)
                }
            }
        }
    }

    /// Ячейка, которую сейчас показывает карточка (последняя пара или ведущий кадр).
    pub(super) fn shown_front_slot(&self) -> Option<FrontSlot> {
        if !self.paired_fronts_active() {
            return None;
        }
        self.paired.as_ref()?.pairing.shown_slot()
    }

    /// Счётчики пар текущего взвода (с переполнением очереди как пропуском).
    pub(super) fn live_pairing_diagnostics(&self) -> DualCamPairingDiagnostics {
        self.paired
            .as_ref()
            .map_or_else(DualCamPairingDiagnostics::default, |paired| {
                pairing_diagnostics(paired.pairing.counters(), paired.queue_overflow)
            })
    }

    /// Переносит счётчики уходящего взвода в накопительную диагностику и забывает ячейки. Возвращает политику
    /// очереди фронталки до взвода.
    fn retire_paired(&mut self, previous: PairedFronts) -> ViewfinderPacing {
        let finished = pairing_diagnostics(previous.pairing.counters(), previous.queue_overflow);
        self.diagnostics.pairing.absorb(&finished);
        if let Some(chain) = self.isp_chain.as_mut() {
            chain.forget_retained();
        }
        previous.restore_pacing
    }
}

/// Записанный шаг фронталки.
pub(in crate::vulkan_backend::camera) struct RecordedFront {
    /// Ячейка кольца с кадром этого шага.
    pub slot: FrontSlot,
    /// Кадры очереди ведения, которые этот шаг пишет в файл (простой задней).
    pub lead: Vec<LeadFrame>,
}

/// Поток задней камеры во взведённом пути.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum RearStreamActivity {
    /// Поток ушёл (холодная смена объектива).
    Inactive,
    /// Кадры снова идут; `first_rear_ts_ns` — метка сенсора только что пришедшего кадра задней (на ней обрывается
    /// ведение фронталки, если задняя стояла).
    Active { first_rear_ts_ns: i64 },
}

fn pairing_diagnostics(counters: PairingCounters, queue_overflow: u64) -> DualCamPairingDiagnostics {
    DualCamPairingDiagnostics {
        pairs: counters.pairs,
        late_pairs: counters.late_pairs,
        front_reused: counters.front_reused,
        front_stalled_frames: counters.front_stalled_frames,
        front_skipped: counters.front_skipped + queue_overflow,
        front_master_frames: counters.front_master_frames,
        lead_frames_unwritten: counters.lead_frames_unwritten,
        rear_without_front: counters.rear_without_front,
        rear_superseded: counters.rear_superseded,
    }
}

impl PendingSecondaryFrame {
    /// Метка сенсора кадра фронталки (`CLOCK_BOOTTIME`, нс).
    pub(in crate::vulkan_backend::camera) fn sensor_ts_ns(&self) -> i64 {
        self.lease.passport().sensor_timestamp.as_nanos()
    }
}

impl DualCamCoordinator {
    /// Взведённый путь без `Dual-Cam`: очередь фронталки (`EveryFrame`) вычерпывается и возвращается камере —
    /// кадры второй камеры без режима не видео, это не потеря.
    pub(in crate::vulkan_backend::camera) fn release_fronts_while_disabled(&mut self) {
        if self.paired.is_none() || self.config.enabled {
            return;
        }
        let Some(frames) = self.frames.as_ref() else {
            return;
        };
        let _overflow_while_disabled = frames.take_overflow_count();
        loop {
            match frames.poll_for_vsync(Instant::now()) {
                ViewfinderPoll::NewFrame(lease) => lease.release_unused(),
                ViewfinderPoll::NoNewFrame => break,
                ViewfinderPoll::StreamInactive => {
                    self.reset_stream_state();
                    break;
                }
            }
        }
    }
}

impl DualCamCoordinator {
    /// Шаг фронталки не дошёл до очереди: кадр возвращён камере, отказ учтён.
    pub(in crate::vulkan_backend::camera) fn note_front_step_failure(&mut self) {
        self.diagnostics.secondary_frame_failures += 1;
    }

    /// Кадр фронталки для заполнителя переворота: при парах — показываемая ячейка, иначе свежий выход цепочки.
    pub(in crate::vulkan_backend::camera) fn held_encoder_front(&self) -> EncoderFront {
        self.shown_front_slot()
            .map_or(EncoderFront::Latest, EncoderFront::Retained)
    }
}

/// Какой кадр фронталки ложится в кадр кодера для выхода задней с решением пар `pairing`
/// (`None` — пары выключены). `None` в ответе — выход в файл не идёт (метка занята фронталкой).
pub(in crate::vulkan_backend::camera) fn encoder_front_for_rear(pairing: Option<RearPairing>) -> Option<EncoderFront> {
    match pairing {
        None | Some(RearPairing::NoFrontYet) => Some(EncoderFront::Latest),
        Some(RearPairing::Paired { slot, .. } | RearPairing::Reused { slot, .. }) => Some(EncoderFront::Retained(slot)),
        Some(RearPairing::Superseded) => None,
    }
}

impl DualCamCoordinator {
    /// Снятие взвода на подтверждённом простое GPU: кольцо фронталки освобождается, следующий взвод выделит его
    /// под свою глубину look-ahead (перевзвод с другой стабилизацией).
    pub(in crate::vulkan_backend::camera) fn drop_front_ring_gpu_idle(&mut self) {
        if let Some(chain) = self.isp_chain.as_mut() {
            chain.drop_retained_gpu_idle();
        }
    }
}
