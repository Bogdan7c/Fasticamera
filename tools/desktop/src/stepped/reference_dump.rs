//! Кадры порта на метках эталонов телефона (FR124): прогон снимает готовую картинку тех же кадров сцены тем же кодом
//! рендера, что телефон, и кладёт в папку прогона тем же форматом (`raw_series::reference`). Сравнивает их сверка.
//!
//! Кадр узнаётся по времени сцены: приложению метки приходят по часам прогона, а переводит их подача сцены
//! ([`SteppedFeed::scene_time_of`]). Ключ в папке прогона — ключ кадра СЦЕНЫ, чтобы пара находилась без пересчётов.

use std::collections::BTreeMap;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use camera_source::stepping::SteppedFeed;
use fasticamera::scene_recording::reference_frame_info;
use raw_series::reference::{ReferenceFrameInfo, ReferenceKey, ReferenceReader, ReferenceWriter};
use render_loop::reference_frames::{
    ReferenceChooser, ReferenceImage, ReferencePixels, ReferenceRequest, ReferenceSelection, ReferenceSink,
    ReferenceSkip, SharedReferenceExchange,
};
use serde::Serialize;

/// Приёмных буферов видеокарты: пиксели забираются из буфера сразу при выдаче, больше кадров в полёте, чем слотов
/// шага, не бывает.
const DUMP_BUFFERS: NonZeroUsize = match NonZeroUsize::new(3) {
    Some(buffers) => buffers,
    None => NonZeroUsize::MIN,
};

/// Почему кадры эталонов не сняты.
#[derive(Debug, thiserror::Error)]
pub enum ReferenceDumpError {
    /// Эталоны сцены не читаются.
    #[error("эталоны сцены не читаются: {0}")]
    Scene(String),
    /// Кадры в папку прогона не записаны.
    #[error("кадры эталонов в папку прогона не записаны: {0}")]
    Write(String),
}

/// Что снято.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReferenceDumpReport {
    /// Сколько эталонов в сцене.
    pub in_scene: u64,
    /// Сколько кадров порта записано в папку прогона.
    pub written: u64,
    /// Номера кадров сцены, картинку которых прогон не снял: кадр не играл, не был показан или копия не удалась.
    pub missing: Vec<u64>,
}

/// Кадры сцены, картинку которых ещё ждут: метка сцены → ключ кадра сцены.
type Wanted = Arc<Mutex<BTreeMap<i64, ReferenceKey>>>;

enum WriterCommand {
    Frame { info: ReferenceFrameInfo, pixels: Vec<u8> },
    Finish,
}

struct Chooser {
    wanted: Wanted,
    feed: Arc<dyn SteppedFeed>,
}

impl Chooser {
    /// Ключ кадра сцены, которым является кадр прогона с меткой `sensor_ns`, если его ещё ждут.
    fn scene_key(&self, sensor_ns: i64) -> Option<ReferenceKey> {
        let scene_ns = self.feed.scene_time_of(sensor_ns)?;
        lock(&self.wanted).get(&scene_ns).copied()
    }
}

impl ReferenceChooser for Chooser {
    fn wants(&self, sensor_ns: i64) -> bool {
        self.scene_key(sensor_ns).is_some()
    }
}

struct Sink {
    chooser: Arc<Chooser>,
    writer: Sender<WriterCommand>,
}

impl ReferenceSink for Sink {
    fn copy_started(&self, _key: render_loop::reference_frames::ReferenceKey) {
        // Прогон забирает все копии до `finish`; не пришедшие остаются в `missing` отчёта.
    }

    fn deliver(&self, image: ReferenceImage, pixels: ReferencePixels) {
        let Some(key) = self.chooser.scene_key(image.key.sensor_ns) else {
            return;
        };
        // Пиксели забираются сразу: в пошаговом прогоне копирование ничего не сдвигает, а занятый буфер сделал бы
        // набор снятых кадров зависящим от скорости диска.
        let pixels = match pixels.read() {
            Ok(pixels) => pixels,
            Err(error) => {
                tracing::warn!(%error, sequence = key.sequence, "кадр эталона не прочитан");
                return;
            }
        };
        lock(&self.chooser.wanted).remove(&key.sensor_ns);
        let mut info = reference_frame_info(&image);
        info.key = key;
        if self.writer.send(WriterCommand::Frame { info, pixels }).is_err() {
            tracing::warn!(sequence = key.sequence, "кадр эталона снят после конца записи");
        }
    }

