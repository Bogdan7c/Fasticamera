//! Команды стадии B и вход звука.
//!
//! Стадия B — единственный владелец писателя сцены, и ВСЁ, что пишется в сцену, идёт к ней одним упорядоченным
//! каналом: кадры обоих потоков, звук, сбросы памяти, пауза, смена потока. Порядок отправки — порядок записи.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, SyncSender};

use raw_series::FrameStager;
use raw_series::manifest::InterruptionCause;
use raw_series::scene::{
    AudioBlockHeader, AudioFormat, AudioGap, AudioGapCause, AudioTimeSource, FramesNotRecorded, MemoryKept,
    MemoryReset, SceneFrameHeader, SceneStream, StreamSource,
};
use shell_contract::clock::BoottimeNanos;

use crate::cells::PreparedFrame;

/// Описание камеры, которое стадия A достала для нового потока (имя камеры и байты).
pub(crate) struct CameraDescription {
    pub(crate) camera: String,
    pub(crate) bytes: Vec<u8>,
}

/// Смена потока: стадия A просит писателя начать новый сегмент и ждёт новый подготовщик кадров.
pub(crate) struct StreamChange {
    pub(crate) stream: SceneStream,
    pub(crate) source: StreamSource,
    pub(crate) cause: InterruptionCause,
    /// Кадры, выброшенные из очереди при смене: называются в заголовке нового сегмента. `None` — выбрасывать было нечего.
    pub(crate) unrecorded: Option<FramesNotRecorded>,
    /// Описание новой камеры, если оно ещё не записано.
    pub(crate) description: Option<CameraDescription>,
    /// Ответ: подготовщик кадров новой раскладки или текст отказа.
    pub(crate) reply: SyncSender<Result<FrameStager, String>>,
}

/// Кадр, подготовленный к записи.
pub(crate) struct FrameCommand {
    pub(crate) stream: SceneStream,
    pub(crate) header: SceneFrameHeader,
    pub(crate) frame: PreparedFrame,
}

/// Что приходит стадии B.
pub(crate) enum WriterCommand {
    /// Кадр в коробке: он на порядок больше остальных команд, а на горячем пути лишняя копия дороже
    /// одной маленькой аллокации.
    Frame(Box<FrameCommand>),
    ChangeStream(Box<StreamChange>),
    Audio(AudioItem),
    MemoryReset(MemoryReset),
    MemoryKept(MemoryKept),
    Pause {
        at: BoottimeNanos,
    },
    Resume {
        at: BoottimeNanos,
    },
    /// Поток стадии A закончил работу и больше ничего не отправит (последняя команда потока).
    StreamClosed(SceneStream),
}

/// Элемент звукового входа.
pub(crate) enum AudioItem {
    Opened(AudioFormat),
    Block { header: AudioBlockHeader, bytes: Vec<u8> },
    Gap(AudioGap),
}

/// Сырой блок микрофона, как его отдала платформа: ДО обработки приложения.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioBlockInput {
    /// Время первого звукового кадра блока на общей шкале (`CLOCK_BOOTTIME`).
    pub time: BoottimeNanos,
    /// Откуда взято время: назвала платформа или продолжено по частоте.
    pub time_source: AudioTimeSource,
    /// Звуковых кадров (отсчётов на канал) в блоке.
    pub frames: u32,
    /// Байты блока в формате, объявленном `open`.
    pub bytes: Vec<u8>,
}

/// Что стало с блоком звука при отправке.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioPushOutcome {
    /// Блок встал в очередь рекордера.
    Queued,
    /// Очередь полна: блок потерян, пробел будет записан перед следующим принятым блоком.
    Overflowed,
}

/// Сцена кончилась: писать в неё больше некому.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("сцена кончилась: записывать в неё больше нечего")]
pub struct SceneClosed;

/// Вход звука в сцену: в него пишет поток чтения микрофона приложения. Очередь ограничена
/// (`audio_queue_blocks`): микрофон нельзя тормозить, поэтому переполнение — не ожидание, а потеря блока
/// с явным пробелом в индексе звука (`recorder_overflow`).
pub struct AudioSender {
    commands: Sender<WriterCommand>,
    queued_items: Arc<AtomicUsize>,
    capacity: usize,
    /// Сколько звуковых кадров потеряно с прошлого записанного блока и ещё не названо пробелом.
    unreported_lost_frames: u64,
}

impl AudioSender {
    pub(crate) fn new(commands: Sender<WriterCommand>, queued_items: Arc<AtomicUsize>, capacity: usize) -> Self {
        Self {
            commands,
            queued_items,
            capacity,
            unreported_lost_frames: 0,
        }
    }

    fn send(&self, item: AudioItem) -> Result<(), SceneClosed> {
        self.queued_items.fetch_add(1, Ordering::AcqRel);
        self.commands.send(WriterCommand::Audio(item)).map_err(|_| {
            self.queued_items.fetch_sub(1, Ordering::AcqRel);
            SceneClosed
        })
    }

    /// Микрофон открыт (или открыт заново): формат следующих блоков. Объявление не теряется при полной очереди.
    pub fn open(&mut self, format: AudioFormat) -> Result<(), SceneClosed> {
        self.send(AudioItem::Opened(format))
    }

    /// Отдаёт блок микрофона. Не ждёт: полная очередь — потеря блока ([`AudioPushOutcome::Overflowed`]).
    pub fn push_block(&mut self, block: AudioBlockInput) -> Result<AudioPushOutcome, SceneClosed> {
        // Блоку нужно место, а если до него были потери — ещё и месту под пробел, который встанет перед ним.
        let slots_needed = if self.unreported_lost_frames > 0 { 2 } else { 1 };
        if self.queued_items.load(Ordering::Acquire) + slots_needed > self.capacity {
            self.unreported_lost_frames += u64::from(block.frames);
            return Ok(AudioPushOutcome::Overflowed);
        }
        if self.unreported_lost_frames > 0 {
            let gap = AudioGap {
                cause: AudioGapCause::RecorderOverflow,
                lost_frames: Some(self.unreported_lost_frames),
            };
            self.send(AudioItem::Gap(gap))?;
            self.unreported_lost_frames = 0;
        }
        let header = AudioBlockHeader {
            time: block.time,
            time_source: block.time_source,
            frames: block.frames,
        };
        self.send(AudioItem::Block {
            header,
            bytes: block.bytes,
        })?;
        Ok(AudioPushOutcome::Queued)
    }

    /// Захват микрофона сломался: в индексе звука встанет пробел `capture_failed` с этим текстом.
    pub fn capture_failed(&mut self, message: String) -> Result<(), SceneClosed> {
        let gap = AudioGap {
            cause: AudioGapCause::CaptureFailed { message },
            lost_frames: None,
        };
        self.send(AudioItem::Gap(gap))
    }

    /// Стадия B записала или отвергла элемент звука: место в очереди освободилось.
    pub(crate) fn note_processed(queued_items: &AtomicUsize) {
        queued_items.fetch_sub(1, Ordering::AcqRel);
    }
}
