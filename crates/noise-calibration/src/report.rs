//! Структуры отчёта замера (serde): единственный обмен между расчётом и форматированием.
//!
//! Все дисперсии в таблицах корзин — в НОРМИРОВАННЫХ единицах (как коэффициенты профиля `S` и `O`);
//! величины в DN названы явно (`*_dn`, `*_dn2`).

use noise_model::{NoiseField, ProfileRejection, QuadPosition, RejectionReason};
use serde::Serialize;

use crate::bands::{BandsReport, CorrelationReport};
use crate::binning::BinLevel;
use crate::corner::CornerSkipReason;
use crate::dark::DarkReport;
use crate::fixed_pattern::FixedPatternReport;
use crate::flicker::FlickerAssessment;
use crate::geometry::PlaneGeometry;
use crate::levels::ChannelLevels;
use crate::loader::RegionRole;
use crate::series_facts::{ChannelCoefficients, PhoneProfileStatus, SeriesProfile};
use crate::settings::AnalysisSettings;

/// Полный отчёт замера.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    /// Настройки, с которыми считали (пороги и допуски — часть результата).
    pub settings: AnalysisSettings,
    /// Серии, вошедшие в замер, и что из них взято.
    pub series: Vec<SeriesReport>,
    /// Результаты по группам «камера × ISO».
    pub groups: Vec<GroupReport>,
    /// Общий вердикт ворот.
    pub gate_verdict: GateVerdict,
    /// С какого ISO появляются узор и полосы (по камерам).
    pub onsets: Vec<OnsetReport>,
    /// Какая модель была эталоном ворот.
    pub reference_model: ReferenceModelKind,
    /// Сравнение закрытого объектива на горячем телефоне с холодным (если есть серии `lens_covered_hot`).
    pub hot_vs_cool: Vec<crate::hot_cool::HotCoolComparison>,
    /// Запись таблицы устройства (если просили `--write-table`).
    pub table_file: Option<crate::table_export::TableFileReport>,
    /// Находки, которые не вписываются в таблицы (профиль меняется, ISO расходится с индексом…).
    pub findings: Vec<Finding>,
}

/// Какая модель служит эталоном ворот.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ReferenceModelKind {
    /// Профиль телефона из результатов кадров.
    PhoneProfile,
    /// Своя таблица устройства (ворота «таблица против замера»).
    DeviceTable {
        /// Откуда прочитана.
        path: String,
        /// Дата замера по таблице.
        measured_on: String,
    },
}

/// Позиции квадрата в виде для отчёта: индекс и сокращение.
pub fn position_label(position: QuadPosition) -> &'static str {
    ["p0", "p1", "p2", "p3"][position.index()]
}

/// Что пошло в подгонку из области.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FitData {
    /// Сырые дисперсии.
    Raw,
    /// Дисперсии после поправки на мерцание света (серия помечена `light_flicker`).
    FlickerCorrected,
}

/// Профиль телефона серии в виде для отчёта.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum ProfileStatusReport {
    /// Профиль есть и правдоподобен.
    Ready {
        /// Коэффициенты по позициям квадрата.
        coefficients: [ChannelCoefficients; QuadPosition::COUNT],
    },
    /// Профиля в кадрах нет.
    Absent,
    /// Профиль отвергнут проверкой правдоподобия.
    Rejected {
        /// Позиция.
        position: u8,
        /// Поле.
        field: String,
        /// Причина словами.
        reason: String,
    },
}

/// Профиль серии и его устойчивость.
#[derive(Debug, Clone, Serialize)]
pub struct ProfileReport {
    /// Исход разбора.
    pub status: ProfileStatusReport,
    /// Сколько разных профилей встретилось в кадрах серии.
    pub distinct_profiles: usize,
    /// Кадров без профиля.
    pub frames_without_profile: usize,
}

