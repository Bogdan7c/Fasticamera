//! Сводки четырёх стадий шумодава в работах видеоцепочки (группа `denoise_summary_cost`, flight-recorder 04).
//!
//! Продолжение [`super::summary`] (хвост и уровни) для слоя `denoise`: режим каталога ([`BenchDenoiseSummary`])
//! переводится в запрос [`DenoiseSummaryRequest`], близнецы стадий строятся ДО прогрева (в измеряемых кадрах пайплайнов не
//! создаётся), а после fence каждого слота сводки собираются в приёмники, выделенные один раз — как это делает продукт
//! (`render-loop`, `pipelines/denoise_summaries.rs`).
//!
//! # Чем строка доказывает, что близнецы действительно работали
//! Сводка стадии, которую шумодав «молча пропустил», не должна пройти как успех. Поэтому после прогона
//! [`DenoiseSummaryRun::verify_after_run`] отказывает строке, если
//! * стадия, которую режим шумодава обязан запускать на КАЖДОМ кадре (`denoise_hot`, `denoise_readout`, а при включённом
//!   пространственном режиме и `denoise_spatial`), хотя бы раз вернула «не работала» или ни разу не собралась;
//! * `denoise_temporal` не собралась ни на одном кадре (на кадрах рестарта стадия законно не запускается);
//! * стадия, которой в режиме быть не должно (`denoise_spatial` при выключенном пространственном слое), собралась;
//! * собранные слова нулевые там, где на естественной сцене они не бывают нулевыми (число ячеек стадии — не ноль).

use denoise_vulkan::{DenoiseStageCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest, DenoiseSummaryStage};
use gpu_vulkan::shader_summary::SummaryGrid;
use isp_vulkan::viewfinder::PreviewGridPlan;

use super::front::VideoChainFront;
use crate::saturation_bench::catalog::{BenchDenoiseSummary, FusedSpatialBenchMode, VideoChainBenchDenoise};

/// Сколько стадий у слоя `denoise` (по [`DenoiseSummaryStage::ALL`]).
const STAGE_COUNT: usize = DenoiseSummaryStage::ALL.len();

/// Что режим шумодава обязан показать по одной стадии.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageExpectation {
    /// Стадия работает на каждом кадре: любой кадр «не работала» — провал строки.
    EveryFrame,
    /// Стадия работает на кадрах с историей, на кадрах рестарта законно молчит: нужен хотя бы один собранный кадр.
    AtLeastOnce,
    /// Стадии в режиме нет: сбор не имеет права вернуть сводку.
    Never,
}

/// Ожидания по стадиям режима шумодава строки.
fn expectations_of(denoise: VideoChainBenchDenoise) -> Result<[StageExpectation; STAGE_COUNT], String> {
    let VideoChainBenchDenoise::Active { spatial, .. } = denoise else {
        return Err("сводки стадий шумодава требуют шумодав в строке (VideoChainBenchDenoise::Active)".to_owned());
    };
    let spatial = match spatial {
        FusedSpatialBenchMode::Off => StageExpectation::Never,
        FusedSpatialBenchMode::Bilateral5x5
        | FusedSpatialBenchMode::ChromaOnlyHalfRes
        | FusedSpatialBenchMode::Bilateral3x3
        | FusedSpatialBenchMode::ChromaOnlyHalfRes3x3 => StageExpectation::EveryFrame,
    };
    // Порядок — `DenoiseSummaryStage::ALL`: горячие, временная, выдача, пространственная.
    Ok([
        StageExpectation::EveryFrame,
        StageExpectation::AtLeastOnce,
        StageExpectation::EveryFrame,
        spatial,
    ])
}

/// Счётчики одной стадии за прогон.
#[derive(Debug, Clone, Copy, Default)]
struct StageTally {
    /// Кадров, на которых сводка стадии собрана.
    ready_frames: u64,
    /// Кадров, на которых стадия «не работала».
    not_run_frames: u64,
    /// Вариант шейдера последней собранной сводки (`f16`, `catmull_rom`, `chroma_half_3x3`, ...).
    variant: Option<&'static str>,
    /// Зон в последней собранной сводке (эффективная сетка может быть меньше заказанной).
    zones: usize,
    /// Сумма всех полей по всем зонам последней собранной сводки: проверка «слова не пустые» и отпечаток для заметки.
    word_sum: u64,
}

/// Сетка зон режима каталога (`None` — сводок нет).
fn grid_of(mode: BenchDenoiseSummary) -> Result<Option<SummaryGrid>, String> {
    let square = |side: u32| SummaryGrid::square(side).map(Some).map_err(|error| error.to_string());
    match mode {
        BenchDenoiseSummary::Off => Ok(None),
        BenchDenoiseSummary::Grid4x4 => square(4),
        BenchDenoiseSummary::Grid16x16 => square(16),
        BenchDenoiseSummary::Grid32x32 => square(32),
    }
}

/// Состояние сводок стадий шумодава одной работы видеоцепочки.
pub(super) struct DenoiseSummaryRun {
    mode: BenchDenoiseSummary,
    /// Сетка зон (`None` — режим `Off`).
    grid: Option<SummaryGrid>,
    expectations: [StageExpectation; STAGE_COUNT],
    /// Приёмники чтения: выделены один раз, чтение кадра память не берёт.
    readouts: Box<DenoiseSummaryReadouts>,
    tallies: [StageTally; STAGE_COUNT],
}

