//! Доска запросов ввода текста: открытое окно ввода видят и окно инструмента, и агент.
//!
//! Приложение просит текст (имя пресета, числа настроек) через `TextInputService` настольной платформы; запросы
//! приходят каналом ([`crate::text_input::TextInputTool::prompts`]). Доска забирает их и помнит последний
//! открытый: новый запрос вытесняет старый (так же, как у брокера приложения), ответ закрывает текущий.

use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::text_input::TextPrompt;

#[derive(Debug)]
struct Board {
    incoming: Receiver<TextPrompt>,
    open: Option<TextPrompt>,
    /// Канал закрыт: приложение остановлено, новых запросов не будет.
    closed: bool,
}

/// Общая доска запросов ввода текста (клонируется).
#[derive(Debug, Clone)]
pub struct PromptBoard {
    board: Arc<Mutex<Board>>,
}

impl PromptBoard {
    /// Доска над каналом запросов приложения.
    pub fn new(incoming: Receiver<TextPrompt>) -> Self {
        Self {
            board: Arc::new(Mutex::new(Board {
                incoming,
                open: None,
                closed: false,
            })),
        }
    }

    /// Открытый сейчас запрос (после того как доска забрала всё пришедшее).
    pub fn open_prompt(&self) -> Option<TextPrompt> {
        let mut board = self.lock();
        Self::drain(&mut board);
        board.open.clone()
    }

    /// Снимает открытый запрос с доски (на него отвечают); `None` — открытого нет.
    pub fn take_open_prompt(&self) -> Option<TextPrompt> {
        let mut board = self.lock();
        Self::drain(&mut board);
        board.open.take()
    }

    fn drain(board: &mut Board) {
        while !board.closed {
            match board.incoming.try_recv() {
                Ok(prompt) => board.open = Some(prompt),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => board.closed = true,
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, Board> {
        self.board.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
