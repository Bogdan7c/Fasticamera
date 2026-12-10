//! Индикатор уровня в режиме «VIDEO + стабилизация Horizon»: факты от стабилизатора и ДЕБАУНС состояния.
//!
//! # Что показывает линия
//! В Horizon превью — «окно в мир»: стабилизированный кадр файла контр-вращается так, что горизонт стоит на месте
//! на экране телефона. Индикатор показывает не «куда наклонён телефон» (как гравитационный уровень в PHOTO), а
//! КАДР ФАЙЛА: насколько ровно в нём стоит горизонт.
//!
//! # Соглашения о знаках (единые для пакета G3)
//! * Углы — в радианах, положительный — ПО ЧАСОВОЙ для зрителя (экран: x вправо, y вниз).
//! * [`VideoHorizonFacts::counter_rotation_rad`] — на сколько превью повернуло кадр файла по часовой.
//!   Рамка файла на экране повёрнута на этот же угол, поэтому линия «ровно по файлу» на экране тоже повёрнута
//!   на него.
//! * [`VideoHorizonFacts::file_tilt_rad`] `ψ > 0` — кадр выглядит снятым камерой, завалённой ПО ЧАСОВОЙ, то есть
//!   горизонт В КАДРЕ ФАЙЛА наклонён ПРОТИВ часовой на `ψ`. Относительно рамки файла линия горизонта поворачивается
//!   на `−ψ`, значит итоговый экранный угол линии (по часовой) = `counter_rotation_rad − ψ`
//!   ([`HorizonLevelReading::line_angle_clockwise_rad`]).
//!
//! # Дебаунс
//! `leveling()` стабилизатора покадровое и без гистерезиса, поэтому на пороге оно дребезжит. Индикатор
//! держит СВОЁ состояние ([`HorizonLevelTracker`]): вход в «упёрлись в предел» — остаток не меньше
//! `enter_at_limit_deg` непрерывно `enter_hold_ms`; выход — остаток меньше `exit_at_limit_deg` непрерывно
//! `exit_hold_ms`. Между порогами — гистерезис: состояние не меняется, а начатый отсчёт сбрасывается.
//! Время берётся из действий экрана (`at`), часов тут нет.
//!
//! «Нет опоры» ([`HorizonReferenceState::Missing`], горизонт запрошен, а вертикали нет) — НЕ шум измерения, а
//! состояние запроса, поэтому переключается сразу в обе стороны, без удержания. Выйдя из него, индикатор начинает
//! с «ровно» и дальше работает по обычному дебаунсу.

use serde::{Deserialize, Serialize};
use shell_contract::clock::MonotonicNanos;
use thiserror::Error;

use crate::display_roll::DisplayRoll;
use crate::mode_behaviour::ShutterRole;
use crate::state::ScreenState;
use crate::time::{deadline_after, has_reached};

/// Покадровая оценка стабилизатора: дотянулся ли он до горизонта (порог 0,5° у стабилизатора, без гистерезиса).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HorizonLeveling {
    /// Горизонт выровнен в пределах запаса.
    Level,
    /// Запас кропа исчерпан (например, ±30° `4K Leveling`): остаётся неустранённый крен.
    AtLimit {
        /// Остаточный крен, радианы (знак как у `file_tilt_rad`; для дебаунса берётся модуль).
        residual_roll_rad: f32,
    },
}

/// Есть ли у стабилизатора опора для горизонта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizonReferenceState {
    /// Вертикаль известна, горизонт считается.
    Available,
    /// Горизонт запрошен, а вертикали нет (нет гравитации/ориентации): честно «опоры нет», а не «ровно».
    Missing,
}

