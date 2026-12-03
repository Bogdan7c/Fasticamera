//! CPU-эталон опорной памяти временного слоя ([`run_anchored_frame`]) — источник истины для
//! четырёх шейдеров `denoise-vulkan::anchored` (`pack`, `restart`, `update`, `output`).
//!
//! # Порядок шагов кадра
//! * **Начало памяти (`FrameDecision::Restart`):** выход равен входу бит-в-бит; `memory` хранит
//!   `DN_SCALE · plane / g` по ячейкам 2×2 (округлённое в f16 RTE при `quantize_f16`), `counts` —
//!   байт с `frames = 1.0` и битом насыщения, если хоть один из 4 отсчётов ячейки обрезан/насыщен.
//! * **Сложение (`FrameDecision::Fold`):**
//!   1. **Упаковка текущего кадра (`pack`):** перевод `plane` в `current_dn` (`DN_SCALE · v / g`) и
//!      4-битную маску недоверия `current_flags` (бит `c` = отсчёт `c` обрезан или насыщен).
//!   2. **Обновление якоря (`update`):** для каждой ячейки `(ax, ay)` нового окна якоря читаем
//!      старую память в `(ax + shift_x, ay + shift_y)` (целый сдвиг без интерполяции!), читаем
//!      текущий кадр в `anchor_to_frame(ax, ay)` через `CR5`/`Bilinear`/`Nearest`, считаем
//!      нормированные остатки `z_c = (v_dn − h_dn) / √denom` и объединяем проверку ячейки с
//!      3×3-окном ячеек (`D = max(D_cell, D_patch3x3)`). Прямой вес истории:
//!      `w = ρ · strength · (n_next − 1) / n_next`, `n' = 1 / (1 − w)`.
//!   3. **Выход (`output`):** для каждой ячейки `(x, y)` текущего кадра читаем счёт и память в
//!      `frame_to_anchor(x, y)`. Если ячейка вне якоря, `count ≤ 1.0`, память насыщена или текущий
//!      кадр недоверен — отдаём **неперенесённый** `plane` бит-в-бит (0 замыва на движении!).
//!      Иначе пересчитываем `mem_dn` обратно в единицы плоскости `mem_dn · (ratio / DN_SCALE) · g`.

use crate::alignment::PlanePoint;
use crate::candidates::noise_check::{NoiseCheckParams, reliability};
use crate::clip::{SampleClip, SensorSaturation};
use crate::driver::FrameInput;
use crate::ledger::{FoldPlan, FrameDecision};
use crate::memory::{FramePart, GeometryMismatch};
use crate::params::TemporalParams;
use crate::plane::{MosaicPlane, PlaneGeometry};

use super::count_byte::ByteCount;
use super::sampler::{CellGrid, CellRgba, sample_cell_rgba, sample_flags_footprint};
use super::tracker::{AlignmentReference, AnchorFrameTracker, AnchorStep, AnchorTrackerError};

/// Масштаб хранения памяти в единицах сенсора (DN 0…1024 вместо 0…1, бэклог 31): уводит
/// тёмный сигнал и шум ISO 6400 на порядки выше порога денормалей f16 (2⁻¹⁴).
pub const DN_SCALE: f32 = 1024.0;

