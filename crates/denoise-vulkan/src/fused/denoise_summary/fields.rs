//! Словарь сводок шумодава (flight-recorder 04, слой `denoise`): стадии, имена и виды полей, единицы, форма групп и
//! защита суммы от переполнения `u32`. Единственный источник правды для CPU; смысл полей и их подсчёт — шейдерные
//! заголовки `fused_{hot,temporal,readout,spatial}_summary.glsl` (в каждом — определение каждого поля и запас `u32`).
//!
//! # Единицы и зоны
//! У всех четырёх стадий единица — ЯЧЕЙКА 2×2 (`unit = "cell"`), но сетка у стадий разная:
//! * `denoise_hot`, `denoise_readout`, `denoise_spatial` — сетка ТЕКУЩЕГО кадра (активная область превью);
//! * `denoise_temporal` — сетка ЯКОРЯ (куда пишется память), а выход рабочей группы — внутренняя плитка 14×14 (группа
//!   16×16 нитей, крайние нити — гало). Запись журнала обязана описывать группу как 14×14: так её отдаёт
//!   [`DenoiseSummaryStage::group_extent`].
//!
//! Прямоугольники зон у стадий поэтому различаются даже при одной сетке зон: сравнивать зоны разных стадий надо через
//! `SummaryZoneMap::zone_rect`, а не по номерам зон.

use gpu_vulkan::shader_summary::{
    GroupCount2d, SummaryDispatchShape, SummaryError, SummaryFieldKind, SummaryFields, SummaryZoneMap, UnitExtent,
};

use super::super::pipelines::{
    PASS1_PLANE_WG_X, PASS1_PLANE_WG_Y, SPATIAL_WG_SIZE, TEMPORAL_OUT_WG_X, TEMPORAL_OUT_WG_Y, UPDATE_SHARED_TILE,
    UPDATE_WG_SIZE,
};

/// Имена девяти полей `denoise_hot` по порядку полей шейдера (`fused_hot_summary.glsl`).
pub const DENOISE_HOT_SUMMARY_FIELD_NAMES: &[&str] = &[
    "suspect_cells",
    "suspect_px",
    "replaced_px",
    "hot_px",
    "cold_px",
    "kept_by_support_px",
    "static_map_px",
    "patched_cells",
    "patch_overflow_cells",
];

/// Имена одиннадцати полей `denoise_temporal` (`fused_temporal_summary.glsl`).
pub const DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES: &[&str] = &[
    "restart_cells",
    "rebase_cells",
    "full_trust_cells",
    "partial_trust_cells",
    "rejected_cells",
    "unexplained_cells",
    "no_history_cells",
    "out_of_frame_cells",
    "saturated_cells",
    "accepted_d2_q64_sum",
    "weight_q1023_sum",
];

/// Имена девяти полей `denoise_readout` (`fused_readout_summary.glsl`).
pub const DENOISE_READOUT_SUMMARY_FIELD_NAMES: &[&str] = &[
    "restart_cells",
    "fresh_cells",
    "all_clipped_cells",
    "no_projection_cells",
    "memory_cells",
    "mixed_clip_cells",
    "n_lt3_cells",
    "at_limit_cells",
    "n_eff_q2_sum",
];

/// Имена одиннадцати полей `denoise_spatial` (`fused_spatial_summary.glsl`).
pub const DENOISE_SPATIAL_SUMMARY_FIELD_NAMES: &[&str] = &[
    "bypass_cells",
    "y_cleaned_cells",
    "n_lt3_cells",
    "clipped_kept_cells",
    "fresh_luma_mix_q255_sum",
    "n_eff_q2_sum",
    "strength_scale_q64_sum",
    "chroma_change_q64_sum",
    "luma_change_q64_sum",
    "chroma_change_q64_max",
    "luma_change_q64_max",
];

/// Виды полей `denoise_spatial`: последние два копятся максимумом, остальные — суммой (маска шейдера `0x600u`).
static SPATIAL_FIELD_KINDS: [SummaryFieldKind; 11] = [
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Sum,
    SummaryFieldKind::Max,
    SummaryFieldKind::Max,
];

/// Предел `d2` (средний квадрат отличия в сигмах) для `accepted_d2_q64_sum`. Зеркало `TSUM_ACCEPTED_D2_CAP` шейдера.
pub const TEMPORAL_ACCEPTED_D2_CAP: u32 = 16;
/// Знаменатель фиксированной запятой `accepted_d2_q64_sum` (1/64). Зеркало `TSUM_D2_SCALE` шейдера.
pub const TEMPORAL_ACCEPTED_D2_SCALE: u32 = 64;
/// Предел изменения яркости/цвета и множителя силы (σ и единицы множителя) в `denoise_spatial`. Зеркало
/// `SSUM_CHANGE_CAP` и `SSUM_SCALE_CAP` шейдера.
pub const SPATIAL_CHANGE_CAP_SIGMA: u32 = 16;
/// Знаменатель фиксированной запятой `*_q64_*` полей `denoise_spatial` (1/64). Зеркало `SSUM_FIXED_POINT` шейдера.
pub const SPATIAL_FIXED_POINT_SCALE: u32 = 64;

/// Стадия сводки шумодава: проход слитого шумодава, у которого есть близнец со сводкой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenoiseSummaryStage {
    /// Поиск горячих/холодных/битых пикселей (проход 1b).
    Hot,
    /// Обновление опорной памяти (проход 2, только кадры, сложенные с историей).
    Temporal,
    /// Выдача очищенной картинки из памяти (проход 3a).
    Readout,
    /// Пространственная чистка (проход 3b; при выключенном пространственном режиме не запускается).
    Spatial,
}

