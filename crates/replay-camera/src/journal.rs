//! Журнал прогона проигрывателя (`replay.jsonl`): что из сцены подано, что потеряно, что приложение просило и чего не
//! получило.
//!
//! Строки пишет свой поток; поток подачи только кладёт готовую строку в ограниченную очередь и не ждёт диска. Что не
//! влезло — считается и называется строкой `journal_overflow`, а не пропадает молча.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use serde::Serialize;
use shell_contract::turns;

use crate::scene_time::SceneTime;

/// Сколько ждать записи очереди на диск при остановке.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(1);
/// Как часто поток без новых строк проверяет, не нужно ли назвать потерянные.
const IDLE_CHECK: Duration = Duration::from_millis(100);

/// Перевод времени сцены на часы ПК: метке сцены `scene_ns` отвечает метка ПК `pc_ns`, дальше сдвиг постоянен.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LegRecord {
    pub id: u64,
    pub scene_ns: i64,
    pub pc_ns: i64,
}

/// Какой камеры строка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamRole {
    Primary,
    Standby,
    Secondary,
}

/// Почему начат поток.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamStartCause {
    /// Движок настроил сессию.
    Configured,
    /// Новый виток или «сначала».
    Restarted,
    /// Сцена сама перешла на другой отрезок съёмки.
    SceneSegment,
    /// Запись сцены стояла на паузе: кадры после неё — новый поток.
    RecordingResumed,
    /// Приложение перестало забирать кадры.
    Stalled,
}

/// Что стало с кадром сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameOutcome {
    Delivered,
    /// Поток кадров его не принял: эпоха уже не показываемая.
    Refused,
    /// Кадр не прочитался из сцены и не подан.
    ReadFailed,
}

/// Почему в сцене дыра.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "cause")]
pub enum GapCause {
    CameraLost { frames: u64 },
    RecorderLost { frames: u64, reasons: Vec<(String, u64)> },
    Paused { paused_at_ns: i64, resumed_at_ns: i64 },
}

/// Разовая просьба человека.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OneShotKind {
    FocusTrigger,
    FocusCancel,
    Burst,
    FlashStill,
}

/// Чем кончилась разовая просьба.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OneShotOutcome {
    Refused,
    /// Отменять было нечего: отвечено «принято».
    Ignored,
}

/// Команда управления воспроизведением: без неё темп и повторы в журнале не объяснить.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "command")]
pub enum TransportCommand {
    Pause,
    Resume,
    StepStill { frames: u32 },
    Speed { factor: f64 },
    Unlimited,
    FreezeTime,
    UnfreezeTime,
    StepFrozen,
    Restart,
}

/// Что из просьбы не исполнено.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RequestField {
    pub field: &'static str,
    pub text: String,
}

/// Что записано рядом у ближайшего кадра сцены.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RecordedValues {
    pub sequence: Option<u64>,
    pub request_ticket: Option<u64>,
    pub exposure_ns: Option<u64>,
    pub iso: Option<u32>,
    pub focus_distance_diopters: Option<f32>,
}

/// Строка журнала. Время строки (`t`, часы сцены) добавляет писатель.
#[derive(Debug, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Record {
    /// Заголовок прогона.
    RawScene {
        scenes: Vec<String>,
        build_revision: Option<String>,
        cameras: Vec<String>,
    },
    StreamBegan {
        role: StreamRole,
        camera: String,
        scene: String,
        epoch: u64,
        /// Отрезок времени первого кадра потока; `None` — поток кончился без кадров или времени не имеет (тёплый).
        leg: Option<LegRecord>,
        cause: StreamStartCause,
        lap: u32,
    },
    /// Новый отрезок времени посреди потока: запрос возобновлён или камера стала основной.
    LegBegan {
        role: StreamRole,
        epoch: u64,
        leg: LegRecord,
    },
    StreamEnded {
        role: StreamRole,
        epoch: u64,
    },
    Frame {
        role: StreamRole,
        scene: String,
        /// Поток сцены, по которому считается `index`: `main` или `secondary`.
        scene_stream: &'static str,
        epoch: u64,
        index: u64,
        lap: u32,
        recorded_sequence: u64,
        recorded_frame_number: Option<i64>,
        recorded_ticket: Option<u64>,
        frame_number: Option<i64>,
        scene_ns: i64,
        pc_ns: i64,
        outcome: FrameOutcome,
        lag_ms: f64,
        /// Который это повтор стоп-кадра (с единицы); поля нет — кадр подан впервые.
        #[serde(skip_serializing_if = "Option::is_none")]
        repeat: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Gap {
        role: StreamRole,
        scene: String,
        before_index: u64,
        lap: u32,
        #[serde(flatten)]
        cause: GapCause,
    },
    Request {
        role: StreamRole,
        engine_ticket: u64,
        intent: &'static str,
        asked: serde_json::Value,
        verdict: &'static str,
        not_fulfilled: Vec<RequestField>,
        recorded: RecordedValues,
    },
    OneShot {
        what: OneShotKind,
        outcome: OneShotOutcome,
        reason: &'static str,
    },
    Notice {
        key: String,
        notice_kind: &'static str,
        text: String,
    },
    NoticeCleared {
        key: String,
    },
    Control {
        #[serde(flatten)]
        command: TransportCommand,
    },
    /// Буферы, чьих fence не дождались: они больше не переиспользуются.
    BuffersLeaked {
        buffers: u64,
    },
    JournalOverflow {
        lost: u64,
    },
}

