//! «Неподвижная камера» для сравнения: куда сетка варпа выбирала бы кадр, если бы корпус не поворачивался.
//!
//! Нужна, чтобы мерить, насколько далеко стабилизатор увёл выборку от «просто кропа»: и числом на кадр
//! ([`crate::StabilizedFrame::grid_shift_max_px`]), и в шейдере варпа (сводка сдвига по точкам кадра).
//! Оба потребителя берут одно отображение — [`StillReference`], — поэтому числа совпадают.

use camera_contract::geometry::PixelSize;

/// Осевое (без поворота) аффинное отображение выхода `[0..1]²` в `uv` источника.
///
/// `uv_источника = out_uv * scale + offset`, покомпонентно, в тех же единицах, что и
/// [`crate::WarpGrid::sensor_uv`]: доли `valid_area` (`(0, 0)` — левый верхний угол, `(1, 1)` — правый
/// нижний). Это то, что дал бы тот же кадр **без поворотов, без rolling shutter и без смещения
/// ограничителя**, но с тем же кропом, автозумом, зумом пользователя и центром кадрирования.
///
/// # Точность
/// Для сеток без поворота (`identity`, кроп без стаба) отображение точное. Для сетки стабилизации оно точное
/// при нулевой дисторсии и центре окна на оптической оси; при смещённом центре зума пользователя или `VA4`
/// настоящая «неподвижная камера» чуть проективна, а отображение — касательная в центре кадра (расхождение
/// растёт к краям окна и входит в сдвиг как постоянная добавка). Радиальная дисторсия тоже не учитывается.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StillReference {
    /// Сколько `uv` источника приходится на весь выход по `(u, v)`: размер окна в долях `valid_area`.
    pub scale: [f32; 2],
    /// `uv` источника, в который отображается левый верхний угол выхода `(0, 0)`.
    pub offset: [f32; 2],
}

impl StillReference {
    /// Отображение для окна с центром `center_uv` и размером `window_uv` (оба — в долях `valid_area`).
    pub(crate) fn from_window(center_uv: [f64; 2], window_uv: [f64; 2]) -> Self {
        Self {
            scale: [window_uv[0] as f32, window_uv[1] as f32],
            offset: [
                (center_uv[0] - 0.5 * window_uv[0]) as f32,
                (center_uv[1] - 0.5 * window_uv[1]) as f32,
            ],
        }
    }

    /// `uv` источника, в который отображается точка выхода `out_uv ∈ [0..1]²`.
    #[must_use]
    pub fn map(self, out_uv: [f64; 2]) -> [f64; 2] {
        [
            out_uv[0] * f64::from(self.scale[0]) + f64::from(self.offset[0]),
            out_uv[1] * f64::from(self.scale[1]) + f64::from(self.offset[1]),
        ]
    }
}

/// Наибольший сдвиг узла сетки от отображения `reference`, пиксели источника.
///
/// Узлы идут по строкам, `cols × rows`; узел `(ix, iy)` стоит в точке выхода
/// `(ix / (cols − 1), iy / (rows − 1))`. Сдвиг одного узла — длина разности его `uv` и `uv` «неподвижной
/// камеры», переведённая в пиксели через размер `valid_size`. Узлов достаточно: внутри ячейки положение
/// билинейно, а отображение `reference` аффинно, поэтому сдвиг внутри ячейки — билинейная векторная функция
/// и наибольшей длины достигает в вершинах.
pub(crate) fn max_shift_px(
    sensor_uv: &[[f32; 2]],
    cols: usize,
    rows: usize,
    valid_size: PixelSize,
    reference: StillReference,
) -> f64 {
    let (width_px, height_px) = (f64::from(valid_size.width), f64::from(valid_size.height));
    let mut largest = 0.0_f64;
    for (index, node) in sensor_uv.iter().enumerate() {
        let (ix, iy) = (index % cols, index / cols);
        let out_uv = [ix as f64 / (cols - 1) as f64, iy as f64 / (rows - 1) as f64];
        let [ref_u, ref_v] = reference.map(out_uv);
        let shift = ((f64::from(node[0]) - ref_u) * width_px).hypot((f64::from(node[1]) - ref_v) * height_px);
        largest = largest.max(shift);
    }
    largest
}

#[cfg(test)]
mod tests {
    use camera_contract::geometry::PixelRect;

    use super::*;
    use crate::config::{GridDimensions, RadialDistortion};
    use crate::warp_grid::WarpGrid;

    const VALID: PixelRect = PixelRect {
        left: 0,
        top: 0,
        size: PixelSize::new(4096, 3072),
    };

    #[test]
    fn identity_and_crop_grids_are_their_own_still_camera() {
        let output = PixelSize::new(3840, 2160);
        let identity = WarpGrid::identity(GridDimensions::default(), VALID, output, RadialDistortion::None);
        let crop_rect = PixelRect {
            left: 1024,
            top: 768,
            size: PixelSize::new(2048, 1536),
        };
        let cropped = WarpGrid::from_crop_rect(
            GridDimensions::default(),
            VALID,
            crop_rect,
            output,
            RadialDistortion::None,
        );
        for grid in [&identity, &cropped] {
            assert!(
                grid.max_shift_from_still_px() < 1e-3,
                "{}",
                grid.max_shift_from_still_px()
            );
        }
        // Окно кропа `2048×1152` вокруг `(2048, 1536)` в долях сенсора: размер и угол выхода `(0, 0)`.
        let reference = cropped.still_reference();
        assert!((f64::from(reference.scale[0]) - 0.5).abs() < 1e-7);
        assert!((f64::from(reference.scale[1]) - 1152.0 / 3072.0).abs() < 1e-7);
        assert!((f64::from(reference.offset[0]) - 0.25).abs() < 1e-7);
        assert!((f64::from(reference.offset[1]) - (1536.0 - 576.0) / 3072.0).abs() < 1e-7);
    }

    #[test]
    fn shift_is_the_distance_to_the_reference_in_source_pixels() {
        let reference = StillReference::from_window([0.5, 0.5], [1.0, 1.0]);
        // Сетка `2×2` с одним узлом, сдвинутым на `0.01` по `u` и `0.02` по `v` от «неподвижной камеры».
        let nodes = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.02]];
        let shift = max_shift_px(&nodes, 2, 2, PixelSize::new(1000, 500), reference);
        assert!((shift - 0.02 * 500.0).abs() < 1e-4, "{shift}");
        let diagonal = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.03, 1.04]];
        let shift = max_shift_px(&diagonal, 2, 2, PixelSize::new(1000, 500), reference);
        assert!((shift - (30.0_f64).hypot(20.0)).abs() < 1e-3, "{shift}");
    }
}
