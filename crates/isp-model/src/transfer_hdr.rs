//! Кривые передачи для HDR-видео (`BT.2100 HLG`, `SMPTE ST 2084 PQ`), логарифмического
//! профиля `Academy ACEScct` (S-2016-001) и плавного расширения светов `VA1` (`> 1.0`).
//!
//! Все формулы перенесены 1-в-1 в `crates/isp-vulkan/shaders/color_tail.glsl` и сверяются
//! тестами паритета CPU ↔ GPU.

use crate::transfer::srgb_encode;

/// Диффузный белый HDR-контента по стандарту ITU-R BT.2408 (нит).
pub const HDR_DIFFUSE_WHITE_NITS: f32 = 203.0;

/// Номинальный пик HDR по умолчанию (нит) для `HDR10 PQ` и оценки запаса светов `HLG`.
pub const DEFAULT_HDR_PEAK_NITS: u16 = 1000;

/// Нижняя допустимая граница `nominal_peak_nits` (нит).
pub const MIN_HDR_PEAK_NITS: u16 = 100;

/// Верхняя допустимая граница `nominal_peak_nits` (нит, максимум PQ ST 2084).
pub const MAX_HDR_PEAK_NITS: u16 = 10_000;

// ===== ITU-R BT.2100 / ARIB STD-B67 HLG ========================================================

const HLG_A: f32 = 0.178_832_77;
const HLG_B: f32 = 1.0 - 4.0 * HLG_A;
/// `0.5 - a * ln(4 * a)` по ITU-R BT.2100-2, таблица 5.
const HLG_C: f32 = 0.559_910_7;
const HLG_BRANCH_LIMIT: f32 = 1.0 / 12.0;
/// Системная гамма HLG для пика 1000 нит (BT.2100 / BT.2408: 1.2).
const HLG_SYSTEM_GAMMA: f32 = 1.2;

/// Стандартная OETF ITU-R BT.2100 HLG (`E ∈ [0, 1] → E' ∈ [0, 1]`).
pub fn hlg_oetf_bt2100(scene_e: f32) -> f32 {
    if scene_e.is_nan() || scene_e <= 0.0 {
        return 0.0;
    }
    let e = scene_e.min(1.0);
    if e <= HLG_BRANCH_LIMIT {
        (3.0 * e).sqrt()
    } else {
        (HLG_A * (12.0 * e - HLG_B).ln() + HLG_C).clamp(0.0, 1.0)
    }
}

/// Обратная OETF ITU-R BT.2100 HLG (`E' ∈ [0, 1] → E ∈ [0, 1]`).
pub fn hlg_oetf_inverse_bt2100(signal: f32) -> f32 {
    if signal.is_nan() || signal <= 0.0 {
        return 0.0;
    }
    let v = signal.min(1.0);
    if v <= 0.5 {
        (v * v) / 3.0
    } else {
        (((v - HLG_C) / HLG_A).exp() + HLG_B) / 12.0
    }
}

/// Кодирует линейный свет в единицах диффузного белого (`1.0 = 203 нит`) в сигнал HLG `[0, 1]`.
///
/// По BT.2408: диффузный белый `1.0` (203 нит) даёт `~0.750` сигнала HLG, а пик `1000/203 ≈ 4.926` — `1.0`.
pub fn hdr_hlg_encode(linear_rel_diffuse_white: f32) -> f32 {
    if linear_rel_diffuse_white.is_nan() || linear_rel_diffuse_white <= 0.0 {
        return 0.0;
    }
    let display_norm = (linear_rel_diffuse_white * (HDR_DIFFUSE_WHITE_NITS / 1000.0)).clamp(0.0, 1.0);
    let scene_e = display_norm.powf(1.0 / HLG_SYSTEM_GAMMA);
    hlg_oetf_bt2100(scene_e)
}

/// Декодирует сигнал HLG `[0, 1]` обратно в линейный свет в единицах диффузного белого (`1.0 = 203 нит`).
pub fn hdr_hlg_decode(signal: f32) -> f32 {
    let scene_e = hlg_oetf_inverse_bt2100(signal);
    if scene_e <= 0.0 {
        return 0.0;
    }
    scene_e.powf(HLG_SYSTEM_GAMMA) * (1000.0 / HDR_DIFFUSE_WHITE_NITS)
}

