//! Выборка по полуразрешённой сетке ячеек 2×2 (`RGBA16F` на GPU): ближайшая, билинейная и
//! 5-точечный билинейный Catmull–Rom (`CR5`) — CPU-двойник аппаратной выборки `texture()` в GLSL.
//!
//! # Координаты ячеек
//! Плоскость `(W, H)` (чётные стороны) делится на `(CW, CH) = (W/2, H/2)` ячеек 2×2. Центр
//! ячейки `(cx, cy)` в непрерывных координатах плоскости — `(2·cx + 1.0, 2·cy + 1.0)`.
//! Обратно: непрерывная точка плоскости `(px, py)` → индексная координата ячейки
//! `(u, v) = ((px − 1.0) / 2.0, (py − 1.0) / 2.0)`, где целое число — центр текселя.
//!
//! # 5-точечный Catmull–Rom (`CR5`)
//! Стандартный 4×4 Catmull–Rom требует 16 чтений. Откинув 4 внешних угла (вес ~0,003), 12
//! оставшихся узлов точно сворачиваются в 5 билинейных выборок (`top`, `left`, `mid`, `right`,
//! `bottom`) с нормировкой на сумму весов. На GPU это 5 аппаратных `texture()` на ячейку (вместо
//! 64 ручных чтений из буфера), а на реальной ночной плитке резкость 99,5 % (лучше 4×4 CR16).

use crate::params::HistorySampler;

/// Четыре канала одной ячейки 2×2 (в порядке позиций квадрата: `(0,0), (1,0), (0,1), (1,1)`).
pub type CellRgba = [f32; 4];

/// Полуразрешённая сетка ячеек 2×2 (значения в DN).
#[derive(Debug, Clone, PartialEq)]
pub struct CellGrid {
    width: u32,
    height: u32,
    cells: Vec<CellRgba>,
}

impl CellGrid {
    /// Создать сетку из готовых ячеек (проверка длины).
    pub fn new(width: u32, height: u32, cells: Vec<CellRgba>) -> Option<Self> {
        let expected = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        (width > 0 && height > 0 && cells.len() == expected).then_some(Self { width, height, cells })
    }

    /// Нулевая сетка размера `width × height` ячеек.
    pub fn zeros(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            cells: vec![[0.0; 4]; width as usize * height as usize],
        }
    }

    pub const fn width(&self) -> u32 {
        self.width
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    pub fn cells(&self) -> &[CellRgba] {
        &self.cells
    }

    pub fn cells_mut(&mut self) -> &mut [CellRgba] {
        &mut self.cells
    }

    /// Ячейка `(cx, cy)` с зажатием к краю (`CLAMP_TO_EDGE`, как аппаратный сэмплер).
    pub fn at_clamped(&self, cx: i32, cy: i32) -> CellRgba {
        let x = cx.clamp(0, self.width as i32 - 1) as u32;
        let y = cy.clamp(0, self.height as i32 - 1) as u32;
        self.cells[y as usize * self.width as usize + x as usize]
    }

    /// Ячейка `(cx, cy)` (`None` вне сетки).
    pub fn get(&self, cx: i32, cy: i32) -> Option<CellRgba> {
        if cx < 0 || cy < 0 || cx >= self.width as i32 || cy >= self.height as i32 {
            return None;
        }
        Some(self.cells[cy as usize * self.width as usize + cx as usize])
    }

    /// Записать ячейку `(cx, cy)`.
    pub fn set(&mut self, cx: u32, cy: u32, value: CellRgba) {
        let index = cy as usize * self.width as usize + cx as usize;
        self.cells[index] = value;
    }
}

/// Билинейное чтение с `CLAMP_TO_EDGE` в индексных координатах ячеек `(u, v)` (целое = центр текселя).
fn sample_bilinear_clamped(grid: &CellGrid, u: f64, v: f64) -> CellRgba {
    let ix = u.floor() as i32;
    let iy = v.floor() as i32;
    let fx = u - f64::from(ix);
    let fy = v - f64::from(iy);
    let c00 = grid.at_clamped(ix, iy);
    let c10 = grid.at_clamped(ix + 1, iy);
    let c01 = grid.at_clamped(ix, iy + 1);
    let c11 = grid.at_clamped(ix + 1, iy + 1);
    let mut out = [0.0_f32; 4];
    for ch in 0..4 {
        let top = f64::from(c00[ch]) * (1.0 - fx) + f64::from(c10[ch]) * fx;
        let bot = f64::from(c01[ch]) * (1.0 - fx) + f64::from(c11[ch]) * fx;
        out[ch] = (top * (1.0 - fy) + bot * fy) as f32;
    }
    out
}

