//! Исполнение сравнения «эталон и вариант» ([`PairComparison`]): запоминает картинки эталонов и пишет в итог варианта
//! заметку с отчётом об отличии (см. [`super::compare_pairs`]).
//!
//! Модуль не знает GPU: ему отдают уже прочитанные [`OutputPixels`]. Заметка идёт в `frame_note` дайджеста строки
//! (она есть и в компактной таблице детальной сводки), поэтому форма результата строки не меняется.

use std::collections::HashMap;

use gpu_vulkan::saturation::{ImageDiffReport, OutputPixels};
use serde::Serialize;

use super::compare_pairs::{PairGate, PictureSource, is_reference, pair_of_variant, reference_of};

/// Что исполнитель получил от работы для сравнения «эталон и вариант».
pub enum PairPixels {
    /// Работа ни в одной паре не участвует: картинку не читали.
    NotInPairs,
    /// Работа в паре, но картинку не отдаёт (по виду в каталоге или по ответу самой работы).
    NotGiven,
    /// Картинка есть, но прочитать её не удалось: причина текстом.
    Unreadable(String),
    /// Прочитанные байты картинки.
    Read(OutputPixels),
}

impl PairPixels {
    /// Картинка члена пары по виду работы (`source`) и ответу самой работы (`read`: `Ok(None)` — «не отдаю»).
    /// `read` зовётся, только если вид работы картинку отдаёт.
    pub fn of_pair_member(source: PictureSource, read: impl FnOnce() -> Result<Option<OutputPixels>, String>) -> Self {
        match source {
            PictureSource::NotGiven => Self::NotGiven,
            PictureSource::ViewfinderImage | PictureSource::HeadroomV4Image => match read() {
                Ok(Some(pixels)) => Self::Read(pixels),
                Ok(None) => Self::NotGiven,
                Err(reason) => Self::Unreadable(reason),
            },
        }
    }

    /// Факт для строки результата (вердикт смотрит именно его, а не текст заметки).
    pub fn fact(&self) -> PairPicture {
        match self {
            Self::NotInPairs => PairPicture::NotInPairs,
            Self::NotGiven => PairPicture::NotGiven,
            Self::Unreadable(_) => PairPicture::ReadFailed,
            Self::Read(_) => PairPicture::Read,
        }
    }
}

/// Картинка строки для сравнений «эталон и вариант» (поле итога строки).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PairPicture {
    /// Работа в парах не участвует.
    #[default]
    NotInPairs,
    /// Картинка прочитана.
    Read,
    /// Картинка есть, но не прочиталась (разовый сбой чтения; причина — в заметке). Строку не проваливает.
    ReadFailed,
    /// Член пары картинку не отдаёт: сравнения нет по устройству работы — строка не `ok` (`no_picture`).
    NotGiven,
}

/// Итог ворот пары у строки-варианта (поле итога строки; вердикт смотрит именно его, а не текст заметки).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(tag = "gate", rename_all = "snake_case")]
pub enum PairGateCheck {
    /// Ворот нет: работа не вариант пары, пара только сообщает отличие ([`PairGate::ReportOnly`]), или картинка
    /// варианта не прочиталась / не отдана (у этого свои вердикты `picture_unread` / `no_picture`).
    #[default]
    NotChecked,
    /// Отличие в воротах.
    Held { max_codes: u32 },
    /// Отличие больше допустимого: строка не `ok` (`pair_gate`).
    Exceeded { allowed_codes: u32, max_codes: u32 },
    /// Отличие меньше обязательного (путь варианта по замыслу другой, а картинка как у эталона): строка не `ok`.
    BelowMinimum { required_codes: u32, max_codes: u32 },
    /// Двойник «бит в бит» совпал по цвету, но не по альфе: строка не `ok`.
    AlphaDiffers { max_alpha_delta: u32 },
    /// Пару с воротами сравнить не удалось (эталона в прогоне раньше нет, картинки разной формы; причина — в
    /// заметке): ворота ничего не проверили — строка не `ok`.
    NotCompared,
}