/// Ошибка шага опорной памяти.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum AnchoredError {
    #[error(transparent)]
    Geometry(#[from] GeometryMismatch),
    #[error(transparent)]
    Tracker(#[from] AnchorTrackerError),
    #[error("геометрия опорной памяти ({memory_w}×{memory_h} ячеек) не совпадает с кадром ({frame_w}×{frame_h})")]
    MemoryExtentMismatch {
        memory_w: u32,
        memory_h: u32,
        frame_w: u32,
        frame_h: u32,
    },
    #[error("решение «сложить» без существующей опорной памяти")]
    MissingMemory,
    #[error("опорная память требует чётных сторон плоскости 2×2, получено {width}×{height}")]
    OddPlaneExtent { width: u32, height: u32 },
}

/// Опорная память в координатах якоря (полуразрешённые ячейки 2×2).
#[derive(Debug, Clone, PartialEq)]
pub struct AnchoredMemory {
    /// Геометрия полной плоскости (чётные стороны).
    geometry: PlaneGeometry,
    /// Значения памяти в единицах DN при опорной экспозиции (`W/2 × H/2`).
    values_dn: CellGrid,
    /// Однобайтовые счёт и метка насыщения (`ByteCount`, `W/2 × H/2`).
    counts: Vec<u8>,
}

impl AnchoredMemory {
    /// Собрать из готовых частей (например, прочитанных с GPU для сверки).
    pub fn from_parts(geometry: PlaneGeometry, values_dn: CellGrid, counts: Vec<u8>) -> Result<Self, AnchoredError> {
        let cw = geometry.width() / 2;
        let ch = geometry.height() / 2;
        if values_dn.width() != cw || values_dn.height() != ch || counts.len() != (cw as usize * ch as usize) {
            return Err(AnchoredError::MemoryExtentMismatch {
                memory_w: values_dn.width(),
                memory_h: values_dn.height(),
                frame_w: cw,
                frame_h: ch,
            });
        }
        Ok(Self {
            geometry,
            values_dn,
            counts,
        })
    }

    pub const fn geometry(&self) -> &PlaneGeometry {
        &self.geometry
    }

    pub const fn values_dn(&self) -> &CellGrid {
        &self.values_dn
    }

    pub fn counts(&self) -> &[u8] {
        &self.counts
    }
}

/// Итог обработки одного кадра опорной памятью.
#[derive(Debug, Clone)]
pub struct AnchoredFrameResult {
    /// Выходная плоскость в единицах плоскости текущего кадра.
    pub output: MosaicPlane,
    /// Обновлённая опорная память в текущем окне якоря.
    pub memory: AnchoredMemory,
    /// Шаг якоря (`None` на кадре начала памяти).
    pub anchor_step: Option<AnchorStep>,
}

/// Выполнить один кадр временного слоя в форме [`crate::MemoryForm::Anchored`].
///
/// `quantize_f16`: округлять ли значения `current_dn` и `memory` к IEEE 754 binary16 RTE (как
/// `RGBA16F` на GPU) — для точной сверки с GPU.
#[expect(
    clippy::too_many_arguments,
    reason = "эталонная точка входа объединяет вход кадра, память, трекер, решение учёта, ручки и параметры"
)]
pub fn run_anchored_frame(
    input: &FrameInput<'_>,
    previous_memory: Option<&AnchoredMemory>,
    tracker: &mut AnchorFrameTracker,
    decision: &FrameDecision,
    reference: AlignmentReference,
    knobs: &NoiseCheckParams,
    params: &TemporalParams,
    quantize_f16: bool,
) -> Result<AnchoredFrameResult, AnchoredError> {
    validate_frame_input(input)?;
    let geometry = *input.mosaic.geometry();
    if !geometry.width().is_multiple_of(2) || !geometry.height().is_multiple_of(2) {
        return Err(AnchoredError::OddPlaneExtent {
            width: geometry.width(),
            height: geometry.height(),
        });
    }
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;

    let (current_dn, current_flags) = pack_current(input, params, quantize_f16);

    match decision {
        FrameDecision::Restart(_) => {
            tracker.reset();
            let counts: Vec<u8> = current_flags
                .iter()
                .map(|&flag| {
                    // Ячейка помечается насыщенной, только когда все 4 канала недоверены (как в 05:
                    // один обрезанный канал под wb=2 не отключает накопление остальных каналов).
                    let sat = if flag == 0x0f {
                        SensorSaturation::Saturated
                    } else {
                        SensorSaturation::Unsaturated
                    };
                    ByteCount::encode(1.0, sat)
                })
                .collect();
            let memory = AnchoredMemory {
                geometry,
                values_dn: current_dn,
                counts,
            };
            // Начало памяти: выход равен входу бит-в-бит.
            Ok(AnchoredFrameResult {
                output: input.mosaic.clone(),
                memory,
                anchor_step: None,
            })
        }
        FrameDecision::Fold(plan) => {
            let prev = previous_memory.ok_or(AnchoredError::MissingMemory)?;
            if prev.values_dn.width() != cw || prev.values_dn.height() != ch {
                return Err(AnchoredError::MemoryExtentMismatch {
                    memory_w: prev.values_dn.width(),
                    memory_h: prev.values_dn.height(),
                    frame_w: cw,
                    frame_h: ch,
                });
            }
            let step = tracker.advance(&geometry, plan.alignment, reference)?;
            let memory = update_anchor(
                &geometry,
                prev,
                &current_dn,
                &current_flags,
                &step,
                plan,
                knobs,
                params,
                quantize_f16,
            );
            let output = reconstruct_output(input, &memory, &current_flags, &step, plan, params);
            Ok(AnchoredFrameResult {
                output,
                memory,
                anchor_step: Some(step),
            })
        }
    }
}

