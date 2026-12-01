//! Уточнение сдвига одной плитки по Лукасу–Канаде (Гаусс–Ньютон) вместе с яркостной поправкой.
//!
//! Модель: яркость плитки цели `T(p)` ≈ `g(p) · R(q(p) + δ) + bias`, где `R` — опорный кадр,
//! `q(p) = подсказка.map(p)` — где точка цели должна быть по подсказке, `δ` — искомый сдвиг плитки
//! (общий для всех её пикселей), `bias` — смещение яркости, а `g(p) = gain + ramp_x·ξ + ramp_y·η` —
//! усиление, которое может плавно меняться по плитке (`ξ`, `η` — положение в плитке от −1 до 1).
//!
//! Зачем поправка. Мерцание света и сдвиг экспозиции между кадрами не должны приниматься за движение:
//! без неё общий множитель 1,2 «тянул» бы плитку к более яркому краю фактуры. А мерцание при rolling
//! shutter даёт яркостные полосы по строкам — внутри плитки это плавный наклон усиления. Он опасен
//! именно из-за большой постоянной составляющей кадра: наклон × постоянная выглядит как градиент и
//! смещает оценку сдвига на пиксели. Поэтому наклон усиления (`ramp_*`) — полноправные параметры.
//!
//! Шум опорного кадра и «залипание» на долях пикселя. Билинейное чтение сглаживает шум опорного кадра
//! тем сильнее, чем ближе сдвиг к половине пикселя (дисперсия шума в точке — `σ²·W`, где
//! `W = ((1−f)²+f²)` по каждой оси). Остаток поэтому «выгоднее» при долях около 0,5, и без поправки
//! оценка липнет к таким долям: на шумных кадрах ошибка достигала долей пикселя. Поправка — вычесть
//! из градиента стоимости математическое ожидание шумовой добавки (`½·g²·σ²·dW/dδ` по сдвигу и
//! `g·σ²·W·φ` по параметрам усиления). Для этого нужен шум опорного кадра на уровне ступени.
//!
//! Один вызов `refine_on_level` — одна ступень пирамиды: фиксированное число итераций с ранним
//! остановом. Плитка не читает ничего, кроме своих пикселей цели и опорного уровня, — её можно
//! считать параллельно с остальными (на GPU — одной рабочей группой). Чем кончилась ступень
//! (сошлась, упёрлась в число итераций, система вырождена), возвращается явно: «не измерилась» не
//! должно выглядеть как «измерена, сдвиг такой-то».

use crate::transform::TargetToReference;

use super::LumaLevel;
use super::linear_solve::solve_normal_equations;
use super::sampling::LevelSample;
use super::tile_grid::TileBounds;

/// Один шаг не может сдвинуть плитку дальше этого (в пикселях уровня). Захват пирамиды — порядка
/// пары пикселей грубого уровня; больший шаг означает, что линеаризация уже не работает, и без
/// ограничения Гаусс–Ньютон перепрыгивал бы на соседний период фактуры.
pub(super) const MAX_STEP_LEVEL_PX: f64 = 2.0;

/// Допустимая доля пикселей плитки, чьи опорные точки попали за край опорного кадра.
/// Больше — «плитка уехала за край»: мерить по остатку честно нельзя.
pub(super) const MIN_VISIBLE_SHARE: f64 = 0.5;

/// Правдоподобный диапазон усиления яркости плитки. Вне него плитка принимает за «сдвиг
/// экспозиции» что-то другое (например, закрытый объектив или пересвет) — считаем её разошедшейся.
pub(super) const GAIN_RANGE: (f64, f64) = (0.25, 4.0);

/// Для нормального распределения медиана модуля = 0,6745·σ, то есть σ = 1,4826·медиана.
const MEDIAN_ABS_TO_SIGMA: f64 = 1.4826;

/// Дисперсия второй разности `I(x−1) − 2I(x) + I(x+1)` белого шума в долях `σ²` (1 + 4 + 1).
const WHITE_SECOND_DIFFERENCE_GAIN: f64 = 6.0;

/// Меньше стольких вторых разностей в плитке — оценка шума по остатку ненадёжна.
const MIN_NOISE_SAMPLES: usize = 64;

/// Найденное для плитки: сдвиг в пикселях буфера и яркостная поправка.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TileFlow {
    /// Поправка поверх подсказки: опорная точка = `подсказка.map(p) + offset`.
    pub offset_buffer_px: (f64, f64),
    pub brightness: BrightnessModel,
}