impl ProfileReport {
    /// Профиль серии → отчёт.
    pub fn from_series(profile: &SeriesProfile) -> Self {
        let status = match &profile.status {
            PhoneProfileStatus::Ready(model) => ProfileStatusReport::Ready {
                coefficients: QuadPosition::all().map(|position| {
                    let channel = model.channel(position);
                    ChannelCoefficients {
                        shot: channel.shot,
                        read: channel.read,
                    }
                }),
            },
            PhoneProfileStatus::Absent => ProfileStatusReport::Absent,
            PhoneProfileStatus::Rejected(rejection) => ProfileStatusReport::Rejected {
                position: rejection.position.index() as u8,
                field: field_name(rejection.field).to_owned(),
                reason: rejection_reason_text(rejection),
            },
        };
        Self {
            status,
            distinct_profiles: profile.distinct_profiles,
            frames_without_profile: profile.frames_without_profile,
        }
    }
}

fn field_name(field: NoiseField) -> &'static str {
    match field {
        NoiseField::Shot => "shot",
        NoiseField::Read => "read",
        NoiseField::VarianceAtWhite => "variance_at_white",
    }
}

/// Причина отказа словами.
pub fn rejection_reason_text(rejection: &ProfileRejection) -> String {
    match rejection.reason {
        RejectionReason::NotFinite { value } => format!("значение не конечно ({value})"),
        RejectionReason::Negative { value } => format!("значение отрицательно ({value})"),
        RejectionReason::ZeroShotNoise => "дробовой член S равен нулю".to_owned(),
        RejectionReason::ImplausiblyLarge { sigma_at_white, limit } => {
            format!("σ при белом {sigma_at_white:.3} выше порога {limit:.3}")
        }
    }
}

/// Мера эффекта поправки мерцания: средняя дисперсия пикселей по позициям до и после.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct VarianceEffect {
    /// Средняя дисперсия сырых данных, DN².
    pub raw_dn2: [f64; QuadPosition::COUNT],
    /// Средняя дисперсия после поправки мерцания (с поправкой смещения), DN²; `None` — поправка не нужна.
    pub flicker_corrected_dn2: Option<[f64; QuadPosition::COUNT]>,
}

/// Отчёт по области серии.
#[derive(Debug, Clone, Serialize)]
pub struct RegionReport {
    /// Имя области.
    pub name: String,
    /// Роль (центр/весь кадр или угол).
    pub role: RegionRole,
    /// Где область лежит в буфере.
    pub geometry: PlaneGeometry,
    /// Мерцание света.
    pub flicker: FlickerAssessment,
    /// Серия помечена `light_flicker` по этой области.
    pub light_flicker: bool,
    /// Какие дисперсии пошли в подгонку.
    pub fit_data: FitData,
    /// Средняя дисперсия пикселей до и после поправки.
    pub variance_effect: VarianceEffect,
    /// Сколько пикселей исключено из подгонки как пересвеченные.
    pub saturated_pixels: usize,
    /// Откуда взята карта дефектных пикселей области.
    pub defect_map: crate::defect_map::DefectMapSource,
    /// Неоднородность шума пикселей (доля пикселей с дисперсией выше ожидаемой в `k` раз).
    pub noisy_pixels: Option<crate::noisy_pixels::NoisyPixelReport>,
    /// Сколько пикселей области исключено из корзин и ворот как дефектные.
    pub excluded_defect_pixels: usize,
    /// Неподвижный узор (DSNU для закрытого объектива, PRNU для ровного поля).
    pub fixed_pattern: Option<FixedPatternReport>,
    /// Полосы.
    pub bands: BandsReport,
    /// Корреляции соседей.
    pub correlations: CorrelationReport,
    /// Чёрный и дефекты (только закрытый объектив).
    pub dark: Option<DarkReport>,
}

/// Отчёт по серии.
#[derive(Debug, Clone, Serialize)]
pub struct SeriesReport {
    /// Номер серии.
    pub series_id: String,
    /// Сцена по индексу.
    pub scene: String,
    /// Камера по индексу.
    pub camera: String,
    /// ISO по индексу.
    pub iso: u32,
    /// ISO по кадрам серии (различные значения).
    pub iso_in_frames: Vec<u32>,
    /// Выдержка по индексу, нс (`None` — в индексе `auto`).
    pub exposure_ns: Option<u64>,
    /// Выдержка первого кадра, нс.
    pub exposure_in_frames_ns: Option<u64>,
    /// Кадров в серии.
    pub frames: u32,
    /// Тепловой статус на старте.
    pub thermal_status: Option<String>,
    /// Уровни, по которым нормирован сигнал.
    pub levels: ChannelLevels,
    /// Профиль телефона.
    pub profile: ProfileReport,
    /// Устройство из манифеста серии.
    pub device: String,
    /// Дата начала серии по часам телефона (`ГГГГ-ММ-ДД`, UTC).
    pub measured_on: String,
    /// Серия помечена `light_flicker` (по любой области).
    pub light_flicker: bool,
    /// Области.
    pub regions: Vec<RegionReport>,
}

