//! Проигрыватель сцены как источник кадров настольной сборки ([`CameraSource`]).

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use camera_core::backend::{BackendFactory, BackendFailure, CameraBackend};
use camera_source::{
    CameraSource, NoticeBoard, NoticeKind, PlaybackTransport, SourceDescription, SourceDevice, SourceEventListener,
    SourceFrames, SourceServices, SourceSettings, SteppedFeed, StreamHistory,
};
use scene_inputs::SceneStream;
use shell_contract::material_start::MaterialStart;
use shell_contract::time_source::SharedTimeSource;

use crate::backend::ReplayCameraBackend;
use crate::config::ReplayConfig;
use crate::device::{DeviceError, DeviceProblem, VirtualDevice, VirtualDevicePlan};
use crate::journal::{Record, RunJournal};
use crate::material::SceneMaterial;
use crate::playback::stage::{Notices, Stage};
use crate::playback::transport::{SceneTransport, TransportSetup};
use crate::scene_time::SceneTime;
use crate::services::{ReplayServices, ServiceScene, ServicesError};
use crate::stepped::SceneSteppedFeed;
use crate::timeline::PlaybackTimeline;

/// Почему источник не открылся.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error(transparent)]
    Device(#[from] DeviceError),
    #[error("журнал прогона {path} не создаётся: {source}")]
    Journal {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Services(#[from] ServicesError),
}

/// Открывает сцены плана и готовит источник: устройство, журнал прогона, датчики и звук.
pub fn open_scene_source(plan: &VirtualDevicePlan, config: ReplayConfig) -> Result<Arc<dyn CameraSource>, SourceError> {
    Ok(Arc::new(ReplaySceneSource::open(plan, config)?))
}

/// Источник «сцена».
struct ReplaySceneSource {
    device: Arc<VirtualDevice>,
    config: ReplayConfig,
    notices: Notices,
    /// Часы сцены: общие для подачи, датчиков, журнала и приложения.
    time: Arc<SceneTime>,
    timeline: PlaybackTimeline,
    transport: Arc<SceneTransport>,
    services: Arc<ReplayServices>,
    backend_taken: Arc<AtomicBool>,
    /// Первый кадр материала: проигрыватель объявляет, рендер забирает.
    material_start: MaterialStart,
}

impl ReplaySceneSource {
    fn open(plan: &VirtualDevicePlan, config: ReplayConfig) -> Result<Self, SourceError> {
        let device = Arc::new(VirtualDevice::resolve(plan)?);
        let time = SceneTime::standing(
            first_scene_ns(device.primary()),
            config.clock_lead_in,
            config.clock_recheck_step,
        );
        let journal = RunJournal::create(&config.run_journal_path, config.journal_queue_lines, Arc::clone(&time))
            .map_err(|source| SourceError::Journal {
                path: config.run_journal_path.clone(),
                source,
            })?;
        let notices = Notices {
            board: NoticeBoard::default(),
            journal,
        };
        let materials = scenes_of(&device);
        notices.journal.record(&Record::RawScene {
            scenes: materials.iter().map(|material| material.name().0.to_string()).collect(),
            build_revision: config.build_revision.clone(),
            cameras: camera_lines(&device),
        });
        report_problems(&notices, device.problems());

        let timeline = PlaybackTimeline::default();
        let service_scenes: Vec<ServiceScene> = materials
            .iter()
            .map(|material| ServiceScene {
                name: material.name(),
                directory: material.directory().to_owned(),
            })
            .collect();
        let services = ReplayServices::open(
            &service_scenes,
            timeline.clone(),
            notices.board.clone(),
            Arc::clone(&time),
            config.services,
        )?;

        let primary = device.primary();
        let frames_total = primary
            .runs(SceneStream::Main)
            .iter()
            .map(|run| run.frames().count())
            .sum::<usize>();
        let recorded_fps = primary
            .runs(SceneStream::Main)
            .first()
            .map_or(0.0, |run| f64::from(run.recorded_fps()));
        let transport = Arc::new(SceneTransport::new(TransportSetup {
            at_end: config.at_end,
            frames_total: u64::try_from(frames_total).unwrap_or(u64::MAX),
            recorded_fps,
            speed_limits: config.speed_limits.clone(),
            time: Arc::clone(&time),
            journal: notices.journal.clone(),
        }));
        time.unfreeze();
        Ok(Self {
            device,
            config,
            notices,
            time,
            timeline,
            transport,
            services: Arc::new(services),
            backend_taken: Arc::new(AtomicBool::new(false)),
            material_start: MaterialStart::default(),
        })
    }
}

impl CameraSource for ReplaySceneSource {
    fn material_start(&self) -> Option<MaterialStart> {
        Some(self.material_start.clone())
    }

    fn stream_history(&self) -> StreamHistory {
        // Запись начата на идущей камере: автоматика телефона к первому кадру сцены давно устоялась.
        StreamHistory::AlreadyRunning {
            white_transition: self.device.primary().white_transition(),
        }
    }

    fn time(&self) -> SharedTimeSource {
        Arc::clone(&self.time) as SharedTimeSource
    }

    fn describe(&self) -> SourceDescription {
        SourceDescription {
            kind: "raw_scene",
            title: self.device.name().0.to_string(),
            details: camera_lines(&self.device),
        }
    }

    fn device(&self) -> Option<SourceDevice> {
        self.device.primary().device().cloned()
    }

    fn settings(&self) -> Option<SourceSettings> {
        Some(self.device.primary().settings().clone())
    }

    fn services(&self) -> SourceServices {
        self.services.services()
    }

    fn backend(&self, frames: SourceFrames) -> BackendFactory {
        let taken = self.backend_taken.swap(true, Ordering::SeqCst);
        let device = Arc::clone(&self.device);
        let config = self.config.clone();
        let notices = self.notices.clone();
        let time = Arc::clone(&self.time);
        let timeline = self.timeline.clone();
        let transport = Arc::clone(&self.transport);
        let material_start = self.material_start.clone();
        Box::new(move |events| {
            let failure = |detail: String| BackendFailure {
                operation: "replay_backend",
                code: 0,
                detail,
            };
            if taken {
                return Err(failure(
                    "бэкенд сцены уже отдан: второй сборки у источника нет".to_owned(),
                ));
            }
            let SourceFrames {
                primary,
                secondary,
                memory,
            } = frames;
            let stage = Stage::new(config, notices, time, timeline, transport, memory, events)
                .map(|stage| stage.announcing(material_start))
                .map_err(|error| failure(format!("потоки проигрывателя не запустились: {error}")))?;
            let backend: Box<dyn CameraBackend> =
                Box::new(ReplayCameraBackend::new(device, Arc::new(stage), primary, secondary));
            Ok(backend)
        })
    }

    fn start_events(&self, listener: Arc<dyn SourceEventListener>) {
        self.services.start_events(listener);
    }

    fn notices(&self) -> NoticeBoard {
        self.notices.board.clone()
    }

    fn transport(&self) -> Option<Arc<dyn PlaybackTransport>> {
        Some(Arc::clone(&self.transport) as Arc<dyn PlaybackTransport>)
    }

    fn stepped_feed(&self) -> Option<Arc<dyn SteppedFeed>> {
        Some(Arc::new(SceneSteppedFeed {
            device: Arc::clone(&self.device),
            time: Arc::clone(&self.time),
            transport: Arc::clone(&self.transport),
            services: Arc::clone(&self.services),
            timeline: self.timeline.clone(),
            notices: self.notices.clone(),
            backend_taken: Arc::clone(&self.backend_taken),
            clock_lead_in: self.config.clock_lead_in,
        }))
    }
}

/// Метка первого кадра основной сцены: от неё отсчитываются часы прогона.
fn first_scene_ns(material: &SceneMaterial) -> i64 {
    [SceneStream::Main, SceneStream::Secondary]
        .into_iter()
        .find_map(|stream| material.runs(stream).iter().find_map(|run| run.frames().next()))
        .map_or(0, |frame| frame.scene_ns)
}

/// Все сцены устройства без повторов, основная первой.
fn scenes_of(device: &VirtualDevice) -> Vec<Arc<SceneMaterial>> {
    let mut seen = BTreeSet::new();
    std::iter::once(device.primary())
        .chain(device.bindings().map(|(_, binding)| &binding.material))
        .filter(|material| seen.insert(material.directory().to_owned()))
        .cloned()
        .collect()
}

/// «камера 2 ← сцена …» по всем камерам каталога и тем, что без записи.
fn camera_lines(device: &VirtualDevice) -> Vec<String> {
    device
        .catalog()
        .iter()
        .map(|descriptor| match device.binding(&descriptor.id) {
            Some(binding) => format!(
                "камера {} ← сцена {} (камера {})",
                descriptor.id,
                binding.material.name().0,
                binding.source_camera
            ),
            None => format!("камера {} — записи нет", descriptor.id),
        })
        .collect()
}

fn report_problems(notices: &Notices, problems: &[DeviceProblem]) {
    for (number, problem) in problems.iter().enumerate() {
        let kind = match problem {
            DeviceProblem::NoDescription { .. }
            | DeviceProblem::DescriptionUnreadable { .. }
            | DeviceProblem::SourceCameraMissing { .. }
            | DeviceProblem::StreamNotInDescription { .. } => NoticeKind::Unavailable,
            DeviceProblem::DescriptionKey { .. } | DeviceProblem::SceneWarning { .. } => NoticeKind::Mismatch,
        };
        notices.raise(&format!("device.{number:02}"), kind, problem.to_string());
    }
}