impl TileFlow {
    /// Начальное состояние: без сдвига и без яркостной поправки.
    pub(super) const START: Self = Self {
        offset_buffer_px: (0.0, 0.0),
        brightness: BrightnessModel::IDENTITY,
    };
}

/// Яркостная поправка плитки (см. шапку файла).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BrightnessModel {
    /// Усиление в середине плитки.
    pub gain: f64,
    pub bias: f64,
    /// Наклон усиления поперёк плитки: на краю (`ξ = ±1`) усиление отличается на столько.
    pub ramp_x: f64,
    pub ramp_y: f64,
}

impl BrightnessModel {
    pub(super) const IDENTITY: Self = Self {
        gain: 1.0,
        bias: 0.0,
        ramp_x: 0.0,
        ramp_y: 0.0,
    };

    /// Усиление в точке плитки с нормированными координатами `(ξ, η)`.
    pub(super) fn gain_at(&self, xi: f64, eta: f64) -> f64 {
        self.gain + self.ramp_x * xi + self.ramp_y * eta
    }

    /// Нет ли нереальных значений: усиление у середины и у всех краёв плитки должно лежать в диапазоне.
    fn is_plausible(&self) -> bool {
        let spread = self.ramp_x.abs() + self.ramp_y.abs();
        let finite = self.gain.is_finite() && self.bias.is_finite() && spread.is_finite();
        finite && (self.gain - spread) >= GAIN_RANGE.0 && (self.gain + spread) <= GAIN_RANGE.1
    }
}

/// Почему ступень прервана и плитку дальше уточнять нельзя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TileFlowFailure {
    /// Слишком большая часть плитки по подсказке и сдвигу лежит за краем опорного кадра.
    LeftTheFrame,
    /// Сдвиг ушёл дальше плитки, усиление нереально или числа стали нечисловыми.
    Diverged,
}

/// Чем кончилась ступень, которая не прервалась.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LevelEnding {
    /// Последний шаг меньше порога сходимости или плитка встала посередине качания вокруг излома
    /// (см. `MAX_SETTLING_OSCILLATION_LEVEL_PX`).
    Converged,
    /// Итерации кончились, а шаг всё ещё не меньше порога.
    IterationLimitReached,
    /// Нормальные уравнения вырождены (нет информации по какому-то направлению): шаг не сделан,
    /// осталось то, что пришло со ступени выше.
    SystemDegenerate,
}

/// Итог ступени: где плитка сейчас и чем ступень кончилась.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct LevelRefinement {
    pub flow: TileFlow,
    pub ending: LevelEnding,
}

/// Ограничения итераций одной ступени.
#[derive(Debug, Clone, Copy)]
pub(super) struct FlowIterationLimits {
    pub max_iterations: u32,
    /// Шаг меньше этого (пиксели уровня) — сошлись.
    pub convergence_level_px: f64,
}

/// Число параметров: сдвиг (2), усиление, смещение, наклон усиления (2).
const PARAMETER_COUNT: usize = 6;

/// Пиксели плитки цели на одном уровне с готовыми опорными точками по подсказке. Строится один раз
/// на ступень и служит и уточнению, и оценке шума по остатку.
pub(super) struct TilePatch {
    /// Ширина и высота плитки в пикселях уровня (пиксели лежат по строкам).
    width: usize,
    height: usize,
    /// Пикселей буфера в пикселе уровня: перевод сдвига «буфер ↔ уровень».
    buffer_px_per_pixel: f64,
    /// Яркость цели.
    target_values: Vec<f32>,
    /// Опорная точка по подсказке в индексных координатах опорного уровня (до прибавления сдвига).
    reference_base: Vec<(f64, f64)>,
    /// Положение пикселя в плитке, нормированное от −1 до 1: `(ξ, η)`.
    normalized_position: Vec<(f64, f64)>,
}

