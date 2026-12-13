//! Покадровый отчёт о горизонте и крене для экрана и счётчиков ([`FrameHorizonReport`]).
//!
//! Отчёт лежит в каждом выданном кадре ([`crate::StabilizedFrame::horizon`]) и отвечает на три вопроса
//! слоя показа:
//! 1. на какой угол превью должно повернуть кадр файла, чтобы горизонт остался «в пространстве»
//!    («окно в мир», [`FrameHorizonReport::preview_counter_rotation_rad`]);
//! 2. упёрлось ли выравнивание в предел и насколько горизонт в файле остался заваленным
//!    ([`FrameHorizonReport::leveling`]);
//! 3. есть ли вообще опора для удержания горизонта ([`FrameHorizonReport::reference`]).
//!
//! # Система отсчёта и знак углов
//! Все углы — в радианах, вокруг оптической оси камеры, в осях **сырого буфера камеры**: `+x` вправо,
//! `+y` вниз, `+z` в сцену. Положительный угол — поворот от `+x` к `+y`, то есть **по часовой стрелке для
//! того, кто смотрит на буфер** (и на кадр файла до поворота по метатегу контейнера). Поворот ролика по
//! метатегу (`0/90/180/270°`) — это поворот без зеркала, он не меняет направление «по часовой», поэтому
//! те же знаки верны и для зрителя готового видео на задней камере.

use video_contract::HorizonBehavior;

use crate::horizon::HorizonReference;

/// Остаточный завал горизонта, начиная с которого кадр считается упёршимся в предел (`0.5°`):
/// меньший остаток глазом не читается и возникает от сглаживания оценки вертикали.
const AT_LIMIT_RESIDUAL_THRESHOLD_RAD: f64 = 0.008_726_646;

/// Справилось ли выравнивание горизонта с креном камеры в этом кадре.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LevelingStatus {
    /// Горизонт в файле ровный (или удержание горизонта не запрошено / нет опоры — тогда ровнять нечем).
    Level,
    /// Выравнивание упёрлось в предел (`4K Leveling` за `±30°`, съёмка в зенит, граница сенсора):
    /// горизонт в файле остался завален.
    AtLimit {
        /// Насколько горизонт в файле завален, радианы, со знаком — как у крена камеры: положительный
        /// значит, что кадр файла выглядит снятым камерой, заваленной по часовой стрелке.
        residual_roll_rad: f64,
    },
}

/// Отчёт о горизонте и применённом крене одного выданного кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FrameHorizonReport {
    behavior: HorizonBehavior,
    reference: HorizonReference,
    camera_roll_rad: Option<f64>,
    applied_roll_rad: f64,
    leveling_roll_rad: f64,
    limited_by_range: bool,
}

/// Исходные величины для отчёта: что измерено и что в итоге применено к кадру.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct HorizonReportInputs {
    /// Удержание горизонта, действующее для этого кадра.
    pub behavior: HorizonBehavior,
    /// Опора удержания горизонта.
    pub reference: HorizonReference,
    /// Измеренный крен камеры относительно вертикали (`None` без опоры или при выключенном удержании).
    pub camera_roll_rad: Option<f64>,
    /// Итоговый крен, применённый к кадру после всех ограничений.
    pub applied_roll_rad: f64,
    /// Часть применённого крена, которая сглаживает дрожь траектории, а не выравнивает горизонт
    /// (весь крен, пока горизонт не удерживается; ноль, когда крен целиком ведёт вертикаль).
    pub smoothing_roll_rad: f64,
    /// Ограничило ли выравнивание что-то кроме плавного включения: предел угла, зенит, граница сенсора.
    pub limited_by_range: bool,
}

impl FrameHorizonReport {
    /// Отчёт кадра, к которому поворот по крену не применялся (режим `Off`, дыра в гироскопе, запасная
    /// тождественная сетка).
    pub(crate) const fn without_roll(behavior: HorizonBehavior, reference: HorizonReference) -> Self {
        Self {
            behavior,
            reference,
            camera_roll_rad: None,
            applied_roll_rad: 0.0,
            leveling_roll_rad: 0.0,
            limited_by_range: false,
        }
    }

    pub(crate) fn new(inputs: HorizonReportInputs) -> Self {
        // Крен выравнивания — то, что осталось от применённого крена за вычетом сглаживания дрожи.
        // Без удержания горизонта или без вертикали выравнивания нет вовсе.
        let horizon_held =
            inputs.behavior != HorizonBehavior::Disabled && inputs.reference == HorizonReference::Gravity;
        let leveling_roll_rad = if horizon_held {
            inputs.applied_roll_rad - inputs.smoothing_roll_rad
        } else {
            0.0
        };
        Self {
            behavior: inputs.behavior,
            reference: inputs.reference,
            camera_roll_rad: inputs.camera_roll_rad,
            applied_roll_rad: inputs.applied_roll_rad,
            leveling_roll_rad,
            limited_by_range: inputs.limited_by_range,
        }
    }