/// Проверка согласованности входа кадра (геометрия `mosaic`, `gains`, `clip`).
fn validate_frame_input(input: &FrameInput<'_>) -> Result<(), GeometryMismatch> {
    let geometry = input.mosaic.geometry();
    if input.gains.geometry() != geometry {
        return Err(GeometryMismatch { part: FramePart::Gains });
    }
    if input.clip.geometry() != geometry {
        return Err(GeometryMismatch { part: FramePart::Clip });
    }
    Ok(())
}

/// Шаг 1 (`pack`): перевод `mosaic` в `current_dn` (`DN_SCALE · v / g`) и 4-битные флаги недоверия.
fn pack_current(input: &FrameInput<'_>, params: &TemporalParams, quantize_f16: bool) -> (CellGrid, Vec<u8>) {
    let geometry = input.mosaic.geometry();
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    let mut grid = CellGrid::zeros(cw, ch);
    let mut flags = vec![0u8; cw as usize * ch as usize];
    let offsets = [(0u32, 0u32), (1, 0), (0, 1), (1, 1)];

    for cy in 0..ch {
        for cx in 0..cw {
            let mut cell = [0.0_f32; 4];
            let mut mask = 0u8;
            for (ch_idx, (ox, oy)) in offsets.iter().enumerate() {
                let x = 2 * cx + ox;
                let y = 2 * cy + oy;
                let value = input.mosaic.value(x, y);
                let gain = input.gains.gain(x, y).value();
                let clip = input.clip.level(x, y);
                let linear = f64::from(value) / gain;
                if clip.classify(value) == SampleClip::AtOrAboveClip
                    || params.saturation.classify(linear) == SensorSaturation::Saturated
                {
                    mask |= 1u8 << ch_idx;
                }
                let dn = (linear * f64::from(DN_SCALE)) as f32;
                cell[ch_idx] = if quantize_f16 { round_f16_rte(dn) } else { dn };
            }
            grid.set(cx, cy, cell);
            flags[cy as usize * cw as usize + cx as usize] = mask;
        }
    }
    (grid, flags)
}

/// Промежуточные данные одной ячейки якоря для 3×3-проверки.
#[derive(Debug, Clone, Copy)]
struct AnchorCellEval {
    /// Есть ли валидный входной отсчёт текущего кадра (внутри кадра).
    has_current: bool,
    /// Перенесённое значение текущего кадра в DN.
    cur_dn: CellRgba,
    /// 4-битная маска обрезанных/насыщенных каналов текущего кадра (бит `c` = канал `c` недоверен).
    cur_flags: u8,
    /// 4-битная маска каналов, пригодных к сложению (текущий канал и история честны).
    trusted_mask: u8,
    /// История при текущей экспозиции `mem_old · r`, в DN.
    hist_dn: CellRgba,
    /// Старый счёт кадров (`≥ 1` при наличии старой памяти).
    old_count: f32,
    /// Была ли старая память полностью насыщена.
    old_sat: bool,
    /// Нормированный остаток `(v_dn − h_dn) / √denom` по 4 каналам (`0` для недоверенных каналов).
    z: [f32; 4],
    /// Была ли нулевая дисперсия при ненулевом отличии (необъяснимо шумом).
    unexplained: bool,
}

