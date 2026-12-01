//! Граница вида «Совмещение»: что показывает сторона и что окно узнаёт о совмещении кадра с прошлым.
//!
//! Вид отвечает на вопрос владельца «где совмещение соседних кадров не попало». Ответ на «как кадр лёг на
//! прошлый» даёт модуль движения камеры (`camera-motion`); стенд только показывает его: серой картинкой
//! разности, наложением двух кадров и числами. Эти типы — данные для показа, математики в них нет.

use camera_motion::{ImageFailure, MotionProvenance, NoMotionReason, TimingError};

use super::api::GapNote;

/// Что показывает картинка вида «Совмещение».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlignmentDisplay {
    /// Разность текущего кадра и прошлого, перенесённого по ответу модуля: `0,5 + (текущий − прошлый)·усиление`.
    /// Серый — совпало, светлее и темнее — совмещение промахнулось.
    Aligned,
    /// Та же разность, но прошлый кадр не сдвинут (перенос «ничего»): шторкой с [`Self::Aligned`] видно, сколько
    /// ошибки совмещение убрало.
    Unaligned,
    /// Наложение: прошлый кадр (перенесённый) в пурпурном, текущий в зелёном; где совпало — серый.
    Overlay,
}

/// Откуда взят прошлый кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviousFrameOrigin {
    /// Стенд держал прошлый кадр с прошлого шага (кадры шли подряд).
    KeptFromPlayback,
    /// Кадры подряд не шли (перемотка, шаг назад, петля, открытие кадра с паузы): прошлый кадр прочитан с диска
    /// заново, как стадии с памятью «разгоняются» на кадрах перед показанным.
    ReadFromDisk,
}

/// Прошлый кадр, с которым совмещали.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreviousFrame {
    /// Номер среди записанных.
    pub index: u64,
    /// Откуда он взят.
    pub origin: PreviousFrameOrigin,
}

/// Почему прошлого кадра нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoPreviousReason {
    /// Первый кадр серии: сравнивать не с чем.
    FirstFrameOfSeries,
    /// После перемотки прошлый кадр не читается (выбрано правилом [`AfterSeek::NoPrevious`]).
    AfterSeek,
}

/// Что делать с прошлым кадром, когда показанные кадры идут не подряд.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AfterSeek {
    /// Прочитать прошлый кадр с диска: на паузе, при перемотке и в `--start-frame` вид сразу рабочий.
    #[default]
    ReadPreviousFromDisk,
    /// Прошлого нет, пока кадры не пойдут подряд (строгая память, как у шумодава после перемотки).
    NoPrevious,
}

/// Совмещение невозможно по причине серии, а не кадров: об этом вид говорит словами, а не падает.
#[derive(Debug, Clone, PartialEq)]
pub enum AlignmentUnavailable {
    /// Файл профиля движения не прочитался или не разобрался.
    ProfileNotLoaded(String),
    /// Камеры серии нет в профиле движения.
    CameraNotInProfile(String),
    /// Геометрия камеры из профиля не получилась (пустая область потока, плохой фокус).
    Geometry(String),
    /// Раскладка серии не годится для совмещения (вырезка, нечётный край полезной области).
    UnsupportedLayout(String),
    /// В паспорте кадра нет времени экспозиции или перекоса затвора.
    TimingIncomplete(TimingError),
    /// Яркость кадра не построилась (кадр мал для пирамиды).
    Pyramid(ImageFailure),
    /// Мозаика кадра не распаковалась.
    MosaicUnreadable(String),
    /// Прошлый кадр не прочитался с диска.
    PreviousFrameUnreadable(String),
    /// Плоскости картинки вида не собрались (уровни кадров не сходятся).
    Planes(String),
}

impl AlignmentUnavailable {
    /// Причина словами (окно, исход кадра стадии): почему серию или кадр совместить нельзя.
    pub fn describe(&self) -> String {
        match self {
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
}

/// Почему картинке нельзя верить, словами.
pub fn image_failure_text(failure: ImageFailure) -> String {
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

/// Сдвиг в пикселях RAW-буфера.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PixelShift {
    /// По горизонтали (вправо — плюс).
    pub dx: f64,
    /// По вертикали (вниз — плюс).
    pub dy: f64,
}

impl PixelShift {
    /// Длина сдвига.
    pub fn length(self) -> f64 {
        self.dx.hypot(self.dy)
    }
}

/// Плитки сетки совмещения по картинке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TileCounts {
    /// Плиток согласных с общим переносом.
    pub inliers: u32,
    /// Плиток с достаточной фактурой.
    pub usable: u32,
    /// Плиток всего.
    pub total: u32,
}

/// Средняя абсолютная разность текущего и прошлого кадров в процентах белого — мера «стало лучше».
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DifferenceMeans {
    /// С совмещением (прошлый перенесён по ответу модуля).
    pub aligned_percent: f64,
    /// Без совмещения (прошлый как есть).
    pub unaligned_percent: f64,
    /// Сколько пикселей картинки уровня 0 сравнено: те, чей перенос попал внутрь прошлого кадра. Обе средние
    /// считаются по одному и тому же набору пикселей.
    pub compared_pixels: u64,
}

/// Числа ответа модуля для окна.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignmentNumbers {
    /// Откуда ответ: гироскоп, гироскоп с картинкой или картинка.
    pub provenance: MotionProvenance,
    /// Ожидаемая ошибка переноса, пиксели буфера.
    pub expected_error_px: f64,
    /// Плитки (есть, когда картинка участвовала в ответе).
    pub tiles: Option<TileCounts>,
    /// Остаток согласных плиток, пиксели буфера (есть, когда картинка участвовала).
    pub residual_px: Option<f64>,
    /// Почему картинка отвергнута (есть, когда её давали, а ответ — только гироскоп).
    pub image_rejected: Option<ImageFailure>,
    /// Сдвиг середины кадра по одному гироскопу (нет, когда гироскоп без показаний или слишком велик).
    pub gyro_center_shift: Option<PixelShift>,
    /// Итоговый сдвиг середины кадра: сколько осталось после работы стабилизации и картинки.
    pub final_center_shift: PixelShift,
    /// Средние разности.
    pub difference: DifferenceMeans,
}

/// Чем кончилась попытка совместить кадр.
#[derive(Debug, Clone, PartialEq)]
pub enum AlignmentOutcome {
    /// Прошлого кадра нет.
    NoPreviousFrame(NoPreviousReason),
    /// Серия не годится или кадр не разобрался.
    Unavailable(AlignmentUnavailable),
    /// Модуль ответил «нет данных» или «слишком велико».
    NoMotion(NoMotionReason),
    /// Ответ получен.
    Measured(Box<AlignmentNumbers>),
}

/// Совмещение показанного кадра с прошлым.
#[derive(Debug, Clone, PartialEq)]
pub struct AlignmentReport {
    /// Показанный кадр.
    pub frame_index: u64,
    /// Прошлый кадр (`None` — его не было).
    pub previous: Option<PreviousFrame>,
    /// Пропуск записи между прошлым и этим кадром: время между кадрами больше номинального, модуль учёл его сам.
    pub gap_before: Option<GapNote>,
    /// Показания гироскопа не прочитались (файл серии): ответ строился без них.
    pub gyro_problem: Option<String>,
    /// Итог.
    pub outcome: AlignmentOutcome,
}