/// Результат подгонки позиции.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum FitReport {
    /// Подгонка выполнена.
    Fitted(FitNumbers),
    /// Корзин мало.
    NotEnoughBins {
        /// Есть.
        available: usize,
        /// Нужно.
        required: usize,
    },
    /// Диапазон сигнала узкий.
    SignalRangeTooNarrow,
}

/// Числа подгонки позиции с повторяемостью и долей квантования.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct FitNumbers {
    /// Дробовой коэффициент `S`.
    pub shot: f64,
    /// Шум чтения `O` как измерено (то, что видит шумодав; включает квантование).
    pub read: f64,
    /// Стандартная ошибка `S`.
    pub shot_standard_error: f64,
    /// Стандартная ошибка `O`.
    pub read_standard_error: f64,
    /// Корзин в подгонке.
    pub bins_used: usize,
    /// `S` по первой половине кадров, если подгонка половины удалась.
    pub shot_first_half: Option<f64>,
    /// `S` по второй половине.
    pub shot_second_half: Option<f64>,
    /// `O` по первой половине.
    pub read_first_half: Option<f64>,
    /// `O` по второй половине.
    pub read_second_half: Option<f64>,
    /// `|S₁ − S₂|`: повторяемость, рядом с числом.
    pub shot_half_difference: Option<f64>,
    /// `|O₁ − O₂|`.
    pub read_half_difference: Option<f64>,
    /// Доля квантования в `O`: `(1/12 DN²)/(диапазон²) / O`.
    pub quantization_share_of_read: f64,
    /// `O` без квантования (если профиль его не включает).
    pub read_without_quantization: f64,
}

/// Строка таблицы корзин (для графика).
#[derive(Debug, Clone, Serialize)]
pub struct BinRow {
    /// Позиция квадрата `0..4`.
    pub position: u8,
    /// Уровень корзины.
    pub level: BinLevel,
    /// Нижняя граница сигнала корзины (нормированная; для тёмной — `null`).
    pub signal_lower: Option<f64>,
    /// Верхняя граница сигнала.
    pub signal_upper: f64,
    /// Средний сигнал пикселей корзины.
    pub mean_signal: f64,
    /// Средняя измеренная дисперсия корзины.
    pub measured_variance: f64,
    /// Средняя дисперсия профиля телефона в тех же пикселях (если профиль есть).
    pub profile_variance: Option<f64>,
    /// Отношение «измерено / профиль» по пикселям с профилем.
    pub measured_to_profile: Option<f64>,
    /// Пикселей в корзине.
    pub pixels: u64,
    /// Корзина достаточно населена и не пересвечена: участвует в подгонке.
    pub used_in_fit: bool,
    /// Корзина лежит в рабочем диапазоне ворот и достаточно населена.
    pub in_working_range: bool,
}

/// Отдельные исходы ворот по позиции.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum GateOutcome {
    /// Отклонение не больше допуска на каждой корзине рабочего диапазона.
    Pass {
        /// Наибольшее `|измерено/профиль − 1|`.
        max_deviation: f64,
        /// То же, если вычесть квантование из измеренной дисперсии (профиль не включает его).
        max_deviation_without_quantization: f64,
        /// Сигнал корзины с наибольшим отклонением.
        worst_signal: f64,
    },
    /// Отклонение больше допуска.
    Fail {
        /// Наибольшее отклонение.
        max_deviation: f64,
        /// То же без квантования.
        max_deviation_without_quantization: f64,
        /// Сигнал корзины с наибольшим отклонением.
        worst_signal: f64,
    },
    /// Нет данных.
    NoData {
        /// Причина.
        reason: NoDataReason,
    },
    /// Профиля в кадрах нет.
    ProfileAbsent,
    /// Профиль отвергнут проверкой правдоподобия.
    ProfileRejected {
        /// Причина словами.
        reason: String,
    },
    /// Эталонная модель из таблицы недоступна: камеры нет в таблице или ISO вне её диапазона.
    ModelUnavailable {
        /// Причина словами.
        reason: String,
    },
}