/// Шаг 2 (`update`): обновление опорной памяти в текущем окне якоря с 3×3-проверкой.
#[expect(
    clippy::too_many_arguments,
    reason = "внутренний шаг эталона принимает геометрию, старую память, кадр, шаг якоря, план и ручки"
)]
fn update_anchor(
    geometry: &PlaneGeometry,
    prev: &AnchoredMemory,
    current_dn: &CellGrid,
    current_flags: &[u8],
    step: &AnchorStep,
    plan: &FoldPlan,
    knobs: &NoiseCheckParams,
    params: &TemporalParams,
    quantize_f16: bool,
) -> AnchoredMemory {
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    let total = cw as usize * ch as usize;
    let ratio = plan.exposure_ratio.value();
    let sat_dn = params.saturation.level() * f64::from(DN_SCALE);
    let raw_noise_coeffs = plan.noise.shader_coefficients();
    // Позиции (0,0), (1,0), (0,1), (1,1) ячейки плоскости могут быть сдвинуты относительно
    // квадрата буфера при нечётном `origin.left`/`origin.top`, поэтому переставляем коэффициенты
    // шума в порядок каналов ячейки плоскости.
    let cell_offsets = [(0u32, 0u32), (1, 0), (0, 1), (1, 1)];
    let noise_coeffs = cell_offsets.map(|(ox, oy)| raw_noise_coeffs[geometry.quad_position(ox, oy).index()]);
    let [sx, sy] = step.shift_cells;

    // Фаза 1: вычисляем `z` для всех ячеек якоря (эквивалент записи в shared 16×16 на GPU).
    let mut evals = Vec::with_capacity(total);
    for ay in 0..ch {
        for ax in 0..cw {
            let plane_pt = PlanePoint {
                x: f64::from(2 * ax) + 1.0,
                y: f64::from(2 * ay) + 1.0,
            };
            let sampled_current = step.anchor_to_frame.map(plane_pt).and_then(|mapped| {
                let u = (mapped.x - 1.0) * 0.5;
                let v = (mapped.y - 1.0) * 0.5;
                let val = sample_cell_rgba(current_dn, u, v, params.sampler)?;
                let flag = sample_flags_footprint(current_flags, cw, ch, u, v, params.sampler);
                Some((val, flag & 0x0f))
            });
            let prev_x = ax as i32 + sx;
            let prev_y = ay as i32 + sy;
            let old_mem = if prev_x >= 0 && prev_y >= 0 && prev_x < cw as i32 && prev_y < ch as i32 {
                let idx = prev_y as usize * cw as usize + prev_x as usize;
                let cnt = ByteCount::decode(prev.counts[idx]);
                cnt.is_present()
                    .then(|| (prev.values_dn.cells()[idx], cnt.frames, cnt.saturation))
            } else {
                None
            };

            let eval = match (sampled_current, old_mem) {
                (None, None) => AnchorCellEval {
                    has_current: false,
                    cur_dn: [0.0; 4],
                    cur_flags: 0,
                    trusted_mask: 0,
                    hist_dn: [0.0; 4],
                    old_count: 0.0,
                    old_sat: false,
                    z: [0.0; 4],
                    unexplained: false,
                },
                (None, Some((mem_dn, old_count, old_sat))) => AnchorCellEval {
                    has_current: false,
                    cur_dn: mem_dn,
                    cur_flags: 0,
                    trusted_mask: 0,
                    hist_dn: mem_dn,
                    old_count,
                    old_sat: old_sat == SensorSaturation::Saturated,
                    z: [0.0; 4],
                    unexplained: false,
                },
                (Some((cur_dn, cur_flags)), None) => AnchorCellEval {
                    has_current: true,
                    cur_dn,
                    cur_flags,
                    trusted_mask: 0,
                    hist_dn: [0.0; 4],
                    old_count: 0.0,
                    old_sat: false,
                    z: [0.0; 4],
                    unexplained: false,
                },
                (Some((cur_dn, cur_flags)), Some((mem_dn, old_count, old_sat))) => {
                    let mut hist_dn = [0.0_f32; 4];
                    let old_is_sat = old_sat == SensorSaturation::Saturated;
                    let mut trusted_mask = 0u8;
                    let mut z = [0.0_f32; 4];
                    let mut unexplained = false;
                    let inv_n = 1.0 / f64::from(old_count);
                    for ch_idx in 0..4 {
                        let h = f64::from(mem_dn[ch_idx]) * ratio;
                        hist_dn[ch_idx] = h as f32;
                        let ch_cur_ok = (cur_flags & (1u8 << ch_idx)) == 0;
                        let ch_hist_ok = !old_is_sat && h < sat_dn;
                        if ch_cur_ok && ch_hist_ok {
                            trusted_mask |= 1u8 << ch_idx;
                            let var_dn = f64::from(DN_SCALE) * f64::from(noise_coeffs[ch_idx].shot) * h.max(0.0)
                                + f64::from(DN_SCALE) * f64::from(DN_SCALE) * f64::from(noise_coeffs[ch_idx].read);
                            let denom = var_dn * (1.0 + inv_n);
                            let diff = f64::from(cur_dn[ch_idx]) - h;
                            if denom > 0.0 {
                                z[ch_idx] = (diff / denom.sqrt()) as f32;
                            } else if diff != 0.0 {
                                unexplained = true;
                            }
                        }
                    }
                    AnchorCellEval {
                        has_current: true,
                        cur_dn,
                        cur_flags,
                        trusted_mask,
                        hist_dn,
                        old_count,
                        old_sat: old_is_sat,
                        z,
                        unexplained,
                    }
                }
            };
            evals.push(eval);
        }
    }

    // Фаза 2: 3×3-проверка и запись новой опорной памяти.
    let mut out_values = CellGrid::zeros(cw, ch);
    let mut out_counts = vec![0u8; total];
    let strength = f64::from(knobs.strength.value());
    let limit = f64::from(params.limit.frames()).min(f64::from(super::count_byte::MAX_ENCODABLE_COUNT));
    let strictness_base = f64::from(knobs.strictness.sigmas());
    let shadow_mult = f64::from(knobs.shadow_strictness.multiplier());
    let shadow_level = f64::from(knobs.shadow_level.fraction_of_white());

    for ay in 0..ch {
        for ax in 0..cw {
            let idx = ay as usize * cw as usize + ax as usize;
            let cell = evals[idx];
            if !cell.has_current {
                // Ячейка якоря вне текущего кадра: сохраняем прежнюю память (если была) или пусто.
                if cell.old_count > 0.0 {
                    out_values.set(ax, ay, cell.cur_dn);
                    let sat = if cell.old_sat {
                        SensorSaturation::Saturated
                    } else {
                        SensorSaturation::Unsaturated
                    };
                    out_counts[idx] = ByteCount::encode(cell.old_count, sat);
                }
                continue;
            }
            if cell.trusted_mask == 0 {
                // Ни один канал ячейки нельзя сложить с историей → пишем текущий кадр со счётом 1.
                let mut mem = [0.0_f32; 4];
                let mut all_sat = true;
                for (ch_idx, mem_ch) in mem.iter_mut().enumerate() {
                    let ch_sat = (cell.cur_flags & (1u8 << ch_idx)) != 0 || f64::from(cell.cur_dn[ch_idx]) >= sat_dn;
                    if !ch_sat {
                        all_sat = false;
                    }
                    let m = (f64::from(cell.cur_dn[ch_idx]) / ratio) as f32;
                    *mem_ch = if quantize_f16 { round_f16_rte(m) } else { m };
                }
                out_values.set(ax, ay, mem);
                out_counts[idx] = ByteCount::encode(
                    1.0,
                    if all_sat {
                        SensorSaturation::Saturated
                    } else {
                        SensorSaturation::Unsaturated
                    },
                );
                continue;
            }

            // 3×3 знаковая сумма нормированных остатков `z` по каналам, доверенным у соседей.
            let mut sum_z = [0.0_f64; 4];
            let mut valid_nb_ch = [0u32; 4];
            let mut any_unexplained = cell.unexplained;
            for dy in -1i32..=1 {
                let ny = (ay as i32 + dy).clamp(0, ch as i32 - 1) as usize;
                for dx in -1i32..=1 {
                    let nx = (ax as i32 + dx).clamp(0, cw as i32 - 1) as usize;
                    let nb = evals[ny * cw as usize + nx];
                    if nb.trusted_mask != 0 {
                        for ch_idx in 0..4 {
                            if (nb.trusted_mask & (1u8 << ch_idx)) != 0 {
                                sum_z[ch_idx] += f64::from(nb.z[ch_idx]);
                                valid_nb_ch[ch_idx] += 1;
                            }
                        }
                        any_unexplained = any_unexplained || nb.unexplained;
                    }
                }
            }
            let rho = if any_unexplained {
                0.0
            } else {
                let mut d2_cell_sum = 0.0_f64;
                let mut d2_patch_sum = 0.0_f64;
                let mut mean_lin_sum = 0.0_f64;
                let mut ch_count = 0u32;
                for ch_idx in 0..4 {
                    if (cell.trusted_mask & (1u8 << ch_idx)) != 0 {
                        let zc = f64::from(cell.z[ch_idx]);
                        d2_cell_sum += zc * zc;
                        d2_patch_sum += (sum_z[ch_idx] * sum_z[ch_idx]) / f64::from(valid_nb_ch[ch_idx].max(1));
                        mean_lin_sum += f64::from(cell.hist_dn[ch_idx]) / f64::from(DN_SCALE);
                        ch_count += 1;
                    }
                }
                let inv_c = 1.0 / f64::from(ch_count.max(1));
                let d2_cell = d2_cell_sum * inv_c;
                let d2_patch = d2_patch_sum * inv_c;
                let mean_linear = mean_lin_sum * inv_c;
                let brightness = (mean_linear / shadow_level).clamp(0.0, 1.0);
                let eff_strictness = strictness_base * (shadow_mult + (1.0 - shadow_mult) * brightness);
                reliability(d2_cell.max(d2_patch), eff_strictness)
            };

            // Прямое ослабление веса истории: при `ρ = 0,25` вес истории ≤ 25 %, а не 80 %.
            let n_next = (f64::from(cell.old_count) + 1.0).min(limit);
            let weight = rho * strength * (n_next - 1.0) / n_next;
            let new_count = (1.0 / (1.0 - weight)).min(limit);
            let mut mem = [0.0_f32; 4];
            let mut all_sat = true;
            for (ch_idx, mem_ch) in mem.iter_mut().enumerate() {
                let folded_dn = if (cell.trusted_mask & (1u8 << ch_idx)) != 0 {
                    f64::from(cell.cur_dn[ch_idx])
                        + (f64::from(cell.hist_dn[ch_idx]) - f64::from(cell.cur_dn[ch_idx])) * weight
                } else {
                    f64::from(cell.cur_dn[ch_idx])
                };
                if folded_dn < sat_dn && (cell.cur_flags & (1u8 << ch_idx)) == 0 {
                    all_sat = false;
                }
                let m = (folded_dn / ratio) as f32;
                *mem_ch = if quantize_f16 { round_f16_rte(m) } else { m };
            }
            out_values.set(ax, ay, mem);
            out_counts[idx] = ByteCount::encode(
                new_count as f32,
                if all_sat {
                    SensorSaturation::Saturated
                } else {
                    SensorSaturation::Unsaturated
                },
            );
        }
    }

    AnchoredMemory {
        geometry: *geometry,
        values_dn: out_values,
        counts: out_counts,
    }
}

