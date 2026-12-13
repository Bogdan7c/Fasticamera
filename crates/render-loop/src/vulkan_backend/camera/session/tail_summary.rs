//! Сводка шейдера видео-хвоста на стороне сессии камеры: когда её просить и когда забирать (flight-recorder 01a).
//!
//! Сессия — единственное место, где рядом лежат журнал (`viewfinder.journal`) и конвейеры (`pipelines`): она
//! склеивает решение журнала («слой включён, сетка такая») с владельцем двойников шейдеров (видеоцепочка) и несёт
//! сводку слота обратно в журнал. Ни той, ни другой стороне не нужно знать о существовании друг друга.
//!
//! Журнал только наблюдает (E10): ничего здесь не отказывает шагу. Недоступная сводка — событие и шаг без сводки.

use super::{CameraPipelines, CameraSession};
use crate::vulkan_backend::camera::journal::summary_failure::SummaryStage;
use crate::vulkan_backend::camera::pipelines::front_levels::FrontLevelsRequest;
use crate::vulkan_backend::camera::pipelines::video_chain::tail_summary::TailSummaryRequest;

impl CameraSession {
    /// Видеоцепочка взведена: слой уже включён — двойники строятся сейчас, а не на первом кадре записи (на Adreno
    /// сборка стоит сотни миллисекунд). Слой выключен — не строится ничего.
    pub(super) fn prepare_tail_summary_at_arm(&mut self, pipelines: &mut CameraPipelines) {
        self.viewfinder.journal_mut().note_summary_arm();
        // Запрос здесь не нужен: важен побочный итог (двойники построены или отказ записан событием).
        let _step_request = self.plan_step_tail_summary(pipelines);
        // Сводка уровней: передний проход строит близнецы сейчас, шумодав — вместе со своим созданием (первый кадр).
        pipelines.arm_front_levels(self.plan_step_front_levels());
        self.report_front_levels_failure(pipelines);
        // Сводки стадий шумодава (слой «Denoise & Motion»): так же, на взводе.
        self.arm_denoise_summaries_at_arm(pipelines);
    }

    /// Что шагу видео делать со сводкой хвоста. Решение журнала проверено видеоцепочкой: двойников нет и построить
    /// нельзя — шаг идёт без сводки, а отказ уходит событием (раз за взвод).
    pub(super) fn plan_step_tail_summary(&mut self, pipelines: &mut CameraPipelines) -> TailSummaryRequest {
        let wish = self.viewfinder.journal().tail_summary_wish();
        let decision = pipelines.prepare_tail_summary(wish);
        if let Some(failure) = decision.unavailable {
            self.viewfinder
                .journal_mut()
                .note_summary_unavailable(SummaryStage::VideoTail, failure);
        }
        decision.request
    }

    /// Слот собран после fence: сводки слота (хвост видеоцепочки и уровни, если были) уходят в журнал со своим кадром.
    pub(super) fn journal_tail_summary_of_slot(&mut self, pipelines: &mut CameraPipelines, slot: usize) {
        let collected = pipelines.collect_tail_summary(slot);
        self.viewfinder
            .journal_mut()
            .note_tail_summary_collected(slot, collected);
        let levels = pipelines.collect_front_levels(slot);
        self.viewfinder.journal_mut().note_front_levels_collected(slot, levels);
    }

    /// Что шагу видео делать со сводкой уровней: решение журнала. Проверку сетки и сборку близнецов делает проход,
    /// который запишет кадр (он один знает, шумодав это или передний проход), причину отказа забирает
    /// [`Self::report_front_levels_failure`].
    pub(super) fn plan_step_front_levels(&self) -> FrontLevelsRequest {
        self.viewfinder.journal().front_levels_wish()
    }

    /// После записи шага: если сводку уровней пришлось выполнить без неё, причина уходит событием (раз за взвод).
    pub(super) fn report_front_levels_failure(&mut self, pipelines: &mut CameraPipelines) {
        if let Some(failure) = pipelines.take_front_levels_failure() {
            self.viewfinder
                .journal_mut()
                .note_summary_unavailable(SummaryStage::FrontLevels, failure);
        }
    }
}