// ===== SMPTE ST 2084:2014 PQ ==================================================================

const PQ_M1: f32 = 2610.0 / 16_384.0;
const PQ_M2: f32 = 2523.0 / 4096.0 * 128.0;
const PQ_C1: f32 = 3424.0 / 4096.0;
const PQ_C2: f32 = 2413.0 / 4096.0 * 32.0;
const PQ_C3: f32 = 2392.0 / 4096.0 * 32.0;
const PQ_PEAK_NITS: f32 = 10_000.0;

/// Обратная EOTF SMPTE ST 2084: абсолютная яркость в нитах (`0..=10000`) → сигнал PQ `[0, 1]`.
pub fn pq_encode_nits(nits: f32) -> f32 {
    if nits.is_nan() || nits <= 0.0 {
        return 0.0;
    }
    let y = (nits / PQ_PEAK_NITS).clamp(0.0, 1.0);
    let ym = y.powf(PQ_M1);
    ((PQ_C1 + PQ_C2 * ym) / (1.0 + PQ_C3 * ym)).powf(PQ_M2).clamp(0.0, 1.0)
}

/// EOTF SMPTE ST 2084: сигнал PQ `[0, 1]` → абсолютная яркость в нитах (`0..=10000`).
pub fn pq_decode_nits(signal: f32) -> f32 {
    if signal.is_nan() || signal <= 0.0 {
        return 0.0;
    }
    let vp = signal.min(1.0).powf(1.0 / PQ_M2);
    let num = (vp - PQ_C1).max(0.0);
    let den = (PQ_C2 - PQ_C3 * vp).max(1e-7);
    PQ_PEAK_NITS * (num / den).powf(1.0 / PQ_M1)
}

/// Кодирует линейный свет в единицах диффузного белого (`1.0 = 203 нит`) в PQ с ограничением `nominal_peak_nits`.
pub fn hdr_pq_encode(linear_rel_diffuse_white: f32, nominal_peak_nits: u16) -> f32 {
    if linear_rel_diffuse_white.is_nan() || linear_rel_diffuse_white <= 0.0 {
        return 0.0;
    }
    let peak = f32::from(nominal_peak_nits.max(1));
    let nits = (linear_rel_diffuse_white * HDR_DIFFUSE_WHITE_NITS).clamp(0.0, peak);
    pq_encode_nits(nits)
}

/// Декодирует сигнал PQ `[0, 1]` в линейный свет в единицах диффузного белого (`1.0 = 203 нит`).
pub fn hdr_pq_decode(signal: f32) -> f32 {
    pq_decode_nits(signal) / HDR_DIFFUSE_WHITE_NITS
}

// ===== Academy ACEScct (S-2016-001) ============================================================

/// Точка склейки линейного и логарифмического участков ACEScct (`2^-7`).
pub const ACESCCT_CUT_LINEAR: f32 = 0.007_812_5;
/// Точка склейки на стороне сигнала: `(log2(0.0078125) + 9.72) / 17.52`.
pub const ACESCCT_CUT_ENCODED: f32 = 0.155_251_14;
/// Наклон линейного участка вблизи чёрного (`S-2016-001`).
pub const ACESCCT_SLOPE: f32 = 10.540_238;
/// Смещение линейного участка (`toe` ACEScct при `x = 0`).
pub const ACESCCT_INTERCEPT: f32 = 0.072_905_53;
const ACESCCT_LOG_OFFSET: f32 = 9.72;
const ACESCCT_LOG_SCALE: f32 = 17.52;

/// Кодирование ACEScct строго по спецификации Academy S-2016-001 (без обрезки `[0, 1]`).
///
/// `NaN` переводится в `0.0`. Значения `0.18` дают `~0.4135884`, `16.0` — `~0.7831050`.
pub fn acescct_encode_unclamped(linear_ap1: f32) -> f32 {
    if linear_ap1.is_nan() {
        return 0.0;
    }
    if linear_ap1 <= ACESCCT_CUT_LINEAR {
        ACESCCT_SLOPE * linear_ap1 + ACESCCT_INTERCEPT
    } else {
        (linear_ap1.log2() + ACESCCT_LOG_OFFSET) / ACESCCT_LOG_SCALE
    }
}