/// Прогон только шага 3 (`output`): восстановление выходной плоскости из уже записанной опорной
/// памяти `memory` (например, прочитанной с GPU после `update` для раздельной пошаговой сверки
/// проходов `update` и `output` без ложного усиления на границе квантования `ByteCount` 1,0 ↔ 1,5).
pub fn reconstruct_anchored_output(
    input: &FrameInput<'_>,
    memory: &AnchoredMemory,
    step: &AnchorStep,
    plan: &FoldPlan,
    params: &TemporalParams,
) -> Result<MosaicPlane, AnchoredError> {
    validate_frame_input(input)?;
    let geometry = *input.mosaic.geometry();
    if !geometry.width().is_multiple_of(2) || !geometry.height().is_multiple_of(2) {
        return Err(AnchoredError::OddPlaneExtent {
            width: geometry.width(),
            height: geometry.height(),
        });
    }
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    if memory.values_dn.width() != cw || memory.values_dn.height() != ch {
        return Err(AnchoredError::MemoryExtentMismatch {
            memory_w: memory.values_dn.width(),
            memory_h: memory.values_dn.height(),
            frame_w: cw,
            frame_h: ch,
        });
    }
    let (_, current_flags) = pack_current(input, params, false);
    Ok(reconstruct_output(input, memory, &current_flags, step, plan, params))
}