    /// Удержание горизонта, действовавшее для кадра (`Disabled` — не запрошено или недоступно).
    #[must_use]
    pub const fn behavior(&self) -> HorizonBehavior {
        self.behavior
    }

    /// Опора удержания горизонта. Имеет смысл при [`Self::behavior`] ≠ `Disabled`.
    #[must_use]
    pub const fn reference(&self) -> HorizonReference {
        self.reference
    }

    /// Горизонт запрошен, но держать его нечем: вертикаль неизвестна. Экран и счётчики обязаны сказать об
    /// этом, а не показывать «горизонт включён».
    #[must_use]
    pub fn is_missing_reference(&self) -> bool {
        self.behavior != HorizonBehavior::Disabled && self.reference == HorizonReference::Unavailable
    }

    /// Крен, на который кадр файла повёрнут относительно буфера сенсора, радианы.
    ///
    /// Это кручение вокруг оптической оси в итоговой поправке кадра (после предела `Leveling`, плавного
    /// включения, границ сенсора): луч выходного кадра `d_out` берётся с сенсора как
    /// `d_sensor = swing · R_z(applied_roll) · d_out`. Положительное значение — содержимое буфера в кадре
    /// файла повёрнуто **против** часовой стрелки на этот угол (так выравнивается камера, заваленная
    /// против часовой: её измеренный крен отрицателен). При полном выравнивании
    /// `applied_roll = −camera_roll`. В режимах без горизонта сюда попадает малый крен сглаживания траектории.
    #[must_use]
    pub const fn applied_roll_rad(&self) -> f64 {
        self.applied_roll_rad
    }

    /// Крен, которым кадр файла выровнен по горизонту, радианы: применённый крен за вычетом части,
    /// сглаживающей дрожь. Знак как у [`Self::applied_roll_rad`]. Равен нулю, когда горизонт не
    /// удерживается (режим без горизонта, нет вертикали); во время плавного включения нарастает от нуля.
    #[must_use]
    pub const fn leveling_roll_rad(&self) -> f64 {
        self.leveling_roll_rad
    }

    /// Угол, на который превью должно повернуть кадр файла **по часовой стрелке**, чтобы картинка на
    /// экране вела себя как «окно в мир»: горизонт на экране параллелен настоящему, а при наклоне
    /// телефона на экране поворачивается рамка кадра, а не мир.
    ///
    /// Это крен выравнивания [`Self::leveling_roll_rad`]: кадр файла — буфер, повёрнутый на него против
    /// часовой; обратный поворот на тот же угол возвращает содержимое в положение, в котором его видит
    /// сенсор, а сенсор жёстко связан с экраном. Сглаживание дрожи сюда не входит — стабилизация в превью
    /// остаётся. Когда горизонт не удерживается, угол равен нулю: превью показывает кадр файла как есть.
    ///
    /// Знак задан в осях буфера (см. описание модуля); показ с зеркалом (фронтальная камера) обязан
    /// сменить знак, но на фронтальной камере удержание горизонта выключено.
    #[must_use]
    pub const fn preview_counter_rotation_rad(&self) -> f64 {
        self.leveling_roll_rad
    }

    /// Измеренный крен камеры относительно вертикали, радианы: положительный — камера завалена по часовой
    /// относительно «верха» ролика. `None`, если удержание выключено или вертикаль неизвестна.
    #[must_use]
    pub const fn camera_roll_rad(&self) -> Option<f64> {
        self.camera_roll_rad
    }

    /// Насколько горизонт в кадре **файла** завален относительно «верха» ролика, радианы:
    /// `крен камеры + применённый крен`. Знак как у крена камеры: положительный — кадр файла выглядит
    /// снятым камерой, заваленной по часовой. `None` без опоры.
    #[must_use]
    pub fn file_horizon_tilt_rad(&self) -> Option<f64> {
        self.camera_roll_rad
            .map(|camera_roll| camera_roll + self.applied_roll_rad)
    }

    /// Упёрлось ли выравнивание в предел и на сколько. Плавное включение удержания пределом не считается.
    #[must_use]
    pub fn leveling(&self) -> LevelingStatus {
        match self.file_horizon_tilt_rad() {
            Some(residual_roll_rad)
                if self.limited_by_range && residual_roll_rad.abs() >= AT_LIMIT_RESIDUAL_THRESHOLD_RAD =>
            {
                LevelingStatus::AtLimit { residual_roll_rad }
            }
            _ => LevelingStatus::Level,
        }
    }

    /// Остаточный завал горизонта в файле, радианы, только когда выравнивание упёрлось в предел
    /// ([`LevelingStatus::AtLimit`]); иначе `None`. Знак — как у [`Self::camera_roll_rad`]. Отдельного числа
    /// «уверенности» отчёт не несёт: оценка вертикали такого показателя не ведёт.
    #[must_use]
    pub fn residual_roll_rad(&self) -> Option<f64> {
        match self.leveling() {
            LevelingStatus::AtLimit { residual_roll_rad } => Some(residual_roll_rad),
            LevelingStatus::Level => None,
        }
    }

