//! Результат замера одной пары соседних кадров. Все числа — пиксели буфера, если не сказано иное.
//! Всё, чего нет, названо причиной: «нет данных» никогда не превращается в ноль.

use serde::Serialize;

use crate::moving::MovingMeasure;
use crate::probes::{ProbeShifts, Shift};
use crate::tile_rings::TileSample;

/// Как пара лежит в серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PairAdjacency {
    /// Соседние кадры потока: идёт в общий итог.
    Adjacent,
    /// Между кадрами пропуск записи (сквозные номера не подряд): в общий итог не идёт.
    AcrossRecordingGap { missing_frames: u64 },
}

/// Что показала картинка.
///
/// «Правда» пары — совмещение по картинке «с нуля» (без подсказки гироскопа): только оно не зависит
/// ни от гироскопа, ни от поправки его часов, поэтому все заголовочные числа замера (остатки, перекос,
/// дно, доля стабилизации, часы, оси) считаются от него. Совмещение от подсказки гироскопа — то, что
/// делает продукт, — хранится рядом отдельно ([`ProductPathImage`]) и правдой не становится никогда:
/// если «с нуля» не сошлось, у пары правды нет, и она честно пропускается.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ImageSide {
    /// Совмещение «с нуля» сошлось: у пары есть правда.
    Measured(ImageMeasure),
    /// Совмещение «с нуля» не сошлось (причина словами): правды нет, в заголовочные числа пара не идёт.
    NoTruth {
        reason: String,
        /// Совмещение от подсказки гироскопа (могло и сойтись: подсказка помогает на быстром движении).
        product_path: ProductPathImage,
    },
}

/// Совмещение по картинке от подсказки гироскопа — путь продукта (одна полоса, поправка часов из профиля).
/// Отвечает «чем гироскоп ошибся», а не «где всё лежит с нуля», поэтому правдой не служит.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ProductPathImage {
    /// Сошлось: сдвиги в точках кадра.
    Measured { shifts: ProbeShifts },
    /// Не сошлось (причина словами).
    Failed { reason: String },
    /// Подсказки не было: гироскоп не ответил или анализируется вырезка.
    NoGyroHint,
}

impl ProductPathImage {
    /// Сдвиги пути продукта, если совмещение от подсказки сошлось.
    pub fn shifts(&self) -> Option<&ProbeShifts> {
        match self {
            Self::Measured { shifts } => Some(shifts),
            Self::Failed { .. } | Self::NoGyroHint => None,
        }
    }
}

/// Совмещение по картинке «с нуля» — правда пары.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ImageMeasure {
    /// Сдвиги в точках кадра по совмещению «с нуля».
    pub shifts: ProbeShifts,
    pub total_tiles: u32,
    pub usable_tiles: u32,
    pub inlier_tiles: u32,
    /// Плитки-выбросы (с фактурой, но не согласные с общим переносом): движущееся или ошибка.
    pub outlier_tiles: u32,
    /// Среднеквадратичный остаток согласных плиток.
    pub residual_rms_px: f64,
    /// Совмещение той же пары от подсказки гироскопа (путь продукта) — отдельной колонкой отчёта.
    pub product_path: ProductPathImage,
}

/// Что предсказал гироскоп.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
#[expect(
    clippy::large_enum_variant,
    reason = "запись пары живёт в списке на сотни пар за прогон; Box ради неё ничего не даёт"
)]
pub enum GyroSide {
    Measured(GyroMeasure),
    /// Предсказания нет (дыра, нет показаний, нет паспорта кадра) — причина словами.
    Unavailable {
        reason: String,
    },
    /// Анализируется вырезка: гироскоп с ней не сверяется.
    NotApplicable,
}

/// Предсказание гироскопа.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GyroMeasure {
    /// Один перенос на кадр (как у продукта по умолчанию).
    pub one_band: ProbeShifts,
    /// Перенос с поправкой перекоса затвора по полосам.
    pub banded: ProbeShifts,
    /// Вектор поворота между серединами кадров в осях УСТРОЙСТВА (без `GyroAxes`), радианы.
    pub rotation_device_rad: [f64; 3],
}