/// Восстановить однобайтовую карту накопления в координатах ТЕКУЩЕГО кадра (`W/2 × H/2`)
/// по тем же правилам, что проход `output` в шейдере: `0x81` при полностью недоверенной ячейке
/// текущего кадра, `0x01` при выходе за якорь или `count ≤ 1 / saturated`, иначе байт якоря.
pub fn reconstruct_anchored_frame_counts(
    input: &FrameInput<'_>,
    memory: &AnchoredMemory,
    step: &AnchorStep,
    params: &TemporalParams,
) -> Result<Vec<u8>, AnchoredError> {
    validate_frame_input(input)?;
    let geometry = *input.mosaic.geometry();
    if !geometry.width().is_multiple_of(2) || !geometry.height().is_multiple_of(2) {
        return Err(AnchoredError::OddPlaneExtent {
            width: geometry.width(),
            height: geometry.height(),
        });
    }
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    if memory.values_dn.width() != cw || memory.values_dn.height() != ch {
        return Err(AnchoredError::MemoryExtentMismatch {
            memory_w: memory.values_dn.width(),
            memory_h: memory.values_dn.height(),
            frame_w: cw,
            frame_h: ch,
        });
    }
    let (_, current_flags) = pack_current(input, params, false);
    let mut frame_counts = vec![0x01_u8; cw as usize * ch as usize];
    for cy in 0..ch {
        for cx in 0..cw {
            let cell_idx = cy as usize * cw as usize + cx as usize;
            let cur_mask = current_flags[cell_idx] & 0x0f;
            if cur_mask == 0x0f {
                frame_counts[cell_idx] = 0x81;
                continue;
            }
            let plane_pt = PlanePoint {
                x: f64::from(2 * cx) + 1.0,
                y: f64::from(2 * cy) + 1.0,
            };
            let Some(mapped) = step.frame_to_anchor.map(plane_pt) else {
                continue;
            };
            let u = (mapped.x - 1.0) * 0.5;
            let v = (mapped.y - 1.0) * 0.5;
            if !(u >= 0.0 && u <= f64::from(cw - 1) && v >= 0.0 && v <= f64::from(ch - 1)) {
                continue;
            }
            let nx = (u + 0.5).floor().clamp(0.0, f64::from(cw - 1)) as usize;
            let ny = (v + 0.5).floor().clamp(0.0, f64::from(ch - 1)) as usize;
            let cbyte = memory.counts[ny * cw as usize + nx];
            let count = ByteCount::decode(cbyte);
            if count.frames > 1.0 && count.saturation == SensorSaturation::Unsaturated {
                frame_counts[cell_idx] = cbyte;
            }
        }
    }
    Ok(frame_counts)
}

