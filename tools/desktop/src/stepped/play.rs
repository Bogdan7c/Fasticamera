//! Команда `play`: сыграть сцену пошагово и сложить всё о прогоне в его папку.
//!
//! Порядок: папка прогона и отпечаток → приложение под водителем → подготовка на стоящем материале → материал кадр за
//! кадром → остановка → итог (`summary.json`, он же ответ команды).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use desktop_platform::app::launch::BUILD_REVISION;
use desktop_platform::stepping::{DriverError, StepOutcome, StepTotals};
use desktop_platform::storage::{DataRoot, DesktopDirectories, StorageError};
use fasticamera::scene_replay::{HumanAction, RunMode};
use replay_camera::device::{PlanError, VirtualDevicePlan};
use serde::Serialize;
use serde_json::json;
use shell_contract::answer_schedule::PhoneTempoReport;

use super::args::{PlayArgs, RecordedActions, ReferenceFrames, VideoRecord};
use super::export::request::ExportRequest;
use super::export::{ExportError, ExportReport, FrameExport};
use super::human::{HumanError, RepeatedAction, SceneHuman, recorded_actions};
use super::preparation::{PreparationError, conclude, prepare};
use super::reference_dump::{ReferenceDump, ReferenceDumpError, ReferenceDumpReport};
use super::session::{SessionError, SessionSettings, StepSession};
use super::sums_file::SumCounts;
use crate::cli::SceneSelection;
use crate::compare::{FINGERPRINT_FILE_NAME, RunFingerprint};
use crate::scene_color::declared_color_name;
use crate::simulator::plan::resolve_scene;
use crate::simulator::settings::{SettingsError, ToolConfig};

/// Имя файла итога в папке прогона.
pub const SUMMARY_FILE_NAME: &str = "summary.json";

