//! Факты горизонта для экрана (G3-D, D3): дорога «рендер → экран» для индикатора уровня и обратной проекции тапа в
//! `VIDEO + Horizon`.
//!
//! Рендер публикует на узкую доску ([`render_loop::viewfinder::HorizonFactsBoard`]) факты о горизонте последнего
//! записанного кадра и поворот с увеличением, которые реально ушли в компоновщик показа. Экран о рендере ничего не
//! знает, ему нужны собственные типы ([`camera_screen::VideoHorizonFacts`]). Здесь два узла:
//! * [`screen_horizon_facts`] — чистый маппер типов (углы `f64 -> f32`, знаки, «нет опоры»), без обращений к рендеру;
//! * [`HorizonFactsWatcher`] — сверяет номер публикации доски на каждом кадре UI (без замка и без копирования статуса
//!   рендера), перечитывает и переводит факты ТОЛЬКО при смене номера и отдаёт экрану лишь изменения
//!   ([`ScreenAction::VideoHorizonFactsChanged`](camera_screen::ScreenAction::VideoHorizonFactsChanged)).
//!
//! # Соглашения о знаках
//! Углы рендера — в осях сырого буфера камеры (положительный — по часовой для зрителя БУФЕРА). Углы экрана — для
//! зрителя ЭКРАНА. Показ с зеркалом меняет направление «по часовой», поэтому в маппере знак меняется ровно один раз и
//! только у зеркального показа ([`DisplayMirror`]). Поворот кадра файла на экране ([`camera_screen::VideoHorizonFacts::counter_rotation_rad`])
//! берётся из того, что рендер РЕАЛЬНО отдал компоновщику ([`AppliedDisplayRoll::screen_clockwise_rad`], он уже учитывает
//! зеркало): `Dual-Cam`, удержанный кадр и отказавший угол показываются без поворота, и индикатор не должен врать о
//! повороте, которого на экране нет.
//!
//! # Когда факты идут
//! Только пока индикатор нужен экрану ([`HorizonIndicator::Wanted`]: режим `VIDEO` и стабилизация `Horizon`) И видеопуть
//! взведён. Иначе экрану сообщается «фактов нет» (`None`), и он сбрасывает дебаунс. Дебаунс по времени экран ведёт сам
//! (его `Tick` на каждом кадре), поэтому повторять одно и то же значение каждый кадр не нужно.

use camera_screen::{HorizonLeveling, HorizonReferenceState, VideoHorizonFacts as ScreenHorizonFacts};
use render_loop::viewfinder::{
    AppliedDisplayRoll, BoardSequence, HorizonFactsBoard, HorizonLeveling as RenderLeveling,
    VideoHorizonFacts as RenderHorizonFacts,
};

/// Меньше этого угла (радианы) знак показа не определяется: поворот практически нулевой, зеркало неразличимо.
const MIRROR_DETECTION_MIN_ANGLE_RAD: f64 = 1.0e-4;

/// Показан ли кадр цепочки зеркально (знак «по часовой» для зрителя экрана противоположен знаку для зрителя буфера).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayMirror {
    /// Показ без зеркала: углы буфера и экрана совпадают по знаку.
    Straight,
    /// Зеркальный показ (фронтальная камера «как в превью»): знаки противоположны.
    Mirrored,
}

impl DisplayMirror {
    /// Зеркало по паре «что просил стабилизатор / что реально отдано компоновщику». Отдельного поля зеркала в статусе
    /// рендера нет, а угол поворота показа его уже содержит: противоположные знаки при заметном угле — зеркало. Без
    /// поворота показа (или при почти нулевом угле) знаки неразличимы и сравнивать нечего: `Straight`.
    pub fn of(counter_rotation_rad: f64, applied_roll: Option<&AppliedDisplayRoll>) -> Self {
        let Some(applied) = applied_roll else {
            return Self::Straight;
        };
        let screen_rad = f64::from(applied.screen_clockwise_rad);
        let signs_differ = counter_rotation_rad * screen_rad < 0.0;
        let angle_is_noticeable = counter_rotation_rad.abs() > MIRROR_DETECTION_MIN_ANGLE_RAD
            && screen_rad.abs() > MIRROR_DETECTION_MIN_ANGLE_RAD;
        if signs_differ && angle_is_noticeable {
            Self::Mirrored
        } else {
            Self::Straight
        }
    }

    /// Угол буфера, пересчитанный в угол для зрителя экрана.
    fn to_screen_angle(self, buffer_angle_rad: f64) -> f64 {
        match self {
            Self::Straight => buffer_angle_rad,
            Self::Mirrored => -buffer_angle_rad,
        }
    }
}

/// Факты рендера о горизонте в факты экрана. `None` — в фактах нет конечного числа там, где оно обязательно
/// (экран такие факты всё равно отверг бы как непригодные): вызывающий считает это потерей фактов.
pub fn screen_horizon_facts(
    render: &RenderHorizonFacts,
    applied_roll: Option<&AppliedDisplayRoll>,
) -> Option<ScreenHorizonFacts> {
    let mirror = DisplayMirror::of(render.counter_rotation_rad, applied_roll);
    // Что показано на самом деле: нет поворота показа (Dual-Cam, удержанный кадр) — кадр файла на экране не повёрнут.
    let counter_rotation_rad = applied_roll.map_or(0.0, |applied| applied.screen_clockwise_rad);
    // Увеличение показа едет вместе с углом: тап и квадрат фокуса учитывают его так же, как компоновщик. Без поворота
    // на экране увеличения нет.
    let display_zoom = applied_roll.map_or(1.0, |applied| applied.zoom);
    let file_tilt_rad = render.file_tilt_rad.map(|tilt| mirror.to_screen_angle(tilt) as f32);
    let leveling = match render.leveling {
        RenderLeveling::Level => HorizonLeveling::Level,
        RenderLeveling::AtLimit { residual_roll_rad } => HorizonLeveling::AtLimit {
            residual_roll_rad: mirror.to_screen_angle(residual_roll_rad) as f32,
        },
    };
    let reference = if render.missing_reference {
        HorizonReferenceState::Missing
    } else {
        HorizonReferenceState::Available
    };
    let facts = ScreenHorizonFacts {
        counter_rotation_rad,
        display_zoom,
        file_tilt_rad,
        leveling,
        reference,
    };
    all_angles_finite(&facts).then_some(facts)
}

