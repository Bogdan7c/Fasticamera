//! Тексты вида «Совмещение»: числа ответа модуля движения и причины, по которым ответа нет. Чистые функции без
//! egui: проверяются тестами без экрана (ответ на вопрос «где совмещение не попало» владелец читает отсюда).

use camera_motion::{GyroUnavailable, ImageFailure, ImageVerdict, MotionProvenance, NoMotionReason};

use super::format::{decimal, gap_label};
use crate::engine::alignment_api::{
    AlignmentNumbers, AlignmentOutcome, AlignmentReport, AlignmentUnavailable, NoPreviousReason, PixelShift,
    PreviousFrameOrigin,
};

/// Как окрашивать строку состояния.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StatusTone {
    /// Ответ получен.
    Fine,
    /// Ответа нет или он неполный: внимание.
    Problem,
    /// Обычное состояние без ответа (первый кадр).
    Neutral,
}

/// Строка таблицы чисел: подпись, значение и подсказка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AlignmentRow {
    /// Подпись.
    pub(super) label: &'static str,
    /// Значение.
    pub(super) value: String,
    /// Подсказка по наведению.
    pub(super) hint: &'static str,
}

/// Всё, что окно показывает во вкладке «Совмещение».
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AlignmentText {
    /// Состояние одной фразой.
    pub(super) status: String,
    /// Как её окрасить.
    pub(super) tone: StatusTone,
    /// Строки таблицы (пусто, если чисел нет).
    pub(super) rows: Vec<AlignmentRow>,
}

/// Текст вкладки для отчёта движка.
pub(super) fn alignment_text(report: &AlignmentReport) -> AlignmentText {
    let mut rows = vec![frames_row(report)];
    if let Some(gap) = &report.gap_before {
        rows.push(AlignmentRow {
            label: "Пропуск записи",
            value: gap_label(gap),
            hint: "Между прошлым и этим кадром камера отдала кадры, которые не записаны: время между кадрами больше номинального, модуль движения учитывает его сам.",
        });
    }
    if let Some(problem) = &report.gyro_problem {
        rows.push(AlignmentRow {
            label: "Гироскоп",
            value: format!("не прочитан: {problem}"),
            hint: "Файл показаний серии не читается: ответ строился только по картинке.",
        });
    }
    let (status, tone) = match &report.outcome {
        AlignmentOutcome::NoPreviousFrame(reason) => (no_previous_text(*reason).to_owned(), StatusTone::Neutral),
        AlignmentOutcome::Unavailable(reason) => (unavailable_text(reason), StatusTone::Problem),
        AlignmentOutcome::NoMotion(reason) => (no_motion_text(reason), StatusTone::Problem),
        AlignmentOutcome::Measured(numbers) => {
            rows.extend(measured_rows(numbers));
            (
                format!("Ответ получен: {}", provenance_text(numbers.provenance)),
                StatusTone::Fine,
            )
        }
    };
    AlignmentText { status, tone, rows }
}

/// Текст, пока отчёта нет (вид не показан или кадр не обработан).
pub(super) fn waiting_text() -> &'static str {
    "Совмещение считается, когда показан вид «Совмещение» и кадр обработан."
}

fn frames_row(report: &AlignmentReport) -> AlignmentRow {
    let value = match &report.previous {
        Some(previous) => format!(
            "{} и прошлый {} ({})",
            report.frame_index,
            previous.index,
            match previous.origin {
                PreviousFrameOrigin::KeptFromPlayback => "кадры шли подряд",
                PreviousFrameOrigin::ReadFromDisk => "прошлый прочитан с диска: кадры подряд не шли",
            }
        ),
        None => format!("{}, прошлого нет", report.frame_index),
    };
    AlignmentRow {
        label: "Кадры",
        value,
        hint: "Показанный кадр и тот, с которым его совмещали: предыдущий записанный (через пропуск записи тоже).",
    }
}

