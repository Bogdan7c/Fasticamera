//! Чистая логика теста «Vulkan → входная Surface MediaCodec» (собирается и тестируется на host):
//! проверка параметров, политика выбора формата swapchain, генератор тестовых кадров (solid /
//! stress noise / 10-bit ramp), время показа, статистика p95 и медиана.
//!
//! Форматы и цветовые пространства здесь хранятся как «сырые» числа Vulkan (`VkFormat`,
//! `VkColorSpaceKHR`), чтобы модуль не зависел от `ash` (его нет на host-сборке).

/// `VK_FORMAT_R8G8B8A8_UNORM`.
pub const FORMAT_R8G8B8A8_UNORM: i32 = 37;
/// `VK_FORMAT_A2R10G10B10_UNORM_PACK32`.
pub const FORMAT_A2R10G10B10_UNORM: i32 = 58;
/// `VK_FORMAT_A2B10G10R10_UNORM_PACK32`.
pub const FORMAT_A2B10G10R10_UNORM: i32 = 64;
/// `VK_COLOR_SPACE_SRGB_NONLINEAR_KHR`.
pub const COLOR_SPACE_SRGB_NONLINEAR: i32 = 0;
/// `VK_COLOR_SPACE_HDR10_HLG_EXT`.
pub const COLOR_SPACE_HDR10_HLG: i32 = 1_000_104_003;
/// `VK_COLOR_SPACE_HDR10_ST2084_EXT`.
pub const COLOR_SPACE_HDR10_ST2084: i32 = 1_000_104_008;
/// `VK_COLOR_SPACE_PASS_THROUGH_EXT`.
pub const COLOR_SPACE_PASS_THROUGH: i32 = 1_000_104_009;

/// Режим заполнения кадров при подаче в `MediaCodec`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PatternMode {
    /// Однотонная заливка (быстрый базовый тест без нагрузки на квантователь кодера).
    #[default]
    Solid = 0,
    /// Высокоэнтропийный шум + движущиеся полосы (проверка реального потолка битрейта).
    StressNoiseAndBar = 1,
    /// Плавный 10-битный серый градиент `0..=1023` (проверка квантователя и отсутствия бандинга).
    Ramp10Bit = 2,
}

impl PatternMode {
    pub fn from_jni(code: i32) -> Result<Self, String> {
        match code {
            0 => Ok(Self::Solid),
            1 => Ok(Self::StressNoiseAndBar),
            2 => Ok(Self::Ramp10Bit),
            _ => Err(format!("неизвестный pattern_mode={code} (0=solid, 1=stress, 2=ramp10)")),
        }
    }
}

/// Предпочтение цветового пространства swapchain на поверхности кодера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpacePref {
    #[default]
    Auto = 0,
    Srgb = 1,
    Pq = 2,
    Hlg = 3,
    Unspecified = 4,
}

impl ColorSpacePref {
    pub fn from_jni(code: i32) -> Result<Self, String> {
        match code {
            0 => Ok(Self::Auto),
            1 => Ok(Self::Srgb),
            2 => Ok(Self::Pq),
            3 => Ok(Self::Hlg),
            4 => Ok(Self::Unspecified),
            _ => Err(format!("неизвестный color_space_pref={code}")),
        }
    }
}

/// Пара «формат + цветовое пространство» в сыром виде.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawSurfaceFormat {
    pub format: i32,
    pub color_space: i32,
}

/// Проверенные параметры теста (приходят из Kotlin как знаковые числа).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderParams {
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    /// Интервал между кадрами, нс. 0 — без паузы между кадрами.
    pub frame_interval_ns: u64,
    pub prefer_ten_bit: bool,
    pub pattern_mode: PatternMode,
    pub color_space_pref: ColorSpacePref,
}

impl RenderParams {
    pub fn from_jni(
        width: i32,
        height: i32,
        frames: i32,
        frame_interval_ns: i64,
        prefer_ten_bit: bool,
    ) -> Result<Self, String> {
        Self::from_jni_ex(width, height, frames, frame_interval_ns, prefer_ten_bit, 0, 0)
    }

