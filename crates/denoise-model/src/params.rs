//! Общие параметры временного слоя, одинаковые для всех кандидатов: предел накопления, способ
//! выборки истории, правило совмещения и допуск совмещения. Ручки конкретного кандидата сюда не входят — они живут у
//! самого кандидата (README, «Ручки на стенде»).

use camera_motion::PixelDistance;

use crate::clip::SaturationLevel;

/// Предел накопления: сколько кадров (в «эффективном» счёте карты накопления) память может
/// держать в одной точке. Ограничивает и выигрыш по шуму (≈ √N), и инерцию памяти: при пределе N
/// новый кадр весит не меньше 1/N.
///
/// Инвариант: конечное число не меньше 1 (предел 1 — память не копится, слой отдаёт текущий кадр).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct AccumulationLimit(f32);

/// Предел накопления не конечен или меньше одного кадра.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("предел накопления должен быть конечным и не меньше 1 кадра, получено {frames}")]
pub struct InvalidAccumulationLimit {
    /// Отвергнутое значение.
    pub frames: f32,
}

impl AccumulationLimit {
    /// Значение предела накопления по умолчанию: 16 кадров.
    pub const DEFAULT: Self = Self(16.0);

    /// Предел в кадрах.
    pub fn new(frames: f32) -> Result<Self, InvalidAccumulationLimit> {
        if frames.is_finite() && frames >= 1.0 {
            Ok(Self(frames))
        } else {
            Err(InvalidAccumulationLimit { frames })
        }
    }

    /// Предел в кадрах.
    pub const fn frames(self) -> f32 {
        self.0
    }

    /// Допустимо ли такое число сложившихся кадров у точки с памятью: `1 ≤ count ≤ предел`.
    pub fn admits(self, count: f32) -> bool {
        count.is_finite() && (1.0..=self.0).contains(&count)
    }
}

/// Как читать историю между отсчётами своего цвета, когда перенос попал между ними.
///
/// Повторная передискретизация копит размытие: каждый кадр память читается со сдвигом и снова
/// пишется, и билинейная выборка за десятки кадров заметно мылит мелкую фактуру. Catmull–Rom
/// (кубическая, проходит через узлы) мылит много меньше, но может «перелетать» за соседей на
/// резких краях — значения выходят за разброс узлов (в том числе ниже нуля, что инвариант 1
/// допускает); зажим к окрестности кандидата 2 это гасит. Ближайший — без размытия совсем, но со
/// ступенькой до половины шага сетки цвета (≈ 1 пиксель буфера): годится для замера и как дешёвый
/// вариант на телефоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HistorySampler {
    /// Ближайший отсчёт своего цвета.
    Nearest,
    /// Билинейная по четырём отсчётам своего цвета.
    Bilinear,
    /// Catmull–Rom по 4×4 отсчётам своего цвета (у края кадра крайние отсчёты повторяются).
    CatmullRom,
}

/// Откуда брать ответ «как прошлый кадр лёг на текущий».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlignmentUse {
    /// Считать, что камера не двигалась. Только для неподвижных серий со штатива: это явное
    /// допущение, а не ответ «движения нет» от модуля движения.
    AssumeStatic,
    /// Спросить модуль движения (`camera-motion`); его «нет ответа» сбрасывает память.
    MotionModule,
}

/// Допуск совмещения: насколько модуль движения может быть не уверен в ответе, чтобы кадр ещё складывался с памятью.
///
/// # Зачем
/// Модуль движения (`camera-motion`) к каждому ответу прикладывает ожидаемую ошибку переноса. У ответа, подтверждённого
/// картинкой, она — сотые-десятые доли пикселя. У ответа одного гироскопа она велика: на основной камере работает
/// оптический стабилизатор (линза двигается, а гироскоп этого не видит), и ошибка ≈ весь предсказанный сдвиг —
/// пиксели (замер denoise 04, решение DN44). Сложить с памятью кадр, совмещённый с ошибкой в 1–3 пикселя, — получить
/// двоение и смаз краёв: при высоком ISO проверка шума по отдельному отсчёту такой промах не ловит (шум сам того же
/// размера, что и разница сдвинутых краёв). Поэтому учёт памяти ([`crate::MemoryLedger`]) при ошибке выше допуска
/// начинает память заново (больше шума на этом кадре, но без двоений).
///
/// # Единицы
/// Пиксели плоскости — то есть отсчёты сенсора (пиксели буфера кадра): плоскость — это буфер, сдвинутый на угол
/// действительной области, масштаб у них один (`PlaneTransform::from_buffer` только переносит), так что ошибку модуля
/// движения (пиксели буфера) сравниваем с допуском без пересчёта. Ошибка модуля — у оптической оси (один смысл для
/// всех источников ответа).
///
/// Инвариант: конечное положительное число.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct AlignmentTolerance(f64);

