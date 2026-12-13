//! Сводка шейдера видео-хвоста в журнале: решение «просить ли сводку», привязка её к кадру и отдача записей
//! `shader_summary` (flight-recorder 01a, слой «Обработка и зум»; сессия 03 — слой «Стабилизация и гироскоп»).
//!
//! # Кто чем владеет
//! * решение «нужна ли сводка этому шагу» — здесь: сводка хвоста нужна, пока включён ЛЮБОЙ из двух слоёв —
//!   `processing_zoom` или `stabilization` — и журнал пишется ([`RenderJournal::video_tail_summary_grid`]). Набор слоёв
//!   и сетка зон заморожены на время записи самим журналом, вне записи могут меняться, поэтому решение берётся на
//!   КАЖДОМ шаге. Один проход хвоста — две записи: `video_tail` (слой `processing_zoom`, прежние семь полей) и
//!   `video_warp` (слой `stabilization`, поля варпа, только у варианта хвоста с варпом); каждая пишется, лишь если её
//!   слой включён;
//! * двойники шейдеров, буферы и чтение — `pipelines::video_chain::tail_summary` и `isp-vulkan`;
//! * ключ кадра (`seq`, `sensor_ns`, слот) запоминает учёт шагов ([`super::steps`]) в момент сабмита; сводка приходит
//!   через 1–3 кадра после fence слота и находит свой кадр по слоту.
//!
//! # Инварианты
//! 1. Журнал только наблюдает (E10): ни один метод не меняет ход шага — отказ сводки превращается в событие и лог.
//! 2. Сводка без ключа кадра не пишется (кадр не угадывается): лучше пропуск, чем сводка чужого кадра.
//! 3. Горячий путь без кучи: слова копируются из приёмника в массив на стеке внутри `make`, который вызывается,
//!    только если слой включён; запись едет по полосе сводок фиксированным размером.
//! 4. Событие «сводка недоступна» — один раз за взвод (FR4: сбой виден всегда, но не сто раз в секунду).

use std::ops::Range;

use frame_journal::record::{BaseRecord, EventRecord, StaticLabel};
use frame_journal::{
    JournalLayer, JournalSummaryGrid, MAX_SUMMARY_WORDS, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey,
    SummaryGridError, SummaryGridSide, SummaryShape, SummaryShapeError, SummaryUnit,
};
use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout, SummaryZoneMap, UnitExtent};
use isp_vulkan::video::{
    TailSummaryInfo, TailSummaryUnit, VIDEO_TAIL_RECORD_SHADER_FIELDS, VIDEO_TAIL_SUMMARY_FIELD_NAMES,
    VIDEO_WARP_RECORD_SHADER_FIELDS, VIDEO_WARP_SUMMARY_FIELD_NAMES,
};

use super::RenderJournal;
use super::steps::StepKey;
use super::summary_failure::{SummaryFailure, SummaryStage};
use crate::vulkan_backend::camera::pipelines::video_chain::tail_summary::{TailSummaryCollected, TailSummaryRequest};

/// Какие стадии уже сообщили в этом взводе, что сводки у них нет (событие — раз за взвод на стадию).
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct UnavailableReported {
    video_tail: bool,
    video_warp: bool,
    front_levels: bool,
}

impl UnavailableReported {
    /// Отмечает стадию; `true` — стадия сообщала впервые.
    fn mark(&mut self, stage: SummaryStage) -> bool {
        let flag = match stage {
            SummaryStage::VideoTail => &mut self.video_tail,
            SummaryStage::VideoWarp => &mut self.video_warp,
            SummaryStage::FrontLevels => &mut self.front_levels,
        };
        !std::mem::replace(flag, true)
    }
}

impl RenderJournal {
    /// Сетка зон выбранного размера, пока слой «Обработка и зум» включён, иначе ничего: единое решение журнала для
    /// всех стадий этого слоя (слой и сетка заморожены на время записи, вне записи могут меняться — берётся на каждом
    /// шаге).
    pub(in crate::vulkan_backend::camera) fn processing_zoom_grid(&self) -> Option<SummaryGrid> {
        if !self.sink.is_layer_active(JournalLayer::ProcessingZoom) {
            return None;
        }
        self.summary_grid_of_journal()
    }