    /// Переводит знаковые JNI-значения в беззнаковые, отвергая бессмысленные.
    pub fn from_jni_ex(
        width: i32,
        height: i32,
        frames: i32,
        frame_interval_ns: i64,
        prefer_ten_bit: bool,
        pattern_mode: i32,
        color_space_pref: i32,
    ) -> Result<Self, String> {
        let positive = |value: i32, name: &str| {
            u32::try_from(value)
                .ok()
                .filter(|v| *v > 0)
                .ok_or(format!("{name} должен быть > 0, получено {value}"))
        };
        Ok(Self {
            width: positive(width, "width")?,
            height: positive(height, "height")?,
            frames: u32::try_from(frames).map_err(|_| format!("frames должен быть >= 0, получено {frames}"))?,
            frame_interval_ns: u64::try_from(frame_interval_ns)
                .map_err(|_| format!("frameIntervalNs должен быть >= 0, получено {frame_interval_ns}"))?,
            prefer_ten_bit,
            pattern_mode: PatternMode::from_jni(pattern_mode)?,
            color_space_pref: ColorSpacePref::from_jni(color_space_pref)?,
        })
    }
}

/// Является ли формат 10-битным (A2…10G10R10 UNORM).
pub fn is_ten_bit_format(format: i32) -> bool {
    matches!(format, FORMAT_A2R10G10B10_UNORM | FORMAT_A2B10G10R10_UNORM)
}

fn cs_rank(color_space: i32, pref: ColorSpacePref) -> u8 {
    match pref {
        ColorSpacePref::Auto | ColorSpacePref::Srgb => match color_space {
            COLOR_SPACE_SRGB_NONLINEAR => 0,
            COLOR_SPACE_HDR10_ST2084 => 1,
            COLOR_SPACE_HDR10_HLG => 2,
            _ => 3,
        },
        ColorSpacePref::Pq => match color_space {
            COLOR_SPACE_HDR10_ST2084 => 0,
            COLOR_SPACE_HDR10_HLG => 1,
            COLOR_SPACE_SRGB_NONLINEAR => 2,
            _ => 3,
        },
        ColorSpacePref::Hlg => match color_space {
            COLOR_SPACE_HDR10_HLG => 0,
            COLOR_SPACE_HDR10_ST2084 => 1,
            COLOR_SPACE_SRGB_NONLINEAR => 2,
            _ => 3,
        },
        ColorSpacePref::Unspecified => match color_space {
            COLOR_SPACE_PASS_THROUGH => 0,
            COLOR_SPACE_SRGB_NONLINEAR => 1,
            _ => 2,
        },
    }
}

/// Ранг пары (меньше — лучше).
fn rank(candidate: &RawSurfaceFormat, prefer_ten_bit: bool, pref: ColorSpacePref) -> u8 {
    if prefer_ten_bit && is_ten_bit_format(candidate.format) {
        return cs_rank(candidate.color_space, pref);
    }
    match (
        candidate.format == FORMAT_R8G8B8A8_UNORM,
        cs_rank(candidate.color_space, pref),
    ) {
        (true, 0) => 4,
        (true, r) => 4 + r,
        _ => 10,
    }
}

/// Выбирает формат swapchain; `None` только если список пуст. При равных рангах — первый.
pub fn select_surface_format(available: &[RawSurfaceFormat], prefer_ten_bit: bool) -> Option<RawSurfaceFormat> {
    select_surface_format_with_pref(available, prefer_ten_bit, ColorSpacePref::Auto)
}

pub fn select_surface_format_with_pref(
    available: &[RawSurfaceFormat],
    prefer_ten_bit: bool,
    pref: ColorSpacePref,
) -> Option<RawSurfaceFormat> {
    available
        .iter()
        .copied()
        .min_by_key(|candidate| rank(candidate, prefer_ten_bit, pref))
}

/// Число картинок swapchain: не меньше 5 (по опыту 06a: убирает стартовый голод C2-кодера)
/// и не меньше `min`, не больше `max` (0 = без предела).
pub fn choose_image_count(min_count: u32, max_count: u32) -> u32 {
    let wanted = min_count.max(5);
    if max_count == 0 { wanted } else { wanted.min(max_count) }
}

/// Цвет очистки кадра: меняется каждый кадр, чтобы энкодер получал разные картинки.
pub fn frame_clear_color(frame_index: u32) -> [f32; 4] {
    let phase = (frame_index % 60) as f32 / 60.0;
    [phase, 1.0 - phase, 0.5, 1.0]
}

