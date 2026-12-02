//! Снимок вида без окна (`--snapshot <out.png>`): движок открывает серию, обрабатывает кадр, собирает картинку тем
//! же путём `compose`, что и для окна, и пишет её в PNG рядом с текстом (`<out>.txt`: факты кадра и числа
//! «Совмещения»). Нужен агенту и скриптам: посмотреть вид, не открывая окно на экране владельца.
//!
//! Картинка берётся из снимка движка (`EngineSnapshot::picture`) — тот же RGBA8, что окно кладёт в текстуру;
//! вид выставляется так, как его выставило бы окно при запуске (вписать, поворот «как на экране телефона»).
//!
//! Как окно при запуске, снимок принимает путь ISP (`--start-path`) и набор A из каталога наборов
//! (`--start-set-a`). Текст снимка называет исходы стадий и скорость обработки кадров снимка (разбег памяти стадий
//! `--warmup-frames` и показанный кадр, с чтением с диска).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::config::LabConfig;
use crate::engine::EngineHandle;
use crate::engine::api::{Comparison, EngineCommand, EngineSnapshot, IspPath, LabDemosaic, ScopesTarget, SettingsSlot};
use crate::engine::measure_api::{MeasureRequest, MeasuresState};
use crate::playback::PlaybackCommand;
use crate::png_writer::{PngError, encode_rgba8};
use crate::ui::{ProcessingSpeed, SettingsFileError, SnapshotRun, load_settings, snapshot_comparison, snapshot_text};
use crate::view::{PixelExtent, ViewTransform, Zoom};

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
    /// Набор A не загрузился (`--start-set-a`).
    #[error("набор A: {0}")]
    SetA(#[from] SettingsFileError),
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
    /// Увеличение снимка в процентах (`None` — «вписать кадр»).
    pub zoom: Option<u32>,
    /// Центр снимка в пикселях кадра (`None` — середина кадра).
    pub center: Option<[f64; 2]>,
    /// Кадр (`None` — первый).
    pub frame: Option<u64>,
    /// Путь ISP.
    pub path: IspPath,
    /// Набор A (`None` — умолчания: все стадии выключены).
    pub set_a: Option<lab_stages::SettingsSet>,
    /// Набор B (`None` — умолчания: все стадии выключены).
    pub set_b: Option<lab_stages::SettingsSet>,
    /// Демозаик стороны A.
    pub demosaic_a: LabDemosaic,
    /// Демозаик стороны B.
    pub demosaic_b: LabDemosaic,
    /// Кадров разбега памяти стадий перед показанным (как у движка, для строки скорости).
    pub warmup_frames: u64,
    /// Посчитать меры шумодава (`--run-measures`) и включить таблицу мер в `.txt`.
    pub run_measures: bool,
}

/// Снимает вид по настройкам запуска и пишет файлы. `Ok(false)`-подобных исходов нет: любая беда — ошибка.
pub fn run(config: &LabConfig) -> Result<(), SnapshotError> {
    let Some(output) = &config.snapshot else {
        return Ok(());
    };
    let series = config.open_series.clone().ok_or(SnapshotError::NoSeries)?;
    let set_a = match &config.start.set_a_file {
        Some(name) => Some(load_settings(
            &config.settings_dir,
            name,
            &lab_stages::StageRegistry::builtin(),
        )?),
        None => None,
    };
    let set_b = match &config.start.set_b_file {
        Some(name) => Some(load_settings(
            &config.settings_dir,
            name,
            &lab_stages::StageRegistry::builtin(),
        )?),
        None => None,
    };
    let job = SnapshotJob {
        series,
        comparison: snapshot_comparison(config.start.view),
        size: config.snapshot_size,
        zoom: config.snapshot_zoom,
        center: config.snapshot_center,
        frame: config.start.frame,
        path: crate::ui::start_isp_path(config.start.path),
        set_a,
        set_b,
        demosaic_a: config.start.demosaic_a,
        demosaic_b: config.start.demosaic_b,
        warmup_frames: config.pause_warmup_frames,
        run_measures: config.start.run_measures,
    };
    let engine = EngineHandle::spawn(config.clone(), Box::new(|| {}))?;
    let (snapshot, speed) = capture(&engine, &job)?;
    let run = SnapshotRun {
        comparison: job.comparison,
        speed: Some(speed),
    };
    write_files(output, &snapshot, &run)
}

