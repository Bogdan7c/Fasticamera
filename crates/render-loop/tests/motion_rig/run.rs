//! Прогон «взвод → предыстория → запись → стоп» с известным движением на настоящем бэкенде и настоящем журнале.
//!
//! Один план ([`RunPlan`]) — один прогон: стенд собирается с источником движения по сценарию, видео взводится со
//! стабилизатором нужного режима, идут кадры до записи (предыстория), подключается кодер (старт записи), идут кадры
//! записи, штатный стоп. Итог ([`StabOutcome`]) — файл журнала (разобранный и как текст), диагностика приёмника,
//! все отсчёты, отданные источником, и (по желанию) картинки выхода цепочки по кадрам.

use std::sync::Arc;

use frame_journal::{JournalDesired, JournalLayer, JournalSummaryGrid, LayerSet, SummaryGridSide};
use render_loop::viewfinder::{VideoProbeCommandOutcome, VideoProbeSinkDiagnostics};
use render_loop::vulkan_backend::ViewfinderReadback;
use shell_contract::motion::GyroSample;
use video_stabilization::VideoOrientationHint;

use crate::denoise_rig::FakeMotionSource;
use crate::flight_journal_rig::{JournalFile, JournalProbe};
use crate::lens_flip_rig::BACK_SIZE;
use crate::live_orientation_rig::{Bench, BenchSetup, SpecOptions, stabilized_spec_with};
use crate::motion_rig::scenario::GyroScenario;
use crate::video_path_rig::arm;

/// Сторона сетки зон сводок шейдера: хватает для таблиц `video_warp` (4×4 зоны).
const SUMMARY_GRID_SIDE: u32 = 4;

/// Когда начинается запись журнала относительно кадров стенда.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalStart {
    /// До первого кадра: в файле вся жизнь стабилизатора с создания.
    BeforeFirstFrame,
    /// Запись журнала начинается вместе с подключением кодера; кадры до неё живут в предыстории журнала длиной
    /// `prehistory_ms` (мс, по ЧАСАМ ЖУРНАЛА: кадры стенда идут быстрее реального времени, поэтому предыстория по
    /// возрасту режет их так же, как у телефона режет секунды без записи).
    AtRecordingStart { prehistory_ms: u64 },
}

/// Включён ли слой журнала `stabilization` в прогоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StabilizationLayer {
    On,
    /// Слой выключен: записей стабилизации нет, двойник шейдера искажения не строится (двойники и записи — только при слое).
    Off,
}

/// План прогона.
pub struct RunPlan {
    pub label: &'static str,
    pub scenario: GyroScenario,
    pub spec: SpecOptions,
    /// Сначала взвод с ЭТОЙ спецификацией на столько кадров, потом повторный взвод с `spec` (смена режима до записи).
    pub earlier_arm: Option<(SpecOptions, usize)>,
    /// Слой `stabilization` журнала (по умолчанию включён).
    pub stabilization_layer: StabilizationLayer,
    /// Прочие слои журнала.
    pub extra_layers: LayerSet,
    /// Кадров от взвода до подключения кодера (предыстория).
    pub pre_roll_frames: usize,
    /// Кадров после подключения кодера до стопа.
    pub recorded_frames: usize,
    pub file_orientation: VideoOrientationHint,
    pub journal_start: JournalStart,
    /// Читать ли картинку выхода цепочки после каждого кадра записи.
    pub capture_pictures: bool,
}

impl RunPlan {
    pub fn new(label: &'static str, scenario: GyroScenario, spec: SpecOptions) -> Self {
        Self {
            label,
            scenario,
            spec,
            earlier_arm: None,
            stabilization_layer: StabilizationLayer::On,
            extra_layers: LayerSet::empty(),
            pre_roll_frames: 8,
            recorded_frames: 60,
            file_orientation: spec.orientation,
            journal_start: JournalStart::BeforeFirstFrame,
            capture_pictures: false,
        }
    }
}

/// Картинка выхода цепочки после очередного кадра записи.
pub struct CapturedPicture {
    /// Сколько кадров дошло до видео-ISP к моменту чтения: номер шага видео (с 1), чья картинка прочитана.
    pub rendered_frames: u64,
    pub picture: ViewfinderReadback,
}

/// Итог прогона.
pub struct StabOutcome {
    pub file: JournalFile,
    /// Текст файла журнала как есть.
    pub text: String,
    /// Диагностика приёмника видеопробы после стопа.
    pub diagnostics: VideoProbeSinkDiagnostics,
    /// Все отсчёты, которые источник отдал кольцу (без дыр сценария).
    pub emitted: Vec<GyroSample>,
    pub pictures: Vec<CapturedPicture>,
    pub scenario: GyroScenario,
    /// Сколько кадров дошло до видео-ISP за прогон целиком.
    pub rendered_frames_total: u64,
}

/// Выполняет план. `None` — GPU осознанно пропущен.
pub fn run(plan: RunPlan) -> Option<StabOutcome> {
    let layers = match plan.stabilization_layer {
        StabilizationLayer::On => plan.extra_layers.with(JournalLayer::Stabilization),
        StabilizationLayer::Off => plan.extra_layers,
    };
    let desired = JournalDesired::enabled(layers).with_summary_grid(JournalSummaryGrid::square(
        SummaryGridSide::new(SUMMARY_GRID_SIDE).expect("сторона сетки в пределах журнала"),
    ));
    let mut config = JournalProbe::quick_config();
    let mut probe = match plan.journal_start {
        JournalStart::BeforeFirstFrame => JournalProbe::recording_with(plan.label, desired, config),
        JournalStart::AtRecordingStart { prehistory_ms } => {
            config.prehistory_ms = prehistory_ms;
            JournalProbe::idle_with(plan.label, desired, config)
        }
    };
    let motion = FakeMotionSource::with_script(Arc::new(plan.scenario.clone()));
    let mut bench = Bench::start_with(BenchSetup {
        sensor_size: BACK_SIZE,
        journal: Some(probe.sink()),
        look_ahead_frames: plan.spec.look_ahead_frames,
        motion: Arc::clone(&motion),
    })?;
    if let Some((earlier, frames)) = plan.earlier_arm {
        arm(&mut bench.backend, stabilized_spec_with(earlier));
        bench.drive(frames);
    }
    let spec = stabilized_spec_with(plan.spec);
    arm(&mut bench.backend, spec);
    bench.drive(plan.pre_roll_frames);
    if matches!(plan.journal_start, JournalStart::AtRecordingStart { .. }) {
        probe.begin_recording();
    }
    assert_eq!(
        bench.attach_with_file_orientation(&spec, plan.file_orientation),
        VideoProbeCommandOutcome::Applied,
        "кодер подключился"
    );
    let mut pictures = Vec::new();
    for _ in 0..plan.recorded_frames {
        bench.drive(1);
        if plan.capture_pictures {
            bench.backend.context().wait_idle().expect("GPU простаивает");
            let rendered_frames = bench.probe().unified_frames_rendered;
            if let Some(picture) = bench.backend.read_video_output_image().expect("выход цепочки читается")
            {
                pictures.push(CapturedPicture {
                    rendered_frames,
                    picture,
                });
            }
        }
    }
    bench.stop_normally();
    let diagnostics = bench.probe();
    let rendered_frames_total = diagnostics.unified_frames_rendered;
    bench.finish();
    let emitted = motion.emitted_samples();
    let (file, text) = probe.finish_with_text();
    Some(StabOutcome {
        file,
        text,
        diagnostics,
        emitted,
        pictures,
        scenario: plan.scenario,
        rendered_frames_total,
    })
}