/// Кодирование ACEScct с приведением в рабочий диапазон `[0.0, 1.0]` для 10-битного сигнала.
pub fn acescct_encode(linear_ap1: f32) -> f32 {
    acescct_encode_unclamped(linear_ap1).clamp(0.0, 1.0)
}

/// Обратная функция ACEScct (сигнал ACEScct → линейный свет AP1).
pub fn acescct_decode(encoded: f32) -> f32 {
    if encoded.is_nan() {
        return 0.0;
    }
    if encoded <= ACESCCT_CUT_ENCODED {
        (encoded - ACESCCT_INTERCEPT) / ACESCCT_SLOPE
    } else {
        (encoded * ACESCCT_LOG_SCALE - ACESCCT_LOG_OFFSET).exp2()
    }
}

// ===== HDR Highlight Extension (BT.2408 + задел VA1 > 1.0) ======================================

/// Вычисляет плавный множитель светов выше диффузного белого (`203 нит → 1.0`, пик `1000 нит → peak_ratio`).
///
/// Ниже диффузного белого `scene_diffuse_white` множитель ровно `1.0`, поэтому тональность и средний
/// серый основы тона и `Look` сохраняются по стандарту BT.2408 (`~36–40` нит для 18%-серого, `203` нита
/// для диффузного белого). Выше `scene_diffuse_white` (реальный запас сенсора и `VA1` `> 1.0`) множитель
/// непрерывно (`C1`) и без раннего клиппинга растягивает блики до `peak_ratio`.
pub fn hdr_highlight_boost(entering_working_rec2020: [f32; 3], scene_diffuse_white: f32, peak_ratio: f32) -> f32 {
    if !peak_ratio.is_finite() || peak_ratio <= 1.0 || !scene_diffuse_white.is_finite() || scene_diffuse_white <= 0.0 {
        return 1.0;
    }
    // Яркость в линейном Rec. 2020 (BT.2020 коэффициенты Y).
    let y_scene = (0.2627 * entering_working_rec2020[0]
        + 0.6780 * entering_working_rec2020[1]
        + 0.0593 * entering_working_rec2020[2])
        .max(0.0);
    if y_scene.is_nan() || y_scene <= scene_diffuse_white {
        return 1.0;
    }
    let excess = y_scene / scene_diffuse_white - 1.0;
    let headroom = peak_ratio - 1.0;
    1.0 + headroom * (excess / (excess + headroom))
}

/// Мягкий роллофф линейного HDR-света (`1.0 = 203 нит`, света `> 1.0`) в диапазон SDR `[0, 1]`
/// с сохранением середины и оттенка — для предпросмотра HDR-потока на SDR-экране.
pub fn hdr_linear_to_sdr_rolloff(linear_rel_diffuse_white: [f32; 3]) -> [f32; 3] {
    let max_c = linear_rel_diffuse_white
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold(0.0_f32, f32::max);
    if max_c <= 0.0 {
        return [0.0; 3];
    }
    if max_c <= 1.0 {
        return linear_rel_diffuse_white.map(|c| c.clamp(0.0, 1.0));
    }
    // Выше 0.85 плавно сжимаем пик `> 1.0` к `1.0` по максимуму канала, не ломая соотношение RGB.
    let knee = 0.85_f32;
    let headroom = 1.0 - knee;
    let compressed_max = knee + headroom * ((max_c - knee) / ((max_c - knee) + headroom));
    let scale = compressed_max / max_c;
    linear_rel_diffuse_white.map(|c| (c * scale).clamp(0.0, 1.0))
}

/// Вспомогательное кодирование линейного SDR-пикселя в sRGB с зажимом `[0, 1]`.
pub(crate) fn encode_sdr_clamped(linear: [f32; 3]) -> [f32; 3] {
    linear.map(|c| srgb_encode(c.clamp(0.0, 1.0)))
}
