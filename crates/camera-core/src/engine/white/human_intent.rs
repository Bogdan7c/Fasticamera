//! Намерение белого человека для журнала («чёрный ящик», sim-05, E136): что человек сделал с белым и действует сейчас.
//!
//! Журнал повторяет входы человека в начале каждого файла (чтобы читатель файла не искал их в прошлых файлах). У
//! белого действующее значение — не вход: его двигают источник и слежение (решения нынешних алгоритмов). Входом
//! остаётся то, что человек сказал: «руками вот так», «взять у источника», «следить за источником», «пауза слежения».
//! Здесь это выбирается из состояния владельца в минимальный набор; сборку записей делает журнал, а владельцу про
//! журнал знать не нужно.

use camera_contract::control::WhiteBalanceSetting;
use camera_contract::white::{WhiteOrigin, WhiteSourceId};

use super::WhiteEngine;
use crate::white::{WhiteFollowPause, WhiteFollowState};

/// Что человек сказал про удерживаемую белую.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::engine) enum HeldWhiteIntent {
    /// Белую никто не называл: действует запасной свет из конфига.
    Unnamed,
    /// Человек задал белую рукой (кнопка света, шкала) или вернул её из памяти: значение — его слово.
    SetByHand(WhiteBalanceSetting),
    /// Человек взял белую у источника. Значение — ответ источника на тот момент (измерение, а не слово человека):
    /// журнал повторяет его как состояние (`white_held`), а не как просьбу «взять сейчас» (`white_take`): порт переиграл
    /// бы просьбу на другом кадре и взял бы другое белое.
    TakenFrom {
        source: WhiteSourceId,
        /// Значение, которое движок держит сейчас.
        setting: WhiteBalanceSetting,
    },
}

/// Слежение за источником, включённое человеком.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine) struct FollowIntent {
    pub(in crate::engine) source: WhiteSourceId,
    /// Пауза слежения, которую поставил экран (раздел калибровки открыт).
    pub(in crate::engine) pause: WhiteFollowPause,
}

/// Намерение белого человека целиком: что с удерживаемой белой и следит ли он за источником.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(in crate::engine) struct WhiteHumanIntent {
    pub(in crate::engine) held: HeldWhiteIntent,
    pub(in crate::engine) follow: Option<FollowIntent>,
}

impl WhiteEngine {
    /// Действующее намерение белого человека. Только читает: белую, заявки и память не трогает (E10).
    pub(in crate::engine) fn human_intent(&self) -> WhiteHumanIntent {
        let held = self.owner.held();
        let held_intent = match held.origin {
            WhiteOrigin::Manual => HeldWhiteIntent::SetByHand(held.setting),
            WhiteOrigin::Source(source) => HeldWhiteIntent::TakenFrom {
                source,
                setting: held.setting,
            },
            WhiteOrigin::Fallback => HeldWhiteIntent::Unnamed,
        };
        // Пауза показывается раньше блокировки AE/AF (`WhiteFollowStatus::state`), блокировка — не слово человека
        // о белой, а замок снаружи: для намерения слежение просто включено.
        let follow = match self.owner.follow_status().state {
            WhiteFollowState::Off => None,
            WhiteFollowState::Following { source } | WhiteFollowState::HeldByLock { source } => Some(FollowIntent {
                source,
                pause: WhiteFollowPause::Running,
            }),
            WhiteFollowState::Paused { source } => Some(FollowIntent {
                source,
                pause: WhiteFollowPause::Paused,
            }),
        };
        WhiteHumanIntent {
            held: held_intent,
            follow,
        }
    }
}
