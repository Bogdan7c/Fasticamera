//! Кадры открытой серии: чтение с диска в своём потоке с упреждением и учёт названных пропусков записи.
//!
//! Чтение кадра 12 Мп — 9–20 мс (диск + проверка CRC32C), ISP — ≈ 30 мс на 780M: поток чтения заранее держит
//! следующие кадры, и чтение не добавляется ко времени кадра. Перемотка меняет «поколение» запроса: кадры
//! старого поколения выбрасываются, а не показываются.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TryRecvError, channel, sync_channel};
use std::thread::JoinHandle;

use raw_series::events::{FrameIndex, SkippedFrame, WrittenFrame};
use raw_series::manifest::SeriesManifest;
use raw_series::reader::{RecordedFrame, SeriesReader};

use crate::engine::api::GapNote;

/// Сколько кадров вперёд держит поток чтения (каждый кадр 12 Мп RAW10 — 15,7 МБ).
const READ_AHEAD_FRAMES: usize = 3;

/// Ошибка источника кадров.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    /// Серия не открылась.
    #[error("серия {directory}: {reason}")]
    Open {
        /// Каталог.
        directory: PathBuf,
        /// Причина.
        reason: String,
    },
    /// Кадр не прочитался (битые байты, CRC, диск).
    #[error("кадр {index}: {reason}")]
    Frame {
        /// Номер кадра.
        index: u64,
        /// Причина.
        reason: String,
    },
    /// Кадра с таким номером в серии нет.
    #[error("кадра {index} нет: в серии {count}")]
    OutOfRange {
        /// Номер.
        index: u64,
        /// Кадров в серии.
        count: u64,
    },
    /// Поток чтения остановился.
    #[error("поток чтения серии остановился")]
    ReaderStopped,
}

/// Запрос потоку чтения: кадры `from..from+count` поколения `generation`.
struct ReadRequest {
    generation: u64,
    from: u64,
    count: u64,
}

/// Ответ потока чтения.
struct ReadResult {
    generation: u64,
    index: u64,
    frame: Result<RecordedFrame, String>,
}

/// Открытая серия (см. модуль).
pub struct SeriesSource {
    manifest: SeriesManifest,
    frame_count: u64,
    gaps: BTreeMap<u64, GapNote>,
    requests: Option<Sender<ReadRequest>>,
    results: Receiver<ReadResult>,
    generation: u64,
    /// Следующий кадр, который придёт от потока в текущем поколении.
    expected_next: Option<u64>,
    thread: Option<JoinHandle<()>>,
}

impl SeriesSource {
    /// Открывает серию и запускает поток чтения.
    pub fn open(directory: &Path) -> Result<Self, SourceError> {
        let open_error = |reason: String| SourceError::Open {
            directory: directory.to_owned(),
            reason,
        };
        let reader = SeriesReader::open(directory).map_err(|error| open_error(error.to_string()))?;
        let manifest = reader.manifest().clone();
        let frame_count = reader.written_frames().len() as u64;
        let gaps = gaps_before_frames(reader.written_frames(), reader.skipped_frames());
        let (requests, request_inbox) = channel::<ReadRequest>();
        let (result_sender, results) = sync_channel::<ReadResult>(READ_AHEAD_FRAMES);
        let thread = std::thread::Builder::new()
            .name("isp-lab-series".to_owned())
            .spawn(move || read_loop(reader, request_inbox, result_sender))
            .map_err(|error| open_error(error.to_string()))?;
        Ok(Self {
            manifest,
            frame_count,
            gaps,
            requests: Some(requests),
            results,
            generation: 0,
            expected_next: None,
            thread: Some(thread),
        })
    }

    /// Манифест серии.
    pub fn manifest(&self) -> &SeriesManifest {
        &self.manifest
    }

    /// Записанных кадров.
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Пропуск записи перед кадром `index` (`None` — кадр сосед прошлому).
    pub fn gap_before(&self, index: u64) -> Option<&GapNote> {
        self.gaps.get(&index)
    }

    /// Кадр `index`. Идёт подряд — берётся из упреждения; иначе поток чтения перенаправляется на новый номер.
    pub fn frame(&mut self, index: u64) -> Result<RecordedFrame, SourceError> {
        if index >= self.frame_count {
            return Err(SourceError::OutOfRange {
                index,
                count: self.frame_count,
            });
        }
        if self.expected_next != Some(index) {
            self.generation += 1;
            let requests = self.requests.as_ref().ok_or(SourceError::ReaderStopped)?;
            requests
                .send(ReadRequest {
                    generation: self.generation,
                    from: index,
                    count: self.frame_count - index,
                })
                .map_err(|_| SourceError::ReaderStopped)?;
        }
        loop {
            let result = self.results.recv().map_err(|_| SourceError::ReaderStopped)?;
            // Кадры прошлого поколения (до перемотки) выбрасываются.
            if result.generation != self.generation {
                continue;
            }
            self.expected_next = Some(result.index + 1);
            return result.frame.map_err(|reason| SourceError::Frame {
                index: result.index,
                reason,
            });
        }
    }
}

