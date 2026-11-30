//! Исполнение сравнения «эталон и вариант» ([`PairComparison`]): запоминает картинки эталонов и пишет в итог варианта
//! заметку с отчётом об отличии (см. [`super::compare_pairs`]).
//!
//! Модуль не знает GPU: ему отдают уже прочитанные [`OutputPixels`]. Заметка идёт в `frame_note` дайджеста строки
//! (она есть и в компактной таблице детальной сводки), поэтому форма результата строки не меняется.

use std::collections::HashMap;

use gpu_vulkan::saturation::OutputPixels;
use serde::Serialize;

use super::compare_pairs::{PictureSource, is_reference, reference_of};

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
            PictureSource::ViewfinderImage => match read() {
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

/// Память сравнений одного прогона.
#[derive(Default)]
pub struct PairComparison {
    references: HashMap<&'static str, OutputPixels>,
}

impl PairComparison {
    /// Принимает картинку только что прогнанной работы `name` и возвращает заметку для её итога: у варианта — отчёт об
    /// отличии от эталона (или почему его нет), у члена пары без картинки — «картинку не отдаёт», у чистого эталона с
    /// картинкой и у работы вне пар — `None`.
    pub fn note_for(&mut self, name: &'static str, pixels: PairPixels) -> Option<String> {
        if matches!(pixels, PairPixels::NotGiven) {
            let role =
                reference_of(name).map_or_else(|| "эталон пары".to_owned(), |reference| format!("diff_vs={reference}"));
            return Some(format!("{role}: работа {name} картинку не отдаёт — сравнения нет"));
        }
        let note = reference_of(name).map(|reference| self.compare(name, reference, &pixels));
        if is_reference(name) {
            // Эталон, не прочитанный из-за ошибки, не сохраняется: варианты честно скажут «эталона нет».
            if let PairPixels::Read(pixels) = pixels {
                self.references.insert(name, pixels);
            }
        }
        note
    }

    fn compare(&self, name: &str, reference: &'static str, pixels: &PairPixels) -> String {
        let variant = match pixels {
            PairPixels::Read(variant) => variant,
            PairPixels::Unreadable(reason) => {
                return format!("diff_vs={reference}: картинку {name} прочитать не удалось: {reason}");
            }
            PairPixels::NotInPairs | PairPixels::NotGiven => {
                return format!("diff_vs={reference}: картинку {name} не читали");
            }
        };
        let Some(base) = self.references.get(reference) else {
            return format!(
                "diff_vs={reference}: эталон не прогонялся раньше в этом списке (поставьте его перед вариантом)"
            );
        };
        match variant.diff_against(base) {
            Ok(report) => format!("diff_vs={reference}: {report}"),
            Err(error) => format!("diff_vs={reference}: сравнить нельзя: {error}"),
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
            None
        );
        let note = comparison
            .note_for("viewfinder_awb_never_twin", PairPixels::Read(picture(&[10, 22, 30])))
            .expect("у варианта есть заметка");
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
            .unwrap();
        assert!(unreadable.contains("нет доступа"), "{unreadable}");
        let wrong_shape = comparison
            .note_for("viewfinder_awb_never_twin", PairPixels::Read(picture(&[1, 2, 3])))
            .unwrap();
        assert!(wrong_shape.contains("сравнить нельзя"), "{wrong_shape}");
    }

    #[test]
    fn work_outside_pairs_gets_no_note() {
        let mut comparison = PairComparison::default();
        assert_eq!(comparison.note_for("viewfinder", PairPixels::NotInPairs), None);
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
            .expect("у варианта без картинки есть заметка");
        assert!(
            note.starts_with("diff_vs=viewfinder_awb_never:") && note.contains("картинку не отдаёт"),
            "{note}"
        );
        let reference_note = comparison
            .note_for("viewfinder_awb_never", PairPixels::NotGiven)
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
}