impl TilePatch {
    /// Собирает плитку `tile` уровня цели; опорные точки — по подсказке `seed` в координатах
    /// `reference_level` (центры пикселей переводятся через начало мозаики каждого кадра).
    pub(super) fn build(
        target_level: &LumaLevel,
        reference_level: &LumaLevel,
        tile: &TileBounds,
        seed: &TargetToReference,
    ) -> Self {
        let width = target_level.width as usize;
        let capacity = tile.width() * tile.height();
        let mut target_values = Vec::with_capacity(capacity);
        let mut reference_base = Vec::with_capacity(capacity);
        let mut normalized_position = Vec::with_capacity(capacity);
        let (half_width, half_height) = (tile.width() as f64 * 0.5, tile.height() as f64 * 0.5);
        for y in tile.y_start..tile.y_end {
            for x in tile.x_start..tile.x_end {
                let buffer_point = target_level.pixel_center_in_buffer(x, y);
                reference_base.push(reference_level.buffer_to_index(seed.map(buffer_point)));
                target_values.push(target_level.pixels[y * width + x]);
                normalized_position.push((
                    ((x - tile.x_start) as f64 + 0.5 - half_width) / half_width,
                    ((y - tile.y_start) as f64 + 0.5 - half_height) / half_height,
                ));
            }
        }
        Self {
            width: tile.width(),
            height: tile.height(),
            buffer_px_per_pixel: target_level.buffer_px_per_pixel,
            target_values,
            reference_base,
            normalized_position,
        }
    }

    /// Пиксели плитки: яркость цели, опорная точка по подсказке, нормированное положение.
    fn pixels(&self) -> impl Iterator<Item = (f32, (f64, f64), (f64, f64))> + '_ {
        self.target_values
            .iter()
            .zip(&self.reference_base)
            .zip(&self.normalized_position)
            .map(|((&value, &base), &position)| (value, base, position))
    }

    /// Сдвиг из пикселей буфера в пиксели уровня.
    fn offset_in_level(&self, offset_buffer_px: (f64, f64)) -> (f64, f64) {
        (
            offset_buffer_px.0 / self.buffer_px_per_pixel,
            offset_buffer_px.1 / self.buffer_px_per_pixel,
        )
    }
}

/// Нормальные уравнения одной итерации: `JᵀJ`, `Jᵀe` и число видимых пикселей.
struct GaussNewtonSystem {
    hessian: [[f64; PARAMETER_COUNT]; PARAMETER_COUNT],
    gradient: [f64; PARAMETER_COUNT],
    visible_pixels: usize,
}

/// Одна ступень пирамиды: уточняет `start` по плитке `patch` и опорному уровню `reference_level`.
pub(super) fn refine_on_level(
    reference_level: &LumaLevel,
    patch: &TilePatch,
    start: TileFlow,
    limits: FlowIterationLimits,
    reference_noise_sigma: f64,
) -> Result<LevelRefinement, TileFlowFailure> {
    // Дальше сдвиг не может уйти за размер плитки (но не меньше захвата одного шага).
    let max_offset_level_px = (patch.width.min(patch.height) as f64).max(MAX_STEP_LEVEL_PX);
    let mut offset_level = patch.offset_in_level(start.offset_buffer_px);
    let mut brightness = start.brightness;
    let mut ending = LevelEnding::IterationLimitReached;
    let mut previous_update: Option<[f64; PARAMETER_COUNT]> = None;
    let mut last_reversed = false;
    for _ in 0..limits.max_iterations {
        let system = accumulate_system(patch, reference_level, offset_level, brightness, reference_noise_sigma);
        if (system.visible_pixels as f64) < MIN_VISIBLE_SHARE * patch.target_values.len() as f64 {
            return Err(TileFlowFailure::LeftTheFrame);
        }
        // Вырождение: шага нет. Решать, годится ли пришедшее сверху, — вызывающему (на грубом уровне
        // без фактуры — да, на последнем уровне — нет: там это «не измерилась»).
        let Some(update) = solve_update(&system) else {
            ending = LevelEnding::SystemDegenerate;
            break;
        };
        let update = clamp_step(update);
        let settles_between_two_points =
            previous_update.is_some_and(|previous| steps_cancel(&previous, &update, limits));
        // Разворот сдвига вокруг излома поправки шума (бэклог 15): гасим шаг вдвое, чтобы быстрее
        // сесть в точку равновесия; монотонный дрейф без разворота не демпфируется.
        let reversed = previous_update.is_some_and(|previous| previous[0] * update[0] + previous[1] * update[1] < 0.0);
        // Качание вокруг излома: шаг возвращает плитку туда, откуда пришёл прошлый. Точка равновесия —
        // посередине между двумя состояниями, туда и ставим.
        let applied = if settles_between_two_points || reversed {
            update.map(|value| value * 0.5)
        } else {
            update
        };
        last_reversed = reversed;
        offset_level = (offset_level.0 + applied[0], offset_level.1 + applied[1]);
        brightness = BrightnessModel {
            gain: brightness.gain + applied[2],
            bias: brightness.bias + applied[3],
            ramp_x: brightness.ramp_x + applied[4],
            ramp_y: brightness.ramp_y + applied[5],
        };
        ensure_plausible(offset_level, &brightness, max_offset_level_px)?;
        if settles_between_two_points || applied[0].hypot(applied[1]) < limits.convergence_level_px {
            ending = LevelEnding::Converged;
            break;
        }
        previous_update = Some(applied);
    }
    // Итерации кончились, но плитка разворачивалась и лишь качается в узких пределах (бэклог 15):
    // ставим её посередине последнего шага. Монотонный дрейф без разворота честно остаётся «не сошлась».
    if ending == LevelEnding::IterationLimitReached
        && last_reversed
        && let Some(last) = previous_update
        && last[0].hypot(last[1]) <= MAX_SETTLING_OSCILLATION_LEVEL_PX
    {
        offset_level = (offset_level.0 - 0.5 * last[0], offset_level.1 - 0.5 * last[1]);
        brightness = BrightnessModel {
            gain: brightness.gain - 0.5 * last[2],
            bias: brightness.bias - 0.5 * last[3],
            ramp_x: brightness.ramp_x - 0.5 * last[4],
            ramp_y: brightness.ramp_y - 0.5 * last[5],
        };
        ending = LevelEnding::Converged;
    }
    Ok(LevelRefinement {
        flow: TileFlow {
            offset_buffer_px: (
                offset_level.0 * patch.buffer_px_per_pixel,
                offset_level.1 * patch.buffer_px_per_pixel,
            ),
            brightness,
        },
        ending,
    })
}