impl Drop for SeriesSource {
    fn drop(&mut self) {
        // Закрыть канал запросов: поток дочитывает текущий кадр и выходит.
        self.requests = None;
        // Вычерпывать ответы, пока поток не выйдет (его выход закрывает канал ответов): поток может ждать на
        // отправке в полную очередь, и одного вычерпывания мало — он успел бы положить следующий кадр.
        while self.results.recv().is_ok() {}
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            eprintln!("isp-lab: поток чтения серии завершился паникой");
        }
    }
}

/// Поток чтения: выполняет последний запрос, бросая начатый, если пришёл новый.
fn read_loop(mut reader: SeriesReader, requests: Receiver<ReadRequest>, results: SyncSender<ReadResult>) {
    let mut current = match requests.recv() {
        Ok(request) => request,
        Err(_) => return,
    };
    loop {
        let mut index = current.from;
        let end = current.from + current.count;
        let mut replaced = None;
        while index < end {
            // Новый запрос (перемотка) — бросить этот; канал запросов закрыт (серию закрыли) — выйти сразу,
            // а не дочитывать запрос в очередь, которую уже никто не вычерпает.
            match requests.try_recv() {
                Ok(newer) => {
                    replaced = Some(newer);
                    break;
                }
                Err(TryRecvError::Disconnected) => return,
                Err(TryRecvError::Empty) => {}
            }
            let frame = reader.read_frame(FrameIndex(index)).map_err(|error| error.to_string());
            let sent = results.send(ReadResult {
                generation: current.generation,
                index,
                frame,
            });
            if sent.is_err() {
                return;
            }
            index += 1;
        }
        current = match replaced {
            Some(request) => request,
            None => match requests.recv() {
                Ok(request) => request,
                Err(_) => return,
            },
        };
    }
}

/// Пропуски перед кадрами: номер кадра камеры прыгнул — между соседями записанных кадров не хватает кадров.
/// Причины — из журнала серии (`skipped` с номером внутри дыры).
pub fn gaps_before_frames(written: &[WrittenFrame], skipped: &[SkippedFrame]) -> BTreeMap<u64, GapNote> {
    let mut gaps = BTreeMap::new();
    for (position, pair) in written.windows(2).enumerate() {
        let (previous, current) = (pair[0].sequence.0, pair[1].sequence.0);
        let missing_frames = current.saturating_sub(previous).saturating_sub(1);
        if missing_frames == 0 {
            continue;
        }
        let mut reasons: Vec<String> = skipped
            .iter()
            .filter(|skip| {
                skip.sequence
                    .is_some_and(|sequence| sequence.0 > previous && sequence.0 < current)
            })
            .map(|skip| format!("{:?}", skip.reason))
            .collect();
        reasons.dedup();
        gaps.insert(
            position as u64 + 1,
            GapNote {
                missing_frames,
                reasons,
            },
        );
    }
    gaps
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        reason = "в тестах падение и есть сообщение"
    )]

    use std::sync::mpsc::channel;
    use std::time::Duration;

    use super::*;
    use crate::test_series::{TestDir, write_long_series};

    /// Сколько ждать закрытия серии, прежде чем назвать это зависанием.
    const CLOSE_DEADLINE: Duration = Duration::from_secs(10);

    #[test]
    fn closing_a_long_series_mid_read_ahead_does_not_hang() {
        let dir = TestDir::new("close");
        let series_dir = write_long_series(dir.path(), "20261129-140000_cam2", 16);
        let mut source = SeriesSource::open(&series_dir).unwrap();
        assert_eq!(source.frame(0).unwrap().index.0, 0);
        // Поток чтения успевает заполнить очередь упреждения и встать на отправке следующего кадра.
        std::thread::sleep(Duration::from_millis(300));
        let (closed, wait_closed) = channel();
        std::thread::spawn(move || {
            drop(source);
            let _ignored_if_test_already_failed = closed.send(());
        });
        assert!(
            wait_closed.recv_timeout(CLOSE_DEADLINE).is_ok(),
            "закрытие серии посреди упреждения зависло"
        );
    }

    #[test]
    fn frames_come_in_order_and_a_seek_returns_the_requested_frame() {
        let dir = TestDir::new("order");
        let series_dir = write_long_series(dir.path(), "20261129-150000_cam2", 8);
        let mut source = SeriesSource::open(&series_dir).unwrap();
        for index in 0..3 {
            assert_eq!(source.frame(index).unwrap().index.0, index);
        }
        // Перемотка назад и вперёд: кадры старого поколения выброшены, приходит ровно запрошенный.
        assert_eq!(source.frame(6).unwrap().index.0, 6);
        assert_eq!(source.frame(1).unwrap().index.0, 1);
        assert_eq!(source.frame(2).unwrap().index.0, 2);
        assert_eq!(
            source.frame(8).unwrap_err(),
            SourceError::OutOfRange { index: 8, count: 8 }
        );
    }
}
