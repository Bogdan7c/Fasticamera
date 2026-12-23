//! Обмен «включено ли и что брать» между владельцем записи и потоком рендера.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::{ReferenceSelection, ReferenceSink};

/// Заявка на эталоны: что брать, сколько буферов выделить и куда отдавать.
#[derive(Clone)]
pub struct ReferenceRequest {
    pub selection: ReferenceSelection,
    /// Приёмные буферы: каждый размером с картинку цепочки, выделяются на первом шаге после открытия.
    pub buffers: NonZeroUsize,
    pub sink: Arc<dyn ReferenceSink>,
}

/// Ручка обмена, общая для приложения и потока рендера.
pub type SharedReferenceExchange = Arc<ReferenceExchange>;

/// Что уже известно о расписании открытой заявки. Живёт в обмене, а не в сессии рендера: сессия может
/// пересоздаться посреди сцены, и новая обязана продолжить сроки, а не молча ждать начала, которое уже прошло.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ScheduleMemory {
    /// Заявку ещё никто не подхватывал.
    #[default]
    Fresh,
    /// Подхватывали, а начало сцены названо не было.
    Adopted,
    /// Сроки считаются.
    Counting(SchedulePoint),
}

/// Где расписание по периоду остановилось.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SchedulePoint {
    pub(crate) scene_start_ns: i64,
    /// Ближайший неизрасходованный срок.
    pub(crate) next_due_ns: i64,
}

#[derive(Default)]
struct Opened {
    request: Option<ReferenceRequest>,
    memory: ScheduleMemory,
}

/// Открыта не более чем одна заявка. Поколение растёт на каждом открытии и закрытии: рендер замечает смену
/// одним атомарным чтением и замок берёт только тогда.
#[derive(Default)]
pub struct ReferenceExchange {
    generation: AtomicU64,
    opened: Mutex<Opened>,
}

impl ReferenceExchange {
    pub fn shared() -> SharedReferenceExchange {
        Arc::new(Self::default())
    }

    /// Открывает заявку (прежняя заменяется).
    pub fn open(&self, request: ReferenceRequest) {
        self.replace(Some(request));
    }

    /// Закрывает заявку: новых копий не будет. Копия, уже летящая на видеокарте, ещё может прийти приёмнику.
    pub fn close(&self) {
        self.replace(None);
    }

    /// Открытая сейчас заявка; `None` — эталоны не снимаются.
    pub fn current(&self) -> Option<ReferenceRequest> {
        self.opened().request.clone()
    }

    fn opened(&self) -> MutexGuard<'_, Opened> {
        // Под замком только присваивания: отравленный замок оставляет заявку целой.
        self.opened.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn replace(&self, request: Option<ReferenceRequest>) {
        let mut current = self.opened();
        *current = Opened {
            request,
            memory: ScheduleMemory::Fresh,
        };
        // Под замком: читатель, увидевший новое поколение, получит заявку именно этого поколения или новее.
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Заявка и память её расписания, если поколение изменилось с `seen`; `seen` обновляется.
    pub(crate) fn changed_since(&self, seen: &mut u64) -> Option<Option<(ReferenceRequest, ScheduleMemory)>> {
        if self.generation.load(Ordering::Acquire) == *seen {
            return None;
        }
        let mut current = self.opened();
        *seen = self.generation.load(Ordering::Acquire);
        let memory = current.memory;
        if current.request.is_some() && memory == ScheduleMemory::Fresh {
            current.memory = ScheduleMemory::Adopted;
        }
        Some(current.request.clone().map(|request| (request, memory)))
    }

    /// Запоминает, где остановилось расписание заявки поколения `seen`; у сменившейся заявки память своя.
    pub(crate) fn remember(&self, seen: u64, point: SchedulePoint) {
        let mut current = self.opened();
        if self.generation.load(Ordering::Acquire) == seen {
            current.memory = ScheduleMemory::Counting(point);
        }
    }
}

impl std::fmt::Debug for ReferenceExchange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReferenceExchange")
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}
