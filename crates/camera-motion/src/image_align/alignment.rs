//! `align`: собирает совмещение из плиток и общей подгонки.
//!
//! Порядок: проверка входов → для каждой плитки (независимо) оценка фактуры на самом тонком уровне
//! у цели и у опорного кадра в точке подсказки и, если её хватает, уточнение сдвига от грубого
//! уровня к тонкому → общая устойчивая поправка по измеренным плиткам (`alignment_summary`) → итог
//! с состоянием каждой плитки и свидетельством.
//!
//! Плитка считается измеренной только тогда, когда последняя ступень пирамиды сошлась. Вырожденная
//! система или кончившиеся итерации на последней ступени — «не измерилась», а не «сдвиг ноль»:
//! иначе ровный (пересвеченный) опорный кадр подтверждал бы любую подсказку с ошибкой 0,05 px.

use crate::answer::ImageFailure;
use crate::config::ImageAlignConfig;
use crate::transform::TargetToReference;
use crate::units::BufferPoint;

use super::alignment_summary::summarize;
use super::global_fit::FrameNormalization;
use super::texture::{assess_tile_texture, noise_at_level};
use super::tile_flow::{
    FlowIterationLimits, LevelEnding, MIN_VISIBLE_SHARE, TileFlow, TileFlowFailure, TilePatch, refine_on_level,
    residual_noise_sigma,
};
use super::tile_grid::{TileBounds, TileCell, TileGrid};
use super::{ImageFit, LumaLevel, LumaPyramid, TextureMissingIn, TileState};

/// Наименьшая сторона плитки на самом грубом уровне (пикселей уровня): меньше — в плитке нет
/// ни фактуры, ни градиентов, чтобы мерить сдвиг.
pub(super) const MIN_TILE_SIDE_LEVEL_PX: usize = 4;

/// Доля порога фактуры, которой должен достичь опорный кадр в точке подсказки. Проверка опорного кадра
/// ловит потерю фактуры (пересвет, ровный кадр — информация там почти ноль), а не переоценивает плитки
/// на грани порога: у них оценка информации по двум кадрам расходится на десятки процентов от шума самой
/// оценки. Замер на штативных сериях основной (`20261129-211731_cam2`, `-211749_cam2`): полный порог
/// выкидывал 1–2 годные плитки из 24 и поднимал дно оценки до 0,21/0,32 px, четверть порога — дно
/// 0,19–0,21 / 0,30–0,31 px, как до проверки (0,19–0,20 / 0,30–0,32 px).
pub(super) const REFERENCE_TEXTURE_SHARE: f64 = 0.25;

/// Совмещает цель с опорным кадром, начиная с подсказки `seed`.
///
/// Входы не меняются. Ответ — `seed.then(поправка)`: для точки цели — где она в опорном кадре.
/// Настройки проверяются здесь же (`ImageFailure::InvalidSettings`), а пирамиды обязаны быть
/// построены по тем же настройкам (`ImageFailure::PyramidSettingsMismatch`).
pub fn align(
    reference: &LumaPyramid,
    target: &LumaPyramid,
    seed: &TargetToReference,
    config: &ImageAlignConfig,
) -> Result<ImageFit, ImageFailure> {
    let plan = AlignPlan::new(reference, target, config)?;
    let (first, first_measurements) = fit_once(&plan, seed, config, NoiseStage::SingleFrame)?;
    let noise_caps = residual_noise_caps(&first_measurements);
    if !correction_needs_refinement(&first, seed) && noise_caps.iter().all(Option::is_none) {
        return Ok(first);
    }
    // Вторая ступень: плитка мерит только перенос, а при заметном повороте/масштабе внутри плитки
    // перенос относится не к её центру, а к «центру тяжести фактуры» (ошибка ∝ поворот × смещение центра
    // тяжести). Поэтому после первой подгонки меряем плитки заново от уточнённой подсказки: остаточное
    // искажение внутри плитки мало, смещение центра тяжести исчезает. Не сошлось — остаётся первая подгонка
    // (её свидетельство честно: это полноценный ответ, вторая ступень лишь уточнение).
    match fit_once(&plan, &first.transform, config, NoiseStage::Capped(&noise_caps)) {
        Ok((second, _)) => Ok(rebase_onto_original_seed(second, &first.transform, seed)),
        Err(_) => Ok(first),
    }
}

