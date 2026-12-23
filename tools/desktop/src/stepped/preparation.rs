//! Подготовка прогона на стоящем материале: настройки агента, режим, прошлое сцены, журнал и запись видео.
//!
//! Порядок важен. Правки агента — до входа в режим, чтобы видеопуть взводился один раз и сразу с ними. Прошлое сцены
//! (всё, что человек сделал до отрезка) — после входа: часть действий принимает только экран нужного режима. Журнал —
//! до записи: он обещает ей своё место.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use camera_source::stepping::{PhoneTempoRelease, UpcomingFrame};
use desktop_platform::stepping::{DriverError, StepDriver};
use fasticamera::scene_replay::{
    ActionOutcome, EndOutcome, Readiness, RecordOrigin, RunCloseOutcome, RunDirector, RunJournalError, RunMode,
    RunOpenOutcome,
};

use super::args::{PlayArgs, SettingOverride, VideoRecord};
use super::human::SceneHuman;
use super::session::StepSession;

/// Журнал приложения в папке прогона.
pub const RUN_JOURNAL_FILE_NAME: &str = "run.journal.jsonl";

/// Почему подготовка или конец прогона не удались.
#[derive(Debug, thiserror::Error)]
pub enum PreparationError {
    /// Водитель остановился.
    #[error(transparent)]
    Driver(#[from] DriverError),
    /// Приложение отказалось от правки агента.
    #[error("настройка {path} не принята: {reason}")]
    Setting {
        /// Путь настройки.
        path: String,
        /// Причина.
        reason: String,
    },
    /// Приложение не пришло к готовности.
    #[error("за {limit:?} времени сцены приложение не дождалось: {what}")]
    NotReady {
        /// Чего ждали.
        what: String,
        /// Предел.
        limit: Duration,
    },
    /// Журнал не начат.
    #[error("журнал прогона не начат: {0}")]
    Journal(#[from] RunJournalError),
    /// Место журнала занято или файл не открылся.
    #[error("журнал прогона не открыт: {0:?}")]
    JournalNotOpened(RunOpenOutcome),
    /// Журнал закрылся не полностью: сравнивать по нему нельзя.
    #[error("журнал прогона не закрыт: {0:?}")]
    JournalNotClosed(RunCloseOutcome),
    /// Запись видео.
    #[error("запись видео: {0}")]
    Record(String),
}

/// Готовит приложение к материалу. Часы идут, вместо кадров сцены подаётся её первый кадр отрезка.
///
/// # Errors
/// [`PreparationError`].
pub fn prepare(
    session: &mut StepSession,
    args: &PlayArgs,
    human: &Arc<SceneHuman>,
    run_dir: &Path,
    limit: Duration,
) -> Result<(), PreparationError> {
    let director = session.app().run_director();
    for setting in &args.overrides {
        override_setting(&mut session.driver, &director, setting)?;
    }
    let mode = args.mode;
    let entering = director.clone();
    step_until(&mut session.driver, limit, move || match entering.enter_mode(mode) {
        ActionOutcome::Applied => Ok(()),
        ActionOutcome::Refused { reason } | ActionOutcome::NotRepeatable { reason } => Err(reason),
    })?;
    wait_ready(&mut session.driver, &director, limit)?;

    let feed = Arc::clone(&session.feed);
    let mut first_scene_ns = 0;
    step_until(&mut session.driver, limit, || match feed.upcoming() {
        UpcomingFrame::Due { frame, .. } => {
            first_scene_ns = frame.scene_ns;
            Ok(())
        }
        _ => Err("первый кадр отрезка".to_owned()),
    })?;
    let past = Arc::clone(human);
    let acted = session
        .driver
        .run_job("scene-past", move || past.catch_up(first_scene_ns))?;
    if acted > 0 {
        wait_ready(&mut session.driver, &director, limit)?;
    }

    let journal_path = run_dir.join(RUN_JOURNAL_FILE_NAME);
    // Запись «как в сцене» может не включаться вовсе: журнал прогона тогда не ждёт её, а идёт с начала сцены.
    let opened = match args.record {
        VideoRecord::WholeRun => director.begin_run_journal(&journal_path, args.layers)?,
        VideoRecord::AsInScene => director.begin_scene_journal(&journal_path, args.layers)?,
    };
    if !matches!(opened, RunOpenOutcome::Opened { .. } | RunOpenOutcome::Reserved { .. }) {
        return Err(PreparationError::JournalNotOpened(opened));
    }
    if args.mode == RunMode::Video && args.record == VideoRecord::WholeRun {
        let outcome = session
            .driver
            .run_job("record-start", move || director.start_video_record(RecordOrigin::Agent))?;
        accepted(outcome).map_err(PreparationError::Record)?;
    }
    Ok(())
}

/// Правка настройки поверх записанной.
///
/// # Errors
/// [`PreparationError`]: водитель остановился или настройка не принята.
pub fn override_setting(
    driver: &mut StepDriver,
    director: &RunDirector,
    setting: &SettingOverride,
) -> Result<(), PreparationError> {
    let (director, wanted) = (director.clone(), setting.clone());
    let outcome = driver.run_job("setting", move || director.override_setting(&wanted.path, wanted.value))?;
    accepted(outcome).map_err(|reason| PreparationError::Setting {
        path: setting.path.clone(),
        reason,
    })
}

/// Материал кончился: доводит запись видео до файла и закрывает журнал.
///
/// # Errors
/// [`PreparationError`].
pub fn conclude(session: &mut StepSession, last_ticks: u32) -> Result<(), PreparationError> {
    // Последний кадр показывается тиком после себя: без этих тиков прогон кончался бы, не дорисовав его.
    for _ in 0..last_ticks {
        session.driver.step_tick()?;
    }
    let director = session.app().run_director();
    let stopping = director.clone();
    let stopped = session.driver.run_job("record-stop", move || {
        stopping.stop_video_record_if_running(RecordOrigin::Agent)
    })?;
    accepted(stopped).map_err(PreparationError::Record)?;
    // Темп телефона: стоп уже довёл хвост до файла, и кадров, которых ждут придержанные ответы, не будет. Им нужны
    // ещё тики, чтобы приложение их забрало. У прогона «ровно» здесь не происходит ничего.
    if session.feed.release_phone_tempo() == PhoneTempoRelease::Released {
        for _ in 0..last_ticks {
            session.driver.step_tick()?;
        }
    }
    match session
        .driver
        .run_job("journal-end", move || director.end_run_journal())?
    {
        RunCloseOutcome::Closed(EndOutcome::Finished(_)) => Ok(()),
        // Запись «как в сцене», а в отрезке её не включали: журналу видео неоткуда взяться.
        RunCloseOutcome::NeverWritten => Ok(()),
        other => Err(PreparationError::JournalNotClosed(other)),
    }
}

fn accepted(outcome: ActionOutcome) -> Result<(), String> {
    match outcome {
        ActionOutcome::Applied => Ok(()),
        ActionOutcome::Refused { reason } | ActionOutcome::NotRepeatable { reason } => Err(reason),
    }
}

fn wait_ready(driver: &mut StepDriver, director: &RunDirector, limit: Duration) -> Result<(), PreparationError> {
    step_until(driver, limit, || match director.is_ready() {
        Readiness::Ready => Ok(()),
        Readiness::Waiting { what } => Err(what.to_owned()),
    })
}

/// Шагает, пока `reached` не ответит `Ok`; `Err` называет, чего не хватает. Спрашивает между шагами, когда потоки
/// приложения стоят.
fn step_until(
    driver: &mut StepDriver,
    limit: Duration,
    mut reached: impl FnMut() -> Result<(), String>,
) -> Result<(), PreparationError> {
    let started = driver.now()?;
    while let Err(what) = reached() {
        if driver.now()?.saturating_duration_since(started) > limit {
            return Err(PreparationError::NotReady { what, limit });
        }
        driver.step()?;
    }
    Ok(())
}
