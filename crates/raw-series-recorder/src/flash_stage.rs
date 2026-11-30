//! Стадия B конвейера записи: поток `fasticamera-raw-series-flash` владеет писателем серии и пишет
//! подготовленные ячейки на флеш.
//!
//! ```text
//!  стадия A (поток рекордера)                       стадия B (этот модуль)
//!  wait_next → порт → stage_frame ──ячейка──▶ [упорядоченный канал команд] ──▶ SeriesWriter
//!        ▲   лизинг СРАЗУ камере                                                    │
//!        └──────────────── пул свободных ячеек ◀──────────────────────────────────┘
//! ```
//!
//! # Зачем
//! Копия кадра из буфера камеры + CRC (≈ 4 мс) и запись `O_DIRECT` во флеш (≈ 14 мс) раньше шли
//! ПОДРЯД в одном потоке (≈ 18 мс > 16,7 мс бюджета 60 к/с). Теперь они перекрываются: скорость =
//! максимум из двух, а буфер камеры возвращается сразу после копии, не дожидаясь флеша.
//!
//! # Инварианты
//! * ВСЕ события журнала (кадры, пропуски, прерывания, гироскоп, закрытие) идут через ОДИН
//!   упорядоченный канал и применяются в порядке отправки: журнал не расходится с файлом.
//! * Строка `written` появляется только после записи ячейки (это гарантирует писатель).
//! * После первой ошибки (запись, журнал, паника) стадия B больше не пишет: ячейки, пришедшие после
//!   сбоя (и сбойная), НЕ числятся записанными и в журнал не попадают (писатель отравлен и журнал
//!   принять не может); их число уходит в лог и в [`FlashClosed::unwritten_after_failure`], а исход
//!   серии (`OutOfSpace` / `WriteFailed`) объясняет, почему хвост серии короче окна.
//! * Паника стадии B не роняет рекордер: ловится на каждой команде и становится `WriteFailed`.
//! * Поток всегда останавливается и присоединяется (`finish` или `Drop`), ячейки освобождаются.

use std::io;
use std::num::NonZeroUsize;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use raw_series::{
    BufferLayout, CameraLostFrames, ClosingFacts, DurableWrite, FrameHeader, FrameStager, Interruption, SeriesSummary,
    SeriesTermination, SeriesWriter, SkippedFrame, StagedFrame,
};
use shell_contract::motion::GyroSample;

use crate::series::termination_for_write_error;

/// Писатель серии с приёмником, который можно отдать другому потоку.
pub(crate) type FramesWriter = SeriesWriter<Box<dyn DurableWrite + Send>>;

/// Команда стадии B. Порядок отправки = порядок применения.
enum FlashCommand {
    /// Заголовок в коробке: он большой (метаданные съёмки), а остальные команды маленькие.
    Frame {
        header: Box<FrameHeader>,
        cell: StagedFrame,
    },
    Skip(SkippedFrame),
    Interruption(Interruption),
    Gyro(Vec<GyroSample>),
    Finish(ClosingFacts),
}

/// Общее состояние двух стадий (читает стадия A, пишет стадия B).
#[derive(Default)]
struct FlashShared {
    frames_written: AtomicU64,
    unwritten_after_failure: AtomicU64,
    /// Первая причина, по которой стадия B перестала писать.
    failure: Mutex<Option<SeriesTermination>>,
}

impl FlashShared {
    fn failure(&self) -> Option<SeriesTermination> {
        self.failure.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Запоминает ПЕРВУЮ причину сбоя; последующие не затирают её.
    fn record_failure(&self, termination: SeriesTermination) {
        let mut slot = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            tracing::error!(?termination, "рекордер серий: запись на флеш остановлена");
            *slot = Some(termination);
        }
    }
}

/// Итог стадии B после закрытия серии.
pub(crate) struct FlashClosed {
    /// Итог закрытия писателя; `Err` — текст ошибки (манифест с итогом не записан или паника).
    pub(crate) summary: Result<SeriesSummary, String>,
    /// Длительности записи каждой ячейки на флеш (для сводки времени).
    pub(crate) write_timings: Vec<Duration>,
    /// Кадры, подготовленные, но не записанные из-за сбоя записи (в журнал не попали).
    pub(crate) unwritten_after_failure: u64,
}

/// Что вернула попытка взять свободную ячейку.
pub(crate) enum CellPoll {
    Cell(StagedFrame),
    /// За отведённое время ни одна ячейка не вернулась.
    Pending,
    /// Стадия B остановилась: ячейки не вернутся.
    FlashStopped,
}

/// Ручка стадии A на поток стадии B.
pub(crate) struct FlashStage {
    commands: Option<Sender<FlashCommand>>,
    free_cells: Receiver<StagedFrame>,
    shared: Arc<FlashShared>,
    thread: Option<JoinHandle<FlashClosed>>,
    stager: FrameStager,
    buffer_layout: BufferLayout,
}