/// Факты стабилизатора об одном кадре для индикатора уровня. Заполняет приложение (из рендера), экран о рендере
/// ничего не знает. Можно слать каждый кадр или только при изменении: экран сам досчитывает удержание по времени.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VideoHorizonFacts {
    /// На сколько превью повернуло кадр файла ПО ЧАСОВОЙ («окно в мир»), радианы.
    pub counter_rotation_rad: f32,
    /// Вписывающее увеличение показа (`>= 1`), с которым превью заполняет рамку повёрнутым кадром; `1.0` — без
    /// увеличения (поворота нет). Вместе с `counter_rotation_rad` это то, что РЕАЛЬНО ушло в компоновщик: по ним тап
    /// и квадрат фокуса переводятся между экраном и кадром ([`crate::display_roll::DisplayRoll`]).
    pub display_zoom: f32,
    /// Остаточный завал горизонта в КАДРЕ ФАЙЛА, радианы: `> 0` — кадр выглядит снятым камерой, завалённой по
    /// часовой (горизонт в кадре наклонён против часовой). `None` — опоры нет.
    pub file_tilt_rad: Option<f32>,
    /// Покадровая оценка «выровнено / упёрлись в предел».
    pub leveling: HorizonLeveling,
    /// Есть ли опора для горизонта.
    pub reference: HorizonReferenceState,
}

/// Подтверждённое (после дебаунса) состояние индикатора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizonLevelStatus {
    /// Горизонт в файле ровный: линия «ровно».
    Level,
    /// Стабилизатор упёрся в предел: линия показывает остаток другим цветом.
    AtLimit,
    /// Опоры нет: отдельный вид (линия разорвана, метка), не «горизонт включён».
    NoReference,
}

/// Что рисует виджет: подтверждённое состояние плюс углы последних фактов.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonLevelReading {
    /// Подтверждённое состояние (с дебаунсом).
    pub status: HorizonLevelStatus,
    /// Поворот кадра файла на экране по часовой, радианы.
    pub counter_rotation_rad: f32,
    /// Остаточный завал в кадре файла, радианы; `None` — не показывается (нет опоры).
    pub file_tilt_rad: Option<f32>,
}

impl HorizonLevelReading {
    /// Угол линии на экране ПО ЧАСОВОЙ: `counter_rotation − ψ` (вывод знаков — в доке модуля). Без опоры
    /// линия не говорит о завале и стоит по рамке файла (`ψ = 0`).
    pub fn line_angle_clockwise_rad(&self) -> f32 {
        self.counter_rotation_rad - self.file_tilt_rad.unwrap_or(0.0)
    }
}

/// Пороги и удержания дебаунса. `[estimate]` — подгонка под 60 кадров/с и ручную съёмку, не Apple.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HorizonLevelConfig {
    /// Остаток, с которого начинается отсчёт входа в «предел», градусы (включительно). `[estimate]` 1,0.
    pub enter_at_limit_deg: f32,
    /// Остаток, ниже которого начинается отсчёт выхода из «предела», градусы (строго меньше). `[estimate]` 0,5 —
    /// порог `leveling()` у стабилизатора; между 0,5 и 1,0 — гистерезис.
    pub exit_at_limit_deg: f32,
    /// Сколько непрерывно держится остаток `>= enter`, чтобы войти в «предел», мс. `[estimate]` 300.
    pub enter_hold_ms: u32,
    /// Сколько непрерывно держится остаток `< exit`, чтобы выйти из «предела», мс. `[estimate]` 500.
    pub exit_hold_ms: u32,
}

impl Default for HorizonLevelConfig {
    fn default() -> Self {
        Self {
            enter_at_limit_deg: 1.0,
            exit_at_limit_deg: 0.5,
            enter_hold_ms: 300,
            exit_hold_ms: 500,
        }
    }
}

/// Верхняя граница удержания: дольше десяти секунд индикатор выглядел бы зависшим.
const MAX_HOLD_MS: u32 = 10_000;

/// Ошибка конфига дебаунса индикатора горизонта.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum HorizonLevelConfigError {
    /// Пороги должны быть конечными, `0 < exit <= enter`.
    #[error("пороги предела: нужно 0 < выход ({exit_deg}) <= вход ({enter_deg}) градусов")]
    Thresholds { enter_deg: f32, exit_deg: f32 },
    /// Удержание должно быть в пределах `0..=10000` мс.
    #[error("удержание {hold_ms} мс вне 0..=10000")]
    HoldTooLong { hold_ms: u32 },
}

