//! Пары «эталон и вариант» стенда насыщения: какая работа сравнивается по картинке с какой (сессия 16a, пакет IL).
//!
//! Отпечаток выхода отвечает только «совпало или нет». Для неточных оптимизаций нужно «насколько»: у работы-варианта
//! в списке есть работа-эталон; после прогона обеих исполнитель читает байты их картинок и пишет в итог варианта отчёт
//! `ImageDiffReport` (max |Δ| в кодах 10 бит, число пикселей с Δ ≥ 1 и ≥ 2, гистограмма). Эталон обязан идти в списке
//! РАНЬШЕ варианта и на той же сцене: иначе отчёт честно говорит «эталон не прогонялся».
//!
//! Таблица — данные: новая пара — новая строка, GPU-кода здесь нет.
//!
//! У каждой пары — ворота ([`PairGate`], `denoise` 05, пакет I): двойник обязан совпасть бит в бит, пара «тот же
//! расчёт другим путём» — уложиться в названное число кодов, пара «рычаг меняет картинку» только сообщает отличие.
//! Ворота проверяет исполнитель на КАЖДОМ устройстве (`pair_comparison`), провал — вердикт строки `pair_gate`. До пакета
//! I ворота «≤ 1 разряда» жили только в тесте ПК, на телефоне пару с отличием в 3 кода никто не проверял.
//!
//! Член пары обязан отдавать картинку ([`picture_source`]): иначе сравнивать нечего, и исполнитель честно помечает строку
//! «картинку не отдаёт» (вердикт `no_picture`), а не оставляет вариант без заметки (сессия 04a, находка S2-03).

use super::catalog::WorkloadKind;

/// Пара: `variant` сравнивается с `reference`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePair {
    pub variant: &'static str,
    pub reference: &'static str,
    /// Какое отличие от эталона допустимо (проверяется на каждом устройстве).
    pub gate: PairGate,
}

/// Ворота пары: какое отличие варианта от эталона (max |Δ| по цветовым каналам в кодах формата картинки) допустимо.
/// Пара с воротами (всё, кроме [`PairGate::ReportOnly`]), которую сравнить не удалось (эталона нет в прогоне раньше
/// варианта, картинки разной формы), проваливает ворота (пакет J): двойник без эталона ничего не доказал.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PairGate {
    /// Вариант отличается по замыслу (рычаг вида): отличие только сообщается, сравнение не обязательно.
    ReportOnly,
    /// Двойник эталона в одном окне: картинки обязаны совпасть бит в бит — цвет И альфа.
    BitExact,
    /// Тот же расчёт другим путём: отличие не больше `codes` кодов ни в одном канале (ноль допустим).
    AtMostCodes { codes: u32 },
    /// Путь другой по замыслу, и разница путей известна: отличие обязано быть не меньше `min` кодов (ноль значит,
    /// что вариант тихо откатился на путь эталона) и не больше `max`.
    CodesWithin { min: u32, max: u32 },
    /// Стадия выключена по замыслу и обязана быть видна: отличие не меньше `min` кодов, потолка нет.
    AtLeastCodes { min: u32 },
}

impl PairGate {
    /// Есть ли у пары ворота (сравнение обязательно; «не сравнилось» — провал).
    pub const fn is_gated(self) -> bool {
        !matches!(self, Self::ReportOnly)
    }
}

