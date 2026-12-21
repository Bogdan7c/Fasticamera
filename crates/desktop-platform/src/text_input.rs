//! Клавиатура ПК вместо системной (FR116): имя пресета и числа вводятся в маленьком окне инструмента
//! (Enter — готово, Esc — отмена).
//!
//! Путь запроса: приложение зовёт [`DesktopTextInput`] (`TextInputService::request_text`) → запрос
//! пишется в журнал и уходит инструменту как [`TextPrompt`] по каналу `std::sync::mpsc`. Инструмент
//! показывает окно и отвечает через [`TextAnswerHandle::answer`] → ответ становится событием
//! `ShellEvent::TextInput` в очереди оболочки.
//!
//! Почему `mpsc`, а не общий слот: у запросов есть порядок, а главное — если инструмент не слушает
//! (получатель закрыт), отправка сразу даёт ошибку и сервис честно отвечает `NotAttached`, а не
//! оставляет запрос висеть без ответа.
//!
//! Инварианты:
//! * на запрос приходит РОВНО один ответ: второй ответ на тот же номер — ошибка `NoOpenRequest`;
//! * новый запрос вытесняет открытый без события (событие `Superseded` шлёт брокер приложения);
//!   запоздавший ответ на вытесненный номер — ошибка `StaleRequest`, а не молчаливый вброс;
//! * текст в ответе передаётся как есть: очистку (`TextRequest::normalize_entry`) делает приёмник.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use shell_contract::commands::CommandOutcome;
use shell_contract::event::ShellEvent;
use shell_contract::event_queue::SendOutcome;
use shell_contract::text_input::{
    TextInputOutcome, TextInputResult, TextInputService, TextPurpose, TextRequest, TextRequestId,
};

use crate::event_link::EventLink;
use crate::run_journal::{RunJournal, StubOutcome, StubService};

/// Что показать в окне ввода инструмента.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextPrompt {
    /// Номер запроса: ответ должен вернуться с ним.
    pub id: TextRequestId,
    /// Для чего текст (заголовок окна).
    pub purpose: TextPurpose,
    /// Что подставить в поле при показе.
    pub initial_text: String,
    /// Предел длины в символах.
    pub max_chars: u32,
}

impl From<&TextRequest> for TextPrompt {
    fn from(request: &TextRequest) -> Self {
        Self {
            id: request.id,
            purpose: request.purpose,
            initial_text: request.initial_text.clone(),
            max_chars: request.max_chars,
        }
    }
}

/// Ответ владельца в окне ввода.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextAnswer {
    /// Enter: введённый текст.
    Entered(String),
    /// Esc (или окно закрыто).
    Cancelled,
}

/// Почему ответ инструмента не принят.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TextAnswerError {
    #[error("ответ на запрос {answered:?}, но открытого запроса нет (ответ уже был или запроса не было)")]
    NoOpenRequest { answered: TextRequestId },
    #[error("устаревший ответ на запрос {answered:?}: открыт запрос {open:?}")]
    StaleRequest {
        answered: TextRequestId,
        open: TextRequestId,
    },
    #[error("ответ на запрос {id:?} не доставлен в очередь событий: {delivery:?}")]
    NotDelivered { id: TextRequestId, delivery: SendOutcome },
}

/// Номер открытого запроса; общий для сервиса приложения и хэндла инструмента.
type OpenRequest = Arc<Mutex<Option<TextRequestId>>>;

fn lock_open(open: &OpenRequest) -> MutexGuard<'_, Option<TextRequestId>> {
    open.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Сторона приложения: реализует `TextInputService`.
pub struct DesktopTextInput {
    open: OpenRequest,
    prompts: Sender<TextPrompt>,
    journal: RunJournal,
}

/// Сторона инструмента: окно ввода читает запросы и отвечает.
pub struct TextInputTool {
    /// Запросы приложения, по одному на каждое окно ввода. Инструмент читает их неблокирующе (`try_recv`).
    pub prompts: Receiver<TextPrompt>,
    /// Хэндл ответов (клонируется, если окно живёт в другом потоке).
    pub answers: TextAnswerHandle,
}

/// Хэндл ответов инструмента.
#[derive(Clone)]
pub struct TextAnswerHandle {
    open: OpenRequest,
    events: EventLink,
    journal: RunJournal,
}

/// Создаёт обе стороны ввода текста.
pub fn text_input_channel(journal: RunJournal, events: EventLink) -> (DesktopTextInput, TextInputTool) {
    let (prompt_sender, prompt_receiver) = channel();
    let open: OpenRequest = Arc::new(Mutex::new(None));
    let service = DesktopTextInput {
        open: Arc::clone(&open),
        prompts: prompt_sender,
        journal: journal.clone(),
    };
    let tool = TextInputTool {
        prompts: prompt_receiver,
        answers: TextAnswerHandle { open, events, journal },
    };
    (service, tool)
}

impl TextInputService for DesktopTextInput {
    fn request_text(&self, request: &TextRequest) -> CommandOutcome {
        let detail = format!("id={} назначение={}", request.id.0, request.purpose.name());
        // Замок держим на время отправки: запрос и «открытый номер» меняются вместе.
        let mut open = lock_open(&self.open);
        if self.prompts.send(TextPrompt::from(request)).is_err() {
            // Инструмент не слушает: ответа не будет, поэтому и открытого запроса не заводим.
            self.journal
                .record(StubService::TextInput, "request_text", &detail, StubOutcome::Failed);
            return CommandOutcome::NotAttached;
        }
        *open = Some(request.id);
        self.journal
            .record(StubService::TextInput, "request_text", &detail, StubOutcome::Accepted);
        CommandOutcome::Queued
    }
}

impl TextAnswerHandle {
    /// Отвечает на запрос `id`; ответ становится событием `ShellEvent::TextInput`.
    pub fn answer(&self, id: TextRequestId, answer: TextAnswer) -> Result<(), TextAnswerError> {
        let mut open = lock_open(&self.open);
        let result = match *open {
            None => Err(TextAnswerError::NoOpenRequest { answered: id }),
            Some(open_id) if open_id != id => Err(TextAnswerError::StaleRequest {
                answered: id,
                open: open_id,
            }),
            Some(_) => self.deliver(id, answer, &mut open),
        };
        let (detail, outcome) = match &result {
            Ok(()) => (format!("id={}", id.0), StubOutcome::Done),
            Err(error) => (format!("id={}: {error}", id.0), StubOutcome::Failed),
        };
        self.journal.record(StubService::TextInput, "answer", &detail, outcome);
        result
    }

    /// Шлёт событие; при неудаче запрос остаётся открытым, чтобы инструмент мог повторить ответ.
    fn deliver(
        &self,
        id: TextRequestId,
        answer: TextAnswer,
        open: &mut Option<TextRequestId>,
    ) -> Result<(), TextAnswerError> {
        let outcome = match answer {
            TextAnswer::Entered(text) => TextInputOutcome::Entered(text),
            TextAnswer::Cancelled => TextInputOutcome::Cancelled,
        };
        let delivery = self.events.send(ShellEvent::TextInput(TextInputResult { id, outcome }));
        if delivery == SendOutcome::Delivered {
            *open = None;
            Ok(())
        } else {
            Err(TextAnswerError::NotDelivered { id, delivery })
        }
    }
}

#[cfg(test)]
#[path = "text_input_tests.rs"]
mod tests;