/// Поправка первой подгонки меньше этого (пиксели буфера) на всех плитках — вторая ступень не нужна:
/// смещение центра тяжести фактуры при такой поправке порядка сотых пикселя.
const REFINEMENT_MIN_CORRECTION_PX: f64 = 0.25;

/// Нужна ли вторая ступень: поправка первой подгонки к подсказке где-то больше порога.
pub(super) fn correction_needs_refinement(first: &ImageFit, seed: &TargetToReference) -> bool {
    first.tiles.iter().any(|tile| {
        let guessed = seed.map(tile.center);
        let refined = first.transform.map(tile.center);
        guessed.distance_to(refined).pixels() > REFINEMENT_MIN_CORRECTION_PX
    })
}

/// Вторая ступень мерила плитки от `refined_seed`; в итоге смещение плитки считаем, как и раньше,
/// относительно исходной подсказки `original_seed`.
pub(super) fn rebase_onto_original_seed(
    mut second: ImageFit,
    refined_seed: &TargetToReference,
    original_seed: &TargetToReference,
) -> ImageFit {
    for tile in &mut second.tiles {
        let measured = refined_seed.map(tile.center);
        let guessed = original_seed.map(tile.center);
        tile.state
            .rebase_offset((measured.x - guessed.x, measured.y - guessed.y));
    }
    second
}

/// Какой шум опорного кадра берёт ступень.
#[derive(Debug, Clone, Copy)]
enum NoiseStage<'a> {
    /// Первая ступень: оценка по одному кадру; заодно мерится шум по остатку (для второй).
    SingleFrame,
    /// Вторая ступень: потолки шума по плиткам (в порядке сетки) от первой; шум по остатку не мерится.
    Capped(&'a [Option<f64>]),
}

impl NoiseStage<'_> {
    fn cap_for(&self, tile_index: usize) -> Option<f64> {
        match self {
            Self::SingleFrame => None,
            Self::Capped(caps) => caps.get(tile_index).copied().flatten(),
        }
    }

    fn measures_residual_noise(&self) -> bool {
        matches!(self, Self::SingleFrame)
    }
}

/// Одна ступень: плитки от подсказки `seed` и общая подгонка. Возвращает и измерения плиток (их шум
/// нужен следующей ступени).
fn fit_once(
    plan: &AlignPlan<'_>,
    seed: &TargetToReference,
    config: &ImageAlignConfig,
    noise: NoiseStage<'_>,
) -> Result<(ImageFit, Vec<TileMeasurement>), ImageFailure> {
    let measurements: Vec<TileMeasurement> = plan
        .grid
        .cells()
        .enumerate()
        .map(|(index, cell)| plan.measure_tile(index, cell, seed, noise))
        .collect();
    let fit = summarize(plan.grid, plan.frame_normalization(), seed, &measurements, config)?;
    Ok((fit, measurements))
}

/// Во сколько раз оценка по одному кадру должна превышать потолок (оценку по остатку), чтобы счесть,
/// что она приняла фактуру за шум. Сама оценка по остатку учитывает сглаживание билинейного чтения точно
/// (`tile_flow::residual_noise_sigma`), поэтому запаса к ней нет. Прежний запас √3 был выведен неверно
/// (настоящее занижение прежней формулы — до 1,36 раза при доле 0,5) и ничего не давал: на синтетике
/// мелкой сильной фактуры ошибка 0,0196 px с ним и 0,0208 px без него, на штативных сериях основной
/// (`20261129-211731_cam2`, `-211749_cam2`) дно одинаково до тысячной. Меньше — оценки согласуются, и потолок не применяется: на реальных
/// тёмных сериях применение потолка (оценка занижена на неучтённую корреляцию шума) давало «дно» 0,44 px
/// вместо 0,17 px, потому что поправка на шум там решает всё.
pub(super) const OVERESTIMATE_RATIO: f64 = 3.0;

/// Потолки шума плиток для второй ступени: оценка по остатку совмещения, но только там, где оценка по одному
/// кадру явно завышена (см. `OVERESTIMATE_RATIO`).
pub(super) fn residual_noise_caps(measurements: &[TileMeasurement]) -> Vec<Option<f64>> {
    measurements
        .iter()
        .map(|measurement| {
            let cap = measurement.residual_noise_base?;
            (measurement.used_noise_base > OVERESTIMATE_RATIO * cap).then_some(cap)
        })
        .collect()
}