/// Путь продукта: `MotionEstimator::between` с гироскопом и картинкой.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum ProductSide {
    Ready {
        /// Откуда ответ.
        provenance: ProductProvenance,
        /// Разница сдвига центра у продукта и у совмещения от подсказки (должна быть ≈ 0: продукт
        /// делает то же совмещение от той же подсказки); `None` — совмещение от подсказки не сошлось.
        center_difference_to_hinted_image_px: Option<f64>,
        /// Разница с оценкой «с нуля»: мера того, насколько подсказка меняет итог.
        center_difference_to_free_image_px: Option<f64>,
        /// Ошибка, которую заявил ответ.
        expected_error_px: f64,
    },
    Unavailable {
        reason: String,
    },
    NotApplicable,
}

/// Откуда ответ продукта — словарь отчёта для `camera_motion::MotionProvenance` (у того нет сериализации:
/// модуль движения не знает о формате отчёта замера).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProductProvenance {
    /// Только гироскоп.
    Gyro,
    /// Гироскоп, уточнённый картинкой.
    GyroRefinedByImage,
    /// Только картинка.
    ImageOnly,
}

impl From<camera_motion::MotionProvenance> for ProductProvenance {
    fn from(provenance: camera_motion::MotionProvenance) -> Self {
        match provenance {
            camera_motion::MotionProvenance::Gyro => Self::Gyro,
            camera_motion::MotionProvenance::GyroRefinedByImage => Self::GyroRefinedByImage,
            camera_motion::MotionProvenance::ImageOnly => Self::ImageOnly,
        }
    }
}

/// Одна пара кадров.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PairRecord {
    pub reference_frame: u64,
    pub target_frame: u64,
    pub adjacency: PairAdjacency,
    pub image: ImageSide,
    pub gyro: GyroSide,
    pub product: ProductSide,
    /// Попиксельная проверка «прошлый кадр, перенесённый картинкой, минус текущий».
    pub moving: Option<MovingMeasure>,
    /// Согласные плитки совмещения «с нуля» с их сдвигами по картинке и по гироскопу (для колец по радиусу).
    pub tile_samples: Vec<TileSample>,
    /// Разброс плиток вокруг общего переноса (среднеквадратичный остаток согласных и несогласных плиток
    /// совмещения «с нуля»), px: параллакс и движущееся растят его, гладкая дисторсия — нет.
    pub tile_scatter_px: Option<f64>,
}

impl PairRecord {
    /// Правда пары (совмещение «с нуля»), если оно сошлось.
    pub fn image_measure(&self) -> Option<&ImageMeasure> {
        match &self.image {
            ImageSide::Measured(measure) => Some(measure),
            ImageSide::NoTruth { .. } => None,
        }
    }

    /// Совмещение пути продукта (от подсказки гироскопа) — есть ли правда у пары или нет.
    pub fn product_path_image(&self) -> &ProductPathImage {
        match &self.image {
            ImageSide::Measured(measure) => &measure.product_path,
            ImageSide::NoTruth { product_path, .. } => product_path,
        }
    }

    pub fn gyro_measure(&self) -> Option<&GyroMeasure> {
        match &self.gyro {
            GyroSide::Measured(measure) => Some(measure),
            _ => None,
        }
    }

    /// Пара с обоими ответами (картинка и гироскоп) — только такие дают остатки.
    pub fn both_measures(&self) -> Option<(&ImageMeasure, &GyroMeasure)> {
        Some((self.image_measure()?, self.gyro_measure()?))
    }

    /// Сдвиг центра по правде пары (картинка «с нуля»): независим от гироскопа.
    pub fn image_center(&self) -> Option<Shift> {
        self.image_measure()
            .map(|measure| measure.shifts.at(crate::probes::Probe::Center))
    }
}