impl PairGateCheck {
    /// Проверка ворот `gate` по отчёту об отличии `report`.
    fn of(gate: PairGate, report: &ImageDiffReport) -> Self {
        let max_codes = report.max_color_delta();
        let within_max = |allowed_codes: u32| {
            if max_codes <= allowed_codes {
                Self::Held { max_codes }
            } else {
                Self::Exceeded {
                    allowed_codes,
                    max_codes,
                }
            }
        };
        let at_least = |required_codes: u32, otherwise: Self| {
            if max_codes < required_codes {
                Self::BelowMinimum {
                    required_codes,
                    max_codes,
                }
            } else {
                otherwise
            }
        };
        match gate {
            PairGate::ReportOnly => Self::NotChecked,
            // Двойник обязан совпасть целиком: цвет проверяется как ворота «0 кодов», альфа — отдельно.
            PairGate::BitExact => match within_max(0) {
                Self::Held { .. } if report.max_alpha_delta > 0 => Self::AlphaDiffers {
                    max_alpha_delta: report.max_alpha_delta,
                },
                color => color,
            },
            PairGate::AtMostCodes { codes } => within_max(codes),
            PairGate::CodesWithin { min, max } => at_least(min, within_max(max)),
            PairGate::AtLeastCodes { min } => at_least(min, Self::Held { max_codes }),
        }
    }

    /// Ворота пары (если сравнение обязательно) при сравнении, которое не состоялось.
    fn not_compared(gate: PairGate) -> Self {
        if gate.is_gated() {
            Self::NotCompared
        } else {
            Self::NotChecked
        }
    }

    /// Почему ворота провалены (`None` — не провалены или не проверялись).
    pub fn failure_reason(self) -> Option<String> {
        match self {
            Self::NotChecked | Self::Held { .. } => None,
            Self::Exceeded {
                allowed_codes,
                max_codes,
            } => Some(format!(
                "отличие от эталона пары {max_codes} кодов при воротах пары {allowed_codes} (тот же расчёт другим путём \
                 разошёлся на этом устройстве)"
            )),
            Self::BelowMinimum {
                required_codes,
                max_codes,
            } => Some(format!(
                "отличие от эталона пары {max_codes} кодов, а по замыслу обязано быть не меньше {required_codes} \
                 (путь варианта неотличим от эталона — тихий откат?)"
            )),
            Self::AlphaDiffers { max_alpha_delta } => Some(format!(
                "двойник совпал с эталоном по цвету, но альфа отличается на {max_alpha_delta} кодов (ворота «бит в бит»)"
            )),
            Self::NotCompared => Some(
                "пару с воротами сравнить не удалось (эталона нет в прогоне раньше варианта или картинки разной \
                 формы) — ворота ничего не проверили"
                    .to_owned(),
            ),
        }
    }
}

/// Что сравнение дало строке: заметка в итог (если есть) и итог ворот пары.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairNote {
    pub text: Option<String>,
    pub gate: PairGateCheck,
}

impl PairNote {
    fn text_only(text: Option<String>) -> Self {
        Self {
            text,
            gate: PairGateCheck::NotChecked,
        }
    }
}

/// Память сравнений одного прогона.
#[derive(Default)]
pub struct PairComparison {
    references: HashMap<&'static str, OutputPixels>,
}

impl PairComparison {
    /// Принимает картинку только что прогнанной работы `name` и возвращает заметку для её итога и итог ворот: у
    /// варианта — отчёт об отличии от эталона (или почему его нет) и проверка ворот пары, у члена пары без картинки —
    /// «картинку не отдаёт», у чистого эталона с картинкой и у работы вне пар — пустая заметка.
    pub fn note_for(&mut self, name: &'static str, pixels: PairPixels) -> PairNote {
        if matches!(pixels, PairPixels::NotGiven) {
            let role =
                reference_of(name).map_or_else(|| "эталон пары".to_owned(), |reference| format!("diff_vs={reference}"));
            return PairNote::text_only(Some(format!(
                "{role}: работа {name} картинку не отдаёт — сравнения нет"
            )));
        }
        let note = match pair_of_variant(name) {
            Some(pair) => self.compare(name, pair.reference, pair.gate, &pixels),
            None => PairNote::text_only(None),
        };
        if is_reference(name) {
            // Эталон, не прочитанный из-за ошибки, не сохраняется: варианты честно скажут «эталона нет».
            if let PairPixels::Read(pixels) = pixels {
                self.references.insert(name, pixels);
            }
        }
        note
    }