/// Шаг 3 (`output`): чтение обновлённой опорной памяти обратно в сетку текущего кадра.
/// При `count ≤ 1`, насыщении, недоверенном текущем кадре или выходе за якорь — отдаём
/// неперенесённый текущий кадр бит-в-бит.
fn reconstruct_output(
    input: &FrameInput<'_>,
    memory: &AnchoredMemory,
    current_flags: &[u8],
    step: &AnchorStep,
    plan: &FoldPlan,
    params: &TemporalParams,
) -> MosaicPlane {
    let geometry = *input.mosaic.geometry();
    let cw = geometry.width() / 2;
    let ch = geometry.height() / 2;
    let ratio = plan.exposure_ratio.value();
    let mut output = input.mosaic.values().to_vec();
    let offsets = [(0u32, 0u32), (1, 0), (0, 1), (1, 1)];

    for cy in 0..ch {
        for cx in 0..cw {
            let cell_idx = cy as usize * cw as usize + cx as usize;
            let cur_mask = current_flags[cell_idx] & 0x0f;
            if cur_mask == 0x0f {
                continue;
            }
            let plane_pt = PlanePoint {
                x: f64::from(2 * cx) + 1.0,
                y: f64::from(2 * cy) + 1.0,
            };
            let Some(mapped) = step.frame_to_anchor.map(plane_pt) else {
                continue;
            };
            let u = (mapped.x - 1.0) * 0.5;
            let v = (mapped.y - 1.0) * 0.5;
            if !(u >= 0.0 && u <= f64::from(cw - 1) && v >= 0.0 && v <= f64::from(ch - 1)) {
                continue;
            }
            let nx = (u + 0.5).floor().clamp(0.0, f64::from(cw - 1)) as usize;
            let ny = (v + 0.5).floor().clamp(0.0, f64::from(ch - 1)) as usize;
            let count = ByteCount::decode(memory.counts[ny * cw as usize + nx]);
            if count.frames <= 1.0 || count.saturation == SensorSaturation::Saturated {
                // Движущийся объект или свежий отсчёт: оставляем неперенесённый текущий кадр бит-в-бит.
                continue;
            }
            let Some(mem_dn) = sample_cell_rgba(&memory.values_dn, u, v, params.sampler) else {
                continue;
            };
            let scale = ratio / f64::from(DN_SCALE);
            for (ch_idx, (ox, oy)) in offsets.iter().enumerate() {
                if (cur_mask & (1u8 << ch_idx)) != 0 {
                    // Отдельный обрезанный канал оставляем бит-в-бит, не мешая остальным 3 каналам ячейки.
                    continue;
                }
                let x = 2 * cx + ox;
                let y = 2 * cy + oy;
                let gain = input.gains.gain(x, y).value();
                output[geometry.index(x, y)] = (f64::from(mem_dn[ch_idx]) * scale * gain) as f32;
            }
        }
    }

    MosaicPlane::from_checked(geometry, output)
}