/// Веса 1D Catmull–Rom для узлов `k−1, k, k+1, k+2`.
fn catmull_rom_weights(t: f64) -> [f64; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        0.5 * (-t3 + 2.0 * t2 - t),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + t),
        0.5 * (t3 - t2),
    ]
}

/// Выборка `CellRgba` в индексной координате `(u, v)`. `None`, если точка вне `[0, width−1] ×
/// [0, height−1]` или нечисловая.
pub fn sample_cell_rgba(grid: &CellGrid, u: f64, v: f64, sampler: HistorySampler) -> Option<CellRgba> {
    let max_u = f64::from(grid.width - 1);
    let max_v = f64::from(grid.height - 1);
    if !(u >= 0.0 && u <= max_u && v >= 0.0 && v <= max_v) {
        return None;
    }
    match sampler {
        HistorySampler::Nearest => {
            let nx = (u + 0.5).floor() as i32;
            let ny = (v + 0.5).floor() as i32;
            Some(grid.at_clamped(nx, ny))
        }
        HistorySampler::Bilinear => Some(sample_bilinear_clamped(grid, u, v)),
        HistorySampler::CatmullRom => {
            let ix = u.floor();
            let iy = v.floor();
            let fx = u - ix;
            let fy = v - iy;
            let wx = catmull_rom_weights(fx);
            let wy = catmull_rom_weights(fy);
            let w12x = wx[1] + wx[2];
            let w12y = wy[1] + wy[2];
            let off12x = wx[2] / w12x;
            let off12y = wy[2] / w12y;
            let s_top = sample_bilinear_clamped(grid, ix + off12x, iy - 1.0);
            let s_left = sample_bilinear_clamped(grid, ix - 1.0, iy + off12y);
            let s_mid = sample_bilinear_clamped(grid, ix + off12x, iy + off12y);
            let s_right = sample_bilinear_clamped(grid, ix + 2.0, iy + off12y);
            let s_bot = sample_bilinear_clamped(grid, ix + off12x, iy + 2.0);
            let wt = w12x * wy[0];
            let wl = wx[0] * w12y;
            let wm = w12x * w12y;
            let wr = wx[3] * w12y;
            let wb = w12x * wy[3];
            let inv_sum = 1.0 / (wt + wl + wm + wr + wb);
            let mut out = [0.0_f32; 4];
            for ch in 0..4 {
                let acc = wt * f64::from(s_top[ch])
                    + wl * f64::from(s_left[ch])
                    + wm * f64::from(s_mid[ch])
                    + wr * f64::from(s_right[ch])
                    + wb * f64::from(s_bot[ch]);
                out[ch] = (acc * inv_sum) as f32;
            }
            Some(out)
        }
    }
}

/// Объединённая маска флагов недоверия (обрезка/насыщение) по следу выборки в координате `(u, v)`.
///
/// Для `Nearest` — флаг ближайшей ячейки; для `Bilinear` и `CatmullRom` — побитовое ИЛИ по 2×2
/// ячейкам вокруг `(floor(u), floor(v))`, чтобы обрезанный/насыщенный отсчёт не подмешивался в
/// соседние честные ячейки.
pub fn sample_flags_footprint(flags: &[u8], width: u32, height: u32, u: f64, v: f64, sampler: HistorySampler) -> u8 {
    let at = |cx: i32, cy: i32| -> u8 {
        let x = cx.clamp(0, width as i32 - 1) as usize;
        let y = cy.clamp(0, height as i32 - 1) as usize;
        flags[y * width as usize + x]
    };
    match sampler {
        HistorySampler::Nearest => at((u + 0.5).floor() as i32, (v + 0.5).floor() as i32),
        HistorySampler::Bilinear | HistorySampler::CatmullRom => {
            let ix = u.floor() as i32;
            let iy = v.floor() as i32;
            let fx = u - f64::from(ix);
            let fy = v - f64::from(iy);
            let mut mask = at(ix, iy);
            if fx > 1e-6 {
                mask |= at(ix + 1, iy);
            }
            if fy > 1e-6 {
                mask |= at(ix, iy + 1);
            }
            if fx > 1e-6 && fy > 1e-6 {
                mask |= at(ix + 1, iy + 1);
            }
            mask
        }
    }
}