    fn compare(&self, name: &str, reference: &'static str, gate: PairGate, pixels: &PairPixels) -> PairNote {
        let variant = match pixels {
            PairPixels::Read(variant) => variant,
            PairPixels::Unreadable(reason) => {
                return PairNote::text_only(Some(format!(
                    "diff_vs={reference}: картинку {name} прочитать не удалось: {reason}"
                )));
            }
            PairPixels::NotInPairs | PairPixels::NotGiven => {
                return PairNote::text_only(Some(format!("diff_vs={reference}: картинку {name} не читали")));
            }
        };
        // Сравнения нет (эталона нет, картинки разной формы): у пары с воротами — провал ворот (пакет J), у пары
        // «только отчёт» — одна заметка.
        let Some(base) = self.references.get(reference) else {
            return PairNote {
                text: Some(format!(
                    "diff_vs={reference}: эталон не прогонялся раньше в этом списке (поставьте его перед вариантом)"
                )),
                gate: PairGateCheck::not_compared(gate),
            };
        };
        match variant.diff_against(base) {
            Ok(report) => PairNote {
                text: Some(format!("diff_vs={reference}: {report}")),
                gate: PairGateCheck::of(gate, &report),
            },
            // Картинки разной формы — ошибка устройства работ, а не «отличие»: громко в заметке и в воротах.
            Err(error) => PairNote {
                text: Some(format!("diff_vs={reference}: сравнить нельзя: {error}")),
                gate: PairGateCheck::not_compared(gate),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use gpu_vulkan::saturation::ImageFormat;

    use super::*;

    fn picture(codes: &[u32]) -> OutputPixels {
        let bytes = codes
            .iter()
            .flat_map(|code| (code | (code << 10) | (code << 20) | (3 << 30)).to_le_bytes())
            .collect();
        OutputPixels::from_dense_bytes(ImageFormat::Rgb10A2, codes.len() as u32, 1, bytes).unwrap()
    }

    #[test]
    fn variant_gets_a_report_against_the_reference_run_before_it() {
        let mut comparison = PairComparison::default();
        assert_eq!(
            comparison.note_for("viewfinder_awb_never", PairPixels::Read(picture(&[10, 20, 30]))),
            PairNote::text_only(None)
        );
        let outcome = comparison.note_for("viewfinder_awb_never_twin", PairPixels::Read(picture(&[10, 22, 30])));
        // Двойник обязан совпасть бит в бит: отличие в 2 кода — провал ворот с числами.
        assert_eq!(
            outcome.gate,
            PairGateCheck::Exceeded {
                allowed_codes: 0,
                max_codes: 2
            }
        );
        let note = outcome.text.expect("у варианта есть заметка");
        assert!(note.starts_with("diff_vs=viewfinder_awb_never:"), "{note}");
        assert!(
            note.contains("max|Δ| R/G/B = 0/2/0") || note.contains("2/2/2"),
            "{note}"
        );
        assert!(note.contains("Δ≥1: 1") && note.contains("Δ≥2: 1"), "{note}");
    }

    #[test]
    fn missing_reference_is_said_aloud_instead_of_silently_skipped() {
        let mut comparison = PairComparison::default();
        let note = comparison
            .note_for("viewfinder_awb_never_twin", PairPixels::Read(picture(&[1])))
            .text
            .unwrap();
        assert!(note.contains("эталон не прогонялся"), "{note}");
    }

    #[test]
    fn unreadable_variant_and_shape_mismatch_are_reported() {
        let mut comparison = PairComparison::default();
        comparison.note_for("viewfinder_awb_never", PairPixels::Read(picture(&[1, 2])));
        let unreadable = comparison
            .note_for(
                "viewfinder_awb_never_twin",
                PairPixels::Unreadable("нет доступа".to_owned()),
            )
            .text
            .unwrap();
        assert!(unreadable.contains("нет доступа"), "{unreadable}");
        let wrong_shape = comparison
            .note_for("viewfinder_awb_never_twin", PairPixels::Read(picture(&[1, 2, 3])))
            .text
            .unwrap();
        assert!(wrong_shape.contains("сравнить нельзя"), "{wrong_shape}");
    }

    #[test]
    fn work_outside_pairs_gets_no_note() {
        let mut comparison = PairComparison::default();
        assert_eq!(
            comparison.note_for("viewfinder", PairPixels::NotInPairs),
            PairNote::text_only(None)
        );
    }

    /// Подставная работа без картинки (её `output_pixels` отвечает `Ok(None)`), стоящая вариантом пары: заметка
    /// `diff_vs=` есть и говорит «не отдаёт», факт строки — `NotGiven`. Так же у эталона без картинки.
    #[test]
    fn a_pair_member_that_gives_no_picture_is_marked_aloud_with_its_own_fact() {
        let mut comparison = PairComparison::default();
        let mut asked = false;
        let fake_work_answer = PairPixels::of_pair_member(PictureSource::ViewfinderImage, || {
            asked = true;
            Ok(None)
        });
        assert!(asked, "работу, чей вид отдаёт картинку, спросили");
        assert_eq!(fake_work_answer.fact(), PairPicture::NotGiven);
        let note = comparison
            .note_for("viewfinder_awb_never_twin", fake_work_answer)
            .text
            .expect("у варианта без картинки есть заметка");
        assert!(
            note.starts_with("diff_vs=viewfinder_awb_never:") && note.contains("картинку не отдаёт"),
            "{note}"
        );
        let reference_note = comparison
            .note_for("viewfinder_awb_never", PairPixels::NotGiven)
            .text
            .expect("у эталона без картинки тоже есть заметка");
        assert!(reference_note.contains("картинку не отдаёт"), "{reference_note}");
    }

    #[test]
    fn a_kind_without_a_picture_is_not_even_asked_and_read_failures_stay_a_separate_fact() {
        let never_called =
            PairPixels::of_pair_member(PictureSource::NotGiven, || panic!("вид без картинки не спрашивают"));
        assert_eq!(never_called.fact(), PairPicture::NotGiven);
        let failed = PairPixels::of_pair_member(PictureSource::ViewfinderImage, || Err("сбой чтения".to_owned()));
        assert_eq!(failed.fact(), PairPicture::ReadFailed);
        let read = PairPixels::of_pair_member(PictureSource::ViewfinderImage, || Ok(Some(picture(&[5]))));
        assert_eq!(read.fact(), PairPicture::Read);
        assert_eq!(PairPixels::NotInPairs.fact(), PairPicture::NotInPairs);
    }

    /// Пакет I: ворота пары проверяются по наибольшему отличию — «≤ 1 кода» держит 1 и проваливает 2, двойник держит
    /// только 0, пара «только отчёт» не проверяется вовсе (а заметка с числами есть у всех трёх).
    #[test]
    fn each_pair_gate_checks_the_largest_difference_against_its_own_allowance() {
        let mut comparison = PairComparison::default();
        comparison.note_for("plane_cut_fused_unshaded", PairPixels::Read(picture(&[100, 200])));
        let within = comparison.note_for("plane_cut_plane_unshaded", PairPixels::Read(picture(&[101, 200])));
        assert_eq!(within.gate, PairGateCheck::Held { max_codes: 1 });
        assert!(within.text.is_some_and(|text| text.contains("Δ≥1: 1")));
        let beyond = comparison.note_for("plane_cut_plane_unshaded", PairPixels::Read(picture(&[102, 200])));
        assert_eq!(
            beyond.gate,
            PairGateCheck::Exceeded {
                allowed_codes: 1,
                max_codes: 2
            }
        );
        let twin = comparison.note_for("plane_cut_fused_unshaded_again", PairPixels::Read(picture(&[100, 200])));
        assert_eq!(twin.gate, PairGateCheck::Held { max_codes: 0 });
        comparison.note_for("look_neutral", PairPixels::Read(picture(&[0, 0])));
        let by_design = comparison.note_for("look_product", PairPixels::Read(picture(&[900, 900])));
        assert_eq!(
            by_design.gate,
            PairGateCheck::NotChecked,
            "рычаг вида меняет картинку по замыслу"
        );
        assert!(
            by_design
                .text
                .is_some_and(|text| text.starts_with("diff_vs=look_neutral:"))
        );
    }

    /// Ворота пары не проверены и не провалены: сравнение прошло.
    fn gate_passed_or_unchecked(gate: PairGateCheck) -> bool {
        matches!(gate, PairGateCheck::NotChecked | PairGateCheck::Held { .. })
    }

    /// Пакет J: пару с воротами сравнить не удалось (эталона нет в прогоне, картинки разной формы) — это провал ворот,
    /// а не «ворота не меряются»: двойник без эталона ничего не доказал. Пара «только отчёт» так не проваливается.
    #[test]
    fn a_gated_pair_that_could_not_compare_fails_its_gate_and_a_report_only_pair_does_not() {
        let mut comparison = PairComparison::default();
        let without_reference = comparison.note_for("plane_cut_fused_again", PairPixels::Read(picture(&[1])));
        assert!(
            !gate_passed_or_unchecked(without_reference.gate),
            "{without_reference:?}"
        );
        assert!(
            without_reference
                .text
                .is_some_and(|text| text.contains("эталон не прогонялся"))
        );
        comparison.note_for("plane_cut_fused", PairPixels::Read(picture(&[1, 2])));
        let wrong_shape = comparison.note_for("plane_cut_fused_again", PairPixels::Read(picture(&[1, 2, 3])));
        assert!(!gate_passed_or_unchecked(wrong_shape.gate), "{wrong_shape:?}");
        assert!(wrong_shape.text.is_some_and(|text| text.contains("сравнить нельзя")));
        let report_only = comparison.note_for("look_product", PairPixels::Read(picture(&[1])));
        assert_eq!(report_only.gate, PairGateCheck::NotChecked, "рычаг вида ворот не имеет");
    }

    /// Пакет J + 05c: пара с воротами `AtLeastCodes` (пробник без сжатия охвата) при нулевом отличии проваливает
    /// ворота; `plane_cut_plane` после поклеточного виньетирования 2×2 (05c) держит ≤ 1 кода (0 и 1 проходят, 2 — нет).
    #[test]
    fn a_pair_that_must_differ_fails_its_gate_when_the_pictures_are_identical() {
        let mut comparison = PairComparison::default();
        comparison.note_for("plane_cut_fused", PairPixels::Read(picture(&[100, 200])));
        let same = comparison.note_for("plane_cut_plane", PairPixels::Read(picture(&[100, 200])));
        assert!(matches!(same.gate, PairGateCheck::Held { max_codes: 0 }), "{same:?}");
        let one_code = comparison.note_for("plane_cut_plane", PairPixels::Read(picture(&[101, 200])));
        assert!(
            matches!(one_code.gate, PairGateCheck::Held { max_codes: 1 }),
            "{one_code:?}"
        );
        let too_large = comparison.note_for("plane_cut_plane", PairPixels::Read(picture(&[102, 200])));
        assert!(!gate_passed_or_unchecked(too_large.gate), "{too_large:?}");
        comparison.note_for("viewfinder_probe", PairPixels::Read(picture(&[300, 700])));
        let probe_same = comparison.note_for(
            "viewfinder_probe_without_output_gamut_compression",
            PairPixels::Read(picture(&[300, 700])),
        );
        assert!(!gate_passed_or_unchecked(probe_same.gate), "{probe_same:?}");
        let probe_differs = comparison.note_for(
            "viewfinder_probe_without_output_gamut_compression",
            PairPixels::Read(picture(&[300, 1000])),
        );
        assert!(
            matches!(probe_differs.gate, PairGateCheck::Held { .. }),
            "потолка нет: {probe_differs:?}"
        );
        comparison.note_for("plane_cut_fused_unshaded", PairPixels::Read(picture(&[100, 200])));
        let unshaded_same = comparison.note_for("plane_cut_plane_unshaded", PairPixels::Read(picture(&[100, 200])));
        assert!(
            matches!(unshaded_same.gate, PairGateCheck::Held { .. }),
            "без карты — только сверху: {unshaded_same:?}"
        );
    }

    /// Пакет J: двойник, отличный от эталона только альфой, — не двойник: «бит в бит» сверяет и альфу.
    #[test]
    fn a_bit_exact_twin_that_differs_only_in_alpha_fails_its_gate() {
        let with_alpha = |alpha: u32| {
            let code = 512_u32;
            let bytes = (code | (code << 10) | (code << 20) | (alpha << 30))
                .to_le_bytes()
                .to_vec();
            OutputPixels::from_dense_bytes(ImageFormat::Rgb10A2, 1, 1, bytes).unwrap()
        };
        let mut comparison = PairComparison::default();
        comparison.note_for("plane_cut_fused", PairPixels::Read(with_alpha(3)));
        let alpha_only = comparison.note_for("plane_cut_fused_again", PairPixels::Read(with_alpha(1)));
        assert!(!gate_passed_or_unchecked(alpha_only.gate), "{alpha_only:?}");
        let twin = comparison.note_for("plane_cut_fused_again", PairPixels::Read(with_alpha(3)));
        assert!(matches!(twin.gate, PairGateCheck::Held { .. }), "{twin:?}");
    }
}