fn no_previous_text(reason: NoPreviousReason) -> &'static str {
    match reason {
        NoPreviousReason::FirstFrameOfSeries => "Нет прошлого кадра: первый кадр серии, сравнивать не с чем.",
        NoPreviousReason::AfterSeek => "Нет прошлого кадра: после перемотки он не читается; пустите кадры подряд.",
    }
}

/// Причина, по которой серию или кадр совместить нельзя.
fn unavailable_text(reason: &AlignmentUnavailable) -> String {
    match reason {
        AlignmentUnavailable::ProfileNotLoaded(text) => format!("Нет профиля движения: {text}"),
        AlignmentUnavailable::CameraNotInProfile(camera) => {
            format!("Камеры {camera} нет в профиле движения: геометрию взять негде.")
        }
        AlignmentUnavailable::Geometry(text) => format!("Геометрия камеры не получилась: {text}"),
        AlignmentUnavailable::UnsupportedLayout(text) => format!("Серия не годится для совмещения: {text}"),
        AlignmentUnavailable::TimingIncomplete(error) => {
            format!("Нет времени кадра: {error}. Без него гироскоп не привязать к кадру.")
        }
        AlignmentUnavailable::Pyramid(failure) => {
            format!("Яркость кадра не построилась: {}", image_failure_text(*failure))
        }
        AlignmentUnavailable::MosaicUnreadable(text) => format!("Мозаика кадра не распаковалась: {text}"),
        AlignmentUnavailable::PreviousFrameUnreadable(text) => format!("Прошлый кадр не прочитался: {text}"),
        AlignmentUnavailable::Planes(text) => format!("Картинка вида не собралась: {text}"),
    }
}

/// Причина, по которой модуль движения не дал ответа.
fn no_motion_text(reason: &NoMotionReason) -> String {
    match reason {
        NoMotionReason::DifferentStream => "Нет ответа: кадры из разных потоков камеры.".to_owned(),
        NoMotionReason::TargetNotAfterReference => "Нет ответа: порядок кадров перепутан.".to_owned(),
        NoMotionReason::TooLarge { center_shift } => format!(
            "Нет ответа: движение слишком велико, оптическая ось сдвинулась на {} px.",
            decimal(center_shift.pixels(), 1)
        ),
        NoMotionReason::NoEvidence { gyro, image } => format!(
            "Нет данных: гироскоп — {}; картинка — {}.",
            gyro_unavailable_text(*gyro),
            image_verdict_text(*image)
        ),
    }
}

fn gyro_unavailable_text(reason: GyroUnavailable) -> String {
    match reason {
        GyroUnavailable::NoSamples => "в интервале кадров нет показаний".to_owned(),
        GyroUnavailable::Gap {
            missing_from,
            missing_to,
        } => {
            let milliseconds = (missing_to.as_nanos() - missing_from.as_nanos()) as f64 / 1.0e6;
            format!("дыра в показаниях {} мс", decimal(milliseconds, 1))
        }
        GyroUnavailable::NonFiniteInterval => "время кадров испорчено (интервал не число)".to_owned(),
    }
}

fn image_verdict_text(verdict: ImageVerdict) -> String {
    match verdict {
        ImageVerdict::NotProvided => "не давали".to_owned(),
        ImageVerdict::Unreliable(failure) => image_failure_text(failure),
    }
}

fn image_failure_text(failure: ImageFailure) -> String {
    match failure {
        ImageFailure::SizeMismatch => "кадры разного размера".to_owned(),
        ImageFailure::FrameTooSmall => "кадр мал для пирамиды и сетки плиток".to_owned(),
        ImageFailure::InvalidSettings(error) => format!("настройки совмещения непригодны: {error}"),
        ImageFailure::PyramidSettingsMismatch => "пирамида построена под другие настройки совмещения".to_owned(),
        ImageFailure::TooFewInliers { inliers, usable, total } => {
            format!("согласных плиток {inliers} из {usable} годных (всего {total}): фактуры мало или всё движется")
        }
    }
}