/// Округление f32 → IEEE 754 binary16 (к ближайшему чётному) → f32.
pub fn round_f16_rte(value: f32) -> f32 {
    let bits = value.to_bits();
    let sign = (bits >> 16) & 0x8000;
    let magnitude = bits & 0x7fff_ffff;
    let half_bits: u16 = if magnitude >= 0x7f80_0000 {
        let qnan = if magnitude > 0x7f80_0000 { 0x0200 } else { 0 };
        (sign | 0x7c00 | qnan) as u16
    } else if magnitude >= 0x477f_f000 {
        (sign | 0x7c00) as u16
    } else if magnitude < 0x3880_0000 {
        let scaled = f32::from_bits(magnitude) * 16_777_216.0;
        let mantissa = scaled.round_ties_even() as u32;
        (sign | mantissa) as u16
    } else {
        let mut h = (((magnitude >> 23) - 112) << 10) | ((magnitude >> 13) & 0x03ff);
        let rest = magnitude & 0x1fff;
        if rest > 0x1000 || (rest == 0x1000 && (h & 1) != 0) {
            h += 1;
        }
        (sign | h) as u16
    };
    f16_bits_to_f32(half_bits)
}

fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 != 0 { -1.0_f32 } else { 1.0 };
    let exp = i32::from((bits >> 10) & 0x1f);
    let mantissa = f32::from(bits & 0x03ff);
    match exp {
        0 => sign * mantissa * 2.0_f32.powi(-24),
        31 if mantissa == 0.0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + mantissa / 1024.0) * 2.0_f32.powi(exp - 15),
    }
}