impl DenoiseSummaryStage {
    /// Все стадии по порядку прохода кадра.
    pub const ALL: [Self; 4] = [Self::Hot, Self::Temporal, Self::Readout, Self::Spatial];

    /// Имя стадии в записи журнала `shader_summary.stage`.
    pub const fn journal_name(self) -> &'static str {
        match self {
            Self::Hot => "denoise_hot",
            Self::Temporal => "denoise_temporal",
            Self::Readout => "denoise_readout",
            Self::Spatial => "denoise_spatial",
        }
    }

    /// Единица зон в записи журнала (`unit`): у всех стадий шумодава — ячейка 2×2.
    pub const fn unit_name(self) -> &'static str {
        "cell"
    }

    /// Имена полей по порядку (порядок = номер поля в шейдере и слова зоны в `SummaryReadout`).
    pub const fn field_names(self) -> &'static [&'static str] {
        match self {
            Self::Hot => DENOISE_HOT_SUMMARY_FIELD_NAMES,
            Self::Temporal => DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES,
            Self::Readout => DENOISE_READOUT_SUMMARY_FIELD_NAMES,
            Self::Spatial => DENOISE_SPATIAL_SUMMARY_FIELD_NAMES,
        }
    }

    /// Имена и виды полей для механизма сводки.
    pub fn fields(self) -> Result<SummaryFields, SummaryError> {
        match self {
            Self::Spatial => SummaryFields::with_kinds(self.field_names(), &SPATIAL_FIELD_KINDS),
            Self::Hot | Self::Temporal | Self::Readout => SummaryFields::new(self.field_names()),
        }
    }

    /// Размер ВЫХОДА рабочей группы в ячейках: то, что записывается в `group` журнала. У `Temporal` это внутренняя
    /// плитка 14×14 (а не 16×16 нитей группы).
    pub const fn group_extent(self) -> UnitExtent {
        match self {
            Self::Hot => UnitExtent {
                width: PASS1_PLANE_WG_X,
                height: PASS1_PLANE_WG_Y,
            },
            Self::Temporal => UnitExtent {
                width: UPDATE_SHARED_TILE,
                height: UPDATE_SHARED_TILE,
            },
            Self::Readout => UnitExtent {
                width: TEMPORAL_OUT_WG_X,
                height: TEMPORAL_OUT_WG_Y,
            },
            Self::Spatial => UnitExtent {
                width: SPATIAL_WG_SIZE,
                height: SPATIAL_WG_SIZE,
            },
        }
    }

    /// Нитей в рабочей группе: поле `i` сбрасывает нить `i`, поэтому нитей не меньше, чем полей.
    pub(super) const fn group_invocations(self) -> u32 {
        match self {
            Self::Hot => PASS1_PLANE_WG_X * PASS1_PLANE_WG_Y,
            Self::Temporal => UPDATE_WG_SIZE * UPDATE_WG_SIZE,
            Self::Readout => TEMPORAL_OUT_WG_X * TEMPORAL_OUT_WG_Y,
            Self::Spatial => SPATIAL_WG_SIZE * SPATIAL_WG_SIZE,
        }
    }

    /// Привязка буфера сводки в дескрипторах близнеца: следующая за всеми привязками обычного пайплайна. Зеркало
    /// `SHADER_SUMMARY_BINDING` обёртки `*_summary.comp` (сверяется тестом).
    pub(super) const fn summary_binding(self) -> u32 {
        match self {
            Self::Hot | Self::Temporal | Self::Spatial => 7,
            Self::Readout => 9,
        }
    }

    /// Наибольший вклад одной ячейки в поле-СУММУ: по нему проверяется, что сумма по зоне помещается в `u32`. Зеркало
    /// запаса в шейдерном заголовке стадии.
    pub const fn max_cell_contribution(self) -> u64 {
        match self {
            // До четырёх отсчётов в ячейке.
            Self::Hot => 4,
            // `d2` ограничен 16 при шаге 1/64.
            Self::Temporal => (TEMPORAL_ACCEPTED_D2_CAP * TEMPORAL_ACCEPTED_D2_SCALE) as u64,
            // Число кадров ≤ 64 при шаге 1/2.
            Self::Readout => 128,
            // Изменение и множитель ограничены 16 при шаге 1/64.
            Self::Spatial => (SPATIAL_CHANGE_CAP_SIGMA * SPATIAL_FIXED_POINT_SCALE) as u64,
        }
    }
}

/// Форма dispatch стадии в единицах механизма: группы покрывают выход `active_cells` ячеек ровно по формуле dispatch.
pub(super) fn stage_dispatch_shape(
    stage: DenoiseSummaryStage,
    active_cells: (u32, u32),
) -> Result<SummaryDispatchShape, SummaryError> {
    let group = stage.group_extent();
    SummaryDispatchShape::new(
        GroupCount2d {
            x: active_cells.0.div_ceil(group.width).max(1),
            y: active_cells.1.div_ceil(group.height).max(1),
        },
        group,
        UnitExtent {
            width: active_cells.0,
            height: active_cells.1,
        },
    )
}

/// Сумма поля в самой большой зоне не должна переполнить `u32` шейдера: иначе она молча завернулась бы. Возвращает
/// число ячеек самой большой зоны, если не помещается.
pub(super) fn zone_sum_overflow(stage: DenoiseSummaryStage, zone_map: &SummaryZoneMap) -> Option<u64> {
    let zone_cells = zone_map.max_zone_units();
    (zone_cells * stage.max_cell_contribution() > u64::from(u32::MAX)).then_some(zone_cells)
}

#[cfg(test)]
#[path = "fields_tests.rs"]
mod tests;