/// Допуск совмещения не конечен или не положителен.
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error("допуск совмещения должен быть конечным и больше 0 пикселей, получено {pixels}")]
pub struct InvalidAlignmentTolerance {
    /// Отвергнутое значение.
    pub pixels: f64,
}

impl AlignmentTolerance {
    /// Умолчание — 0,6 px (решение владельца в сессии denoise 05c по замерам всех трёх камер):
    /// * основная (`cam2`): картинка 0,05…0,24 px, только гироскоп 0,68…9 px;
    /// * ширик (`cam3`): картинка p50 0,14…0,26 / p90 0,20…0,33 px, только гироскоп 0,71…1,49 px;
    /// * фронт (`cam1`): картинка p50 0,09…0,35 / p90 0,13…0,54 px, только гироскоп 0,97…2,06 px.
    ///
    /// Порог 0,6 px пропускает p90 фронта ночью без лишних сбросов и отсекает «только гироскоп»
    /// (≥ 0,71 px) на всех трёх камерах.
    pub const DEFAULT: Self = Self(0.6);

    /// Допуск в пикселях плоскости.
    pub fn new(pixels: f64) -> Result<Self, InvalidAlignmentTolerance> {
        if pixels.is_finite() && pixels > 0.0 {
            Ok(Self(pixels))
        } else {
            Err(InvalidAlignmentTolerance { pixels })
        }
    }

    /// Допуск в пикселях плоскости.
    pub const fn pixels(self) -> f64 {
        self.0
    }

    /// Можно ли складывать по ответу с такой ожидаемой ошибкой: `ошибка ≤ допуск`. Нечисловая ошибка (NaN) —
    /// нельзя: сравнение записано как «≤», и NaN его не проходит (неизвестность не превращается в уверенность).
    pub fn admits(self, expected_error: PixelDistance) -> bool {
        expected_error.pixels() <= self.0
    }
}

/// Общие параметры рамки сложения: предел, выборка, порог насыщения сенсора, допуск совмещения. Правило совмещения
/// ([`AlignmentUse`]) сюда не входит: оно решается при сборке фактов кадра
/// (`FrameAlignment::resolve`), рамка получает уже решённое совмещение.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TemporalParams {
    /// Предел накопления.
    pub limit: AccumulationLimit,
    /// Выборка истории.
    pub sampler: HistorySampler,
    /// С какого линейного сигнала отсчёт считается насыщенным.
    pub saturation: SaturationLevel,
    /// Насколько неуверенный ответ модуля движения ещё складывается с памятью (решает учёт памяти).
    pub alignment_tolerance: AlignmentTolerance,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_rejects_less_than_one_frame_and_non_finite() {
        for frames in [0.0, 0.99, -1.0, f32::NAN, f32::INFINITY] {
            assert!(AccumulationLimit::new(frames).is_err(), "{frames}");
        }
        assert_eq!(AccumulationLimit::new(1.0).map(AccumulationLimit::frames), Ok(1.0));
    }

    #[test]
    fn limit_admits_only_counts_between_one_and_the_limit() {
        let limit = AccumulationLimit::new(8.0).unwrap();
        assert!(limit.admits(1.0) && limit.admits(8.0) && limit.admits(3.5));
        for count in [0.0, 0.5, 8.01, f32::NAN] {
            assert!(!limit.admits(count), "{count}");
        }
    }

    #[test]
    fn tolerance_rejects_non_positive_and_non_finite() {
        for pixels in [0.0, -0.1, f64::NAN, f64::INFINITY] {
            assert_eq!(
                AlignmentTolerance::new(pixels).map_err(|error| error.pixels.to_bits()),
                Err(pixels.to_bits()),
                "{pixels}"
            );
        }
        assert_eq!(AlignmentTolerance::new(0.25).map(AlignmentTolerance::pixels), Ok(0.25));
    }

    #[test]
    fn tolerance_admits_errors_up_to_itself_and_never_nan() {
        let tolerance = AlignmentTolerance::new(0.5).unwrap();
        assert!(tolerance.admits(PixelDistance(0.0)) && tolerance.admits(PixelDistance(0.5)));
        for error in [0.500_001, 3.0, f64::NAN, f64::INFINITY] {
            assert!(!tolerance.admits(PixelDistance(error)), "{error}");
        }
    }
}
