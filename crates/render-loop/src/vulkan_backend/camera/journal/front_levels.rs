//! Сводка уровней в журнале (flight-recorder 01a, стадия `front_levels`, решение владельца FR22): решение «просить ли
//! сводку» и отдача записи `shader_summary`. Привязка к кадру, один раз за взвод событие недоступности и общая форма
//! записи — как у `video_tail`, см. [`super::summary`]; ключ кадра слота — третья независимая заявка учёта шагов
//! ([`super::steps`]).

use frame_journal::SummaryUnit;
use isp_vulkan::viewfinder::front_pass::summary::{FRONT_LEVELS_SUMMARY_FIELD_NAMES, FrontLevelsUnit};

use super::RenderJournal;
use super::summary::SummaryBody;
use super::summary_failure::{SummaryFailure, SummaryStage};
use crate::vulkan_backend::camera::pipelines::front_levels::{FrontLevelsCollected, FrontLevelsRequest};

impl RenderJournal {
    /// Чего журнал просит у сводки уровней на этом шаге: сетку выбранного размера, пока слой включён, иначе ничего.
    pub(in crate::vulkan_backend::camera) fn front_levels_wish(&self) -> FrontLevelsRequest {
        self.processing_zoom_grid()
            .map_or(FrontLevelsRequest::Off, FrontLevelsRequest::Collect)
    }

    /// Слот собран после fence: итог сводки уровней слота. Ключ кадра слота забирается ВСЕГДА, иначе он дожил бы до
    /// чужого кадра.
    pub(in crate::vulkan_backend::camera) fn note_front_levels_collected(
        &mut self,
        resource_slot: usize,
        collected: FrontLevelsCollected<'_>,
    ) {
        let key = self.steps.claim_for_front_levels(resource_slot);
        match collected {
            FrontLevelsCollected::NothingPending => {}
            FrontLevelsCollected::Failed(error) => {
                // Постоянный отказ чтения повторяется на каждом кадре: текст — только при первом сообщении взвода.
                self.note_summary_unavailable_with_detail(
                    SummaryStage::FrontLevels,
                    SummaryFailure::ReadFailed,
                    Some(&error),
                );
            }
            FrontLevelsCollected::Ready(ready) => match key {
                Some(key) => self.emit_summary(
                    key,
                    &SummaryBody {
                        stage: SummaryStage::FrontLevels,
                        variant: ready.info.variant.name(),
                        unit: match ready.info.unit {
                            FrontLevelsUnit::Cell => SummaryUnit::Cell,
                        },
                        field_names: FRONT_LEVELS_SUMMARY_FIELD_NAMES,
                        zone_map: &ready.info.zone_map,
                        readout: ready.readout,
                    },
                ),
                None => tracing::debug!(
                    resource_slot,
                    "сводка уровней без ключа кадра отброшена (шаг не записан журналом или запись ISP шага не удалась)"
                ),
            },
        }
    }
}