/// Пары каталога (порядок не важен).
pub const PAIRS: &[ComparePair] = &[
    // Самопроверка механизма: двойник точной работы обязан совпасть с ней бит в бит (отчёт «Δ = 0»).
    ComparePair {
        variant: "viewfinder_awb_never_twin",
        reference: "viewfinder_awb_never",
        gate: PairGate::BitExact,
    },
    // Группа `look_cost` (14o): вариант «вкл» против «выкл»-эталона, который идёт в списке раньше. Заметка `diff_vs=`
    // в итоге варианта показывает, что рычаг действительно меняет картинку (иначе цена рычага — цена пустоты).
    ComparePair {
        variant: "look_product",
        reference: "look_neutral",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "look_tone_base_agx",
        reference: "look_tone_base_legacy",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "look_tone_base_aces",
        reference: "look_tone_base_legacy",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "look_tone_base_filmic",
        reference: "look_tone_base_legacy",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "look_wheels_sample",
        reference: "look_without_wheels",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "look_tone_sample",
        reference: "look_without_tone",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "look_primaries_sample",
        reference: "look_without_primaries",
        gate: PairGate::ReportOnly,
    },
    // Группа `scene_probe` (04a): тот же видоискатель без выходного сжатия охвата против продукта — на ПРОБНИКЕ.
    // Отличие обязано быть ненулевым (механизм сравнения на пробнике видит стадию). На ПК (RADV) эта стадия на пробнике
    // меняет ≈ 28 % пикселей (max |Δ| 419), на «натуре» — ≈ 0,3 % (max |Δ| 137): насыщенных цветов в «натуре» почти нет.
    // Ворота (пакет J) — только снизу: величина отличия зависит от вида и сцены, а Δ = 0 значит «стадию не видно».
    ComparePair {
        variant: "viewfinder_probe_without_output_gamut_compression",
        reference: "viewfinder_probe",
        gate: PairGate::AtLeastCodes { min: 1 },
    },
    // Группа `plane_cut` (`denoise` 05c): после перевода переднего прохода на поклеточное виньетирование 2×2
    // (`FrontCellLevelsStage`, бэклог 23) путь через плоскость использует ту же выборку карты теней по центру
    // ячейки, что и слитый проход (решение 174). Поэтому отличие с картой и без неё — не больше 1 разряда 10 бит
    // (0 кодов на RADV, ≤ 1 кода при разной склейке fma на Adreno).
    ComparePair {
        variant: "plane_cut_plane",
        reference: "plane_cut_fused",
        gate: PairGate::AtMostCodes { codes: 1 },
    },
    // Вторая основа чередования — двойник первой: в одном окне обязана совпасть бит в бит (иначе цены не сравнимы).
    ComparePair {
        variant: "plane_cut_fused_again",
        reference: "plane_cut_fused",
        gate: PairGate::BitExact,
    },
    // Налог разреза БЕЗ виньетирования (`denoise` 05, пакет I): различие путей без карты теней — только округления.
    ComparePair {
        variant: "plane_cut_plane_unshaded",
        reference: "plane_cut_fused_unshaded",
        gate: PairGate::AtMostCodes { codes: 1 },
    },
    ComparePair {
        variant: "plane_cut_fused_unshaded_again",
        reference: "plane_cut_fused_unshaded",
        gate: PairGate::BitExact,
    },
    // Группа `plane_cut_awb` (`denoise` 08): продуктовый передний проход с AWB + видоискатель из очищенной мозаики.
    ComparePair {
        variant: "pca_split",
        reference: "pca_fused",
        gate: PairGate::AtMostCodes { codes: 1 },
    },
    ComparePair {
        variant: "pca_fused_again",
        reference: "pca_fused",
        gate: PairGate::BitExact,
    },
    // Группа `temporal_vf` (`denoise` 05, G2): вторая основа — двойник первой (оба без стадии на одной серии, оба после
    // сброса и тех же K кадров отпечатка): бит в бит. Пар «кандидат → эталон» нет — они различаются по замыслу.
    ComparePair {
        variant: "tvf_ref2",
        reference: "tvf_ref",
        gate: PairGate::BitExact,
    },
    // Группа `temporal_anchored_vf` (`denoise` 05c): вторая основа чередования — двойник первой, бит в бит.
    ComparePair {
        variant: "tav_ref2",
        reference: "tav_ref",
        gate: PairGate::BitExact,
    },
    // Группа `demosaic_video` (`denoise` 07): слитый путь обязан совпасть с разрезанным до округления FMA (≤ 1 кода),
    // а повтор эталона в конце группы — бит в бит.
    ComparePair {
        variant: "dm_bil_fused",
        reference: "dm_bil_sep",
        gate: PairGate::AtMostCodes { codes: 1 },
    },
    ComparePair {
        variant: "dm_ha_fused",
        reference: "dm_ha_sep",
        gate: PairGate::AtMostCodes { codes: 1 },
    },
    ComparePair {
        variant: "dm_hrc_fused",
        reference: "dm_hrc_sep",
        gate: PairGate::AtMostCodes { codes: 1 },
    },
    ComparePair {
        variant: "dm_v4_ref2",
        reference: "dm_v4_ref",
        gate: PairGate::BitExact,
    },
    // Группа `color_lut_video` (`denoise` 07): отклонение 3D-LUT от точного хвоста на пробнике.
    // Для 65³ DualCenterCorner (основная схема, `16b`) стоят строгие ворота ≤ 60 кодов; 33³ и SingleCorner — отчёт.
    ComparePair {
        variant: "cl_lut33_1_ha",
        reference: "cl_exact_ha",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "cl_lut65_1_ha",
        reference: "cl_exact_ha",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "cl_lut33_2_ha",
        reference: "cl_exact_ha",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "cl_lut65_2_ha",
        reference: "cl_exact_ha",
        gate: PairGate::AtMostCodes { codes: 60 },
    },
    ComparePair {
        variant: "cl_lut33_2_ha_fused",
        reference: "cl_exact_ha",
        gate: PairGate::ReportOnly,
    },
    ComparePair {
        variant: "cl_lut65_2_ha_fused",
        reference: "cl_exact_ha",
        gate: PairGate::AtMostCodes { codes: 60 },
    },
    ComparePair {
        variant: "cl_lut65_2_hrc_fused",
        reference: "cl_exact_hrc",
        gate: PairGate::ReportOnly,
    },
    // Группа `video_chain_16b` (`16b`): повтор эталона `vc16b_4k_isp_only` в конце группы — бит в бит.
    ComparePair {
        variant: "vc16b_4k_isp_only_again",
        reference: "vc16b_4k_isp_only",
        gate: PairGate::BitExact,
    },
    // Группа `shader_summary_cost` (flight-recorder 01a): сводка хвоста не имеет права менять картинку — каждый вариант
    // со сводкой (заголовок выключен, сетки 4×4 и 16×16, сводки хвоста и уровней вместе) и повтор основы совпадают с основой своего режима бит в бит.
    ComparePair {
        variant: "scs_1080p_off_disabled",
        reference: "scs_1080p_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_off_grid4",
        reference: "scs_1080p_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_off_grid16",
        reference: "scs_1080p_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_off_plain_again",
        reference: "scs_1080p_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_4k_off_disabled",
        reference: "scs_4k_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_4k_off_grid4",
        reference: "scs_4k_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_4k_off_grid16",
        reference: "scs_4k_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_4k_off_plain_again",
        reference: "scs_4k_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_full_disabled",
        reference: "scs_1080p_full_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_full_grid4",
        reference: "scs_1080p_full_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_full_grid16",
        reference: "scs_1080p_full_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_full_plain_again",
        reference: "scs_1080p_full_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_off_both_grid4",
        reference: "scs_1080p_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_off_both_grid16",
        reference: "scs_1080p_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_4k_off_both_grid4",
        reference: "scs_4k_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_4k_off_both_grid16",
        reference: "scs_4k_off_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_full_both_grid4",
        reference: "scs_1080p_full_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "scs_1080p_full_both_grid16",
        reference: "scs_1080p_full_plain",
        gate: PairGate::BitExact,
    },
    // Группа `denoise_summary_cost` (flight-recorder 04): сводки стадий шумодава не имеют права менять картинку — каждый
    // вариант (сетки 4×4, 16×16, 32×32, все слои сразу) и повтор основы совпадают с основой своей сцены бит в бит.
    ComparePair {
        variant: "dsc_1080p_grid4",
        reference: "dsc_1080p_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_1080p_grid16",
        reference: "dsc_1080p_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_1080p_grid32",
        reference: "dsc_1080p_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_1080p_all_grid16",
        reference: "dsc_1080p_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_1080p_plain_again",
        reference: "dsc_1080p_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_4k_grid4",
        reference: "dsc_4k_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_4k_grid16",
        reference: "dsc_4k_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_4k_grid32",
        reference: "dsc_4k_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_4k_all_grid16",
        reference: "dsc_4k_plain",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dsc_4k_plain_again",
        reference: "dsc_4k_plain",
        gate: PairGate::BitExact,
    },
    // Группа `video_stab_07` (`07`): повтор эталона `vs07_4k_isp_only` в конце группы — бит в бит.
    ComparePair {
        variant: "vs07_4k_isp_only_again",
        reference: "vs07_4k_isp_only",
        gate: PairGate::BitExact,
    },
    // Группа `video_lut_parity` (`16b`): паритет 65³ DualCenterCorner внутри VideoFastIsp на 4K пробнике
    // против точного хвоста по всем 4 основам тона. На ПК RADV без карты теней (L = 1.0): AgX ~57, ACES ~18,
    // filmic = 44, Legacy ~42 кодов; на OnePlus 11 (CPH2447, камера 2 с реальным виньетированием до 4,40× в 4K):
    // AgX = 73, ACES = 38, filmic = 55, Legacy = 85 кодов (пик — на пересветах/контрастных краях пробника).
    // Ворота откалиброваны под реальную карту теней OnePlus 11 + небольшой запас на Adreno FMA.
    ComparePair {
        variant: "vlp_agx_dual65",
        reference: "vlp_agx_exact",
        gate: PairGate::AtMostCodes { codes: 80 },
    },
    ComparePair {
        variant: "vlp_aces_dual65",
        reference: "vlp_aces_exact",
        gate: PairGate::AtMostCodes { codes: 45 },
    },
    ComparePair {
        variant: "vlp_filmic_dual65",
        reference: "vlp_filmic_exact",
        gate: PairGate::AtMostCodes { codes: 60 },
    },
    ComparePair {
        variant: "vlp_legacy_dual65",
        reference: "vlp_legacy_exact",
        gate: PairGate::AtMostCodes { codes: 90 },
    },
    // Группа `denoise_fused` (`denoise` 08b): разделённый `CellImageDn` (RGBA16F) против слитого продукта (tolerance <= 2 кода на fp16)
    // и повтор эталона в конце обеих групп — бит в бит.
    ComparePair {
        variant: "df_split_cell",
        reference: "df_ref",
        gate: PairGate::AtMostCodes { codes: 2 },
    },
    ComparePair {
        variant: "df_ref2",
        reference: "df_ref",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dfv_ref2",
        reference: "dfv_ref",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dff_ref2",
        reference: "dff_ref",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dfvf_ref2",
        reference: "dfvf_ref",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "ds_ref2",
        reference: "ds_ref",
        gate: PairGate::BitExact,
    },
    ComparePair {
        variant: "dp_split2",
        reference: "dp_split",
        gate: PairGate::BitExact,
    },
];