    /// Сетка зон журнала в словах механизма сводки (сам слой вызывающий уже проверил).
    fn summary_grid_of_journal(&self) -> Option<SummaryGrid> {
        let grid = self.sink.summary_grid();
        match SummaryGrid::new(grid.columns().get(), grid.rows().get()) {
            Ok(grid) => Some(grid),
            Err(error) => {
                // Пределы журнала и механизма совпадают (тест `journal_and_mechanism_grid_limits_agree`): сюда не
                // попасть, но «молча выключить слой» нельзя.
                tracing::warn!(%error, "сетка зон журнала не принята механизмом сводки: сводки выключены");
                None
            }
        }
    }

    /// Сетка зон выбранного размера, пока включён хотя бы один слой, которому нужна сводка ХВОСТА видео
    /// (`processing_zoom` — поля `video_tail`, `stabilization` — поля `video_warp`), иначе ничего. Один проход хвоста
    /// считает поля обоих слоёв, поэтому близнец строится и сводка собирается, если нужна хотя бы одному из них.
    pub(in crate::vulkan_backend::camera) fn video_tail_summary_grid(&self) -> Option<SummaryGrid> {
        if self.sink.is_layer_active(JournalLayer::Stabilization) {
            return self.summary_grid_of_journal();
        }
        self.processing_zoom_grid()
    }

    /// Чего журнал просит у сводки хвоста на этом шаге.
    pub(in crate::vulkan_backend::camera) fn tail_summary_wish(&self) -> TailSummaryRequest {
        self.video_tail_summary_grid()
            .map_or(TailSummaryRequest::Off, TailSummaryRequest::Collect)
    }

    /// Новый взвод видеоцепочки: сводка может снова оказаться недоступной, и это надо записать (раз за взвод).
    pub(in crate::vulkan_backend::camera) fn note_summary_arm(&mut self) {
        self.summary_unavailable_reported = UnavailableReported::default();
    }

    /// Сводка стадии `stage` запрошена, но её нет: событие и текстовый лог — один раз за взвод на стадию (повторы
    /// молчат: вызывается с горячего пути каждого шага).
    pub(in crate::vulkan_backend::camera) fn note_summary_unavailable(
        &mut self,
        stage: SummaryStage,
        failure: SummaryFailure,
    ) {
        self.note_summary_unavailable_with_detail(stage, failure, None);
    }

    /// То же, а `detail` (ошибка владельца стадии, например отказ чтения) попадает в текстовый лог первого сообщения:
    /// при повторах она не форматируется вовсе.
    pub(super) fn note_summary_unavailable_with_detail(
        &mut self,
        stage: SummaryStage,
        failure: SummaryFailure,
        detail: Option<&dyn std::fmt::Display>,
    ) {
        if !self.summary_unavailable_reported.mark(stage) {
            return;
        }
        tracing::warn!(
            stage = stage.label(),
            reason = failure.label(),
            detail = detail.map(tracing::field::display),
            "сводка шейдера недоступна: кадры идут без неё"
        );
        self.sink.emit_base(|| {
            BaseRecord::Event(EventRecord::ShaderSummaryUnavailable {
                stage: StaticLabel::new(stage.label()),
                reason: StaticLabel::new(failure.label()),
            })
        });
    }

    /// Слот собран после fence: итог сводки хвоста слота. Ключ кадра слота забирается ВСЕГДА (что бы ни пришло), иначе
    /// он дожил бы до чужого кадра.
    pub(in crate::vulkan_backend::camera) fn note_tail_summary_collected(
        &mut self,
        resource_slot: usize,
        collected: TailSummaryCollected<'_>,
    ) {
        let key = self.steps.claim_for_summary(resource_slot);
        match collected {
            TailSummaryCollected::NothingPending => {}
            TailSummaryCollected::Failed(error) => {
                // Постоянный отказ чтения повторяется на каждом кадре: текст — только при первом сообщении взвода.
                self.note_summary_unavailable_with_detail(
                    SummaryStage::VideoTail,
                    SummaryFailure::ReadFailed,
                    Some(&error),
                );
            }
            TailSummaryCollected::Ready(ready) => match key {
                Some(key) => self.emit_tail_summary_records(key, ready.info, ready.readout),
                None => tracing::debug!(
                    resource_slot,
                    "сводка хвоста без ключа кадра отброшена (шаг не записан журналом или запись ISP шага не удалась)"
                ),
            },
        }
    }