impl HorizonLevelConfig {
    /// Проверка: пороги конечны и образуют гистерезис (`0 < exit <= enter`), удержания ограничены.
    pub fn validate(&self) -> Result<(), HorizonLevelConfigError> {
        let thresholds_ok = self.enter_at_limit_deg.is_finite()
            && self.exit_at_limit_deg.is_finite()
            && self.exit_at_limit_deg > 0.0
            && self.exit_at_limit_deg <= self.enter_at_limit_deg;
        if !thresholds_ok {
            return Err(HorizonLevelConfigError::Thresholds {
                enter_deg: self.enter_at_limit_deg,
                exit_deg: self.exit_at_limit_deg,
            });
        }
        for hold_ms in [self.enter_hold_ms, self.exit_hold_ms] {
            if hold_ms > MAX_HOLD_MS {
                return Err(HorizonLevelConfigError::HoldTooLong { hold_ms });
            }
        }
        Ok(())
    }
}

/// Куда тянет последний кадр (до удержания).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pull {
    /// Остаток требует «предела».
    TowardAtLimit,
    /// Остаток требует «ровно».
    TowardLevel,
    /// Остаток между порогами (или совпадает с текущим состоянием): оставаться как есть.
    Stay,
}

/// Начатый отсчёт удержания: к какому состоянию и с какого момента кадры непрерывно тянут.
#[derive(Debug, Clone, Copy, PartialEq)]
struct PendingSwitch {
    target: HorizonLevelStatus,
    since: MonotonicNanos,
}

/// Дебаунс индикатора: владеет подтверждённым состоянием, отсчётом удержания и последними фактами.
///
/// Все решения — в интент-методах: [`Self::observe`] (пришли факты), [`Self::advance`] (время идёт, фактов нет),
/// [`Self::reset`] (режим сменился или факты потеряны), [`Self::reading`] (что рисовать).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonLevelTracker {
    /// Подтверждённое состояние; осмысленно, пока есть `latest`.
    status: HorizonLevelStatus,
    /// Последние факты (нужны, чтобы рисовать углы и досчитывать удержание по времени). `None` — фактов нет.
    latest: Option<VideoHorizonFacts>,
    /// Идущий отсчёт смены состояния.
    pending: Option<PendingSwitch>,
}

impl Default for HorizonLevelTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl HorizonLevelTracker {
    /// Свежий дебаунс: фактов нет, рисовать нечего.
    pub const fn new() -> Self {
        Self {
            status: HorizonLevelStatus::Level,
            latest: None,
            pending: None,
        }
    }

    /// Забыть всё: режим сменился, выход из VIDEO или факты потеряны. Следующие факты начнут с «ровно».
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Есть ли что рисовать (факты получены и не сброшены).
    pub const fn has_facts(&self) -> bool {
        self.latest.is_some()
    }

    /// Пришли факты кадра в момент `at`: обновляет дебаунс и возвращает подтверждённое состояние.
    pub fn observe(
        &mut self,
        facts: &VideoHorizonFacts,
        at: MonotonicNanos,
        config: &HorizonLevelConfig,
    ) -> HorizonLevelStatus {
        self.latest = Some(*facts);
        if !is_usable(facts) {
            // Нет опоры (или негодные числа): сразу и без удержания, отсчёт сброшен.
            self.status = HorizonLevelStatus::NoReference;
            self.pending = None;
            return self.status;
        }
        if self.status == HorizonLevelStatus::NoReference {
            // Опора вернулась: начинаем с «ровно» и дальше по обычному дебаунсу.
            self.status = HorizonLevelStatus::Level;
            self.pending = None;
        }
        match self.pull_of(facts, config) {
            Pull::Stay => self.pending = None,
            Pull::TowardAtLimit => self.hold_toward(HorizonLevelStatus::AtLimit, at, config.enter_hold_ms),
            Pull::TowardLevel => self.hold_toward(HorizonLevelStatus::Level, at, config.exit_hold_ms),
        }
        self.status
    }