/// Откуда у работы картинка для сравнения «эталон и вариант».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureSource {
    /// Картинка выхода видоискателя: слитого прохода (`ViewfinderSaturation::output_pixels`) или видоискателя через
    /// плоскость (`PlaneViewfinderSaturation::output_pixels`, тот же размер и формат картинки).
    ViewfinderImage,
    /// Картинка выхода настроенной цепочки V4 (`HeadroomSaturation::output_pixels`).
    HeadroomV4Image,
    /// Работа картинку для сравнения не отдаёт (только отпечаток).
    NotGiven,
}

/// Откуда картинка у работы вида `kind`. Перебор исчерпывающий (без `_`): новый вид работы обязан явно сказать, отдаёт
/// ли он картинку. По этому же правилу исполнитель решает «картинки нет», а тест — что у каждого члена [`PAIRS`] она есть.
pub fn picture_source(kind: WorkloadKind) -> PictureSource {
    match kind {
        WorkloadKind::Viewfinder { .. }
        | WorkloadKind::ViewfinderLook { .. }
        | WorkloadKind::LookParity { .. }
        | WorkloadKind::PlaneViewfinder { .. }
        | WorkloadKind::ProductSplitViewfinder
        | WorkloadKind::FusedRawViewfinder { .. }
        | WorkloadKind::ScreenPreviewViewfinder { mode: _ }
        | WorkloadKind::DenoiseProfile { .. }
        | WorkloadKind::VideoChain16b { .. }
        | WorkloadKind::VideoChainSummary { .. }
        | WorkloadKind::VideoStab07 { .. }
        | WorkloadKind::PlaneCutUnshaded { .. } => PictureSource::ViewfinderImage,
        WorkloadKind::HeadroomV4Tuned(_) => PictureSource::HeadroomV4Image,
        WorkloadKind::Scopes { .. }
        | WorkloadKind::ScopesAblated { .. }
        | WorkloadKind::Compositor
        | WorkloadKind::Display { .. }
        | WorkloadKind::HeadroomV4
        | WorkloadKind::HeadroomV4WithStage { .. }
        | WorkloadKind::MotionAlign { .. }
        | WorkloadKind::Still
        | WorkloadKind::StillTuned { .. } => PictureSource::NotGiven,
    }
}