/// Просит у движка вид и ждёт картинку нужного кадра. Вместе со снимком — скорость обработки кадра снимка (от
/// просьбы показать кадр до картинки).
pub fn capture(engine: &EngineHandle, job: &SnapshotJob) -> Result<(EngineSnapshot, ProcessingSpeed), SnapshotError> {
    engine.send(EngineCommand::SetViewport(job.size));
    // Приборы для снимка не нужны: лишняя цепочка ISP на кадр.
    engine.send(EngineCommand::SetScopes(ScopesTarget::Off));
    engine.send(EngineCommand::SetPath(job.path));
    if let Some(settings) = &job.set_a {
        engine.send(EngineCommand::SetSettings {
            slot: SettingsSlot::A,
            settings: settings.clone(),
        });
    }
    if let Some(settings) = &job.set_b {
        engine.send(EngineCommand::SetSettings {
            slot: SettingsSlot::B,
            settings: settings.clone(),
        });
    }
    engine.send(EngineCommand::SetDemosaic {
        slot: SettingsSlot::A,
        demosaic: job.demosaic_a,
    });
    engine.send(EngineCommand::SetDemosaic {
        slot: SettingsSlot::B,
        demosaic: job.demosaic_b,
    });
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
    let mut view = ViewTransform::fit_rotated(frame_extent, series.upright_rotation);
    if let Some(percent) = job.zoom {
        view.zoom = Zoom::percent(percent);
    }
    if let Some(center) = job.center {
        view.center = center;
    }
    engine.send(EngineCommand::SetView(view));
    let target = job.frame.unwrap_or(0);
    let started = Instant::now();
    if target != 0 {
        engine.send(EngineCommand::Playback(PlaybackCommand::Seek(target)));
    }
    let seen_generation = opened.picture.as_ref().map_or(0, |picture| picture.generation);
    let alignment_shown = [job.comparison.left, job.comparison.right]
        .iter()
        .any(|source| source.alignment_display().is_some());
    let shown = wait_until(engine, "кадра и картинки вида", |snapshot| {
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
    })?;
    // Перемотка на кадр N пересчитывает разбег (до `warmup_frames` кадров перед N) и сам кадр; первый кадр серии
    // — только он (и он уже был при открытии: тогда время — пересборка картинки).
    let frames = if target == 0 {
        1
    } else {
        target.min(job.warmup_frames) + 1
    };
    let speed = ProcessingSpeed {
        frames,
        seconds: started.elapsed().as_secs_f64(),
    };
    let final_snapshot = if job.run_measures {
        engine.send(EngineCommand::StartMeasures(MeasureRequest::default()));
        wait_until(engine, "расчёта мер шумодава", |s| {
            matches!(s.measures, MeasuresState::Finished(_) | MeasuresState::Failed(_))
        })?
    } else {
        shown
    };
    Ok((final_snapshot, speed))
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
pub fn write_files(output: &Path, snapshot: &EngineSnapshot, run: &SnapshotRun) -> Result<(), SnapshotError> {
    let picture = snapshot
        .picture
        .as_ref()
        .ok_or_else(|| SnapshotError::EngineFailed("кадр обработан без картинки".to_owned()))?;
    let png = encode_rgba8(picture.extent.width, picture.extent.height, &picture.rgba8)?;
    write(output, &png)?;
    let mut text_path = output.as_os_str().to_owned();
    text_path.push(".txt");
    write(Path::new(&text_path), snapshot_text(snapshot, run).as_bytes())
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), SnapshotError> {
    std::fs::write(path, bytes).map_err(|source| SnapshotError::Write {
        path: path.to_owned(),
        source,
    })
}
