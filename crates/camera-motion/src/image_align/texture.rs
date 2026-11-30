//! Хватает ли плитке фактуры, чтобы мерить сдвиг.
//!
//! Сдвиг плитки определяется матрицей структуры `S = среднее [gx², gx·gy; gx·gy, gy²]` (градиенты
//! яркости по плитке). Если вдоль какого-то направления градиентов нет («пустая стена», «край без
//! поперечной фактуры»), сдвиг вдоль него не определён. Мерило — наименьшее собственное число `λ`.
//!
//! Но «мало» — относительно чего? Ответ: относительно шума. Дисперсия оценки сдвига плитки из `N`
//! пикселей — примерно `σ² / (N·λ)`, поэтому берём «информацию» `N·λ / σ²` и требуем, чтобы она была
//! не меньше порога. Так одинаково честно решаются и тёмная шумная сцена, и яркая чистая.
//!
//! Шум `σ` оцениваем устойчиво по самой плитке на УРОВНЕ 0 (там сигнал по соседним пикселям меняется
//! меньше всего, а шум крупнее всего — оценка наименее загрязнена фактурой), а на других уровнях берём
//! `σ/2^уровень`: среднее 2×2 независимых пикселей уменьшает белый шум вдвое. Оценка: вторые разности `I(x−1) − 2·I(x) + I(x+1)` убирают
//! плавный сигнал (в том числе любой линейный градиент), а для белого шума их дисперсия ровно `6σ²`.
//! Берём медиану модулей (MAD): редкие резкие детали на неё почти не влияют. Если фактура сильная и
//! везде, оценка завысится, а решение станет осторожнее — безопасная сторона ошибки.

use super::LumaLevel;
use super::tile_grid::TileBounds;

/// Для нормального распределения медиана модуля = 0,6745·σ, то есть σ = 1,4826·медиана.
const MEDIAN_ABS_TO_SIGMA: f64 = 1.4826;

/// Дисперсия второй разности белого шума в долях `σ²` (коэффициенты 1, −2, 1: 1 + 4 + 1).
const SECOND_DIFFERENCE_VARIANCE_GAIN: f64 = 6.0;

/// Дисперсия центральной разности `(I(x+1) − I(x−1))/2` для белого шума в долях `σ²` (2·σ²/4).
/// Её надо вычесть из `λ`: иначе плоская шумная плитка выглядела бы «с фактурой».
const CENTRAL_GRADIENT_NOISE_GAIN: f64 = 0.5;

/// Нижняя граница оценки шума на уровне 0: отсчёты целые, значит ошибка округления есть всегда
/// (1/√12 на отсчёт, в сумме четырёх — вдвое больше). Без неё идеально ровная плитка дала бы
/// `σ = 0` и деление нуля на нуль.
pub(super) const NOISE_FLOOR: f64 = 0.58;

/// Результат оценки фактуры плитки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct TextureReport {
    /// Оценка шума плитки, единицы яркости уровня.
    pub noise_sigma: f64,
    /// Наименьшее собственное число матрицы структуры за вычетом шумовой добавки (не меньше нуля).
    pub min_eigenvalue: f64,
    /// `N·λ / σ²`: чем больше, тем точнее мерится сдвиг.
    pub information: f64,
}

impl TextureReport {
    /// Плитка годится для измерения сдвига: информации не меньше порога из настроек
    /// (`ImageAlignConfig::min_tile_information`). Порог с запасом выше шумовых колебаний самой
    /// оценки `λ` на плоской плитке (они порядка 0,004·σ²·N), поэтому плоская плитка не проходит.
    pub(super) fn is_usable(&self, min_information: f64) -> bool {
        self.information >= min_information
    }
}

/// Накопленные суммы по плитке, из которых получается отчёт.
struct StructureSums {
    xx: f64,
    xy: f64,
    yy: f64,
    count: usize,
}