/// Суммирует `JᵀJ` и `Jᵀe` по видимым пикселям плитки. Остаток `e = g·R + bias − T`,
/// параметры `[dx, dy, gain, bias, ramp_x, ramp_y]`, строка якобиана `[g·Rx, g·Ry, R, 1, R·ξ, R·η]`.
fn accumulate_system(
    patch: &TilePatch,
    reference_level: &LumaLevel,
    offset_level: (f64, f64),
    brightness: BrightnessModel,
    reference_noise_sigma: f64,
) -> GaussNewtonSystem {
    let mut system = GaussNewtonSystem {
        hessian: [[0.0; PARAMETER_COUNT]; PARAMETER_COUNT],
        gradient: [0.0; PARAMETER_COUNT],
        visible_pixels: 0,
    };
    for (target_value, (base_u, base_v), (xi, eta)) in patch.pixels() {
        // Пиксель вне опорного кадра в сумму не входит (а не читается нулём).
        let Some(sample) = reference_level.sample_bilinear(base_u + offset_level.0, base_v + offset_level.1) else {
            continue;
        };
        let gain = brightness.gain_at(xi, eta);
        let residual = gain * sample.value + brightness.bias - f64::from(target_value);
        let jacobian = [
            gain * sample.gradient_u,
            gain * sample.gradient_v,
            sample.value,
            1.0,
            sample.value * xi,
            sample.value * eta,
        ];
        for row in 0..PARAMETER_COUNT {
            system.gradient[row] += jacobian[row] * residual;
            for column in row..PARAMETER_COUNT {
                system.hessian[row][column] += jacobian[row] * jacobian[column];
            }
        }
        system.visible_pixels += 1;
        remove_reference_noise_bias(&mut system.gradient, &sample, gain, (xi, eta), reference_noise_sigma);
    }
    // Нижний треугольник — зеркало верхнего.
    for row in 1..PARAMETER_COUNT {
        for column in 0..row {
            system.hessian[row][column] = system.hessian[column][row];
        }
    }
    system
}

/// Вес шума билинейного чтения по одной оси при доле `f`: `(1−f)² + f²` (сумма квадратов весов).
fn interpolation_noise_weight(fraction: f64) -> f64 {
    (1.0 - fraction).powi(2) + fraction.powi(2)
}