    fn skipped(&self, _key: render_loop::reference_frames::ReferenceKey, reason: ReferenceSkip) {
        // Пропущенный кадр останется в `missing` отчёта.
        tracing::warn!(?reason, "кадр эталона не скопирован");
    }
}

/// Открытый на прогон съём кадров.
pub struct ReferenceDump {
    exchange: SharedReferenceExchange,
    wanted: Wanted,
    in_scene: u64,
    writer: Sender<WriterCommand>,
    thread: JoinHandle<Result<u64, String>>,
}

impl ReferenceDump {
    /// Читает метки эталонов сцены и открывает съём. `None` — в сцене эталонов нет: снимать нечего.
    ///
    /// # Errors
    /// [`ReferenceDumpError`].
    pub fn open(
        scene: &Path,
        run_dir: &Path,
        feed: Arc<dyn SteppedFeed>,
        exchange: SharedReferenceExchange,
    ) -> Result<Option<Self>, ReferenceDumpError> {
        let Some(reader) =
            ReferenceReader::open(scene).map_err(|error| ReferenceDumpError::Scene(error.to_string()))?
        else {
            return Ok(None);
        };
        let wanted: Wanted = Arc::new(Mutex::new(
            reader
                .frames()
                .iter()
                .map(|frame| (frame.info.key.sensor_ns, frame.info.key))
                .collect(),
        ));
        let in_scene = lock(&wanted).len() as u64;
        let (writer, commands) = channel();
        let thread = spawn_writer(run_dir.to_owned(), commands)?;
        let chooser = Arc::new(Chooser {
            wanted: Arc::clone(&wanted),
            feed,
        });
        exchange.open(ReferenceRequest {
            selection: ReferenceSelection::Chosen(Arc::clone(&chooser) as _),
            buffers: DUMP_BUFFERS,
            sink: Arc::new(Sink {
                chooser,
                writer: writer.clone(),
            }),
        });
        Ok(Some(Self {
            exchange,
            wanted,
            in_scene,
            writer,
            thread,
        }))
    }

    /// Закрывает съём, дописывает снятое и называет не снятое. Звать после тиков, забравших итоги последних шагов.
    ///
    /// # Errors
    /// [`ReferenceDumpError::Write`].
    pub fn finish(self) -> Result<ReferenceDumpReport, ReferenceDumpError> {
        self.exchange.close();
        // Поток уже кончил с ошибкой — отправить некому; ошибку вернёт `join`.
        let _ = self.writer.send(WriterCommand::Finish);
        let written = self
            .thread
            .join()
            .map_err(|_| ReferenceDumpError::Write("поток записи упал".to_owned()))?
            .map_err(ReferenceDumpError::Write)?;
        let mut missing: Vec<u64> = lock(&self.wanted).values().map(|key| key.sequence).collect();
        missing.sort_unstable();
        Ok(ReferenceDumpReport {
            in_scene: self.in_scene,
            written,
            missing,
        })
    }
}

fn spawn_writer(
    run_dir: PathBuf,
    commands: Receiver<WriterCommand>,
) -> Result<JoinHandle<Result<u64, String>>, ReferenceDumpError> {
    // Предел объёма не нужен: кадров не больше, чем эталонов в сцене.
    let mut writer =
        ReferenceWriter::create(&run_dir, u64::MAX).map_err(|error| ReferenceDumpError::Write(error.to_string()))?;
    std::thread::Builder::new()
        .name("reference-dump".to_owned())
        .spawn(move || {
            let mut written = 0;
            while let Ok(WriterCommand::Frame { info, pixels }) = commands.recv() {
                writer.write_frame(info, &pixels).map_err(|error| error.to_string())?;
                written += 1;
            }
            writer.sync().map_err(|error| error.to_string())?;
            Ok(written)
        })
        .map_err(|error| ReferenceDumpError::Write(error.to_string()))
}

fn lock(wanted: &Wanted) -> std::sync::MutexGuard<'_, BTreeMap<i64, ReferenceKey>> {
    wanted.lock().unwrap_or_else(PoisonError::into_inner)
}
