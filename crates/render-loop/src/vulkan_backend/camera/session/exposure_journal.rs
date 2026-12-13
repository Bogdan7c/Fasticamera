//! Связь сессии камеры с журналом слоёв `exposure` и `white` (flight-recorder 05): покадровые записи `ae_frame` и
//! `white_frame`. Сессия — единственное место, где рядом лежат решение расписания статистики, план AE, план белой и
//! цветность, ушедшая в параметры ISP; она лишь несёт факты владельцев в журнал и ничего не решает (E10). Перевод фактов
//! в записи — `journal/exposure.rs`.

use isp_model::color::chromaticity::Chromaticity;

use super::CameraSession;
use crate::viewfinder::AwbFrameIdentity;
use crate::vulkan_backend::camera::statistics_schedule::StatisticsDecision;

impl CameraSession {
    /// Записи `ae_frame` и `white_frame` нового кадра камеры `frame`: что AE и белая решили на кадре обработки.
    ///
    /// Вызывается ОДИН раз на новый кадр, сразу после решения расписания статистики и ДО ранних выходов подготовки
    /// (кадр без параметров ISP тоже прошёл `plan_frame` и тикнул период, поэтому запись есть у каждого такого кадра и
    /// их число сходится с `StatisticsDiagnostics`). `white` — цветность из плана белой, она же уходит в параметры ISP.
    ///
    /// Факты читаются у владельцев внутри замыканий журнала: слой выключен — работы нет (E13).
    pub(super) fn journal_automation_frame(
        &self,
        frame: AwbFrameIdentity,
        statistics: StatisticsDecision,
        white: Chromaticity,
    ) {
        let journal = self.viewfinder.journal();
        if let Some(exposure) = self.exposure.as_ref() {
            journal.note_ae_frame(frame, statistics, || exposure.frame_facts());
        }
        journal.note_white_frame(frame, white, || self.white.frame_facts());
    }
}
