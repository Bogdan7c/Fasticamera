//! Узкая доска «рендер → экран»: факты горизонта и поворот показа без копирования всего статуса рендера.
//!
//! # Зачем
//! Индикатор уровня и обратная проекция тапа в `VIDEO + Horizon` нуждаются только в двух вещах: фактах
//! стабилизатора о последнем кадре ([`VideoHorizonFacts`]) и повороте, который реально ушёл в компоновщик
//! ([`AppliedDisplayRoll`]). Раньше экран брал их из полного снимка `RenderStatus` (клон под замком) на КАЖДОМ кадре
//! UI, хотя факты меняются не на каждом. Доска отдаёт ровно эти два значения и номер публикации:
//! * писатель — поток рендера, он публикует вместе со статусом ([`HorizonFactsBoard::publish`]);
//! * читатель сверяет номер без замка ([`HorizonFactsBoard::read_if_newer`]) и берёт значение, только если оно
//!   сменилось.
//!
//! # Инварианты
//! * Значение и номер меняются вместе под одним замком: читатель никогда не видит новое значение со старым номером.
//! * Номер растёт ТОЛЬКО при смене значения: одинаковая публикация (кадры без новых фактов) читателя не будит.
//! * «Фактов нет» — полноценное значение (`None`): снятие пути, потеря сессии и отказ поворота публикуются так же,
//!   как факты, иначе доска зависла бы на последнем кадре ушедшего пути.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::video_horizon::{AppliedDisplayRoll, VideoHorizonFacts};
use super::video_path::VideoPathPhase;
use super::video_probe::VideoProbeSinkDiagnostics;

/// Факты горизонта одного кадра вместе с поворотом, с которым он показан.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonReport {
    /// Факты стабилизатора о последнем записанном кадре.
    pub horizon: VideoHorizonFacts,
    /// Поворот, который реально ушёл в компоновщик; `None` — показ без поворота (`Dual-Cam`, удержанный кадр, отказ).
    pub display_roll: Option<AppliedDisplayRoll>,
}

impl HorizonReport {
    /// Отчёт из диагностики видеопробы. `None` (фактов нет) — когда видоискателя нет, видеопуть снят
    /// ([`VideoPathPhase::Disarmed`]) или стабилизатор фактов не дал. Условие то же, что раньше проверял экран по
    /// полному статусу: смысл «есть ли что показывать» принадлежит владельцу фактов, а не читателю.
    pub fn from_probe(probe: Option<&VideoProbeSinkDiagnostics>) -> Option<Self> {
        let probe = probe?;
        if probe.phase == VideoPathPhase::Disarmed {
            return None;
        }
        Some(Self {
            horizon: probe.horizon?,
            display_roll: probe.display_roll,
        })
    }
}

/// Номер публикации доски. `Default` — «ничего не читано»: первое же чтение вернёт текущее значение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BoardSequence(u64);

/// Прочитанное значение доски и его номер.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HorizonBoardRead {
    /// Номер публикации, с которой читатель теперь синхронен.
    pub sequence: BoardSequence,
    /// Само значение; `None` — фактов нет.
    pub report: Option<HorizonReport>,
}

/// Общее состояние: номер читается без замка, значение — под ним.
#[derive(Debug, Default)]
struct Shared {
    sequence: AtomicU64,
    latest: Mutex<Option<HorizonReport>>,
}

/// Доска фактов горизонта. Клоны делят одно состояние (как остальные доски «рендер → приложение»).
#[derive(Debug, Clone, Default)]
pub struct HorizonFactsBoard {
    shared: Arc<Shared>,
}

impl HorizonFactsBoard {
    /// Пустая доска: фактов нет, номер нулевой.
    pub fn new() -> Self {
        Self::default()
    }

    /// Публикует значение (пишет поток рендера). Номер растёт только при отличии от текущего значения.
    pub fn publish(&self, report: Option<HorizonReport>) {
        let mut latest = self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if *latest == report {
            return;
        }
        *latest = report;
        // Номер увеличивается под замком значения: читатель, взявший замок, видит пару «значение + его номер».
        self.shared.sequence.fetch_add(1, Ordering::Release);
    }

    /// Текущий номер публикации (без замка).
    pub fn sequence(&self) -> BoardSequence {
        BoardSequence(self.shared.sequence.load(Ordering::Acquire))
    }

    /// Значение, если оно новее `seen`; `None` — с прошлого чтения ничего не менялось (замок не берётся).
    pub fn read_if_newer(&self, seen: BoardSequence) -> Option<HorizonBoardRead> {
        if self.sequence() == seen {
            return None;
        }
        let latest = self.shared.latest.lock().unwrap_or_else(PoisonError::into_inner);
        // Номер перечитывается под замком: он соответствует значению, которое мы держим.
        Some(HorizonBoardRead {
            sequence: self.sequence(),
            report: *latest,
        })
    }
}

#[cfg(test)]
#[path = "horizon_board_tests.rs"]
mod tests;