/// Почему данных для ворот нет.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoDataReason {
    /// Для этой камеры нет ни одной серии на этом ISO (при том, что на других камерах есть).
    NoSeriesForIso,
    /// Серии есть, но в рабочем диапазоне нет ни одной населённой корзины.
    NoBinsInWorkingRange,
}

/// Ворота по позиции.
#[derive(Debug, Clone, Serialize)]
pub struct ChannelGateReport {
    /// Позиция квадрата.
    pub position: u8,
    /// Исход.
    pub outcome: GateOutcome,
}

/// Вердикт ворот.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GateVerdict {
    /// Везде в допуске.
    Pass,
    /// Хотя бы одна позиция вне допуска.
    Fail,
    /// Провалов нет, но данных не везде хватило (нет данных, профиля нет или отвергнут).
    Incomplete,
}

/// Подгонка позиции с профилем телефона рядом.
#[derive(Debug, Clone, Serialize)]
pub struct ChannelFitReport {
    /// Позиция квадрата.
    pub position: u8,
    /// Измеренное.
    pub measured: FitReport,
    /// Профиль телефона для этой позиции (если есть).
    pub phone: Option<ChannelCoefficients>,
    /// `S_изм / S_проф`.
    pub shot_ratio_to_phone: Option<f64>,
    /// `O_изм / O_проф`.
    pub read_ratio_to_phone: Option<f64>,
}

/// Сравнение угла с центром и проверка коррекции виньетирования.
#[derive(Debug, Clone, Serialize)]
pub struct CornerReport {
    /// Эталонная модель, по которой предсказана дисперсия усиленного угла (та же, что у ворот).
    pub prediction_model: ReferenceModelKind,
    /// По позициям: модель угла в сырых отсчётах против модели центра.
    pub raw_vs_center: Vec<CornerRawComparison>,
    /// Корзины усиленного угла или причина, почему проверки нет.
    pub corrected: CornerCorrectedReport,
}

/// Угол против центра по позиции.
#[derive(Debug, Clone, Serialize)]
pub struct CornerRawComparison {
    /// Позиция квадрата.
    pub position: u8,
    /// `S` центра и угла, если подогнаны.
    pub shot_center: Option<f64>,
    /// `S` угла.
    pub shot_corner: Option<f64>,
    /// `O` центра.
    pub read_center: Option<f64>,
    /// `O` угла.
    pub read_corner: Option<f64>,
}

/// Корзины усиленного угла.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum CornerCorrectedReport {
    /// Проверка выполнена.
    Computed {
        /// Корзины по усиленному сигналу: измерено против `variance_after_gain`.
        bins: Vec<CornerCorrectedBin>,
        /// Наибольшее `|отношение − 1|` по населённым корзинам.
        max_deviation: Option<f64>,
        /// Сколько пикселей угла выпало из проверки и почему (по всем сериям группы).
        dropped_pixels: crate::corner::DroppedCornerPixels,
        /// Причины, по которым часть серий группы в проверку НЕ вошла (пусто — угол посчитан по всем сериям).
        skipped_reasons: Vec<CornerSkipReason>,
    },
    /// Проверить нельзя.
    Skipped {
        /// Причины по сериям.
        reasons: Vec<CornerSkipReason>,
    },
}

/// Корзина усиленного угла.
#[derive(Debug, Clone, Serialize)]
pub struct CornerCorrectedBin {
    /// Позиция квадрата.
    pub position: u8,
    /// Средний усиленный сигнал.
    pub mean_signal: f64,
    /// Измеренная дисперсия усиленных отсчётов.
    pub measured_variance: f64,
    /// Предсказание `variance_after_gain` по профилю телефона.
    pub predicted_variance: f64,
    /// Отношение измерено / предсказано.
    pub measured_to_predicted: f64,
    /// Пикселей.
    pub pixels: u64,
}

