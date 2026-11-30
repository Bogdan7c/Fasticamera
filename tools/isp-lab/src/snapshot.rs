//! Снимок вида без окна (`--snapshot <out.png>`): движок открывает серию, обрабатывает кадр, собирает картинку тем
//! же путём `compose`, что и для окна, и пишет её в PNG рядом с текстом (`<out>.txt`: факты кадра и числа
//! «Совмещения»). Нужен агенту и скриптам: посмотреть вид, не открывая окно на экране владельца.
//!
//! Картинка берётся из снимка движка (`EngineSnapshot::picture`) — тот же RGBA8, что окно кладёт в текстуру;
//! вид выставляется так, как его выставило бы окно при запуске (вписать, поворот «как на экране телефона»).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::LabConfig;
use crate::engine::EngineHandle;
use crate::engine::api::{Comparison, EngineCommand, EngineSnapshot, ScopesTarget};
use crate::playback::PlaybackCommand;
use crate::png_writer::{PngError, encode_rgba8};
use crate::ui::{snapshot_comparison, snapshot_text};
use crate::view::{PixelExtent, ViewTransform};

/// Сколько ждать движок на каждый шаг снимка (открытие серии, кадр 12 Мп, перемотка).
const STEP_TIMEOUT: Duration = Duration::from_secs(120);
/// Как часто смотреть на снимок движка.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Снимок не получился.
#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    /// Не задана серия (`--open`).
    #[error("для снимка нужна серия: --open <каталог серии>")]
    NoSeries,
    /// Движок не запустился.
    #[error(transparent)]
    Engine(#[from] crate::engine::EngineStartError),
    /// Движок сообщил ошибку.
    #[error("движок: {0}")]
    EngineFailed(String),
    /// Не дождались состояния.
    #[error("не дождались: {0}")]
    TimedOut(&'static str),
    /// PNG не закодировался.
    #[error(transparent)]
    Png(#[from] PngError),
    /// Файл не записался.
    #[error("запись {path}: {source}")]
    Write {
        /// Файл.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
}

/// Что снимать.
#[derive(Debug, Clone)]
pub struct SnapshotJob {
    /// Каталог серии.
    pub series: PathBuf,
    /// Сравнение (вид).
    pub comparison: Comparison,
    /// Размер картинки.
    pub size: PixelExtent,
    /// Кадр (`None` — первый).
    pub frame: Option<u64>,
}

/// Снимает вид по настройкам запуска и пишет файлы. `Ok(false)`-подобных исходов нет: любая беда — ошибка.
pub fn run(config: &LabConfig) -> Result<(), SnapshotError> {
    let Some(output) = &config.snapshot else {
        return Ok(());
    };
    let series = config.open_series.clone().ok_or(SnapshotError::NoSeries)?;
    let job = SnapshotJob {
        series,
        comparison: snapshot_comparison(config.start.view),
        size: config.snapshot_size,
        frame: config.start.frame,
    };
    let engine = EngineHandle::spawn(config.clone(), Box::new(|| {}))?;
    let snapshot = capture(&engine, &job)?;
    write_files(output, &snapshot)
}

/// Просит у движка вид и ждёт картинку нужного кадра.
pub fn capture(engine: &EngineHandle, job: &SnapshotJob) -> Result<EngineSnapshot, SnapshotError> {
    engine.send(EngineCommand::SetViewport(job.size));
    // Приборы для снимка не нужны: лишняя цепочка ISP на кадр.
    engine.send(EngineCommand::SetScopes(ScopesTarget::Off));
    engine.send(EngineCommand::SetComparison(job.comparison));
    engine.send(EngineCommand::OpenSeries(job.series.clone()));
    let opened = wait_until(
        engine,
        "открытия серии и первого кадра",
        |snapshot| snapshot.series.is_some() && snapshot.frame.is_some() && snapshot.picture.is_some(),
    )?;
    // Вид как в окне при запуске: вписать кадр, повернуть «как на экране телефона».
    let (Some(frame_extent), Some(series)) = (opened.frame_extent, &opened.series) else {
        return Err(SnapshotError::EngineFailed(
            "серия открыта без размера кадра".to_owned(),
        ));
    };
    engine.send(EngineCommand::SetView(ViewTransform::fit_rotated(
        frame_extent,
        series.upright_rotation,
    )));
    let target = job.frame.unwrap_or(0);
    if target != 0 {
        engine.send(EngineCommand::Playback(PlaybackCommand::Seek(target)));
    }
    let seen_generation = opened.picture.as_ref().map_or(0, |picture| picture.generation);
    let alignment_shown = [job.comparison.left, job.comparison.right]
        .iter()
        .any(|source| source.alignment_display().is_some());
    wait_until(engine, "кадра и картинки вида", |snapshot| {
        snapshot.frame.as_ref().is_some_and(|frame| frame.index == target)
            && snapshot
                .picture
                .as_ref()
                .is_some_and(|picture| picture.generation > seen_generation && picture.extent == job.size)
            && (!alignment_shown
                || snapshot
                    .alignment
                    .as_ref()
                    .is_some_and(|report| report.frame_index == target))
    })
}

fn wait_until(
    engine: &EngineHandle,
    what: &'static str,
    mut condition: impl FnMut(&EngineSnapshot) -> bool,
) -> Result<EngineSnapshot, SnapshotError> {
    let deadline = Instant::now() + STEP_TIMEOUT;
    loop {
        let snapshot = engine.snapshot();
        if let Some(error) = &snapshot.error {
            return Err(SnapshotError::EngineFailed(error.clone()));
        }
        if condition(&snapshot) {
            return Ok(snapshot);
        }
        if Instant::now() >= deadline {
            return Err(SnapshotError::TimedOut(what));
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

/// Пишет PNG и `<out>.txt` (имя файла с добавленным `.txt`).
pub fn write_files(output: &Path, snapshot: &EngineSnapshot) -> Result<(), SnapshotError> {
    let picture = snapshot
        .picture
        .as_ref()
        .ok_or_else(|| SnapshotError::EngineFailed("кадр обработан без картинки".to_owned()))?;
    let png = encode_rgba8(picture.extent.width, picture.extent.height, &picture.rgba8)?;
    write(output, &png)?;
    let mut text_path = output.as_os_str().to_owned();
    text_path.push(".txt");
    write(Path::new(&text_path), snapshot_text(snapshot).as_bytes())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), SnapshotError> {
    std::fs::write(path, bytes).map_err(|source| SnapshotError::Write {
        path: path.to_owned(),
        source,
    })
}
