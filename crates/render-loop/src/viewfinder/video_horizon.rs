//! Факты о горизонте записанного кадра видеоцепочки и о повороте, с которым он показан («окно в мир»).
//!
//! Стабилизатор в режиме `Horizon` ровняет горизонт в кадре ФАЙЛА, а превью контр-вращает этот кадр обратно
//! (`FrameHorizonReport::preview_counter_rotation_rad`), чтобы на экране горизонт стоял параллельно настоящему.
//! Рендер хранит про каждый записанный в цепочку кадр маленькую копию отчёта стабилизатора
//! ([`VideoHorizonFacts`]) — собственный тип, потому что конструктор отчёта закрыт в `video-stabilization`, а
//! приложению (индикатор уровня, счётчики) нужны именно эти факты — и то, что реально ушло в компоновщик показа
//! ([`AppliedDisplayRoll`]).
//!
//! # Знаки
//! Углы `VideoHorizonFacts` — в осях сырого буфера камеры (`+x` вправо, `+y` вниз), положительный — ПО ЧАСОВОЙ для
//! зрителя буфера. [`AppliedDisplayRoll::screen_clockwise_rad`] — ЭКРАННЫЙ угол по часовой: при показе с зеркалом
//! он равен углу буфера с обратным знаком (зеркало меняет направление «по часовой»).

use video_stabilization::{FrameHorizonReport, LevelingStatus};

/// Справилось ли выравнивание горизонта с креном камеры в этом кадре (копия [`LevelingStatus`]).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HorizonLeveling {
    /// Горизонт в файле ровный (или удержание не запрошено / нет опоры — ровнять нечем).
    Level,
    /// Выравнивание упёрлось в предел (`4K Leveling` за `±30°`, зенит, граница сенсора): горизонт в файле заварен.
    AtLimit {
        /// Остаточный завал горизонта в файле, радианы, со знаком: положительный — кадр файла выглядит снятым камерой,
        /// заваленной по часовой стрелке.
        residual_roll_rad: f64,
    },
}

/// Факты о горизонте одного кадра, записанного в цепочку.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoHorizonFacts {
    /// На сколько превью должно повернуть кадр файла ПО ЧАСОВОЙ (оси буфера), радианы; `0` — горизонта/вертикали нет.
    pub counter_rotation_rad: f64,
    /// Насколько горизонт в кадре файла завален относительно «верха» ролика, радианы; `None` — нет опоры.
    pub file_tilt_rad: Option<f64>,
    /// Справилось ли выравнивание.
    pub leveling: HorizonLeveling,
    /// Горизонт запрошен, а вертикали нет: индикатор обязан сказать об этом, а не показывать «горизонт включён».
    pub missing_reference: bool,
}

impl VideoHorizonFacts {
    /// Копия отчёта стабилизатора через его публичные геттеры.
    pub(crate) fn from_report(report: &FrameHorizonReport) -> Self {
        Self {
            counter_rotation_rad: report.preview_counter_rotation_rad(),
            file_tilt_rad: report.file_horizon_tilt_rad(),
            leveling: match report.leveling() {
                LevelingStatus::Level => HorizonLeveling::Level,
                LevelingStatus::AtLimit { residual_roll_rad } => HorizonLeveling::AtLimit { residual_roll_rad },
            },
            missing_reference: report.is_missing_reference(),
        }
    }
}

/// Поворот, который реально ушёл в компоновщик экрана на последнем показе кадра цепочки.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AppliedDisplayRoll {
    /// Экранный угол по часовой стрелке, радианы (учитывает зеркало).
    pub screen_clockwise_rad: f32,
    /// Вписывающее увеличение, с которым картинка заполняет прямоугольник без пустых углов (`>= 1`).
    pub zoom: f32,
}
