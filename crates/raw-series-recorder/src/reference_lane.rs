//! Дорожка кадров-эталонов (FR124): свой поток, чтобы мегабайты готовой картинки не задерживали запись кадров
//! сенсора и не стояли на потоке рендера.
//!
//! # Эталон — первая жертва (FR76)
//! * писатель кадров сенсора отстаёт (в его очереди больше кадров, чем разрешает конфиг) — эталон пропущен;
//! * предел объёма эталонов или сцены — пропущен;
//! * копия не прочиталась или не записалась — пропущен.
//!
//! Каждый пропуск — строка с причиной в индексе эталонов и счётчик. Сцену ничто из этого не кончает.

use std::io;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;

use raw_series::reference::{ReferenceFrameInfo, ReferenceKey, ReferenceSkipReason, ReferenceWrite, ReferenceWriter};

use crate::status::SharedStatus;
use crate::writer_commands::SceneClosed;

/// Пиксели эталона у того, кто их снял. Читаются на потоке дорожки; значение уничтожается сразу после чтения,
/// освобождая приёмный буфер.
pub trait ReferencePixelSource: Send {
    fn read(&self) -> Result<Vec<u8>, String>;
}

enum LaneCommand {
    Frame {
        info: ReferenceFrameInfo,
        pixels: Box<dyn ReferencePixelSource>,
    },
    Skipped {
        key: ReferenceKey,
        reason: ReferenceSkipReason,
    },
    /// Сцена кончается: всё, присланное раньше, записать и отдать писателя.
    Close,
}

/// Вход дорожки для приложения. Ни один метод не ждёт: очередь не ограничена, а кадров в ней не больше, чем
/// приёмных буферов у снимающего.
#[derive(Clone)]
pub struct ReferenceInput {
    commands: Sender<LaneCommand>,
}

impl ReferenceInput {
    /// Отдаёт снятый эталон. `Err` — сцена уже закрыта, кадр никуда не записан.
    pub fn frame(&self, info: ReferenceFrameInfo, pixels: Box<dyn ReferencePixelSource>) -> Result<(), SceneClosed> {
        self.send(LaneCommand::Frame { info, pixels })
    }

    /// Очередной эталон не снят.
    pub fn skipped(&self, key: ReferenceKey, reason: ReferenceSkipReason) -> Result<(), SceneClosed> {
        self.send(LaneCommand::Skipped { key, reason })
    }

    fn send(&self, command: LaneCommand) -> Result<(), SceneClosed> {
        self.commands.send(command).map_err(|_| SceneClosed)
    }
}

/// Счёт эталонов сцены.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReferenceTally {
    pub written: u64,
    pub skipped: u64,
}

/// Что дорожка отдаёт при закрытии.
pub(crate) struct LaneExit {
    pub(crate) writer: ReferenceWriter,
    pub(crate) tally: ReferenceTally,
}

/// Работающая дорожка на стороне сцены.
pub(crate) struct ReferenceLane {
    commands: Sender<LaneCommand>,
    thread: JoinHandle<LaneExit>,
}

impl ReferenceLane {
    /// Запускает поток дорожки. `max_writer_backlog_frames` — сколько кадров сенсора может ждать писателя,
    /// чтобы эталон ещё писался.
    pub(crate) fn spawn(
        writer: ReferenceWriter,
        status: Arc<SharedStatus>,
        max_writer_backlog_frames: usize,
    ) -> io::Result<Self> {
        let (commands, receiver) = channel();
        let state = LaneState {
            writer,
            status,
            max_writer_backlog_frames,
            tally: ReferenceTally::default(),
        };
        let thread = std::thread::Builder::new()
            .name("fasticamera-scene-reference".to_owned())
            .spawn(move || state.run(&receiver))?;
        Ok(Self { commands, thread })
    }

    pub(crate) fn input(&self) -> ReferenceInput {
        ReferenceInput {
            commands: self.commands.clone(),
        }
    }

    /// Дописывает присланное и возвращает писателя. `None` — поток дорожки упал.
    pub(crate) fn close(self) -> Option<LaneExit> {
        // Отправить некому — поток уже кончил (паника); `join` это покажет.
        let _ = self.commands.send(LaneCommand::Close);
        match self.thread.join() {
            Ok(exit) => Some(exit),
            Err(_) => {
                tracing::error!("рекордер сцены: поток кадров-эталонов упал, индекс эталонов не запечатан");
                None
            }
        }
    }
}

struct LaneState {
    writer: ReferenceWriter,
    status: Arc<SharedStatus>,
    max_writer_backlog_frames: usize,
    tally: ReferenceTally,
}

impl LaneState {
    fn run(mut self, commands: &Receiver<LaneCommand>) -> LaneExit {
        // Все отправители ушли без `Close` — тоже конец: сцену бросили.
        while let Ok(command) = commands.recv() {
            match command {
                LaneCommand::Frame { info, pixels } => self.write(info, pixels),
                LaneCommand::Skipped { key, reason } => self.skip(key, reason),
                LaneCommand::Close => break,
            }
        }
        tracing::info!(
            written = self.tally.written,
            skipped = self.tally.skipped,
            "рекордер сцены: кадры-эталоны"
        );
        LaneExit {
            writer: self.writer,
            tally: self.tally,
        }
    }

    fn write(&mut self, info: ReferenceFrameInfo, pixels: Box<dyn ReferencePixelSource>) {
        if self.status.frames_awaiting_writer() > self.max_writer_backlog_frames {
            drop(pixels);
            self.skip(info.key, ReferenceSkipReason::WriterBusy);
            return;
        }
        let read = pixels.read();
        // Буфер видеокарты нужен следующему эталону: отпускаем до записи на накопитель.
        drop(pixels);
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(message) => {
                tracing::warn!(%message, "рекордер сцены: пиксели эталона не прочитаны");
                self.skip(info.key, ReferenceSkipReason::CopyFailed);
                return;
            }
        };
        match self.writer.write_frame(info, &bytes) {
            Ok(ReferenceWrite::Written) => self.tally.written += 1,
            // Строку пропуска писатель уже поставил.
            Ok(ReferenceWrite::Skipped(reason)) => {
                self.tally.skipped += 1;
                tracing::warn!(?reason, "рекордер сцены: эталон не поместился");
            }
            Err(error) => {
                tracing::error!(%error, "рекордер сцены: эталон не записан");
                self.skip(info.key, ReferenceSkipReason::WriteFailed);
            }
        }
    }

    fn skip(&mut self, key: ReferenceKey, reason: ReferenceSkipReason) {
        self.tally.skipped += 1;
        tracing::warn!(sequence = key.sequence, ?reason, "рекордер сцены: эталон пропущен");
        if let Err(error) = self.writer.record_skip(key, reason) {
            tracing::error!(%error, "рекордер сцены: пропуск эталона не записан в индекс");
        }
    }
}
