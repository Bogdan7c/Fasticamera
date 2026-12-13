//! Происхождение плана экспозиции: откуда взялись выдержка и ISO запроса (для журнала «чёрного ящика»).
//!
//! Исполнитель экспозиции знает то, чего движок снаружи не видит: по какому предложению (кадру замера и цели)
//! построен план, что закрепил человек, в каком режиме гистерезис «быстрые к/с ↔ длинная выдержка» и сработал ли
//! потолок выдержки ради резкости. Эти факты едут рядом с планом в [`crate::three_a_control::ExposureDecision`] и
//! никак не влияют на сам запрос: ни в `RequestControls`, ни в `RepeatingRequest` их нет (их сравнивают, и лишнее
//! поле вызвало бы перезапуски запроса).
//!
//! Все типы — маленькие `Copy`-значения без кучи: исполнитель строит их при каждом плане, и стоить это должно
//! копейки независимо от того, включён ли журнал (E10, E13).

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::capture_result::SensorTimestamp;

/// Кто решил значения сенсорного плана.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DecisionSource {
    /// Исполнитель происхождение не называет (вендорский AE, подставной исполнитель, деградация плана).
    Unattributed,
    /// Обе величины заданы человеком: замер ничего не решает.
    Manual,
    /// Ведёт наш AE (полностью или полуавтоматом).
    Automatic {
        /// Кадр, по статистике которого принята цель; `None` — цель стартовая или из памяти прошлого потока.
        measured_frame: Option<SensorTimestamp>,
        /// Цель без компенсации, на которой стоит план; `None` — исполнитель её не назвал.
        target: Option<ExposureProduct>,
    },
}

/// Что закреплено при делёже произведения «выдержка × ISO» между выдержкой и ISO.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DivisionAnchor {
    /// Ничего: делит автомат.
    Free,
    /// ISO закреплён человеком.
    Iso,
    /// Выдержка закреплена человеком.
    Shutter,
    /// Закреплены обе величины.
    Both,
}

/// Состояние гистерезиса «номинальные к/с ↔ длинная выдержка» в момент плана.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LowLightMode {
    /// Выдержка не длиннее номинального кадра.
    FastFrameRate,
    /// В темноте выдержка растянута сверх номинального кадра.
    ExtendedShutter,
}

/// Работал ли потолок выдержки ради резкости при движении.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionCapOutcome {
    /// Потолок рассматривался, но делёж не менялся.
    Inactive,
    /// Потолок подрезал выдержку.
    Applied,
}

/// Происхождение одного плана экспозиции.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExposureProvenance {
    pub source: DecisionSource,
    /// Что закреплено при делёже; `None` — делёжа нет (вендорский AE ставит компенсацию, а не значения).
    pub anchor: Option<DivisionAnchor>,
    /// Состояние гистерезиса; `None` — исполнитель его не ведёт.
    pub low_light: Option<LowLightMode>,
    /// Потолок выдержки при движении; `None` — потолок не рассматривался (фото, закреплённая величина, видео без потолка).
    pub motion_cap: Option<MotionCapOutcome>,
}

impl ExposureProvenance {
    /// Исполнитель ничего про происхождение не говорит.
    pub const UNATTRIBUTED: Self = Self {
        source: DecisionSource::Unattributed,
        anchor: None,
        low_light: None,
        motion_cap: None,
    };

    /// Обе величины вручную: делёж полностью закреплён человеком.
    pub const MANUAL_BOTH: Self = Self {
        source: DecisionSource::Manual,
        anchor: Some(DivisionAnchor::Both),
        low_light: None,
        motion_cap: None,
    };
}