/// Вычитает из градиента стоимости ожидаемую шумовую добавку одного пикселя (см. шапку файла).
fn remove_reference_noise_bias(
    gradient: &mut [f64; PARAMETER_COUNT],
    sample: &LevelSample,
    gain: f64,
    position: (f64, f64),
    noise_sigma: f64,
) {
    let noise_variance = noise_sigma * noise_sigma;
    let weight_u = interpolation_noise_weight(sample.fraction_u);
    let weight_v = interpolation_noise_weight(sample.fraction_v);
    // Производная веса по доле: d/df [(1−f)² + f²] = 4f − 2.
    let slope_u = 4.0 * sample.fraction_u - 2.0;
    let slope_v = 4.0 * sample.fraction_v - 2.0;
    gradient[0] -= 0.5 * gain * gain * noise_variance * slope_u * weight_v;
    gradient[1] -= 0.5 * gain * gain * noise_variance * slope_v * weight_u;
    let gain_noise = gain * noise_variance * weight_u * weight_v;
    gradient[2] -= gain_noise;
    gradient[4] -= gain_noise * position.0;
    gradient[5] -= gain_noise * position.1;
}

/// Шаг Гаусса–Ньютона: решение `JᵀJ·Δ = −Jᵀe`.
fn solve_update(system: &GaussNewtonSystem) -> Option<[f64; PARAMETER_COUNT]> {
    let negative_gradient = system.gradient.map(|value| -value);
    solve_normal_equations(&system.hessian, &negative_gradient)
}

/// Наибольший размах качания (пиксели уровня), которое ещё считается «сошлась к излому» (бэклог 15:
/// сужено с 0,25 до 0,10 при обязательном развороте направления и половинном демпфировании). Поправка
/// шума опорного кадра делает стоимость изломанной в целых долях пикселя (вес шума `W(f)` там максимален),
/// и Гаусс–Ньютон с гладким гессианом качается вокруг излома с периодом 2: на синтетике размах
/// 0,01–0,05 пикселя уровня. Качание шире 0,10 пикселя уровня или монотонный дрейф — не излом.
pub(super) const MAX_SETTLING_OSCILLATION_LEVEL_PX: f64 = 0.10;

/// Шаг `update` почти точно отменяет прошлый шаг `previous` (их сумма по сдвигу меньше порога
/// сходимости), а сам невелик: плитка качается между двумя точками вокруг излома стоимости.
fn steps_cancel(
    previous: &[f64; PARAMETER_COUNT],
    update: &[f64; PARAMETER_COUNT],
    limits: FlowIterationLimits,
) -> bool {
    let sum_length = (previous[0] + update[0]).hypot(previous[1] + update[1]);
    let swing = update[0].hypot(update[1]);
    sum_length < limits.convergence_level_px && swing <= MAX_SETTLING_OSCILLATION_LEVEL_PX
}

/// Ограничивает длину шага по сдвигу, сохраняя направление всего шага (включая яркость).
fn clamp_step(update: [f64; PARAMETER_COUNT]) -> [f64; PARAMETER_COUNT] {
    let shift_length = update[0].hypot(update[1]);
    if shift_length <= MAX_STEP_LEVEL_PX {
        return update;
    }
    let shrink = MAX_STEP_LEVEL_PX / shift_length;
    update.map(|value| value * shrink)
}

/// Отбраковка разошедшегося уточнения.
fn ensure_plausible(
    offset_level: (f64, f64),
    brightness: &BrightnessModel,
    max_offset_level_px: f64,
) -> Result<(), TileFlowFailure> {
    let offset_is_finite = offset_level.0.is_finite() && offset_level.1.is_finite();
    let offset_is_sane = offset_level.0.hypot(offset_level.1) <= max_offset_level_px;
    if offset_is_finite && offset_is_sane && brightness.is_plausible() {
        Ok(())
    } else {
        Err(TileFlowFailure::Diverged)
    }
}

/// Дисперсия второй разности (вдоль оси с долей `along`) билинейно прочитанного белого шума, в долях
/// `σ²`. Вдоль оси чтение смешивает соседей с весами `(1−f, f)`, и вторая разность получает четыре
/// коэффициента `(1−f), (3f−2), (1−3f), f`; поперёк — лишь вес `W(f) = (1−f)² + f²`.
/// При `f = 0` это `6` (белый шум), при `f = 0,5` — `1 · 0,5`: в 12 раз меньше.
fn interpolated_second_difference_gain(along: f64, across: f64) -> f64 {
    let along_gain = (1.0 - along).powi(2) + (3.0 * along - 2.0).powi(2) + (1.0 - 3.0 * along).powi(2) + along.powi(2);
    along_gain * interpolation_noise_weight(across)
}