/// Почему прогон не состоялся.
#[derive(Debug, thiserror::Error)]
pub enum PlayError {
    /// Приложение или источник.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// Водитель остановился посреди сцены.
    #[error(transparent)]
    Driver(#[from] DriverError),
    /// Конфиг инструмента.
    #[error(transparent)]
    Settings(#[from] SettingsError),
    /// Файл виртуального устройства.
    #[error(transparent)]
    Plan(#[from] PlanError),
    /// Папка данных настольной сборки.
    #[error(transparent)]
    Storage(#[from] StorageError),
    /// Файл прогона не записан.
    #[error("файл прогона {path}: {source}")]
    RunFile {
        /// Путь.
        path: PathBuf,
        /// Причина.
        source: std::io::Error,
    },
    /// Приложение не подготовилось к сцене или не закончило прогон.
    #[error(transparent)]
    Preparation(#[from] PreparationError),
    /// Действия человека сцены не прочитались.
    #[error("действия сцены: {0}")]
    Actions(#[from] HumanError),
    /// Суммы кадров записались не все: такой прогон сравнивать нельзя.
    #[error("суммы кадров не записаны: {0}")]
    Sums(String),
    /// Кадры на метках эталонов телефона не сняты.
    #[error("кадры эталонов: {0}")]
    ReferenceFrames(#[from] ReferenceDumpError),
    /// Кадры не выгружены.
    #[error(transparent)]
    FrameExport(#[from] ExportError),
    /// Просят выгрузить кадры записи, а запись в этом прогоне включить некому.
    #[error(
        "выгрузить нечего: запись видео в прогоне не включится (--record scene, а среди повторяемых действий нет \
         «старт записи»)"
    )]
    NothingRecords,
}

/// Итог прогона.
#[derive(Debug, Clone, Serialize)]
pub struct PlaySummary {
    /// Папка прогона.
    pub run_dir: PathBuf,
    /// Что сделал водитель, пока шёл материал.
    pub steps: StepCounts,
    /// Повторённые действия человека сцены: на каком кадре и приняло ли их приложение.
    pub actions: Vec<RepeatedAction>,
    /// Сколько картинок посчитано.
    pub pictures: SumCounts,
    /// Время: подготовка, материал и скорость.
    pub speed: PlaySpeed,
    /// Что прошло не штатно при остановке.
    pub stop_problems: Vec<String>,
    /// Кадры на метках эталонов телефона; `null` — не просили или в сцене эталонов нет.
    pub reference_frames: Option<ReferenceDumpReport>,
    /// Что сделал темп «как на телефоне»; `null` — прогон шёл «ровно».
    pub phone_tempo: Option<PhoneTempoReport>,
    /// Выгрузка кадров без потерь; `null` — не просили.
    pub frame_export: Option<ExportReport>,
}

/// Кто будет нажимать в прогоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunLead {
    /// Только записанные действия сцены.
    Script,
    /// Ещё и агент: он может включить запись сам.
    Agent,
}

/// Счётчики водителя в итоге.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct StepCounts {
    /// Кадров подано.
    pub frames: u64,
    /// Кадров не прочиталось.
    pub unreadable: u64,
    /// Кадров ушло в остановленную камеру.
    pub lost: u64,
    /// Тиков экрана.
    pub ticks: u64,
    /// Сколько раз кадр ждал места.
    pub waits_for_room: u64,
    /// Действий человека повторено.
    pub human_actions: u64,
}

impl From<StepTotals> for StepCounts {
    fn from(totals: StepTotals) -> Self {
        Self {
            frames: totals.frames,
            unreadable: totals.unreadable,
            lost: totals.lost,
            ticks: totals.ticks,
            waits_for_room: totals.waits_for_room,
            human_actions: totals.human_actions,
        }
    }
}

/// Сколько прогон занял настоящего времени.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct PlaySpeed {
    /// Запуск и подготовка, секунд.
    pub preparation_s: f64,
    /// Материал, секунд.
    pub material_s: f64,
    /// Кадров сцены в секунду настоящего времени; `null` — материал не играли.
    pub frames_per_second: Option<f64>,
}

/// Подготовленный прогон: приложение вошло в нужный режим, материал ещё не начат.
pub struct PreparedRun {
    /// Приложение под водителем.
    pub session: StepSession,
    /// Папка прогона.
    pub run_dir: PathBuf,
    human: Arc<SceneHuman>,
    ticks_after_material: u32,
    preparation: Duration,
    /// Сколько настоящего времени ушло на шаги материала (без пауз между командами агента).
    material: Duration,
    mode: RunMode,
    reference_dump: Option<ReferenceDump>,
    frame_export: Option<FrameExport>,
}

impl PreparedRun {
    /// Заводит папку прогона, запускает приложение и пишет отпечаток.
    ///
    /// # Errors
    /// [`PlayError`].
    pub fn prepare(args: &PlayArgs, lead: RunLead) -> Result<Self, PlayError> {
        let started = Instant::now();
        let config = ToolConfig::load(&args.tool_config_path)?;
        let plan = resolve_plan(args, &config)?;
        let run_dir = run_dir(args)?;
        // Нечитаемая сцена видна сразу, а не после сборки приложения.
        let actions = recorded_actions(&plan.scene, &args.actions, args.record)?;
        let frame_export = match &args.export {
            ExportRequest::Off => None,
            ExportRequest::Frames { picks, format } => {
                let records = args.record == VideoRecord::WholeRun
                    || lead == RunLead::Agent
                    || actions.iter().any(|action| action.action == HumanAction::RecordStart);
                if !records {
                    return Err(PlayError::NothingRecords);
                }
                Some(FrameExport::open(
                    picks,
                    *format,
                    &plan.scene,
                    &run_dir,
                    config.frame_export,
                )?)
            }
        };
        let mut session = StepSession::start(&SessionSettings {
            plan: &plan,
            segment: args.segment,
            run_dir: &run_dir,
            config_path: &args.config_path,
            screen_profile_path: &args.screen_profile_path,
            recorder_config_path: &args.recorder_config_path,
            stepping: config.stepping,
            read_delay: args.read_delay,
            tempo: args.tempo,
            export: frame_export.as_ref(),
        })?;
        let mut run_fingerprint = fingerprint(args, &plan, &config);
        // Цвет экрана входит в отпечаток, только когда задан сценой: у сцен без записи отпечаток прежний.
        if let Some(name) = declared_color_name(session.color_report()) {
            run_fingerprint.settings["screen_color"] = json!(name);
        }
        write_json(&run_dir.join(FINGERPRINT_FILE_NAME), &run_fingerprint)?;
        let human = SceneHuman::new(session.app().human_actions(), actions);
        prepare(
            &mut session,
            args,
            &human,
            &run_dir,
            config.stepping.longest_preparation(),
        )?;
        session.driver.let_act(match &frame_export {
            Some(export) => export.watch(Arc::clone(&human) as _),
            None => Arc::clone(&human) as _,
        });
        session.driver.restart_totals();
        session.driver.set_pace(args.pace);
        session.sums.begin();
        if let Some(export) = &frame_export {
            export.begin();
        }
        // До первого кадра материала: иначе эталон на нём уже прошёл бы мимо.
        let reference_dump = match args.reference_frames {
            ReferenceFrames::Off => None,
            ReferenceFrames::LikeScene => ReferenceDump::open(
                &plan.scene,
                &run_dir,
                Arc::clone(&session.feed),
                session.app().reference_frames(),
            )?,
        };
        session.feed.begin_material();
        Ok(Self {
            session,
            run_dir,
            human,
            ticks_after_material: config.stepping.ticks_after_material.get(),
            preparation: started.elapsed(),
            material: Duration::ZERO,
            mode: args.mode,
            reference_dump,
            frame_export,
        })
    }

    /// Шагает, пока `enough` не скажет «хватит» или материал не кончится. Отвечает, чем кончился последний шаг.
    ///
    /// # Errors
    /// Водитель остановился.
    pub fn play_until(
        &mut self,
        mut enough: impl FnMut(StepOutcome, StepTotals) -> bool,
    ) -> Result<StepOutcome, PlayError> {
        let started = Instant::now();
        let outcome = loop {
            let outcome = self.session.driver.step()?;
            if outcome == StepOutcome::Finished || enough(outcome, self.session.driver.totals()) {
                break outcome;
            }
        };
        self.material += started.elapsed();
        Ok(outcome)
    }

    /// Останавливает приложение и пишет итог.
    ///
    /// # Errors
    /// [`PlayError`]: остановка или запись не удались.
    pub fn finish(mut self) -> Result<PlaySummary, PlayError> {
        self.session.driver.stop_acting();
        conclude(&mut self.session, self.ticks_after_material)?;
        // Тики после материала уже забрали итоги последних шагов.
        let reference_frames = self.reference_dump.take().map(ReferenceDump::finish).transpose()?;
        let steps = StepCounts::from(self.session.driver.totals());
        let pictures = self.session.sums.finish().map_err(PlayError::Sums)?;
        let phone_tempo = phone_tempo_report(&self.session, self.mode);
        let stop_problems = self.session.stop()?;
        // Только после остановки: журнал подачи и журнал приложения дописаны.
        let frame_export = self
            .frame_export
            .take()
            .map(|export| export.finish(&self.run_dir))
            .transpose()?;
        #[expect(
            clippy::cast_precision_loss,
            reason = "кадров в сцене тысячи: точность f64 с запасом"
        )]
        let frames = steps.frames as f64;
        let summary = PlaySummary {
            steps,
            actions: self.human.report(),
            pictures,
            speed: PlaySpeed {
                preparation_s: self.preparation.as_secs_f64(),
                material_s: self.material.as_secs_f64(),
                frames_per_second: (!self.material.is_zero()).then(|| frames / self.material.as_secs_f64()),
            },
            stop_problems,
            reference_frames,
            phone_tempo,
            frame_export,
            run_dir: self.run_dir,
        };
        write_json(&summary.run_dir.join(SUMMARY_FILE_NAME), &summary)?;
        Ok(summary)
    }
}

/// Играет сцену целиком и пишет папку прогона.
///
/// # Errors
/// [`PlayError`].
pub fn play(args: &PlayArgs) -> Result<PlaySummary, PlayError> {
    let mut run = PreparedRun::prepare(args, RunLead::Script)?;
    run.play_until(|_, _| false)?;
    run.finish()
}

/// Итоги темпа телефона вместе с тем, чего он в этом прогоне не повторил.
fn phone_tempo_report(session: &StepSession, mode: RunMode) -> Option<PhoneTempoReport> {
    let mut report = session.feed.phone_tempo_report()?;
    if mode == RunMode::Photo {
        report.notes.push(
            "темп телефона повторяется только для видеопути: в фото-режиме ответы видеокарты учтены без него"
                .to_owned(),
        );
    }
    Some(report)
}

fn resolve_plan(args: &PlayArgs, config: &ToolConfig) -> Result<VirtualDevicePlan, PlayError> {
    match &args.selection {
        SceneSelection::DeviceFile(file) => Ok(VirtualDevicePlan::load(file)?),
        SceneSelection::Scene(scene) => {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let root = match &args.scenes_root {
                Some(root) => root.clone(),
                None => config.scenes_root(home.as_deref())?,
            };
            let current_dir = current_dir()?;
            Ok(VirtualDevicePlan::single(resolve_scene(
                &scene.to_string_lossy(),
                &root,
                &current_dir,
            )))
        }
    }
}

/// Папка прогона: названная агентом или новая рядом с обычными запусками.
fn run_dir(args: &PlayArgs) -> Result<PathBuf, PlayError> {
    match &args.run_dir {
        Some(run_dir) => Ok(current_dir()?.join(run_dir)),
        None => Ok(DesktopDirectories::prepare(&DataRoot::Xdg)?.create_run_dir()?),
    }
}

fn current_dir() -> Result<PathBuf, PlayError> {
    std::env::current_dir().map_err(|source| PlayError::RunFile {
        path: PathBuf::from("."),
        source,
    })
}

/// Всё, что задаёт результат. Темп и помехи сюда не входят: на результат они влиять не должны.
fn fingerprint(args: &PlayArgs, plan: &VirtualDevicePlan, config: &ToolConfig) -> RunFingerprint {
    let overrides: Vec<_> = args
        .overrides
        .iter()
        .map(|setting| json!({ "path": setting.path, "value": setting.value }))
        .collect();
    RunFingerprint {
        scene: format!("{} {:?}", plan.scene.display(), args.segment),
        build: BUILD_REVISION.to_owned(),
        settings: json!({
            "mode": format!("{:?}", args.mode),
            "record": match args.record {
                VideoRecord::WholeRun => "whole",
                VideoRecord::AsInScene => "scene",
            },
            "tempo": args.tempo.name(),
            "ticks_after_material": config.stepping.ticks_after_material,
            "overrides": overrides,
            "actions": match &args.actions {
                RecordedActions::All => json!("recorded"),
                RecordedActions::Nobody => json!("none"),
                RecordedActions::Only(kinds) => json!({ "only": kinds }),
                RecordedActions::Except(kinds) => json!({ "without": kinds }),
            },
            "layers": args.layers.names(),
            "free_space_gib": config.stepping.free_space_gib,
            "refresh_millihertz": config.stepping.refresh_millihertz,
            "cameras": plan.cameras.iter().map(|(camera, substitution)| {
                json!({ "camera": camera.as_str(), "scene": substitution.scene })
            }).collect::<Vec<_>>(),
        }),
        pace: Some(format!("{:?}", args.pace)),
    }
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<(), PlayError> {
    let failed = |source| PlayError::RunFile {
        path: path.to_owned(),
        source,
    };
    let mut text = serde_json::to_string_pretty(value).map_err(|error| failed(error.into()))?;
    text.push('\n');
    std::fs::write(path, text).map_err(failed)
}
