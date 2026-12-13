//! Факты белой для журнала «чёрного ящика» (слой `white`, flight-recorder 05): что применено к кадру, куда идёт
//! переход, какое указание действует. Перевод в запись `white_frame` — в `journal::exposure`; здесь только факты
//! владельца состояния, прочитанные ЛЕНИВО (внутри замыкания отдачи записи).
//!
//! # Инварианты
//! 1. Применённая белая в записи — то же значение, что ушло в параметры ISP этого кадра: цветность `applied_xy`
//!    передаёт вызывающий из `FramePlan::white`, а не пересчитывает здесь (E21: одно измерение — два потребителя).
//! 2. Журнал только наблюдает (E10): методы читают состояние и ничего не меняют.

use camera_contract::white::WhileAwaitingWhite;

use super::WhiteBalanceRunner;
use super::applied::WhitePoint;
use super::cold_start::ColdStartVerdict;
use crate::viewfinder::ColdStartState;
use camera_contract::white::WhiteSourceRequest;

/// Что холодный старт сделал с кадром, когда «открытие» вообще идёт.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColdStartNote {
    /// Кадр показан (открытие идёт или только что закрылось).
    Show,
    /// Кадр скрыт до ответа источника.
    Hide,
    /// Предел скрытых кадров исчерпан, кадр показан принудительно.
    ShowForced {
        /// Сколько кадров скрыто до принудительного показа.
        hidden: u32,
    },
}

impl ColdStartNote {
    /// Заметка о кадре; `None` — открытия нет (заявки на скрытие не было и не закрылась на этом кадре), писать нечего.
    pub(super) fn of_frame(
        before: ColdStartState,
        request: Option<WhiteSourceRequest>,
        verdict: ColdStartVerdict,
    ) -> Option<Self> {
        let opening_in_play = request.is_some_and(|request| request.while_awaiting == WhileAwaitingWhite::HideFrames)
            || matches!(before, ColdStartState::Pending { .. });
        match verdict {
            ColdStartVerdict::Hide => Some(Self::Hide),
            ColdStartVerdict::ShowForced { hidden } => Some(Self::ShowForced { hidden }),
            ColdStartVerdict::Show => opening_in_play.then_some(Self::Show),
        }
    }
}

/// Что белая решила на кадре обработки (после `plan_frame`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WhiteFrameFacts {
    /// Применённая точка (майред, Duv); `None` — указания ещё не было, применено запасное белое.
    pub applied: Option<WhitePoint>,
    /// Цель перехода; `None` — указания ещё нет.
    pub target: Option<WhitePoint>,
    /// Доля пройденного перехода; `None` — перехода нет.
    pub ramp_progress: Option<f32>,
    /// Поколение применённого указания владельца белого.
    pub directive_generation: Option<u64>,
    /// Номер заявки источнику, ожидающей ответа.
    pub request: Option<u64>,
    /// Холодный старт на этом кадре.
    pub cold_start: Option<ColdStartNote>,
}

impl WhiteBalanceRunner {
    /// Факты последнего `plan_frame` для журнала. Читает состояние, ничего не меняет.
    pub fn frame_facts(&self) -> WhiteFrameFacts {
        WhiteFrameFacts {
            applied: self.applied.applied_point(),
            target: self.applied.target_point(),
            ramp_progress: self.applied.ramp_progress(),
            directive_generation: self.applied_generation.map(|generation| generation.0),
            request: self.request().map(|request| request.id.0),
            cold_start: self.last_cold_start,
        }
    }
}
