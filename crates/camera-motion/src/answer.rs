//! Ответ модуля: «как кадр-цель лёг на опорный» — с тем, откуда ответ и насколько ему верить,
//! или различимая причина, почему ответа нет.
//!
//! Исходы не сливаются в общий `bool` (правило 6 архитектуры): шумодаву важно, сбросить память
//! (другой поток, движение слишком велико) или только ослабить её (ответ есть, но ошибка велика).
//! «Нет показаний» — честный исход, а не «движения нет» (инвариант сессии 04).

use shell_contract::clock::BoottimeNanos;

use crate::config_validation::ImageAlignConfigError;
use crate::transform::TargetToReference;
use crate::units::PixelDistance;

/// Ответ на запрос движения между двумя кадрами.
#[derive(Debug, Clone, PartialEq)]
pub enum MotionAnswer {
    Ready(FrameMotion),
    Unavailable(NoMotionReason),
}

/// Движение найдено.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameMotion {
    /// Для точки цели — где она была в опорном кадре.
    pub transform: TargetToReference,
    /// Откуда ответ.
    pub provenance: MotionProvenance,
    /// Ожидаемая ошибка переноса У ОПТИЧЕСКОЙ ОСИ, пиксели буфера — один смысл для всех источников:
    /// * ответ картинки — ошибка общей поправки в этой точке по ковариации взвешенного МНК, умноженная
    ///   на `ImageAlignConfig::expected_error_gain` (плитки не независимы), не меньше шумового пола
    ///   (`ImageFit::expected_error_at`); разброс одной плитки — в
    ///   `ImageEvidence::residual`, он больше в ≈ √(число согласных) раз;
    /// * ответ одного гироскопа — правило замера 04 `пол + доля · |предсказанный сдвиг у оси|`.
    pub expected_error: PixelDistance,
    /// Что с картинкой: не давали, подтвердила (с доказательством) или отвергнута (с причиной).
    pub image: ImageCheck,
    /// Насколько ответ разошёлся с одним гироскопом у оптической оси, пиксели буфера (`None` —
    /// гироскопа нет или ответ и есть гироскоп). При работающей стабилизации без данных линзы
    /// расхождение велико законно (линза погасила дрожание); без стабилизации большое расхождение —
    /// повод заподозрить, что картинка села на движущийся предмет. Решает потребитель.
    pub gyro_disagreement: Option<PixelDistance>,
}

/// Что картинка сказала об ответе.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ImageCheck {
    /// Картинку не давали (запрос только по гироскопу).
    NotProvided,
    /// Картинка сошлась: ответ — её уточнение.
    Confirmed(ImageEvidence),
    /// Картинку давали, но ей нельзя верить: ответ — гироскоп, причина отказа картинки здесь.
    Rejected(ImageFailure),
}

/// Откуда ответ.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionProvenance {
    /// Только гироскоп (картинку не давали или ей нельзя верить).
    Gyro,
    /// Гироскоп дал подсказку, картинка уточнила.
    GyroRefinedByImage,
    /// Гироскопа нет за интервал, ответ дала одна картинка.
    ImageOnly,
}

/// Что показала картинка.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageEvidence {
    /// Плиток всего на сетке.
    pub total_tiles: u32,
    /// Плиток с достаточной фактурой, чтобы мерить сдвиг.
    pub usable_tiles: u32,
    /// Плиток, согласных с общим переносом (остальные — движущиеся предметы или ошибки).
    pub inlier_tiles: u32,
    /// Разброс одной согласной плитки вокруг общего переноса (длина вектора остатка с поправкой на
    /// степени свободы), пиксели буфера. Это мера согласия плиток, а не ошибка ответа — та в
    /// `FrameMotion::expected_error`.
    pub residual: PixelDistance,
}

/// Почему ответа нет.
#[derive(Debug, Clone, PartialEq)]
pub enum NoMotionReason {
    /// Кадры из разных потоков (другая камера или перезапуск потока): память шумодава чужая.
    DifferentStream,
    /// Цель не позже опорного кадра: порядок перепутан у вызывающего.
    TargetNotAfterReference,
    /// Сдвиг середины кадра больше предела: совмещать бесполезно.
    TooLarge { center_shift: PixelDistance },
    /// Сдвиг за время выдержки целевого кадра больше предела: кадр смазан движением (бэклог 14).
    ExcessiveMotionBlur { blur_px: PixelDistance },
    /// Нет ни гироскопа, ни картинки, которой можно верить.
    NoEvidence { gyro: GyroUnavailable, image: ImageVerdict },
}

/// Гироскоп не покрывает интервал между кадрами.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GyroUnavailable {
    /// Ни одного показания рядом с интервалом (датчик молчит или кольцо уже забыло интервал).
    NoSamples,
    /// Показания есть, но внутри интервала дыра больше допуска.
    Gap {
        missing_from: BoottimeNanos,
        missing_to: BoottimeNanos,
    },
    /// Интервал кадров вышел нечисловым (NaN/∞): время кадров испорчено, интегрировать нечего.
    NonFiniteInterval,
}

/// Что с картинкой, когда ответа нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageVerdict {
    /// Картинку не давали (запрос только по гироскопу).
    NotProvided,
    /// Картинку давали, но ей нельзя верить.
    Unreliable(ImageFailure),
}

/// Почему картинке нельзя верить.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFailure {
    /// Кадры разного размера.
    SizeMismatch,
    /// Кадр меньше, чем нужно пирамиде и сетке плиток из настроек.
    FrameTooSmall,
    /// Настройки совмещения непригодны (см. `ImageAlignConfig::validate`).
    InvalidSettings(ImageAlignConfigError),
    /// Пирамида построена под другие настройки (число уровней или сетка плиток).
    PyramidSettingsMismatch,
    /// Согласных плиток меньше порога (нет фактуры, всё движется или совмещение не сошлось).
    TooFewInliers { inliers: u32, usable: u32, total: u32 },
}
