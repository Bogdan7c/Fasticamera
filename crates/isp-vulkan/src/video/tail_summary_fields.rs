//! Поля сводки видео-хвоста: имена, виды, пределы и две записи журнала, на которые режется один проход.
//!
//! Шейдер хвоста (`video_tail_summary.glsl`) считает ОДИННАДЦАТЬ полей за один проход; журнал получает из них две
//! записи (сессия 03 flight-recorder):
//! * `video_tail` (слой `processing_zoom`) — поля `0..7`, ровно те семь, что были с сессии 01a;
//! * `video_warp` (слой `stabilization`) — поля `6..11`: `edge_px` (общий с `video_tail`) и четыре поля варпа.
//!
//! Порядок и имена здесь — зеркало шейдера; согласованность с ним (индексы, маска «максимум», пределы) проверяют тесты
//! ниже, которые читают сам файл шейдера.

use std::ops::Range;

use gpu_vulkan::shader_summary::SummaryFieldKind;

/// Имена семи полей записи `video_tail` по порядку полей шейдера (`video_tail_summary.glsl`, там же — определения).
pub const VIDEO_TAIL_SUMMARY_FIELD_NAMES: &[&str] = &[
    "clipped_px",
    "crushed_px",
    "over_range_px",
    "out_of_gamut_px",
    "luma_q1023_sum",
    "high_lut_weight_q255_sum",
    "edge_px",
];

/// Имена пяти полей записи `video_warp`: `edge_px` и четыре поля варпа. Единица — пиксель выхода; длины — пиксели
/// СЕНСОРА (полезной области) в четвертях (`q4`):
/// * `edge_px` — выборки за краем мозаики (то же число, что у `video_tail`);
/// * `edge_margin_q4_min` — наименьший запас от позиции выборки до края мозаики по зоне, `≥ 0`, не больше
///   [`EDGE_MARGIN_CAP_Q4`]; `0` — выборка на самом крае или за ним (вылет — в следующем поле);
/// * `edge_overrun_q4_max` — наибольший вылет позиции выборки ЗА край мозаики по зоне (`0` — вылета нет);
/// * `still_shift_q4_max` — наибольший сдвиг выборки относительно «неподвижной камеры»;
/// * `still_shift_q4_sum` — сумма сдвигов по пикселям зоны (среднее — сумма / (4 × пиксели зоны)); вклад одного пикселя
///   ограничен [`STILL_SHIFT_SUM_CAP_Q4`].
pub const VIDEO_WARP_SUMMARY_FIELD_NAMES: &[&str] = &[
    "edge_px",
    "edge_margin_q4_min",
    "edge_overrun_q4_max",
    "still_shift_q4_max",
    "still_shift_q4_sum",
];

/// Какие поля шейдера (по номерам) входят в запись `video_tail`.
pub const VIDEO_TAIL_RECORD_SHADER_FIELDS: Range<usize> = 0..7;
/// Какие поля шейдера (по номерам) входят в запись `video_warp`.
pub const VIDEO_WARP_RECORD_SHADER_FIELDS: Range<usize> = 6..11;

/// Предел запаса до края, четверти пикселя (4095,75 пикселя): запас больше «не различается». Зеркало
/// `VIDEO_SUMMARY_EDGE_MARGIN_CAP_Q4` шейдера.
pub const EDGE_MARGIN_CAP_Q4: u32 = 16_383;
/// Предел вылета за край, четверти пикселя. Зеркало `VIDEO_SUMMARY_OVERRUN_CAP_Q4`.
pub const EDGE_OVERRUN_CAP_Q4: u32 = 65_535;
/// Предел наибольшего сдвига, четверти пикселя. Зеркало `VIDEO_SUMMARY_STILL_SHIFT_MAX_CAP_Q4`.
pub const STILL_SHIFT_MAX_CAP_Q4: u32 = 65_535;
/// Предел вклада ОДНОГО пикселя в СУММУ сдвигов, четверти пикселя (255,75 пикселя): по нему сумма зоны не переполняет
/// `u32` (проверка `check_sums_fit`). Зеркало `VIDEO_SUMMARY_STILL_SHIFT_SUM_CAP_Q4`.
pub const STILL_SHIFT_SUM_CAP_Q4: u32 = 1_023;

/// Имена всех полей шейдера по порядку (11 штук): `video_tail` (0..7) и поля варпа (7..11).
pub(super) const SHADER_FIELD_NAMES: &[&str] = &[
    "clipped_px",
    "crushed_px",
    "over_range_px",
    "out_of_gamut_px",
    "luma_q1023_sum",
    "high_lut_weight_q255_sum",
    "edge_px",
    "edge_margin_q4_min",
    "edge_overrun_q4_max",
    "still_shift_q4_max",
    "still_shift_q4_sum",
];