/// Все углы фактов — конечные числа.
fn all_angles_finite(facts: &ScreenHorizonFacts) -> bool {
    let leveling_ok = match facts.leveling {
        HorizonLeveling::Level => true,
        HorizonLeveling::AtLimit { residual_roll_rad } => residual_roll_rad.is_finite(),
    };
    leveling_ok
        && facts.counter_rotation_rad.is_finite()
        && facts.display_zoom.is_finite()
        && facts.file_tilt_rad.is_none_or(f32::is_finite)
}

/// Нужен ли экрану индикатор уровня прямо сейчас (решает экран: `ScreenState::is_horizon_level_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HorizonIndicator {
    /// Режим `VIDEO` со стабилизацией `Horizon`: факты нужны.
    Wanted,
    /// Другой режим или другая стабилизация: фактов не нужно, экран их игнорирует.
    NotWanted,
}

/// Что наблюдатель советует отправить экрану.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HorizonFactsUpdate {
    /// Экран уже знает текущее значение: ничего не отправлять.
    Unchanged,
    /// Новые факты (отличаются от последних отправленных).
    Facts(ScreenHorizonFacts),
    /// Фактов больше нет (путь снят, рендер потерян, режим сменился): экран сбросит дебаунс.
    Lost,
}

/// Счётчики наблюдателя (диагностика и тесты).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HorizonFactsCounters {
    /// Отправлено экрану обновлений с фактами.
    pub facts_sent: u64,
    /// Отправлено экрану сообщений «фактов нет».
    pub lost_sent: u64,
    /// Кадры рендера с нечисловым углом: факты считаются потерянными, а не пропускаются молча.
    pub non_finite_dropped: u64,
}

/// Наблюдатель за фактами горизонта: помнит последнее ОТПРАВЛЕННОЕ экрану и отдаёт только изменения.
pub struct HorizonFactsWatcher {
    /// Доска рендера; `None` — источника нет (сборки без рендера, тесты).
    board: Option<HorizonFactsBoard>,
    /// Номер публикации доски, с которой факты ниже синхронны.
    seen: BoardSequence,
    /// Последние факты доски в типах экрана; `None` — фактов нет (или они непригодны, см. счётчик).
    latest: Option<ScreenHorizonFacts>,
    /// Что экран уже знает; `None` — «фактов нет» (так экран выглядит до первого сообщения).
    last_sent: Option<ScreenHorizonFacts>,
    counters: HorizonFactsCounters,
}

impl HorizonFactsWatcher {
    /// Наблюдатель за доской фактов рендера.
    pub fn new(board: HorizonFactsBoard) -> Self {
        Self {
            board: Some(board),
            seen: BoardSequence::default(),
            latest: None,
            last_sent: None,
            counters: HorizonFactsCounters::default(),
        }
    }

    /// Наблюдатель без источника: фактов не будет никогда (сборки без рендера, тесты).
    pub fn silent() -> Self {
        Self {
            board: None,
            seen: BoardSequence::default(),
            latest: None,
            last_sent: None,
            counters: HorizonFactsCounters::default(),
        }
    }

    /// Счётчики наблюдателя.
    pub fn counters(&self) -> HorizonFactsCounters {
        self.counters
    }

    /// Что отправить экрану на этом кадре.
    pub fn poll(&mut self, indicator: HorizonIndicator) -> HorizonFactsUpdate {
        let desired = match indicator {
            HorizonIndicator::Wanted => self.current_facts(),
            HorizonIndicator::NotWanted => None,
        };
        if desired == self.last_sent {
            return HorizonFactsUpdate::Unchanged;
        }
        self.last_sent = desired;
        match desired {
            Some(facts) => {
                self.counters.facts_sent += 1;
                HorizonFactsUpdate::Facts(facts)
            }
            None => {
                self.counters.lost_sent += 1;
                HorizonFactsUpdate::Lost
            }
        }
    }

    /// Факты последнего кадра: доска перечитывается и переводится только при смене её номера (между публикациями
    /// кадр UI берёт готовое значение, не трогая ни замок доски, ни статус рендера).
    fn current_facts(&mut self) -> Option<ScreenHorizonFacts> {
        let board = self.board.as_ref()?;
        if let Some(read) = board.read_if_newer(self.seen) {
            self.seen = read.sequence;
            self.latest = read.report.and_then(|report| {
                let mapped = screen_horizon_facts(&report.horizon, report.display_roll.as_ref());
                if mapped.is_none() {
                    self.counters.non_finite_dropped += 1;
                }
                mapped
            });
        }
        self.latest
    }
}

#[cfg(test)]
#[path = "horizon_facts_tests.rs"]
mod tests;