impl FlashStage {
    /// Запускает стадию B: пул из `slots` ячеек, поток владеет `writer`.
    /// Ошибка — поток не запустился (писатель при этом пропал вместе с замыканием).
    pub(crate) fn start(writer: FramesWriter, slots: NonZeroUsize) -> io::Result<Self> {
        let stager = writer.frame_stager();
        let buffer_layout = writer.manifest().buffer;
        let (free_sender, free_cells) = channel();
        for _ in 0..slots.get() {
            // Приёмник жив (создан ниже): отправка в пустой канал не может не удаться.
            if free_sender.send(stager.new_cell()).is_err() {
                return Err(io::Error::other("пул ячеек не создан"));
            }
        }
        let (commands, command_receiver) = channel();
        let shared = Arc::new(FlashShared::default());
        let shared_for_thread = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("fasticamera-raw-series-flash".to_owned())
            .spawn(move || run_flash_thread(writer, command_receiver, free_sender, shared_for_thread))?;
        Ok(Self {
            commands: Some(commands),
            free_cells,
            shared,
            thread: Some(thread),
            stager,
            buffer_layout,
        })
    }

    /// Подготовщик кадров (стадия A готовит ячейки им).
    pub(crate) fn stager(&self) -> &FrameStager {
        &self.stager
    }

    /// Раскладка буфера камеры, с которой записана серия.
    pub(crate) fn buffer_layout(&self) -> BufferLayout {
        self.buffer_layout
    }

    /// Сколько кадров уже записано (журнал и файл). Отстаёт от отправленных на глубину конвейера.
    pub(crate) fn frames_written(&self) -> u64 {
        self.shared.frames_written.load(Ordering::Acquire)
    }

    /// Причина, по которой запись остановилась; `None` — стадия B здорова.
    pub(crate) fn failure(&self) -> Option<SeriesTermination> {
        self.shared.failure()
    }

    /// Ждёт свободную ячейку не дольше `wait` (`Duration::ZERO` — без ожидания).
    pub(crate) fn take_free_cell(&self, wait: Duration) -> CellPoll {
        match self.free_cells.recv_timeout(wait) {
            Ok(cell) => CellPoll::Cell(cell),
            Err(RecvTimeoutError::Timeout) => CellPoll::Pending,
            Err(RecvTimeoutError::Disconnected) => CellPoll::FlashStopped,
        }
    }

    /// Отдаёт стадии B подготовленную ячейку (`Err` — запись остановлена, причина внутри).
    pub(crate) fn submit_frame(&self, header: FrameHeader, cell: StagedFrame) -> Result<(), SeriesTermination> {
        self.submit(FlashCommand::Frame {
            header: Box::new(header),
            cell,
        })
    }

    pub(crate) fn submit_skip(&self, skipped: SkippedFrame) -> Result<(), SeriesTermination> {
        self.submit(FlashCommand::Skip(skipped))
    }

    pub(crate) fn submit_interruption(&self, interruption: Interruption) -> Result<(), SeriesTermination> {
        self.submit(FlashCommand::Interruption(interruption))
    }

    pub(crate) fn submit_gyro(&self, samples: &[GyroSample]) -> Result<(), SeriesTermination> {
        self.submit(FlashCommand::Gyro(samples.to_vec()))
    }

    fn submit(&self, command: FlashCommand) -> Result<(), SeriesTermination> {
        if let Some(failure) = self.shared.failure() {
            return Err(failure);
        }
        let sent = self.commands.as_ref().map(|sender| sender.send(command));
        match sent {
            Some(Ok(())) => Ok(()),
            _ => Err(self.stopped_termination()),
        }
    }

    /// Причина остановки: записанная стадией B, а если её нет — «поток исчез».
    pub(crate) fn stopped_termination(&self) -> SeriesTermination {
        self.shared.failure().unwrap_or_else(|| SeriesTermination::WriteFailed {
            message: "поток записи на флеш остановился".to_owned(),
        })
    }

    /// Закрывает серию: стадия B дописывает ВСЁ отправленное, закрывает писатель и завершается.
    /// Если стадия B уже сбоила, исход серии — её причина, а не `closing.termination`.
    pub(crate) fn finish(mut self, closing: ClosingFacts) -> FlashClosed {
        if let Some(sender) = self.commands.take() {
            // Если поток уже умер, отправка не удастся: `join` ниже покажет это ошибкой.
            let _ = sender.send(FlashCommand::Finish(closing));
        }
        self.join_thread()
    }

    fn join_thread(&mut self) -> FlashClosed {
        let died = || FlashClosed {
            summary: Err("поток записи на флеш аварийно завершился".to_owned()),
            write_timings: Vec::new(),
            unwritten_after_failure: self.shared.unwritten_after_failure.load(Ordering::Acquire),
        };
        match self.thread.take() {
            Some(handle) => handle.join().unwrap_or_else(|_| died()),
            None => died(),
        }
    }
}