/// Вид каждого поля шейдера. Зеркало `SHADER_SUMMARY_MAX_FIELD_MASK 0x380u` в `video_tail_summary.glsl`: поля 7, 8, 9
/// копятся максимумом (7 — «минимум» в перевёрнутом виде), остальные — суммы.
pub(super) const SHADER_FIELD_KINDS: &[SummaryFieldKind] = &[
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::MinAtMost {
        cap: EDGE_MARGIN_CAP_Q4,
    },
    SummaryFieldKind::Max,
    SummaryFieldKind::Max,
    SummaryFieldKind::Sum,
];

/// Наибольший вклад ОДНОГО пикселя в одно поле-СУММУ (`luma_q1023_sum` — до 1023, сдвиг — до
/// [`STILL_SHIFT_SUM_CAP_Q4`]): по нему проверяется, что сумма по зоне помещается в `u32` шейдера.
pub(super) const MAX_SUM_FIELD_VALUE_PER_PIXEL: u64 = 1023;

#[cfg(test)]
mod tests {
    use gpu_vulkan::shader_summary::SummaryFields;

    use super::*;

    const TAIL_GLSL: &str = include_str!("../../shaders/video_tail_summary.glsl");

    /// Значение `const uint ИМЯ = число u;` из шейдера.
    fn glsl_uint_constant(name: &str) -> u32 {
        let marker = format!("const uint {name} = ");
        let start = TAIL_GLSL
            .find(&marker)
            .unwrap_or_else(|| panic!("в шейдере нет константы {name}"))
            + marker.len();
        let digits: String = TAIL_GLSL[start..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().unwrap_or_else(|_| panic!("константа {name} не число"))
    }

    #[test]
    fn the_two_records_are_slices_of_the_shader_field_list() {
        assert_eq!(SHADER_FIELD_NAMES.len(), SHADER_FIELD_KINDS.len());
        assert_eq!(
            &SHADER_FIELD_NAMES[VIDEO_TAIL_RECORD_SHADER_FIELDS],
            VIDEO_TAIL_SUMMARY_FIELD_NAMES
        );
        assert_eq!(
            &SHADER_FIELD_NAMES[VIDEO_WARP_RECORD_SHADER_FIELDS],
            VIDEO_WARP_SUMMARY_FIELD_NAMES
        );
        assert_eq!(
            VIDEO_TAIL_SUMMARY_FIELD_NAMES.len(),
            7,
            "запись video_tail — прежние семь полей"
        );
        assert!(SummaryFields::with_kinds(SHADER_FIELD_NAMES, SHADER_FIELD_KINDS).is_ok());
    }

    #[test]
    fn field_numbers_and_the_maximum_mask_match_the_shader_source() {
        for (index, name) in SHADER_FIELD_NAMES.iter().enumerate() {
            let constant = format!("VIDEO_SUMMARY_{}", name.to_ascii_uppercase());
            assert_eq!(
                glsl_uint_constant(&constant) as usize,
                index,
                "номер поля {name} в шейдере"
            );
        }
        let fields = SummaryFields::with_kinds(SHADER_FIELD_NAMES, SHADER_FIELD_KINDS).unwrap();
        let marker = "#define SHADER_SUMMARY_MAX_FIELD_MASK 0x";
        let start = TAIL_GLSL.find(marker).expect("маска «максимум» объявлена в шейдере") + marker.len();
        let hex: String = TAIL_GLSL[start..].chars().take_while(char::is_ascii_hexdigit).collect();
        assert_eq!(
            u32::from_str_radix(&hex, 16).unwrap(),
            fields.max_field_mask(),
            "маска «максимум»"
        );
        assert!(
            TAIL_GLSL.contains(&format!("#if SHADER_SUMMARY_FIELDS != {}", SHADER_FIELD_NAMES.len())),
            "число полей шейдера"
        );
    }

    #[test]
    fn caps_match_the_shader_source_and_the_sum_cap_keeps_the_u32_guard_valid() {
        assert_eq!(
            glsl_uint_constant("VIDEO_SUMMARY_EDGE_MARGIN_CAP_Q4"),
            EDGE_MARGIN_CAP_Q4
        );
        assert_eq!(glsl_uint_constant("VIDEO_SUMMARY_OVERRUN_CAP_Q4"), EDGE_OVERRUN_CAP_Q4);
        assert_eq!(
            glsl_uint_constant("VIDEO_SUMMARY_STILL_SHIFT_MAX_CAP_Q4"),
            STILL_SHIFT_MAX_CAP_Q4
        );
        assert_eq!(
            glsl_uint_constant("VIDEO_SUMMARY_STILL_SHIFT_SUM_CAP_Q4"),
            STILL_SHIFT_SUM_CAP_Q4
        );
        // Охрана переполнения считает вклад пикселя в сумму не больше `MAX_SUM_FIELD_VALUE_PER_PIXEL`.
        assert!(u64::from(STILL_SHIFT_SUM_CAP_Q4) <= MAX_SUM_FIELD_VALUE_PER_PIXEL);
    }
}
