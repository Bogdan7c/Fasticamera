//! Сводки стадий шумодава в журнале (flight-recorder 04, слой «Denoise & Motion»): решение «просить ли», отдача
//! четырёх записей `shader_summary` (`denoise_hot`, `denoise_temporal`, `denoise_readout`, `denoise_spatial`) и копия
//! плиток совмещения. Привязка к кадру, событие недоступности раз за взвод и общая форма записи — как у `video_tail`
//! (см. [`super::summary`]); ключ кадра слота — независимая заявка учёта шагов ([`super::steps`]).
//!
//! # Инварианты
//! 1. Слой `denoise` выключен — запрос `OFF`: ни близнецов, ни команд, ни чтения (E13).
//! 2. Один проход слитого шумодава на шаг — одна заявка на ключ кадра для всех четырёх стадий; запись пишется на
//!    каждую стадию, которая на кадре РАБОТАЛА. Стадия без запуска ([`DenoiseStageCollect::NotRun`]) записи не
//!    оставляет: «не работала» не выдаётся за нулевую сводку.
//! 3. Журнал только наблюдает (E10): отказ любой стадии — событие `shader_summary_unavailable` (раз за взвод на стадию)
//!    и шаг без сводок.

use denoise_vulkan::{DenoiseStageCollect, DenoiseSummaryRequest, DenoiseSummaryStage};
use frame_journal::{JournalLayer, SummaryUnit};

use super::RenderJournal;
use super::summary::SummaryBody;
use super::summary_failure::{SummaryFailure, SummaryStage};
use crate::vulkan_backend::camera::pipelines::denoise_summaries::{
    DenoiseJournalRequest, DenoiseSummariesCollected, ReadyDenoiseSummaries, TileCopyRequest,
};

impl RenderJournal {
    /// Что журнал просит у шумодава на этом шаге: сетка выбранного размера и копия плиток, пока слой включён, иначе
    /// ничего. Слой и сетка заморожены на время записи, вне записи могут меняться — берётся на каждом шаге.
    pub(in crate::vulkan_backend::camera) fn denoise_journal_request(&self) -> DenoiseJournalRequest {
        if !self.sink.is_layer_active(JournalLayer::Denoise) {
            return DenoiseJournalRequest::OFF;
        }
        DenoiseJournalRequest {
            summaries: self
                .summary_grid_of_journal()
                .map_or(DenoiseSummaryRequest::Off, DenoiseSummaryRequest::Collect),
            tiles: TileCopyRequest::Copy,
        }
    }

    /// Сводки шумодава запрошены, но их нет (отказ сборки, сетка не годится кадру): событие раз за взвод на каждую из
    /// четырёх стадий — все они недоступны разом.
    pub(in crate::vulkan_backend::camera) fn note_denoise_summaries_unavailable(&mut self, failure: SummaryFailure) {
        for stage in SummaryStage::DENOISE_STAGES {
            self.note_summary_unavailable(stage, failure);
        }
    }

    /// Слот собран после fence: итог сводок шумодава слота. Ключ кадра слота забирается ВСЕГДА (что бы ни пришло),
    /// иначе он дожил бы до чужого кадра.
    pub(in crate::vulkan_backend::camera) fn note_denoise_summaries_collected(
        &mut self,
        resource_slot: usize,
        collected: DenoiseSummariesCollected<'_>,
    ) {
        let key = self.steps.claim_for_denoise_summary(resource_slot);
        match collected {
            DenoiseSummariesCollected::NothingPending => {}
            DenoiseSummariesCollected::Failed(error) => {
                // Постоянный отказ чтения повторяется на каждом кадре: текст — только при первом сообщении взвода.
                for stage in SummaryStage::DENOISE_STAGES {
                    self.note_summary_unavailable_with_detail(stage, SummaryFailure::ReadFailed, Some(&error));
                }
            }
            DenoiseSummariesCollected::Ready(ready) => match key {
                Some(key) => self.emit_denoise_stage_summaries(key, &ready),
                None => tracing::debug!(
                    resource_slot,
                    "сводки шумодава без ключа кадра отброшены (шаг не записан журналом или запись ISP шага не удалась)"
                ),
            },
        }
    }