/// Откуда ответ, словами.
fn provenance_text(provenance: MotionProvenance) -> &'static str {
    match provenance {
        MotionProvenance::Gyro => "только гироскоп",
        MotionProvenance::GyroRefinedByImage => "гироскоп, уточнённый картинкой",
        MotionProvenance::ImageOnly => "только картинка (гироскопа нет)",
    }
}

/// Сдвиг: «длина px (x +2,9; y −1,0)».
fn shift_text(shift: PixelShift) -> String {
    format!(
        "{} px (x {}; y {})",
        decimal(shift.length(), 1),
        signed(shift.dx),
        signed(shift.dy)
    )
}

/// Число со знаком и запятой: `+2,9`, `-1,0`.
fn signed(value: f64) -> String {
    let text = decimal(value, 1);
    if value >= 0.0 { format!("+{text}") } else { text }
}

fn measured_rows(numbers: &AlignmentNumbers) -> Vec<AlignmentRow> {
    let mut rows = vec![AlignmentRow {
        label: "Ожидаемая ошибка",
        value: format!("{} px", decimal(numbers.expected_error_px, 2)),
        hint: "Насколько можно верить переносу, в пикселях RAW-буфера: по остатку картинки или, без неё, по замеру для этой камеры.",
    }];
    if let (Some(tiles), Some(residual)) = (numbers.tiles, numbers.residual_px) {
        rows.push(AlignmentRow {
            label: "Плитки",
            value: format!(
                "согласных {} из годных {} (всего {}); остаток {} px",
                tiles.inliers,
                tiles.usable,
                tiles.total,
                decimal(residual, 2)
            ),
            hint: "Сетка плиток по кадру: годные — с достаточной фактурой, согласные — с общим переносом. Остальные — движущиеся предметы или ошибка. Остаток — среднеквадратичный по согласным.",
        });
    }
    if let Some(failure) = numbers.image_rejected {
        rows.push(AlignmentRow {
            label: "Картинка",
            value: format!("отвергнута: {}", image_failure_text(failure)),
            hint: "Картинку давали, но совмещению по ней нельзя верить (смаз, нет фактуры, всё движется), поэтому ответ — гироскоп с его ожидаемой ошибкой.",
        });
    }
    rows.push(AlignmentRow {
        label: "Сдвиг у оси: гироскоп",
        value: numbers
            .gyro_center_shift
            .map_or_else(|| "гироскоп ответа не дал".to_owned(), shift_text),
        hint: "Куда сдвинулась оптическая ось по одному гироскопу: то, что видит рука. При работающей стабилизации линза часть этого уже погасила.",
    });
    rows.push(AlignmentRow {
        label: "Сдвиг у оси: итог",
        value: shift_text(numbers.final_center_shift),
        hint: "Куда оптическая ось сдвинулась на самом деле (ответ модуля). Разница с гироскопом — то, что погасила стабилизация линзы и уточнила картинка.",
    });
    rows.push(difference_row(numbers));
    rows
}

fn difference_row(numbers: &AlignmentNumbers) -> AlignmentRow {
    let difference = numbers.difference;
    let verdict = if difference.aligned_percent > 0.0 && difference.unaligned_percent > difference.aligned_percent {
        format!(
            "; в {} раза меньше",
            decimal(difference.unaligned_percent / difference.aligned_percent, 1)
        )
    } else if difference.aligned_percent > difference.unaligned_percent {
        "; совмещение сделало хуже".to_owned()
    } else {
        String::new()
    };
    AlignmentRow {
        label: "Средняя |разность|",
        value: format!(
            "с совмещением {} %, без {} % белого{verdict} (сравнено {} пикселей уровня 0)",
            decimal(difference.aligned_percent, 2),
            decimal(difference.unaligned_percent, 2),
            difference.compared_pixels
        ),
        hint: "Мера «стало лучше»: средняя разность текущего и прошлого кадра по тем же пикселям, в процентах белого. С совмещением должна быть заметно меньше; движущиеся предметы и шум оставляют остаток.",
    }
}

#[cfg(test)]
#[path = "alignment_format_tests.rs"]
mod alignment_format_tests;