/// Упаковка 10-битного RGB (или 8-битного при fallback) под конкретный `VkFormat`.
#[inline]
pub fn pack_rgb10(r10: u32, g10: u32, b10: u32, vk_format: i32) -> u32 {
    let r = r10.min(1023);
    let g = g10.min(1023);
    let b = b10.min(1023);
    match vk_format {
        FORMAT_A2B10G10R10_UNORM => (3 << 30) | (b << 20) | (g << 10) | r,
        FORMAT_A2R10G10B10_UNORM => (3 << 30) | (r << 20) | (g << 10) | b,
        _ => (255 << 24) | ((b >> 2) << 16) | ((g >> 2) << 8) | (r >> 2),
    }
}

/// Заполняет плоский буфер `width * total_rows` пикселей (`u32`) для копирования в `VkImage`.
/// Для `StressNoiseAndBar` даёт высокую энтропию (чтобы аппаратный кодек честно держал битрейт),
/// для `Ramp10Bit` — гладкий 10-битный горизонтальный серый градиент `0..=1023`.
pub fn fill_pattern_buffer(
    width: u32,
    total_rows: u32,
    vk_format: i32,
    pattern: PatternMode,
    out: &mut Vec<u32>,
) {
    let total = (width as usize).saturating_mul(total_rows as usize);
    out.resize(total, 0);
    if width == 0 || total_rows == 0 {
        return;
    }
    match pattern {
        PatternMode::Solid => {
            let px = pack_rgb10(512, 512, 512, vk_format);
            out.fill(px);
        }
        PatternMode::StressNoiseAndBar => {
            let w = width as usize;
            let h = total_rows as usize;
            for y in 0..h {
                let row = &mut out[y * w..(y + 1) * w];
                let by = (y / 8) as u64;
                let base_y = (y * 768) / h.max(1);
                let band_x = ((y * 17) % w.max(1)).min(w - 1);
                for (x, dst) in row.iter_mut().enumerate() {
                    // Сжимаемый высокодетальный паттерн: плавный 2D градиент + фактура блоков 8×8
                    // + умеренное зерно ±64 вокруг базы + движущаяся диагональная полоса.
                    let bx = (x / 8) as u64;
                    let mut h8 = bx.wrapping_mul(0x9E37_79B9_7F4A_7C15)
                        ^ by.wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    h8 ^= h8 >> 29;
                    h8 = h8.wrapping_mul(0x94D0_49BB_1331_11EB);
                    h8 ^= h8 >> 31;
                    let block_bias = (h8 & 0xFF) as i32; // 0..255
                    let fine_hash = ((x as u64).wrapping_mul(0x2545_F491_4F6C_DD1D)
                        ^ (y as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
                        >> 57; // 0..127 (зерно ±64)
                    let base_x = (x * 768) / w.max(1);
                    let mut r = (base_x as i32 + block_bias / 2 + fine_hash as i32 - 64).clamp(0, 1023) as u32;
                    let mut g = (base_y as i32 + block_bias / 2 + (127 - fine_hash as i32) - 64).clamp(0, 1023) as u32;
                    let mut b = (((base_x + base_y) / 2) as i32 + block_bias / 2 + ((fine_hash as i32) ^ 0x3F) - 64)
                        .clamp(0, 1023) as u32;
                    if x.abs_diff(band_x) < 32 {
                        r = 900;
                        g = 120;
                        b = 900;
                    }
                    *dst = pack_rgb10(r, g, b, vk_format);
                }
            }
        }
        PatternMode::Ramp10Bit => {
            let w = width as usize;
            let h = total_rows as usize;
            let denom = (w - 1).max(1);
            for y in 0..h {
                let row = &mut out[y * w..(y + 1) * w];
                for (x, dst) in row.iter_mut().enumerate() {
                    let level = ((x * 1023) / denom) as u32;
                    // Верхние 75% кадра — чистый монотонный 10-бит серый градиент 0..1023,
                    // нижние 25% — отдельные 10-бит R/G/B рампы для оценки цветного квантования.
                    let (r, g, b) = if y * 4 < h * 3 {
                        (level, level, level)
                    } else if (y * 12) < h * 10 {
                        (level, 0, 0)
                    } else if (y * 12) < h * 11 {
                        (0, level, 0)
                    } else {
                        (0, 0, level)
                    };
                    *dst = pack_rgb10(r, g, b, vk_format);
                }
            }
        }
    }
}

/// Желаемое время показа кадра (нс): `base + index * interval`, без переполнения.
pub fn desired_present_time_ns(base_ns: u64, frame_index: u32, frame_interval_ns: u64) -> u64 {
    base_ns.saturating_add(u64::from(frame_index).saturating_mul(frame_interval_ns))
}

/// Перцентиль по отсортированным/неотсортированным значениям (`p` в `0..=100`); пустой набор → 0.
pub fn percentile_u64(values: &[u64], pct: u32) -> u64 {
    if values.is_empty() {
        return 0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    let idx = ((sorted.len() - 1) * (pct.min(100) as usize)) / 100;
    sorted[idx]
}

/// Медиана (для чётного числа — верхняя из двух средних); пустой набор → 0.
pub fn median_u64(values: &[u64]) -> u64 {
    let mut sorted = values.to_vec();
    sorted.sort_unstable();
    sorted.get(sorted.len() / 2).copied().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn pair(format: i32, color_space: i32) -> RawSurfaceFormat {
        RawSurfaceFormat { format, color_space }
    }

    #[test]
    fn ten_bit_preferred_when_available() {
        let list = [pair(FORMAT_R8G8B8A8_UNORM, 0), pair(FORMAT_A2B10G10R10_UNORM, 0)];
        assert_eq!(
            select_surface_format(&list, true),
            Some(pair(FORMAT_A2B10G10R10_UNORM, 0))
        );
    }

    #[test]
    fn ten_bit_ignored_when_not_requested() {
        let list = [pair(FORMAT_A2B10G10R10_UNORM, 0), pair(FORMAT_R8G8B8A8_UNORM, 0)];
        assert_eq!(
            select_surface_format(&list, false),
            Some(pair(FORMAT_R8G8B8A8_UNORM, 0))
        );
    }

    #[test]
    fn color_space_pref_selects_pq_or_hlg_when_asked() {
        let list = [
            pair(FORMAT_A2B10G10R10_UNORM, COLOR_SPACE_SRGB_NONLINEAR),
            pair(FORMAT_A2B10G10R10_UNORM, COLOR_SPACE_HDR10_HLG),
            pair(FORMAT_A2B10G10R10_UNORM, COLOR_SPACE_HDR10_ST2084),
        ];
        assert_eq!(
            select_surface_format_with_pref(&list, true, ColorSpacePref::Pq),
            Some(list[2])
        );
        assert_eq!(
            select_surface_format_with_pref(&list, true, ColorSpacePref::Hlg),
            Some(list[1])
        );
    }

    #[test]
    fn image_count_respects_minimum_five_and_limits() {
        assert_eq!(choose_image_count(2, 0), 5);
        assert_eq!(choose_image_count(6, 0), 6);
        assert_eq!(choose_image_count(2, 8), 5);
        assert_eq!(choose_image_count(2, 3), 3);
    }

    #[test]
    fn ramp10_contains_all_1024_levels() {
        let mut buf = Vec::new();
        fill_pattern_buffer(2048, 16, FORMAT_A2B10G10R10_UNORM, PatternMode::Ramp10Bit, &mut buf);
        let mut seen = [false; 1024];
        for px in &buf[..2048] {
            let r = (px & 0x3FF) as usize;
            let g = ((px >> 10) & 0x3FF) as usize;
            let b = ((px >> 20) & 0x3FF) as usize;
            assert_eq!(r, g);
            assert_eq!(g, b);
            seen[r] = true;
        }
        assert!(seen.iter().all(|&v| v), "в 10-бит рампе должны присутствовать все 1024 уровня");
    }

    #[test]
    fn stress_pattern_has_high_variation() {
        let mut buf = Vec::new();
        fill_pattern_buffer(128, 32, FORMAT_A2B10G10R10_UNORM, PatternMode::StressNoiseAndBar, &mut buf);
        let unique: std::collections::HashSet<u32> = buf.iter().copied().collect();
        assert!(unique.len() > 2000, "ожидался высокоэнтропийный шум, уникальных={}", unique.len());
    }

    #[test]
    fn params_reject_nonsense() {
        assert!(RenderParams::from_jni(0, 2160, 10, 0, false).is_err());
        assert!(RenderParams::from_jni_ex(1920, 1080, 10, 0, false, 99, 0).is_err());
        assert!(RenderParams::from_jni_ex(1920, 1080, 10, 0, false, 1, 2).is_ok());
    }

    #[test]
    fn percentile_and_median_work() {
        assert_eq!(median_u64(&[]), 0);
        assert_eq!(median_u64(&[9, 1, 5]), 5);
        assert_eq!(percentile_u64(&(1..=100).collect::<Vec<_>>(), 95), 95);
    }
}
