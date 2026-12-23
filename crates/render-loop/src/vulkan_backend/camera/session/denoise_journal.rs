//! Шумодав в журнале на стороне сессии камеры: итог отправленного шага и вердикт GPU-решателя слота.
//!
//! Сессия — единственное место, где рядом лежат журнал и конвейеры: она несёт факты шумодава из прохода в журнал и
//! ничего не решает (E10). Перевод фактов в записи — `journal/denoise.rs`.

use frame_journal::record::AlignmentFate;

use super::{CameraPipelines, CameraSession};
use crate::viewfinder::AwbFrameIdentity;
use crate::vulkan_backend::camera::pipelines::denoise_summaries::DenoiseJournalRequest;
use crate::vulkan_backend::camera::video_path::step_ring::StepSlot;

impl CameraSession {
    /// Шаг видео принят очередью: шумодав фиксирует учёт отправленного кадра и (если журнал включён) отдаёт его итог,
    /// который уходит в журнал с ключом этого шага.
    pub(super) fn finish_denoise_submitted_in_step(
        &mut self,
        pipelines: &mut CameraPipelines,
        slot: StepSlot,
        frame: AwbFrameIdentity,
    ) {
        let wish = self.viewfinder.journal().denoise_facts_wish();
        let submitted = pipelines.finish_denoise_submitted(slot.resource_slot, self.viewfinder.denoise_mut(), wish);
        if let Some(submitted) = submitted {
            self.viewfinder
                .journal()
                .note_denoise_submitted(frame, slot, &submitted);
        }
    }

    /// Слот собран после fence: итог GPU-решателя слота (вердикт и плитки) и сводки стадий шумодава уходят в журнал с
    /// ключом шага, который в нём работал. Ключи забираются всегда (даже если решатель не работал и сводок нет), иначе
    /// они дожили бы до чужого кадра. Вызывать ПОСЛЕ `pipelines.collect_slot` (его `collect_raw_slot` освобождает
    /// наборы дескрипторов близнецов, без чего сводки читать нельзя).
    ///
    /// Возвращает, что мост сделал с вердиктом слота (для `answer_fate`).
    pub(super) fn journal_denoise_align_of_slot(
        &mut self,
        pipelines: &mut CameraPipelines,
        slot: usize,
    ) -> AlignmentFate {
        let outcome = pipelines.take_denoise_align_outcome(slot);
        let fate = pipelines.take_denoise_align_fate(slot);
        self.viewfinder
            .journal_mut()
            .note_denoise_align_collected(slot, outcome, fate);
        let summaries = pipelines.collect_denoise_summaries(slot);
        self.viewfinder
            .journal_mut()
            .note_denoise_summaries_collected(slot, summaries);
        fate
    }

    /// Что шагу видео просить у шумодава для журнала: решение журнала (слой включён — сводки и плитки). Проверку сетки
    /// и сборку близнецов делает шумодав, который запишет кадр, причину отказа забирает
    /// [`Self::report_denoise_summaries_failure`].
    pub(super) fn plan_step_denoise_journal(&self) -> DenoiseJournalRequest {
        self.viewfinder.journal().denoise_journal_request()
    }

    /// Видеоцепочка взведена: слой включён — близнецы живого шумодава строятся и буферы копии плиток выделяются сейчас,
    /// а не на первом кадре записи.
    pub(super) fn arm_denoise_summaries_at_arm(&mut self, pipelines: &mut CameraPipelines) {
        pipelines.arm_denoise_journal(self.plan_step_denoise_journal());
        self.report_denoise_summaries_failure(pipelines);
    }

    /// После записи шага: если сводки шумодава пришлось выполнить без них, причина уходит событием (раз за взвод).
    pub(super) fn report_denoise_summaries_failure(&mut self, pipelines: &mut CameraPipelines) {
        if let Some(failure) = pipelines.take_denoise_summaries_failure() {
            self.viewfinder
                .journal_mut()
                .note_denoise_summaries_unavailable(failure);
        }
    }
}