impl DenoiseSummaryRun {
    /// Переводит режим каталога в запрос. Режим со сводками без шумодава в строке — ошибка сборки, а не молчаливый `Off`.
    pub(super) fn new(mode: BenchDenoiseSummary, denoise: VideoChainBenchDenoise) -> Result<Self, String> {
        let grid = grid_of(mode)?;
        let expectations = match grid {
            Some(_) => expectations_of(denoise)?,
            // Без сводок ожидать нечего: прежние строки сюда попадают и шумодава не имеют.
            None => [StageExpectation::Never; STAGE_COUNT],
        };
        Ok(Self {
            mode,
            grid,
            expectations,
            readouts: Box::new(DenoiseSummaryReadouts::new()),
            tallies: [StageTally::default(); STAGE_COUNT],
        })
    }

    /// Запрос шумодаву, с которым пишется каждый кадр.
    pub(super) fn request(&self) -> DenoiseSummaryRequest {
        match self.grid {
            Some(grid) => DenoiseSummaryRequest::Collect(grid),
            None => DenoiseSummaryRequest::Off,
        }
    }

    /// Проверяет сетку для кадра сетки превью `plan` и строит близнецы стадий. Звать до прогрева. Режим `Off` ничего не
    /// делает (близнецы не строятся — число пайплайнов прежнее).
    pub(super) fn prepare(&self, front: &mut VideoChainFront, plan: &PreviewGridPlan) -> Result<(), String> {
        match self.grid {
            Some(grid) => front.prepare_denoise_summaries(grid, plan),
            None => Ok(()),
        }
    }

    /// После fence слота И после `collect_raw_slot`: собирает сводки стадий кадра. Режим `Off` ничего не делает.
    pub(super) fn collect_after_raw_slot(&mut self, front: &mut VideoChainFront, slot: usize) -> Result<(), String> {
        if self.grid.is_none() {
            return Ok(());
        }
        let collected = front.collect_denoise_summaries(slot, &mut self.readouts)?;
        for (index, stage) in DenoiseSummaryStage::ALL.into_iter().enumerate() {
            let tally = &mut self.tallies[index];
            match collected.stage(stage) {
                DenoiseStageCollect::NotRun => tally.not_run_frames += 1,
                DenoiseStageCollect::Ready(info) => {
                    tally.ready_frames += 1;
                    tally.variant = Some(info.variant);
                    let readout = self.readouts.stage(stage);
                    tally.zones = info.zone_map.zone_count();
                    tally.word_sum = (0..readout.field_count())
                        .filter_map(|field| readout.field_total(field))
                        .sum();
                }
            }
        }
        Ok(())
    }

    /// Итог прогона: правда ли, что близнецы всех обязательных стадий работали (см. описание модуля). `Ok` у режима `Off`.
    pub(super) fn verify_after_run(&self) -> Result<(), String> {
        if self.grid.is_none() {
            return Ok(());
        }
        let mut problems = Vec::new();
        for (index, stage) in DenoiseSummaryStage::ALL.into_iter().enumerate() {
            let (tally, name) = (&self.tallies[index], stage.journal_name());
            match self.expectations[index] {
                StageExpectation::EveryFrame if tally.not_run_frames > 0 => problems.push(format!(
                    "{name}: не работала на {} кадрах (собрана на {})",
                    tally.not_run_frames, tally.ready_frames
                )),
                StageExpectation::EveryFrame | StageExpectation::AtLeastOnce if tally.ready_frames == 0 => {
                    problems.push(format!("{name}: сводка не собрана ни на одном кадре"));
                }
                StageExpectation::Never if tally.ready_frames > 0 => problems.push(format!(
                    "{name}: стадии в режиме нет, а сводка собрана на {} кадрах",
                    tally.ready_frames
                )),
                _ => {}
            }
            // Горячие пиксели на чистой сцене законно дают нули во всех полях: стадию доказывает собранная карта зон.
            let must_have_words = stage != DenoiseSummaryStage::Hot;
            if must_have_words && tally.ready_frames > 0 && tally.word_sum == 0 {
                problems.push(format!("{name}: все слова сводки нулевые"));
            }
        }
        if problems.is_empty() {
            Ok(())
        } else {
            Err(format!("сводки стадий шумодава не сошлись: {}", problems.join("; ")))
        }
    }

    /// Заметка отпечатка строки: режим и по стадии `вариант/зон/собрано кадров/сумма слов` последнего собранного кадра
    /// (видно на телефоне, что стадия действительно считалась). `None` — сводок нет.
    pub(super) fn digest_note(&self) -> Option<String> {
        self.grid?;
        let mut note = format!("denoise_summary={:?}", self.mode);
        for (index, stage) in DenoiseSummaryStage::ALL.into_iter().enumerate() {
            let tally = &self.tallies[index];
            note.push_str(&format!(
                ";{}={}/{}z/{}f/sum{}",
                stage.journal_name(),
                tally.variant.unwrap_or("none"),
                tally.zones,
                tally.ready_frames,
                tally.word_sum,
            ));
        }
        Some(note)
    }
}

#[cfg(test)]
#[path = "denoise_summaries_tests.rs"]
mod tests;
