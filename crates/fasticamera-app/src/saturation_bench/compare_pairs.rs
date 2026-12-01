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
    // Группа `plane_cut` (`denoise` 05, налог разреза): видоискатель через плоскость против слитого прохода без AWB.
    // Отличие обязано быть малым и ненулевым: виньетирование «по отсчёту» против «по центру ячейки» (решение 174).
    // С картой теней настоящей камеры отличие — по замыслу: усиление «по отсчёту» против «центра ячейки» расходится на
    // ±0,1 % у R и B в левом крае кадра (усиление 5–6×, почти чёрный вход → насыщенный красный), сдвиг R выводит G за
    // охват, основа filmic растягивает его ≈ 9×, OETF у тёмного G — ≈ 1450–1800 кодов на единицу: 2–3 кода. Эталон CPU
    // даёт то же (пакет I, `tests/saturation_plane_pair_product_inputs.rs`; телефон 1/3/3, ПК 2/3/3 при виде продукта).
    // Ворота — 4 кода: число с одним кодом запаса на пресет владельца; «≤ 1 кода» держит пара без карты ниже.
    // Снизу (пакет J) — 1 код: путь плоскости обязан отличаться (Δ = 0 — тихий откат на слитый проход). Отличие есть
    // и без карты (ПК: округление плоскости f32 против регистров, `tests/saturation_plane_cut.rs`).
    ComparePair {
        variant: "plane_cut_plane",
        reference: "plane_cut_fused",
        gate: PairGate::CodesWithin { min: 1, max: 4 },
    },
    // Вторая основа чередования — двойник первой: в одном окне обязана совпасть бит в бит (иначе цены не сравнимы).
    ComparePair {
        variant: "plane_cut_fused_again",
        reference: "plane_cut_fused",
        gate: PairGate::BitExact,
    },
    // Налог разреза БЕЗ виньетирования (`denoise` 05, пакет I): различие путей без карты теней — только округления
    // (плоскость f32 против регистров слитого прохода), «по отсчёту против центра ячейки» здесь нет.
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
    // Группа `temporal_vf` (`denoise` 05, G2): вторая основа — двойник первой (оба без стадии на одной серии, оба после
    // сброса и тех же K кадров отпечатка): бит в бит. Пар «кандидат → эталон» нет — они различаются по замыслу.
    ComparePair {
        variant: "tvf_ref2",
        reference: "tvf_ref",
        gate: PairGate::BitExact,
    },
];

/// Откуда у работы картинка для сравнения «эталон и вариант».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureSource {
    /// Картинка выхода видоискателя: слитого прохода (`ViewfinderSaturation::output_pixels`) или видоискателя через
    /// плоскость (`PlaneViewfinderSaturation::output_pixels`, тот же размер и формат картинки).
    ViewfinderImage,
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
        | WorkloadKind::PlaneCutUnshaded { .. } => PictureSource::ViewfinderImage,
        WorkloadKind::Scopes { .. }
        | WorkloadKind::ScopesAblated { .. }
        | WorkloadKind::Compositor
        | WorkloadKind::Display { .. }
        | WorkloadKind::HeadroomV4
        | WorkloadKind::HeadroomV4Tuned(_)
        | WorkloadKind::HeadroomV4WithStage { .. }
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
        // С картой теней — по замыслу до 3 кодов на телефоне и ПК, ворота с кодом запаса; ноль — откат пути.
        assert_eq!(
            pair_of_variant("plane_cut_plane").map(|pair| pair.gate),
            Some(PairGate::CodesWithin { min: 1, max: 4 })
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