    /// Один прочитанный проход хвоста → до двух записей: `video_tail` (всегда есть у хвоста; слой `processing_zoom`) и
    /// `video_warp` (только у варианта с варпом и «неподвижной камерой»; слой `stabilization`). Каждая запись берёт
    /// свои поля из одного прочитанного приёмника; запись слоя, который выключен, не строится вовсе (E13).
    fn emit_tail_summary_records(&self, key: StepKey, info: TailSummaryInfo, readout: &SummaryReadout) {
        let unit = match info.unit {
            TailSummaryUnit::Pixel => SummaryUnit::Pixel,
        };
        self.emit_summary_slice(
            key,
            &SummaryBody {
                stage: SummaryStage::VideoTail,
                variant: info.variant.name(),
                unit,
                field_names: VIDEO_TAIL_SUMMARY_FIELD_NAMES,
                zone_map: &info.zone_map,
                readout,
            },
            SummarySlice {
                layer: JournalLayer::ProcessingZoom,
                shader_fields: VIDEO_TAIL_RECORD_SHADER_FIELDS,
            },
        );
        if info.warp.has_warp_record() {
            self.emit_summary_slice(
                key,
                &SummaryBody {
                    stage: SummaryStage::VideoWarp,
                    variant: info.variant.name(),
                    unit,
                    field_names: VIDEO_WARP_SUMMARY_FIELD_NAMES,
                    zone_map: &info.zone_map,
                    readout,
                },
                SummarySlice {
                    layer: JournalLayer::Stabilization,
                    shader_fields: VIDEO_WARP_RECORD_SHADER_FIELDS,
                },
            );
        }
    }

    /// Отдаёт запись `shader_summary` стадии слоя «Обработка и зум» со ВСЕМИ полями приёмника: форма из `body`, ключи
    /// кадра из `key`.
    pub(super) fn emit_summary(&self, key: StepKey, body: &SummaryBody<'_>) {
        self.emit_summary_slice(
            key,
            body,
            SummarySlice {
                layer: JournalLayer::ProcessingZoom,
                shader_fields: 0..body.readout.field_count(),
            },
        );
    }

    /// Отдаёт запись `shader_summary` слоя `slice.layer` с полями шейдера `slice.shader_fields` из приёмника (имена
    /// полей записи — `body.field_names`, по одному на поле среза). Слой выключен — запись не строится.
    fn emit_summary_slice(&self, key: StepKey, body: &SummaryBody<'_>, slice: SummarySlice) {
        // Слой выключен (E13): ни формы записи, ни копии слов — ноль работы ради журнала.
        if !self.sink.is_layer_active(slice.layer) {
            return;
        }
        let grid = match effective_grid(body.zone_map) {
            Ok(grid) => grid,
            Err(error) => {
                tracing::warn!(
                    %error,
                    stage = body.stage.label(),
                    "эффективная сетка сводки вне пределов журнала: сводка отброшена"
                );
                return;
            }
        };
        let frame = SummaryFrameKey {
            seq: key.sequence,
            sensor_ns: key.sensor_timestamp_ns,
            slot: key.ring_slot,
        };
        let shape = SummaryShape {
            stage: StaticLabel::new(body.stage.label()),
            variant: StaticLabel::new(body.variant),
            unit: body.unit,
            field_names: body.field_names,
            grid,
            extent: extent_of(body.zone_map.shape().output_extent()),
            group: extent_of(body.zone_map.shape().group_extent()),
        };
        self.sink.emit_shader_summary(slice.layer, || {
            let words = zone_words_of(body.zone_map, body.readout, &slice.shader_fields)?;
            ShaderSummaryRecord::new(frame, shape, words.as_slice())
        });
    }
}

/// Что нужно, чтобы отдать запись сводки стадии: имена и числа берутся у владельца стадии, журнал их не знает.
pub(super) struct SummaryBody<'a> {
    pub(super) stage: SummaryStage,
    pub(super) variant: &'static str,
    pub(super) unit: SummaryUnit,
    pub(super) field_names: &'static [&'static str],
    pub(super) zone_map: &'a SummaryZoneMap,
    pub(super) readout: &'a SummaryReadout,
}

/// Какой слой пишет запись и какие поля шейдера (по номерам, подряд) в неё входят.
struct SummarySlice {
    layer: JournalLayer,
    shader_fields: Range<usize>,
}

