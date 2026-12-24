//! Выгрузка отдельных кадров видео без потерь в пошаговом прогоне (`--export-frames`, `--export-time`, sim-12).
//!
//! # Что выгружается
//! Картинка кодера до перевода в YUV ([`render_loop::vulkan_backend::ReadyPicture`]) — ровно те байты, по которым
//! посчитана сумма кадра в `video-sums.jsonl`. PNG 16 бит — смотреть глазами, сырой дамп — считать числа.
//!
//! # Как узнаётся номер кадра
//! Картинка несёт только номер кадра камеры (`seq`) и метку файла (`pts_ns`, уже без пауз записи), а номер
//! материала знает подача сцены. Связку дают два журнала самого прогона: запись кодера в журнале приложения
//! переводит `(seq, pts_ns)` в метку сенсора, а `replay.jsonl` переводит метку сенсора в номер кадра материала.
//! Считать паузы и метки заново не приходится. Журналы полны только после остановки приложения, поэтому прогон
//! копит кандидатов ([`spool`]), а имена и отсев решаются в конце ([`finalize`]).
//!
//! # Почему не копится всё подряд
//! Кадр 4K занимает 33 МБ. Картинка отстаёт от подачи на считаные кадры, поэтому на диск идут только картинки,
//! пришедшие, когда один из просимых номеров подан не раньше чем `picture_lag_frames` кадров назад.
//!
//! Части: [`request`] — что попросили, [`spool`] — приём картинок и служебный поток записи, [`finalize`] — сборка
//! файлов и отчёт, [`picture`] — 16 бит и цвет.

mod finalize;
mod picture;
pub mod request;
mod spool;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_source::stepping::MaterialFrame;
use desktop_platform::stepping::HumanInput;
use render_loop::vulkan_backend::{FrameSumSink, SharedFrameSumSink};
use replay_camera::material::{MaterialError, SceneMaterial};
use replay_camera::playback::playlist::Playlist;
use scene_inputs::SceneStream;

pub use finalize::{ExportReport, MissingFrame, MissingReason};
use request::{ExportFormat, ExportSelection, FramePick, SelectionError};
use spool::PictureSpool;

use super::config::FrameExportConfig;

/// Папка выгрузки внутри папки прогона.
pub const FRAMES_DIR: &str = "frames";

/// Почему выгрузка не состоялась.
#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    /// Материал сцены не читается: номера кадров сверять не с чем.
    #[error("выгрузка кадров: материал сцены не читается: {0}")]
    Material(#[from] MaterialError),
    /// Просят то, чего в материале нет.
    #[error("выгрузка кадров: {0}")]
    Selection(#[from] SelectionError),
    /// Файл не создан, не записан или не прочитан.
    #[error("выгрузка кадров: {path}: {source}")]
    File {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Служебный поток записи не смог записать картинку.
    #[error("выгрузка кадров не записана: {0}")]
    Spool(String),
    /// Журнал прогона не разобран.
    #[error("выгрузка кадров: {path}, строка {line}: {reason}")]
    Journal {
        /// Файл.
        path: PathBuf,
        /// Номер строки с единицы.
        line: usize,
        /// Причина.
        reason: String,
    },
    /// У картинки нет цвета в журнале прогона.
    #[error("выгрузка кадров: цвет кадра seq {seq} не назван журналом прогона ({what})")]
    NoColor {
        /// Номер кадра камеры.
        seq: u64,
        /// Чего не хватает.
        what: &'static str,
    },
    /// PNG не записан.
    #[error("выгрузка кадров: {0}")]
    Png(#[from] crate::png_io::PngError),
}

/// Открытая на прогон выгрузка.
pub struct FrameExport {
    selection: Arc<ExportSelection>,
    spool: Arc<PictureSpool>,
    format: ExportFormat,
    directory: PathBuf,
    /// Метка первого кадра материала: от неё считается время кадра в `frames.jsonl`.
    first_scene_ns: i64,
    png_threads: usize,
}

impl FrameExport {
    /// Сверяет просьбу с материалом сцены, заводит `run_dir/frames` и служебный поток записи.
    ///
    /// # Errors
    /// [`ExportError`].
    pub fn open(
        picks: &[FramePick],
        format: ExportFormat,
        scene: &Path,
        run_dir: &Path,
        config: FrameExportConfig,
    ) -> Result<Self, ExportError> {
        let material = SceneMaterial::open(scene)?;
        // Тот же список кадров, по которому подача режет `--frames` и `--time`.
        let playlist = Playlist::of_stream(&material, SceneStream::Main);
        let selection = Arc::new(ExportSelection::resolve(picks, &playlist)?);
        let directory = run_dir.join(FRAMES_DIR);
        let failed = |source| ExportError::File {
            path: directory.clone(),
            source,
        };
        std::fs::create_dir_all(run_dir).map_err(failed)?;
        std::fs::create_dir(&directory).map_err(failed)?;
        let spool = PictureSpool::start(&directory, Arc::clone(&selection), config)?;
        Ok(Self {
            selection,
            spool: Arc::new(spool),
            format,
            directory,
            first_scene_ns: playlist.shots.first().map_or(0, |shot| shot.scene_ns),
            png_threads: config.png_threads.get(),
        })
    }

    /// Приёмник прогона: суммы идут как шли, картинки — ещё и в выгрузку.
    pub fn tee(&self, sums: SharedFrameSumSink) -> Arc<dyn FrameSumSink> {
        spool::tee(sums, Arc::clone(&self.spool))
    }

    /// Человек сцены, заодно сообщающий выгрузке, какой кадр сейчас подаётся.
    pub fn watch(&self, human: Arc<dyn HumanInput>) -> Arc<dyn HumanInput> {
        Arc::new(FrameWatch {
            human,
            spool: Arc::clone(&self.spool),
        })
    }

    /// С этого момента картинки принимаются: подготовка прогона не выгружается.
    pub fn begin(&self) {
        self.spool.begin();
    }

    /// Дожидается всех записей и раскладывает файлы. Звать после остановки приложения: тогда оба журнала полны.
    ///
    /// # Errors
    /// [`ExportError`]: запись, разбор журналов или PNG.
    pub fn finish(self, run_dir: &Path) -> Result<ExportReport, ExportError> {
        let pictures = self.spool.finish()?;
        finalize::finalize(finalize::FinalizeInput {
            run_dir,
            directory: &self.directory,
            selection: &self.selection,
            format: self.format,
            first_scene_ns: self.first_scene_ns,
            png_threads: self.png_threads,
            pictures,
        })
    }
}

struct FrameWatch {
    human: Arc<dyn HumanInput>,
    spool: Arc<PictureSpool>,
}

impl HumanInput for FrameWatch {
    fn act_before(&self, upcoming: MaterialFrame) -> usize {
        self.spool.reached(upcoming.index);
        self.human.act_before(upcoming)
    }
}

/// Номера материала, попавшие в множество, — для отчёта о пропавших.
fn listed(selection: &ExportSelection) -> Option<&BTreeSet<u64>> {
    match selection {
        ExportSelection::All => None,
        ExportSelection::Listed(frames) => Some(frames),
    }
}