/// Отчёт по группе «камера × ISO».
#[derive(Debug, Clone, Serialize)]
pub struct GroupReport {
    /// Камера.
    pub camera: String,
    /// ISO.
    pub iso: u32,
    /// Серии группы.
    pub series_ids: Vec<String>,
    /// Подгонка по позициям.
    pub fits: Vec<ChannelFitReport>,
    /// Точки кривой опорных областей (одна на серию × область × позицию и тёмная точка): ИМЕННО они идут в
    /// подгонку и в ворота.
    pub bins: Vec<BinRow>,
    /// Корзины по сигналу — только диагностика: края распределения средних смещены выбором по выборочному
    /// среднему (пиксели с большей собственной дисперсией обогащают хвосты), в модель и ворота не идут.
    pub diagnostic_bins: Vec<BinRow>,
    /// Доля шумных пикселей по опорным областям группы.
    pub noisy_pixels: Option<NoisyPixelGroupSummary>,
    /// Ворота по позициям.
    pub gate: Vec<ChannelGateReport>,
    /// Вердикт группы.
    pub verdict: GateVerdict,
    /// Угол (если в группе есть угловые области).
    pub corner: Option<CornerReport>,
    /// Годится ли группа для записи в таблицу устройства.
    pub table_eligibility: TableEligibility,
    /// Исключённые дефектные пиксели по опорным областям серий группы и источник карты.
    pub defect_exclusions: Vec<DefectExclusion>,
}

/// Доля шумных пикселей группы «камера × ISO».
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct NoisyPixelGroupSummary {
    /// Порог отношения дисперсий.
    pub variance_ratio_threshold: f64,
    /// Порог безопасен статистически во всех областях.
    pub threshold_is_statistically_safe: bool,
    /// Проверено пикселей.
    pub pixels_checked: usize,
    /// Шумных пикселей.
    pub noisy_pixels: usize,
    /// Доля.
    pub share: f64,
}

/// Попадает ли группа «камера × ISO» в таблицу устройства.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum TableEligibility {
    /// Подгонка состоялась по всем позициям, есть и тёмная точка, и яркие корзины.
    Eligible,
    /// В таблицу не идёт.
    Excluded {
        /// Почему.
        reason: TableExclusion,
    },
}

/// Почему группа не попала в таблицу.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TableExclusion {
    /// Нет ни одной серии (группа-пустышка «нет данных для ISO»).
    NoSeries,
    /// Подгонка не состоялась хотя бы у одной позиции.
    FitMissing,
    /// У хотя бы одной позиции нет населённой тёмной точки.
    NoDarkPoint,
    /// У хотя бы одной позиции нет ярких корзин (нужна кривая, а не одна точка).
    NoBrightBins,
    /// Подгонка нефизична: `S ≤ 0` или `O < 0`.
    NonPhysicalFit,
}

/// Сколько пикселей исключено в области серии и откуда карта.
#[derive(Debug, Clone, Serialize)]
pub struct DefectExclusion {
    /// Серия.
    pub series_id: String,
    /// Область.
    pub region: String,
    /// Исключено пикселей.
    pub excluded_pixels: usize,
    /// Источник карты.
    pub source: crate::defect_map::DefectMapSource,
}

/// С какого ISO появляется явление.
#[derive(Debug, Clone, Serialize)]
pub struct OnsetReport {
    /// Камера.
    pub camera: String,
    /// Явление.
    pub phenomenon: Phenomenon,
    /// Наименьший ISO, на котором явление есть; `None` — не найдено ни на одном.
    pub first_iso: Option<u32>,
    /// Какие ISO проверены.
    pub checked_iso: Vec<u32>,
}

/// Явления, для которых ищется ISO появления.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phenomenon {
    /// Тёмный неподвижный узор.
    Dsnu,
    /// Неподвижный узор чувствительности.
    Prnu,
    /// Временные полосы по строкам (закрытый объектив).
    TemporalRowBands,
    /// Неподвижные полосы по строкам (закрытый объектив).
    FixedRowBands,
    /// Временные полосы по столбцам.
    TemporalColumnBands,
    /// Неподвижные полосы по столбцам.
    FixedColumnBands,
    /// Связь соседних пикселей.
    CorrelatedNeighbours,
}

/// Находка отчёта: факт, который читателю нужно знать.
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// Серия или группа, к которой относится находка.
    pub subject: String,
    /// Суть.
    pub message: String,
}