#[derive(Serialize)]
struct Line<'a> {
    t: i64,
    #[serde(flatten)]
    record: &'a Record,
}

enum Message {
    Line(String),
    Flush(SyncSender<()>),
}

/// Писатель журнала. Клоны пишут в один файл.
#[derive(Clone)]
pub struct RunJournal {
    lines: Option<SyncSender<Message>>,
    lost: Arc<AtomicU64>,
    writer: Arc<WriterThread>,
    /// Метки строк — часы сцены, те же, что у кадров.
    time: Arc<SceneTime>,
}

struct WriterThread(Option<JoinHandle<()>>);

impl Drop for RunJournal {
    fn drop(&mut self) {
        // Последняя ручка: закрыть очередь и дождаться, пока файл допишется.
        self.lines = None;
        if let Some(thread) = Arc::get_mut(&mut self.writer).and_then(|writer| writer.0.take())
            && thread.join().is_err()
        {
            tracing::error!("поток журнала прогона завершился паникой");
        }
    }
}

impl RunJournal {
    /// Создаёт файл (и папку) и поток записи; `queue` — сколько строк может ждать.
    pub fn create(path: &Path, queue: usize, time: Arc<SceneTime>) -> std::io::Result<Self> {
        if let Some(folder) = path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
            std::fs::create_dir_all(folder)?;
        }
        let file = BufWriter::new(File::create(path)?);
        let (lines, receiver) = sync_channel(queue.max(1));
        let lost = Arc::new(AtomicU64::new(0));
        let writer_lost = Arc::clone(&lost);
        let writer_time = Arc::clone(&time);
        let thread = std::thread::Builder::new()
            .name("replay-journal".to_owned())
            .spawn(move || write_lines(file, &receiver, &writer_lost, &writer_time))?;
        Ok(Self {
            lines: Some(lines),
            lost,
            writer: Arc::new(WriterThread(Some(thread))),
            time,
        })
    }

    /// Кладёт строку в очередь, не дожидаясь диска. Поток, ведомый пошаговым водителем, при полной очереди ждёт
    /// место: пропавшая из-за медленного диска строка сделала бы два прогона разными.
    pub fn record(&self, record: &Record) {
        let line = Line {
            t: self.time.boottime_ns(),
            record,
        };
        let text = match serde_json::to_string(&line) {
            Ok(text) => text,
            Err(error) => {
                tracing::error!(%error, "строка журнала прогона не сериализуется");
                self.lost.fetch_add(1, Ordering::Relaxed);
                return;
            }
        };
        let Some(lines) = &self.lines else { return };
        let refused = if turns::driven_by_steps() {
            lines.send(Message::Line(text)).is_err()
        } else {
            matches!(
                lines.try_send(Message::Line(text)),
                Err(TrySendError::Full(_) | TrySendError::Disconnected(_))
            )
        };
        if refused {
            self.lost.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Сколько строк не дошло до файла.
    pub fn lost(&self) -> u64 {
        self.lost.load(Ordering::Relaxed)
    }

    /// Ждёт, пока всё положенное окажется в файле (для остановки и проверок).
    pub fn flush(&self) {
        let Some(lines) = &self.lines else { return };
        let (done, waiting) = sync_channel(1);
        if lines.send(Message::Flush(done)).is_err() || waiting.recv_timeout(FLUSH_TIMEOUT).is_err() {
            tracing::warn!("журнал прогона не дописался в срок");
        }
    }
}

/// Все ручки журнала закрыты: строк больше не будет.
struct EndOfJournal;

/// Следующее сообщение; `None` — за [`IDLE_CHECK`] ничего не пришло.
///
/// Перед ожиданием буфер уходит на диск. Ждать для этого паузы в строках нельзя: кадры идут чаще любого разумного
/// срока, и журнал живого прогона лежал бы в памяти, пока буфер не заполнится. Пачка строк при этом по-прежнему
/// пишется одним обращением к диску.
fn next_message(file: &mut BufWriter<File>, receiver: &Receiver<Message>) -> Result<Option<Message>, EndOfJournal> {
    match receiver.try_recv() {
        Ok(message) => return Ok(Some(message)),
        Err(TryRecvError::Disconnected) => return Err(EndOfJournal),
        Err(TryRecvError::Empty) => {}
    }
    if let Err(error) = file.flush() {
        // Строки остались в буфере; о той же беде скажет и следующая запись.
        tracing::debug!(%error, "журнал прогона не сброшен на диск");
    }
    match receiver.recv_timeout(IDLE_CHECK) {
        Ok(message) => Ok(Some(message)),
        Err(RecvTimeoutError::Timeout) => Ok(None),
        Err(RecvTimeoutError::Disconnected) => Err(EndOfJournal),
    }
}

fn write_lines(mut file: BufWriter<File>, receiver: &Receiver<Message>, lost: &AtomicU64, time: &SceneTime) {
    let mut reported_lost = 0;
    let mut broken = false;
    loop {
        let message = match next_message(&mut file, receiver) {
            Ok(message) => message,
            Err(EndOfJournal) => break,
        };
        let total_lost = lost.load(Ordering::Relaxed);
        let outcome = (|| -> std::io::Result<()> {
            if total_lost > reported_lost {
                let line = Line {
                    t: time.boottime_ns(),
                    record: &Record::JournalOverflow {
                        lost: total_lost - reported_lost,
                    },
                };
                writeln!(file, "{}", serde_json::to_string(&line)?)?;
                reported_lost = total_lost;
            }
            match message {
                Some(Message::Line(text)) => writeln!(file, "{text}"),
                Some(Message::Flush(done)) => {
                    file.flush()?;
                    // Ждущий мог уже уйти по сроку: это не ошибка записи.
                    let _ = done.send(());
                    Ok(())
                }
                None => file.flush(),
            }
        })();
        if let Err(error) = outcome
            && !broken
        {
            broken = true;
            tracing::error!(%error, "журнал прогона не пишется");
        }
    }
    if let Err(error) = file.flush() {
        tracing::error!(%error, "журнал прогона не дописан");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Строки идут чаще любой паузы, как кадры живого прогона: файл обязан расти сразу, а не когда заполнится буфер.
    #[test]
    fn lines_reach_the_file_while_the_run_goes_on() {
        const LINE_PERIOD: Duration = Duration::from_millis(5);
        /// Больше строк за тест не пишется: все вместе они меньше буфера файла, сам он на диск не уйдёт.
        const MOST_LINES: u64 = 100;
        let path = std::env::temp_dir().join(format!("replay-journal-live-{}.jsonl", std::process::id()));
        let time = SceneTime::running(1_000, Duration::ZERO, Duration::from_millis(1));
        let journal = RunJournal::create(&path, 64, time).expect("журнал");

        let mut seen_on_line = None;
        for epoch in 0..MOST_LINES {
            journal.record(&Record::StreamEnded {
                role: StreamRole::Primary,
                epoch,
            });
            std::thread::sleep(LINE_PERIOD);
            if std::fs::read_to_string(&path).expect("файл").contains("stream_ended") {
                seen_on_line = Some(epoch);
                break;
            }
        }
        drop(journal);

        let written = std::fs::read_to_string(&path).expect("файл").lines().count() as u64;
        std::fs::remove_file(&path).expect("уборка");
        let seen_on_line = seen_on_line.expect("пока строки шли, файл оставался пустым");
        assert_eq!(written, seen_on_line + 1, "после закрытия в файле все строки");
    }
}