/// Проверенные входы и всё, что нужно плиткам.
struct AlignPlan<'a> {
    reference: &'a LumaPyramid,
    target: &'a LumaPyramid,
    grid: TileGrid,
    coarsest_level: usize,
    finest_level: usize,
    limits_per_level: FlowIterationLimits,
    /// Порог «у плитки хватает фактуры» из настроек.
    min_tile_information: f64,
}

/// Что вышло у плитки до общей подгонки.
#[derive(Debug, Clone, Copy)]
pub struct TileMeasurement {
    pub cell: TileCell,
    pub center: BufferPoint,
    pub outcome: MeasurementOutcome,
    /// Шум опорного кадра на уровне 0, которым пользовалась плитка (поправка шума при чтении).
    pub used_noise_base: f64,
    /// Шум по остатку совмещённой плитки на уровне 0 — несмещённая по фактуре оценка; нужна второй ступени.
    pub residual_noise_base: Option<f64>,
}

impl TileMeasurement {
    /// Плитка без измерения (нет фактуры, ушла за край, не сошлась).
    pub fn without_measurement(cell: TileCell, center: BufferPoint, outcome: MeasurementOutcome) -> Self {
        Self {
            cell,
            center,
            outcome,
            used_noise_base: 0.0,
            residual_noise_base: None,
        }
    }
}

/// Исход плитки до общей подгонки.
#[derive(Debug, Clone, Copy)]
pub enum MeasurementOutcome {
    /// Фактуры не хватает (у цели или у опорного кадра в точке подсказки): сдвиг не мерился.
    NoTexture(TextureMissingIn),
    /// Мерилась, но не измерилась: такую плитку честно считаем «измерявшейся» (чаще всего — движущийся
    /// предмет), она остаётся в знаменателе доли согласных.
    Unstable(UnstableTile),
    /// Плитка по подсказке ушла за край опорного кадра (быстрая панорама): это законно, в долю не входит.
    LeftTheFrame,
    Measured {
        offset: (f64, f64),
        confidence: f64,
    },
}

/// Почему мерившаяся плитка не измерилась.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnstableTile {
    /// Сдвиг ушёл дальше плитки, усиление нереально или числа стали нечисловыми.
    Diverged,
    /// На последней ступени итерации кончились раньше сходимости.
    NotConverged,
    /// На последней ступени нормальные уравнения вырождены: шаг не сделан.
    Degenerate,
}

impl UnstableTile {
    /// Состояние плитки в ответе.
    pub(super) fn tile_state(self) -> TileState {
        match self {
            Self::Diverged => TileState::Diverged,
            Self::NotConverged => TileState::NotConverged,
            Self::Degenerate => TileState::Degenerate,
        }
    }
}

/// Плитка дошла до последней ступени: где она и как эта ступень кончилась.
struct FinestStep {
    flow: TileFlow,
    ending: LevelEnding,
    patch: TilePatch,
}

impl<'a> AlignPlan<'a> {
    /// Проверяет настройки, согласованность кадров, пирамид и сетки. Ошибки — по смыслу контракта
    /// ответа: неверные настройки → `InvalidSettings`; пирамида не по этим настройкам →
    /// `PyramidSettingsMismatch`; разные размеры → `SizeMismatch`; плитки мельче минимума → `FrameTooSmall`.
    fn new(
        reference: &'a LumaPyramid,
        target: &'a LumaPyramid,
        config: &ImageAlignConfig,
    ) -> Result<Self, ImageFailure> {
        config.validate().map_err(ImageFailure::InvalidSettings)?;
        let (Some(reference_base), Some(target_base)) = (reference.level(0), target.level(0)) else {
            return Err(ImageFailure::FrameTooSmall);
        };
        if (reference_base.width, reference_base.height) != (target_base.width, target_base.height) {
            return Err(ImageFailure::SizeMismatch);
        }
        let grid = TileGrid {
            columns: config.tile_columns,
            rows: config.tile_rows,
        };
        let levels = config.levels as usize;
        if !reference.is_built_for(config) || !target.is_built_for(config) {
            return Err(ImageFailure::PyramidSettingsMismatch);
        }
        let coarsest_level = levels - 1;
        let coarsest_target = target
            .level(coarsest_level)
            .ok_or(ImageFailure::PyramidSettingsMismatch)?;
        let tiles_are_large_enough = grid.cells().all(|cell| {
            let tile = TileBounds::of_cell(coarsest_target, grid, cell);
            tile.width().min(tile.height()) >= MIN_TILE_SIDE_LEVEL_PX
        });
        if !tiles_are_large_enough {
            return Err(ImageFailure::FrameTooSmall);
        }
        Ok(Self {
            reference,
            target,
            grid,
            coarsest_level,
            finest_level: config.finest_level as usize,
            limits_per_level: FlowIterationLimits {
                max_iterations: config.max_iterations_per_level,
                convergence_level_px: config.convergence_px,
            },
            min_tile_information: config.min_tile_information,
        })
    }