impl Drop for FlashStage {
    /// Серию бросили без закрытия (паника стадии A): отключаем канал, поток закроет серию
    /// правдивым исходом `WriteFailed` и завершится; ждём его, чтобы ячейки и файлы освободились.
    fn drop(&mut self) {
        if self.thread.is_some() {
            self.commands = None;
            let _ = self.join_thread();
        }
    }
}

/// Тело потока стадии B.
fn run_flash_thread(
    mut writer: FramesWriter,
    commands: Receiver<FlashCommand>,
    free_cells: Sender<StagedFrame>,
    shared: Arc<FlashShared>,
) -> FlashClosed {
    let mut write_timings = Vec::new();
    let fallback_end_facts = writer.manifest().start_facts.clone();
    let closing = loop {
        match commands.recv() {
            Ok(FlashCommand::Finish(closing)) => break closing,
            Ok(command) => apply_command(&mut writer, command, &free_cells, &shared, &mut write_timings),
            // Канал закрыт без `Finish`: стадию A бросили. Закрываем серию правдивым исходом.
            Err(_) => {
                break ClosingFacts {
                    termination: SeriesTermination::WriteFailed {
                        message: "серия брошена без закрытия: поток записи остановлен аварийно".to_owned(),
                    },
                    end_facts: fallback_end_facts,
                    // Аварийное закрытие: счётчиков потока за серию под рукой нет. Потери камеры — честное
                    // «не считалось», а не ноль; исчерпаний пула формат хранит числом, серия всё равно брошена.
                    reader_pool_exhaustions: 0,
                    camera_lost_frames: CameraLostFrames::NotCounted,
                };
            }
        }
    };
    let mut closing = closing;
    if let Some(failure) = shared.failure() {
        // Сбой записи главнее любой причины закрытия: данные не легли, «завершена» было бы неправдой.
        closing.termination = failure;
    }
    let summary = match catch_unwind(AssertUnwindSafe(move || writer.finish(closing))) {
        Ok(Ok(summary)) => Ok(summary),
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("паника при закрытии серии".to_owned()),
    };
    FlashClosed {
        summary,
        write_timings,
        unwritten_after_failure: shared.unwritten_after_failure.load(Ordering::Acquire),
    }
}

/// Применяет одну команду к писателю. После сбоя писатель не трогаем: только возвращаем ячейки.
fn apply_command(
    writer: &mut FramesWriter,
    command: FlashCommand,
    free_cells: &Sender<StagedFrame>,
    shared: &FlashShared,
    write_timings: &mut Vec<Duration>,
) {
    let already_failed = shared.failure().is_some();
    match command {
        FlashCommand::Frame { header, cell } => {
            if already_failed {
                shared.unwritten_after_failure.fetch_add(1, Ordering::AcqRel);
            } else {
                let started = Instant::now();
                let outcome = catch_unwind(AssertUnwindSafe(|| writer.write_staged_frame(*header, &cell)));
                write_timings.push(started.elapsed());
                match outcome {
                    Ok(Ok(_)) => shared.frames_written.store(writer.frames_written(), Ordering::Release),
                    Ok(Err(error)) => {
                        shared.unwritten_after_failure.fetch_add(1, Ordering::AcqRel);
                        shared.record_failure(termination_for_write_error(&error));
                    }
                    Err(_) => {
                        shared.unwritten_after_failure.fetch_add(1, Ordering::AcqRel);
                        shared.record_failure(panic_termination("записи кадра"));
                    }
                }
            }
            // Ячейка возвращается в пул при любом исходе. Приёмника может уже не быть (серия
            // закрывается): тогда ячейка просто освобождается вместе с каналом.
            let _ = free_cells.send(cell);
        }
        FlashCommand::Skip(skipped) => {
            apply_journal_event(shared, already_failed, "пропуска", || {
                writer.record_skip(skipped)
            });
        }
        FlashCommand::Interruption(interruption) => {
            apply_journal_event(shared, already_failed, "прерывания", || {
                writer.record_interruption(interruption)
            });
        }
        FlashCommand::Gyro(samples) => {
            apply_journal_event(shared, already_failed, "гироскопа", || {
                writer.append_gyro(&samples)
            });
        }
        FlashCommand::Finish(_) => {
            // `Finish` обрабатывается в цикле потока и сюда не попадает.
        }
    }
}

/// Событие журнала (не кадр) под защитой от паники; ошибка или паника останавливают запись.
fn apply_journal_event(
    shared: &FlashShared,
    already_failed: bool,
    what: &str,
    write: impl FnOnce() -> Result<(), raw_series::SeriesWriteError>,
) {
    if already_failed {
        return;
    }
    match catch_unwind(AssertUnwindSafe(write)) {
        Ok(Ok(())) => {}
        Ok(Err(error)) => shared.record_failure(termination_for_write_error(&error)),
        Err(_) => shared.record_failure(panic_termination(what)),
    }
}

fn panic_termination(what: &str) -> SeriesTermination {
    SeriesTermination::WriteFailed {
        message: format!("паника при записи {what}"),
    }
}