    /// Время дошло до `at`, новых фактов нет: досчитывает удержание по последним фактам (если фактов нет — ничего).
    pub fn advance(&mut self, at: MonotonicNanos, config: &HorizonLevelConfig) -> HorizonLevelStatus {
        match self.latest {
            Some(facts) => self.observe(&facts, at, config),
            None => self.status,
        }
    }

    /// Поворот показа по последним фактам; [`DisplayRoll::NONE`], пока фактов нет (вне `VIDEO + Horizon` они сброшены).
    pub fn display_roll(&self) -> DisplayRoll {
        self.latest.map_or(DisplayRoll::NONE, |facts| {
            DisplayRoll::from_applied(facts.counter_rotation_rad, facts.display_zoom)
        })
    }

    /// Что рисовать; `None`, пока фактов нет.
    pub fn reading(&self) -> Option<HorizonLevelReading> {
        let facts = self.latest?;
        Some(HorizonLevelReading {
            status: self.status,
            counter_rotation_rad: facts.counter_rotation_rad,
            file_tilt_rad: facts.file_tilt_rad,
        })
    }

    /// Куда тянет кадр относительно ТЕКУЩЕГО подтверждённого состояния (гистерезис: пороги разные).
    fn pull_of(&self, facts: &VideoHorizonFacts, config: &HorizonLevelConfig) -> Pull {
        let residual_deg = match facts.leveling {
            HorizonLeveling::Level => 0.0,
            HorizonLeveling::AtLimit { residual_roll_rad } => residual_roll_rad.abs().to_degrees(),
        };
        match self.status {
            HorizonLevelStatus::Level if residual_deg >= config.enter_at_limit_deg => Pull::TowardAtLimit,
            HorizonLevelStatus::AtLimit if residual_deg < config.exit_at_limit_deg => Pull::TowardLevel,
            // `NoReference` сюда не попадает (выше он заменён на `Level`); остальное — гистерезис или то же состояние.
            _ => Pull::Stay,
        }
    }

    /// Кадры тянут к `target`: запускает отсчёт (если он идёт к другой цели — заново) и переключает по истечении.
    fn hold_toward(&mut self, target: HorizonLevelStatus, at: MonotonicNanos, hold_ms: u32) {
        let since = match self.pending {
            Some(pending) if pending.target == target => pending.since,
            _ => at,
        };
        if has_reached(at, deadline_after(since, hold_ms)) {
            self.status = target;
            self.pending = None;
        } else {
            self.pending = Some(PendingSwitch { target, since });
        }
    }
}

/// Годятся ли факты для рисования линии: опора есть, `file_tilt` задан, все числа конечны.
fn is_usable(facts: &VideoHorizonFacts) -> bool {
    let residual_ok = match facts.leveling {
        HorizonLeveling::Level => true,
        HorizonLeveling::AtLimit { residual_roll_rad } => residual_roll_rad.is_finite(),
    };
    facts.reference == HorizonReferenceState::Available
        && facts.counter_rotation_rad.is_finite()
        && facts.file_tilt_rad.is_some_and(f32::is_finite)
        && residual_ok
}

impl ScreenState {
    /// Работает ли сейчас индикатор уровня «VIDEO + стабилизация Horizon» (а не гравитационный уровень PHOTO).
    ///
    /// Единственное место решения: режим съёмки — видео (по данным реестра режимов, не по имени) И в действующих
    /// настройках стабилизация `Horizon`. От него зависят и сброс дебаунса в редьюсере, и вид линии в виджете.
    pub fn is_horizon_level_mode(&self) -> bool {
        self.mode_behaviour().shutter_role == ShutterRole::Video
            && self.settings_view().video_stabilization_mode() == video_contract::StabilizationMode::Horizon
    }
}