    /// Короткая форма [`Self::leveling`]: выравнивание на пределе.
    #[must_use]
    pub fn is_leveling_at_limit(&self) -> bool {
        matches!(self.leveling(), LevelingStatus::AtLimit { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(camera_roll_deg: f64, applied_roll_deg: f64, limited_by_range: bool) -> FrameHorizonReport {
        FrameHorizonReport::new(HorizonReportInputs {
            behavior: HorizonBehavior::Leveling,
            reference: HorizonReference::Gravity,
            camera_roll_rad: Some(camera_roll_deg.to_radians()),
            applied_roll_rad: applied_roll_deg.to_radians(),
            smoothing_roll_rad: 0.0,
            limited_by_range,
        })
    }

    #[test]
    fn levelled_frame_reports_counter_rotation_equal_to_applied_roll_and_no_tilt() {
        // Камера завалена на 12° по часовой, выравнивание применило −12°.
        let levelled = report(12.0, -12.0, false);
        assert!((levelled.preview_counter_rotation_rad().to_degrees() + 12.0).abs() < 1e-9);
        assert!(levelled.file_horizon_tilt_rad().expect("опора есть").abs() < 1e-12);
        assert_eq!(levelled.leveling(), LevelingStatus::Level);
        assert!(!levelled.is_leveling_at_limit());
        assert!(!levelled.is_missing_reference());
    }

    #[test]
    fn frame_beyond_the_limit_reports_how_far_the_file_horizon_is_tilted() {
        // Камера завалена на 40°, предел дал только −30°: в файле горизонт завален на 10° по часовой.
        let limited = report(40.0, -30.0, true);
        match limited.leveling() {
            LevelingStatus::AtLimit { residual_roll_rad } => {
                assert!((residual_roll_rad.to_degrees() - 10.0).abs() < 1e-9);
            }
            LevelingStatus::Level => panic!("кадр за пределом обязан сообщить об упоре"),
        }
        assert!(limited.is_leveling_at_limit());
        assert!((limited.residual_roll_rad().expect("упор").to_degrees() - 10.0).abs() < 1e-9);
        assert_eq!(report(12.0, -12.0, false).residual_roll_rad(), None);

        // Тот же остаток во время плавного включения пределом не считается.
        assert_eq!(report(40.0, -30.0, false).leveling(), LevelingStatus::Level);
        // Остаток меньше полуградуса упором не считается, даже если ограничитель сработал.
        assert_eq!(report(12.0, -11.7, true).leveling(), LevelingStatus::Level);
    }

    #[test]
    fn missing_reference_is_reported_only_when_horizon_was_requested() {
        let requested = FrameHorizonReport::without_roll(HorizonBehavior::Full360Lock, HorizonReference::Unavailable);
        assert!(requested.is_missing_reference());
        assert_eq!(requested.file_horizon_tilt_rad(), None);
        assert_eq!(requested.leveling(), LevelingStatus::Level);

        let not_requested = FrameHorizonReport::without_roll(HorizonBehavior::Disabled, HorizonReference::Unavailable);
        assert!(!not_requested.is_missing_reference());
    }

    #[test]
    fn preview_counter_rotation_is_only_the_leveling_part_of_the_applied_roll() {
        let inputs = |behavior, reference, smoothing_roll_deg: f64| HorizonReportInputs {
            behavior,
            reference,
            camera_roll_rad: None,
            applied_roll_rad: 6.0_f64.to_radians(),
            smoothing_roll_rad: smoothing_roll_deg.to_radians(),
            limited_by_range: false,
        };
        // Горизонт включается: из 6° применённого крена 2° — сглаживание дрожи, 4° — выравнивание.
        let engaging = FrameHorizonReport::new(inputs(HorizonBehavior::Full360Lock, HorizonReference::Gravity, 2.0));
        assert!((engaging.preview_counter_rotation_rad().to_degrees() - 4.0).abs() < 1e-9);
        assert!((engaging.applied_roll_rad().to_degrees() - 6.0).abs() < 1e-9);

        // Без удержания горизонта и без вертикали превью кадр не доворачивает: весь крен — стабилизация.
        let action = FrameHorizonReport::new(inputs(HorizonBehavior::Disabled, HorizonReference::Gravity, 6.0));
        assert_eq!(action.preview_counter_rotation_rad(), 0.0);
        let no_reference =
            FrameHorizonReport::new(inputs(HorizonBehavior::Full360Lock, HorizonReference::Unavailable, 6.0));
        assert_eq!(no_reference.preview_counter_rotation_rad(), 0.0);
        assert!((no_reference.applied_roll_rad().to_degrees() - 6.0).abs() < 1e-9);
    }
}