/// Эталон, с которым сравнивается работа `name` (`None` — работа ни с чем не сравнивается).
pub fn reference_of(name: &str) -> Option<&'static str> {
    PAIRS
        .iter()
        .find(|pair| pair.variant == name)
        .map(|pair| pair.reference)
}

/// Эталон и ворота пары, в которой работа `name` — вариант (`None` — работа ни с чем не сравнивается).
pub fn pair_of_variant(name: &str) -> Option<ComparePair> {
    PAIRS.iter().find(|pair| pair.variant == name).copied()
}

/// Нужны ли байты картинки работы `name` для чьих-то сравнений (работа — эталон или вариант).
pub fn needs_pixels(name: &str) -> bool {
    PAIRS.iter().any(|pair| pair.variant == name || pair.reference == name)
}

/// Работа — эталон хотя бы одной пары (её байты надо запомнить до конца прогона).
pub fn is_reference(name: &str) -> bool {
    PAIRS.iter().any(|pair| pair.reference == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairs_resolve_in_both_directions() {
        assert_eq!(reference_of("viewfinder_awb_never_twin"), Some("viewfinder_awb_never"));
        assert_eq!(
            reference_of("viewfinder_awb_never"),
            None,
            "эталон сам ни с чем не сравнивается"
        );
        assert!(is_reference("viewfinder_awb_never") && needs_pixels("viewfinder_awb_never_twin"));
        assert!(!needs_pixels("viewfinder") && !is_reference("viewfinder_awb_never_twin"));
    }

    #[test]
    fn every_pair_names_entries_that_exist_in_the_catalog_and_the_reference_is_not_a_variant() {
        use super::super::catalog::find_entry;
        for pair in PAIRS {
            assert!(find_entry(pair.variant).is_ok(), "{}", pair.variant);
            assert!(find_entry(pair.reference).is_ok(), "{}", pair.reference);
            assert_eq!(
                reference_of(pair.reference),
                None,
                "эталон {} не может быть вариантом",
                pair.reference
            );
        }
    }

    /// Находка S2-03: пара с работой без картинки молча оставалась без сравнения. Каждый член КАЖДОЙ пары обязан
    /// отдавать картинку по виду своей работы в каталоге, и оба члена — на одной сцене (иначе Δ — разница сцен).
    #[test]
    fn every_member_of_every_pair_gives_a_picture_and_both_members_share_one_scene() {
        use super::super::catalog::find_entry;
        for pair in PAIRS {
            let variant = find_entry(pair.variant).expect("вариант в каталоге");
            let reference = find_entry(pair.reference).expect("эталон в каталоге");
            for entry in [variant, reference] {
                assert_ne!(
                    picture_source(entry.kind),
                    PictureSource::NotGiven,
                    "{}: член пары не отдаёт картинку",
                    entry.name
                );
            }
            assert_eq!(
                variant.scene, reference.scene,
                "{} и {}: разные сцены",
                pair.variant, pair.reference
            );
        }
    }

    /// Пакет I: двойник (имя `*_again`, `*_twin`, `*_ref2`) обязан совпасть бит в бит — его ворота нулевые; пара
    /// «тот же расчёт без карты теней» — не больше 1 кода (оба без AWB).
    #[test]
    fn twins_are_bit_exact_and_the_unshaded_plane_is_within_one_code() {
        for pair in PAIRS {
            let twin = ["_again", "_twin", "_ref2"]
                .iter()
                .any(|suffix| pair.variant.ends_with(suffix));
            if twin {
                assert_eq!(pair.gate, PairGate::BitExact, "{}", pair.variant);
            }
        }
        let unshaded = pair_of_variant("plane_cut_plane_unshaded").expect("пара в таблице");
        assert_eq!(unshaded.reference, "plane_cut_fused_unshaded");
        assert_eq!(unshaded.gate, PairGate::AtMostCodes { codes: 1 });
        assert!(!PairGate::ReportOnly.is_gated());
        // После перевода переднего прохода на поклеточное виньетирование 2×2 (05c, бэклог 23) плоскость
        // с картой теней сходится со слитым проходом в пределах 1 кода (как и без карты).
        assert_eq!(
            pair_of_variant("plane_cut_plane").map(|pair| pair.gate),
            Some(PairGate::AtMostCodes { codes: 1 })
        );
        assert_eq!(
            pair_of_variant("viewfinder_probe_without_output_gamut_compression").map(|pair| pair.gate),
            Some(PairGate::AtLeastCodes { min: 1 })
        );
    }

    #[test]
    fn works_without_a_picture_are_named_so_by_their_kind() {
        use super::super::catalog::find_entry;
        for name in ["headroom_v4", "still", "display_photo", "scopes_waveform", "compositor"] {
            assert_eq!(
                picture_source(find_entry(name).expect("работа").kind),
                PictureSource::NotGiven,
                "{name}"
            );
        }
        assert_eq!(
            picture_source(find_entry("viewfinder").expect("работа").kind),
            PictureSource::ViewfinderImage
        );
    }
}