    fn level_pair(&self, index: usize) -> Option<(&LumaLevel, &LumaLevel)> {
        Some((self.reference.level(index)?, self.target.level(index)?))
    }

    /// Одна плитка: фактура на тонком уровне у обоих кадров, затем сдвиг сверху вниз по пирамиде.
    fn measure_tile(
        &self,
        tile_index: usize,
        cell: TileCell,
        seed: &TargetToReference,
        noise: NoiseStage<'_>,
    ) -> TileMeasurement {
        // Уровни проверены в `new`, поэтому `None` здесь — нарушение инварианта плана; честный исход —
        // «разошлась», а не «нет движения».
        let Some((finest_reference, finest_target)) = self.level_pair(self.finest_level) else {
            return TileMeasurement::without_measurement(
                cell,
                BufferPoint::new(f64::NAN, f64::NAN),
                MeasurementOutcome::Unstable(UnstableTile::Diverged),
            );
        };
        let finest_tile = TileBounds::of_cell(finest_target, self.grid, cell);
        let center = finest_tile.center_in_buffer(finest_target);
        let without = |outcome| TileMeasurement::without_measurement(cell, center, outcome);
        // Шум обоих кадров оценён по уровню 0 при построении пирамиды (там фактура мешает оценке меньше всего).
        let target_noise = self.target.tile_noise_sigma(tile_index);
        let single_frame_noise = self.reference.tile_noise_sigma(tile_index);
        // Оценка по одному кадру на мелкой сильной фактуре завышена (фактура принята за шум); вторая ступень
        // приносит оценку по остатку совмещения и берёт меньшую из двух.
        let reference_noise = noise
            .cap_for(tile_index)
            .map_or(single_frame_noise, |cap| cap.min(single_frame_noise));
        let target_texture = assess_tile_texture(
            finest_target,
            &finest_tile,
            noise_at_level(target_noise, self.finest_level),
        );
        if !target_texture.is_usable(self.min_tile_information) {
            return without(MeasurementOutcome::NoTexture(TextureMissingIn::Target));
        }
        if let Some(outcome) = self.reference_texture_problem(
            (finest_reference, finest_target),
            &finest_tile,
            center,
            seed,
            single_frame_noise,
        ) {
            return without(outcome);
        }
        let finest = match self.refine_down_the_pyramid(cell, seed, reference_noise) {
            Ok(finest) => finest,
            Err(TileFlowFailure::LeftTheFrame) => return without(MeasurementOutcome::LeftTheFrame),
            Err(TileFlowFailure::Diverged) => return without(MeasurementOutcome::Unstable(UnstableTile::Diverged)),
        };
        let outcome = match finest.ending {
            LevelEnding::Converged => MeasurementOutcome::Measured {
                offset: finest.flow.offset_buffer_px,
                confidence: target_texture.information,
            },
            LevelEnding::IterationLimitReached => MeasurementOutcome::Unstable(UnstableTile::NotConverged),
            LevelEnding::SystemDegenerate => MeasurementOutcome::Unstable(UnstableTile::Degenerate),
        };
        let residual_noise_base = (noise.measures_residual_noise()
            && matches!(outcome, MeasurementOutcome::Measured { .. }))
        .then(|| residual_noise_sigma(finest_reference, &finest.patch, &finest.flow))
        .flatten()
        .map(|sigma| sigma * 2.0_f64.powi(self.finest_level as i32));
        TileMeasurement {
            cell,
            center,
            outcome,
            used_noise_base: reference_noise,
            residual_noise_base,
        }
    }

