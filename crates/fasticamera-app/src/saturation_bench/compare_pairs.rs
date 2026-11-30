//! Пары «эталон и вариант» стенда насыщения: какая работа сравнивается по картинке с какой (сессия 16a, пакет IL).
//!
//! Отпечаток выхода отвечает только «совпало или нет». Для неточных оптимизаций нужно «насколько»: у работы-варианта
//! в списке есть работа-эталон; после прогона обеих исполнитель читает байты их картинок и пишет в итог варианта отчёт
//! `ImageDiffReport` (max |Δ| в кодах 10 бит, число пикселей с Δ ≥ 1 и ≥ 2, гистограмма). Эталон обязан идти в списке
//! РАНЬШЕ варианта и на той же сцене: иначе отчёт честно говорит «эталон не прогонялся».
//!
//! Таблица — данные: новая пара — новая строка, GPU-кода здесь нет.
//!
//! Член пары обязан отдавать картинку ([`picture_source`]): иначе сравнивать нечего, и исполнитель честно помечает строку
//! «картинку не отдаёт» (вердикт `no_picture`), а не оставляет вариант без заметки (сессия 04a, находка S2-03).

use super::catalog::WorkloadKind;

/// Пара: `variant` сравнивается с `reference`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComparePair {
    pub variant: &'static str,
    pub reference: &'static str,
}

/// Пары каталога (порядок не важен).
pub const PAIRS: &[ComparePair] = &[
    // Самопроверка механизма: двойник точной работы обязан совпасть с ней бит в бит (отчёт «Δ = 0»).
    ComparePair {
        variant: "viewfinder_awb_never_twin",
        reference: "viewfinder_awb_never",
    },
    // Группа `look_cost` (14o): вариант «вкл» против «выкл»-эталона, который идёт в списке раньше. Заметка `diff_vs=`
    // в итоге варианта показывает, что рычаг действительно меняет картинку (иначе цена рычага — цена пустоты).
    ComparePair {
        variant: "look_product",
        reference: "look_neutral",
    },
    ComparePair {
        variant: "look_tone_base_agx",
        reference: "look_tone_base_legacy",
    },
    ComparePair {
        variant: "look_tone_base_aces",
        reference: "look_tone_base_legacy",
    },
    ComparePair {
        variant: "look_tone_base_filmic",
        reference: "look_tone_base_legacy",
    },
    ComparePair {
        variant: "look_wheels_sample",
        reference: "look_without_wheels",
    },
    ComparePair {
        variant: "look_tone_sample",
        reference: "look_without_tone",
    },
    ComparePair {
        variant: "look_primaries_sample",
        reference: "look_without_primaries",
    },
    // Группа `scene_probe` (04a): тот же видоискатель без выходного сжатия охвата против продукта — на ПРОБНИКЕ.
    // Отличие обязано быть ненулевым (механизм сравнения на пробнике видит стадию). На ПК (RADV) эта стадия на пробнике
    // меняет ≈ 28 % пикселей (max |Δ| 419), на «натуре» — ≈ 0,3 % (max |Δ| 137): насыщенных цветов в «натуре» почти нет.
    ComparePair {
        variant: "viewfinder_probe_without_output_gamut_compression",
        reference: "viewfinder_probe",
    },
];

/// Откуда у работы картинка для сравнения «эталон и вариант».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureSource {
    /// Картинка выхода слитого прохода видоискателя (`ViewfinderSaturation::output_pixels`).
    ViewfinderImage,
    /// Работа картинку для сравнения не отдаёт (только отпечаток).
    NotGiven,
}

/// Откуда картинка у работы вида `kind`. Перебор исчерпывающий (без `_`): новый вид работы обязан явно сказать, отдаёт
/// ли он картинку. По этому же правилу исполнитель решает «картинки нет», а тест — что у каждого члена [`PAIRS`] она есть.
pub fn picture_source(kind: WorkloadKind) -> PictureSource {
    match kind {
        WorkloadKind::Viewfinder { .. } | WorkloadKind::ViewfinderLook { .. } | WorkloadKind::LookParity { .. } => {
            PictureSource::ViewfinderImage
        }
        WorkloadKind::Scopes { .. }
        | WorkloadKind::ScopesAblated { .. }
        | WorkloadKind::Compositor
        | WorkloadKind::Display { .. }
        | WorkloadKind::HeadroomV4
        | WorkloadKind::HeadroomV4Tuned(_)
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
                assert_eq!(
                    picture_source(entry.kind),
                    PictureSource::ViewfinderImage,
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