    /// Одна запись на каждую стадию, которая работала на кадре.
    fn emit_denoise_stage_summaries(&mut self, key: super::steps::StepKey, ready: &ReadyDenoiseSummaries<'_>) {
        for stage in DenoiseSummaryStage::ALL {
            let DenoiseStageCollect::Ready(info) = ready.collect.stage(stage) else {
                continue;
            };
            self.emit_layer_summary(
                JournalLayer::Denoise,
                key,
                &SummaryBody {
                    stage: SummaryStage::of_denoise(stage),
                    variant: info.variant,
                    unit: SummaryUnit::Cell,
                    field_names: stage.field_names(),
                    zone_map: &info.zone_map,
                    readout: ready.readouts.stage(stage),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::LayerSet;

    use super::*;
    use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;

    #[test]
    fn a_disabled_journal_and_a_disabled_layer_request_nothing() {
        assert_eq!(
            RenderJournal::default().denoise_journal_request(),
            DenoiseJournalRequest::OFF
        );
        let probe = JournalProbe::recording_with_layers(
            "denoise-request-off",
            LayerSet::empty().with(JournalLayer::ProcessingZoom),
            4,
        );
        let journal = RenderJournal::new(probe.sink());
        assert_eq!(
            journal.denoise_journal_request(),
            DenoiseJournalRequest::OFF,
            "соседний слой включён, слой шумодава — нет"
        );
        drop(probe.finish());
    }

    #[test]
    fn the_denoise_layer_requests_the_journal_grid_and_the_tile_copy() {
        let probe =
            JournalProbe::recording_with_layers("denoise-request-on", LayerSet::empty().with(JournalLayer::Denoise), 8);
        let journal = RenderJournal::new(probe.sink());
        let request = journal.denoise_journal_request();
        assert_eq!(request.tiles, TileCopyRequest::Copy);
        let grid = probe.sink().summary_grid();
        assert_eq!(
            request.summaries,
            DenoiseSummaryRequest::Collect(
                gpu_vulkan::shader_summary::SummaryGrid::new(grid.columns().get(), grid.rows().get())
                    .expect("сетка журнала принята механизмом")
            ),
            "сетка запроса — сетка журнала"
        );
        drop(probe.finish());
    }

    #[test]
    fn the_journal_stage_names_are_the_denoise_vocabulary_and_the_four_stages_are_all_covered() {
        for stage in DenoiseSummaryStage::ALL {
            assert_eq!(SummaryStage::of_denoise(stage).label(), stage.journal_name());
        }
        let labels: Vec<_> = SummaryStage::DENOISE_STAGES.iter().map(|stage| stage.label()).collect();
        let expected: Vec<_> = DenoiseSummaryStage::ALL
            .iter()
            .map(|stage| stage.journal_name())
            .collect();
        assert_eq!(labels, expected);
    }

    #[test]
    fn a_failed_request_names_all_four_stages_once_per_arm() {
        let probe = JournalProbe::recording_with_layers(
            "denoise-unavailable",
            LayerSet::empty().with(JournalLayer::Denoise),
            4,
        );
        let mut journal = RenderJournal::new(probe.sink());
        journal.note_denoise_summaries_unavailable(SummaryFailure::BuildFailed);
        journal.note_denoise_summaries_unavailable(SummaryFailure::BuildFailed);
        journal.note_summary_arm();
        journal.note_denoise_summaries_unavailable(SummaryFailure::GridTooCoarse);
        let file = probe.finish();
        let events = file.events("shader_summary_unavailable");
        let named: Vec<_> = events
            .iter()
            .map(|event| {
                (
                    event["stage"].as_str().unwrap_or("?").to_owned(),
                    event["reason"].as_str().unwrap_or("?").to_owned(),
                )
            })
            .collect();
        let mut expected = Vec::new();
        for reason in ["build_failed", "grid_too_coarse"] {
            for stage in ["denoise_hot", "denoise_temporal", "denoise_readout", "denoise_spatial"] {
                expected.push((stage.to_owned(), reason.to_owned()));
            }
        }
        assert_eq!(named, expected, "{events:?}");
    }
}