    /// Хватает ли фактуры опорному кадру там, куда плитку кладёт подсказка (сдвиг подсказки в центре
    /// плитки в пикселях уровня с учётом начала мозаики обоих кадров, округлённый до пикселя). `None` —
    /// хватает; иначе исход плитки.
    fn reference_texture_problem(
        &self,
        (finest_reference, finest_target): (&LumaLevel, &LumaLevel),
        finest_tile: &TileBounds,
        center: BufferPoint,
        seed: &TargetToReference,
        reference_noise_base: f64,
    ) -> Option<MeasurementOutcome> {
        let (target_u, target_v) = finest_target.buffer_to_index(center);
        let (reference_u, reference_v) = finest_reference.buffer_to_index(seed.map(center));
        let level_shift = |shift: f64| {
            let rounded = shift.round();
            // Нечисловая или гигантская подсказка — плитке в опорном кадре места нет.
            if rounded.is_finite() {
                rounded.clamp(-1e9, 1e9) as isize
            } else {
                isize::MAX / 4
            }
        };
        let (shift_x, shift_y) = (level_shift(reference_u - target_u), level_shift(reference_v - target_v));
        let in_reference = finest_tile.shifted_within(finest_reference, shift_x, shift_y);
        if (in_reference.area() as f64) < MIN_VISIBLE_SHARE * finest_tile.area() as f64 {
            return Some(MeasurementOutcome::LeftTheFrame);
        }
        let reference_texture = assess_tile_texture(
            finest_reference,
            &in_reference,
            noise_at_level(reference_noise_base, self.finest_level),
        );
        (!reference_texture.is_usable(self.min_tile_information * REFERENCE_TEXTURE_SHARE))
            .then_some(MeasurementOutcome::NoTexture(TextureMissingIn::Reference))
    }

    /// От самого грубого уровня к `finest_level`: результат ступени — старт следующей. На грубых
    /// ступенях вырождение и нехватка итераций допустимы (дальше уточнят тонкие); как кончилась
    /// последняя — решает вызывающий.
    fn refine_down_the_pyramid(
        &self,
        cell: TileCell,
        seed: &TargetToReference,
        reference_base_noise: f64,
    ) -> Result<FinestStep, TileFlowFailure> {
        let mut flow = TileFlow::START;
        for level_index in (self.finest_level + 1..=self.coarsest_level).rev() {
            let (reference_level, target_level) = self.level_pair(level_index).ok_or(TileFlowFailure::Diverged)?;
            let patch = TilePatch::build(
                target_level,
                reference_level,
                &TileBounds::of_cell(target_level, self.grid, cell),
                seed,
            );
            let level_noise = noise_at_level(reference_base_noise, level_index);
            flow = refine_on_level(reference_level, &patch, flow, self.limits_per_level, level_noise)?.flow;
        }
        let (reference_level, target_level) = self.level_pair(self.finest_level).ok_or(TileFlowFailure::Diverged)?;
        let patch = TilePatch::build(
            target_level,
            reference_level,
            &TileBounds::of_cell(target_level, self.grid, cell),
            seed,
        );
        let level_noise = noise_at_level(reference_base_noise, self.finest_level);
        let finest = refine_on_level(reference_level, &patch, flow, self.limits_per_level, level_noise)?;
        Ok(FinestStep {
            flow: finest.flow,
            ending: finest.ending,
            patch,
        })
    }

    /// Центр и масштаб нормировки кадра цели для общей подгонки (пиксели буфера).
    fn frame_normalization(&self) -> FrameNormalization {
        let Some(level) = self.target.level(0) else {
            return FrameNormalization {
                center: BufferPoint::new(0.0, 0.0),
                half_extent_px: 1.0,
            };
        };
        let first = level.pixel_center_in_buffer(0, 0);
        let last = level.pixel_center_in_buffer(level.width as usize - 1, level.height as usize - 1);
        let half_extent = 0.5 * f64::from(level.width.max(level.height)) * level.buffer_px_per_pixel;
        FrameNormalization {
            center: BufferPoint::new(0.5 * (first.x + last.x), 0.5 * (first.y + last.y)),
            half_extent_px: half_extent.max(1.0),
        }
    }
}