/// Эффективная сетка зон записи (та, что реально посчитала видеокарта).
fn effective_grid(zone_map: &SummaryZoneMap) -> Result<JournalSummaryGrid, SummaryGridError> {
    let grid = zone_map.effective_grid();
    Ok(JournalSummaryGrid::new(
        SummaryGridSide::new(grid.columns())?,
        SummaryGridSide::new(grid.rows())?,
    ))
}

fn extent_of(extent: UnitExtent) -> SummaryExtent {
    SummaryExtent {
        width: extent.width,
        height: extent.height,
    }
}

/// Числа зон «зона за зоной» на стеке (без кучи): копия из приёмника, чтобы запись владела своими словами.
struct ZoneWords {
    words: [u32; MAX_SUMMARY_WORDS],
    used: usize,
}

impl ZoneWords {
    fn as_slice(&self) -> &[u32] {
        &self.words[..self.used]
    }
}

/// Копирует поля `shader_fields` каждой зоны (зона за зоной) из приёмника на стек.
fn zone_words_of(
    zone_map: &SummaryZoneMap,
    readout: &SummaryReadout,
    shader_fields: &Range<usize>,
) -> Result<ZoneWords, SummaryShapeError> {
    let zones = zone_map.zone_count();
    let per_zone = shader_fields.len();
    let used = zones * per_zone;
    let mut words = [0u32; MAX_SUMMARY_WORDS];
    for zone in 0..zones {
        let range = zone * per_zone..(zone + 1) * per_zone;
        let (Some(target), Some(source)) = (
            words.get_mut(range.clone()),
            readout
                .zone_fields(zone)
                .and_then(|fields| fields.get(shader_fields.clone())),
        ) else {
            return Err(SummaryShapeError::WordCountMismatch {
                expected: used,
                actual: zone * per_zone,
            });
        };
        target.copy_from_slice(source);
    }
    Ok(ZoneWords { words, used })
}

#[cfg(test)]
mod tests {
    use frame_journal::{JournalSummaryGrid, MAX_SUMMARY_GRID_SIDE};
    use gpu_vulkan::shader_summary::SUMMARY_MAX_GRID_SIDE;

    use super::*;
    use crate::vulkan_backend::camera::journal::test_probe::JournalProbe;

    #[test]
    fn journal_and_mechanism_grid_limits_agree() {
        assert_eq!(MAX_SUMMARY_GRID_SIDE, SUMMARY_MAX_GRID_SIDE);
        for side in 1..=MAX_SUMMARY_GRID_SIDE {
            let grid = JournalSummaryGrid::square(SummaryGridSide::new(side).expect("сторона в пределах"));
            assert!(
                SummaryGrid::new(grid.columns().get(), grid.rows().get()).is_ok(),
                "механизм сводки не принял сторону {side}"
            );
        }
    }

    #[test]
    fn a_disabled_journal_wishes_no_summary() {
        assert_eq!(RenderJournal::default().tail_summary_wish(), TailSummaryRequest::Off);
    }

    #[test]
    fn the_unavailable_event_is_written_once_per_arm() {
        let probe = JournalProbe::recording("summary-unavailable");
        let mut journal = RenderJournal::new(probe.sink());
        journal.note_summary_unavailable(SummaryStage::VideoTail, SummaryFailure::BuildFailed);
        journal.note_summary_unavailable(SummaryStage::VideoTail, SummaryFailure::BuildFailed);
        journal.note_summary_arm();
        journal.note_summary_unavailable(SummaryStage::VideoTail, SummaryFailure::ReadFailed);
        let file = probe.finish();
        let events = file.events("shader_summary_unavailable");
        let reasons: Vec<_> = events
            .iter()
            .map(|event| event["reason"].as_str().unwrap_or("?"))
            .collect();
        assert_eq!(reasons, vec!["build_failed", "read_failed"], "{events:?}");
        assert!(events.iter().all(|event| event["stage"] == "video_tail"));
    }

    #[test]
    fn failure_labels_are_the_frozen_vocabulary() {
        assert_eq!(SummaryFailure::UnsupportedConfig.label(), "unsupported_config");
        assert_eq!(SummaryFailure::BuildFailed.label(), "build_failed");
        assert_eq!(SummaryFailure::ReadFailed.label(), "read_failed");
        assert_eq!(SummaryFailure::GridTooCoarse.label(), "grid_too_coarse");
    }
}