/// Остаток пикселя плитки и доли билинейного чтения в нём (`None` — опорная точка вне кадра).
#[derive(Debug, Clone, Copy)]
struct ResidualPixel {
    residual: f64,
    fraction_u: f64,
    fraction_v: f64,
}

/// Шум опорного кадра на уровне ступени по остатку совмещённой плитки.
///
/// Остаток `e = g·R + bias − T` содержит шум обоих кадров, а плавные ошибки (остаточная неточность
/// сдвига, яркости) вторые разности `e(x−1) − 2e(x) + e(x+1)` почти убирают. Шум цели в ней —
/// белый (`6σ²`), а шум опорного кадра прочитан билинейно и сглажен (`g²σ²·K(f)·W(f⊥)`, см.
/// [`interpolated_second_difference_gain`]). При равном шуме кадров ожидание `E[d²] = σ²(6 + g²KW)`
/// известно точно для каждого пикселя (доли чтения известны), поэтому каждая разность делится на свой
/// множитель, а `σ = 1,4826·медиана|d/√(6 + g²KW)|`. Прежняя формула делила на одно `√(6(1+g²))` и при
/// доле 0,5 занижала σ в 1,36 раза.
///
/// В отличие от оценки по одному кадру, фактура здесь вычтена вместе с опорным кадром: даже на мелкой
/// сильной фактуре остаётся только шум. `None` — слишком мало видимых пикселей.
pub(super) fn residual_noise_sigma(reference_level: &LumaLevel, patch: &TilePatch, flow: &TileFlow) -> Option<f64> {
    let offset_level = patch.offset_in_level(flow.offset_buffer_px);
    let residuals: Vec<Option<ResidualPixel>> = patch
        .pixels()
        .map(|(target_value, (base_u, base_v), (xi, eta))| {
            let sample = reference_level.sample_bilinear(base_u + offset_level.0, base_v + offset_level.1)?;
            Some(ResidualPixel {
                residual: flow.brightness.gain_at(xi, eta) * sample.value + flow.brightness.bias
                    - f64::from(target_value),
                fraction_u: sample.fraction_u,
                fraction_v: sample.fraction_v,
            })
        })
        .collect();
    let normalized = normalized_second_differences(&residuals, patch.width, patch.height, flow.brightness.gain);
    robust_sigma_of_normalized(normalized)
}

/// Вторые разности остатка по обеим осям, каждая поделена на `√(ожидаемая дисперсия / σ²)`.
fn normalized_second_differences(
    residuals: &[Option<ResidualPixel>],
    width: usize,
    height: usize,
    gain: f64,
) -> Vec<f32> {
    let gain_squared = gain * gain;
    let mut normalized = Vec::with_capacity(2 * width * height);
    for y in 1..height.saturating_sub(1) {
        for x in 1..width.saturating_sub(1) {
            let at = |column: usize, row: usize| residuals[row * width + column];
            let (Some(center), Some(left), Some(right), Some(above), Some(below)) =
                (at(x, y), at(x - 1, y), at(x + 1, y), at(x, y - 1), at(x, y + 1))
            else {
                continue;
            };
            let (fraction_u, fraction_v) = (center.fraction_u, center.fraction_v);
            let along_x = WHITE_SECOND_DIFFERENCE_GAIN
                + gain_squared * interpolated_second_difference_gain(fraction_u, fraction_v);
            let along_y = WHITE_SECOND_DIFFERENCE_GAIN
                + gain_squared * interpolated_second_difference_gain(fraction_v, fraction_u);
            let difference_x = left.residual - 2.0 * center.residual + right.residual;
            let difference_y = above.residual - 2.0 * center.residual + below.residual;
            normalized.push((difference_x.abs() / along_x.sqrt()) as f32);
            normalized.push((difference_y.abs() / along_y.sqrt()) as f32);
        }
    }
    normalized
}

/// σ по медиане модулей нормированных разностей; `None`, если их мало.
fn robust_sigma_of_normalized(mut normalized: Vec<f32>) -> Option<f64> {
    if normalized.len() < MIN_NOISE_SAMPLES {
        return None;
    }
    let middle = normalized.len() / 2;
    let (_, median, _) = normalized.select_nth_unstable_by(middle, f32::total_cmp);
    Some(MEDIAN_ABS_TO_SIGMA * f64::from(*median))
}

#[cfg(test)]
#[path = "tile_flow_tests.rs"]
mod tile_flow_tests;