/// Шум плитки на уровне `level_index`, если на уровне 0 он равен `base_sigma` (белый шум, среднее 2×2).
pub(super) fn noise_at_level(base_sigma: f64, level_index: usize) -> f64 {
    base_sigma / 2.0_f64.powi(level_index as i32)
}

/// Оценивает фактуру плитки при известном шуме уровня. Края плитки (1 пиксель) не берутся: у них нет
/// соседей для разностей. Плитка меньше 3×3 даёт нулевую информацию (негодна).
pub(super) fn assess_tile_texture(level: &LumaLevel, tile: &TileBounds, noise_sigma: f64) -> TextureReport {
    let sums = accumulate_structure(level, tile);
    if sums.count == 0 {
        return TextureReport {
            noise_sigma,
            min_eigenvalue: 0.0,
            information: 0.0,
        };
    }

    let count = sums.count as f64;
    let (xx, xy, yy) = (sums.xx / count, sums.xy / count, sums.yy / count);
    let half_trace = 0.5 * (xx + yy);
    let half_spread = (0.25 * (xx - yy).powi(2) + xy * xy).sqrt();
    let noise_bias = CENTRAL_GRADIENT_NOISE_GAIN * noise_sigma * noise_sigma;
    let min_eigenvalue = (half_trace - half_spread - noise_bias).max(0.0);
    let information = count * min_eigenvalue / (noise_sigma * noise_sigma);
    TextureReport {
        noise_sigma,
        min_eigenvalue,
        information,
    }
}

/// Устойчивая оценка шума плитки на уровне 0 (см. шапку файла).
pub(super) fn estimate_base_noise_sigma(base_level: &LumaLevel, tile: &TileBounds) -> f64 {
    let width = base_level.width as usize;
    let pixels = &base_level.pixels;
    let mut second_differences: Vec<f32> = Vec::with_capacity(2 * tile.width() * tile.height());
    if tile.width() >= 3 && tile.height() >= 3 {
        for y in tile.y_start + 1..tile.y_end - 1 {
            for x in tile.x_start + 1..tile.x_end - 1 {
                let here = pixels[y * width + x];
                second_differences.push((pixels[y * width + x - 1] - 2.0 * here + pixels[y * width + x + 1]).abs());
                second_differences.push((pixels[(y - 1) * width + x] - 2.0 * here + pixels[(y + 1) * width + x]).abs());
            }
        }
    }
    robust_noise_sigma(&mut second_differences)
}

/// Проход по внутренности плитки: суммы произведений градиентов.
fn accumulate_structure(level: &LumaLevel, tile: &TileBounds) -> StructureSums {
    let width = level.width as usize;
    let pixels = &level.pixels;
    let mut sums = StructureSums {
        xx: 0.0,
        xy: 0.0,
        yy: 0.0,
        count: 0,
    };
    if tile.width() < 3 || tile.height() < 3 {
        return sums;
    }
    for y in tile.y_start + 1..tile.y_end - 1 {
        for x in tile.x_start + 1..tile.x_end - 1 {
            let (left, right) = (pixels[y * width + x - 1], pixels[y * width + x + 1]);
            let (above, below) = (pixels[(y - 1) * width + x], pixels[(y + 1) * width + x]);
            let gradient_x = f64::from(right - left) * 0.5;
            let gradient_y = f64::from(below - above) * 0.5;
            sums.xx += gradient_x * gradient_x;
            sums.xy += gradient_x * gradient_y;
            sums.yy += gradient_y * gradient_y;
            sums.count += 1;
        }
    }
    sums
}

/// Шум по медиане модулей вторых разностей (см. шапку файла).
fn robust_noise_sigma(second_differences: &mut [f32]) -> f64 {
    if second_differences.is_empty() {
        return NOISE_FLOOR;
    }
    let middle = second_differences.len() / 2;
    let (_, median, _) = second_differences.select_nth_unstable_by(middle, f32::total_cmp);
    let sigma = MEDIAN_ABS_TO_SIGMA * f64::from(*median) / SECOND_DIFFERENCE_VARIANCE_GAIN.sqrt();
    sigma.max(NOISE_FLOOR)
}
