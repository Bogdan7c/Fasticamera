//! ПК-платформа целиком: набор частей для `assemble_app` и ручки, по которым тест наблюдает за ними.

use std::path::PathBuf;
use std::sync::Arc;

use camera_core::fake::FakeBackendControl;
use fasticamera::app_assembly::{PerformanceHintSupport, PlatformParts};
use shell_contract::event_queue::{ShellEventSender, ShellQueueConfig, shell_event_channel};
use shell_contract::time_source::SharedTimeSource;

use super::audio_fakes::FakeAudioCaptureService;
use super::calls::CallLog;
use super::camera::{CameraOperator, PcCameraPlatform};
use super::display::{DisplayProbe, PcDisplayPlatform};
use super::hevc::HevcClip;
use super::output::{OutputReader, collecting_output};
use super::recorder::{PcVideoRecorder, RecorderReader};
use super::shell::PcShellPlatform;
use super::still_ports::PcStillPorts;

/// Что задаёт тест при сборке платформы.
pub struct PlatformOptions {
    /// Куда рекордер кладёт файлы записей.
    pub video_output_directory: PathBuf,
    /// HEVC, которым «кодер» кормит муксер.
    pub clip: Arc<HevcClip>,
    /// `Some(причина)` — оболочка отказывается встать.
    pub shell_refusal: Option<String>,
    /// Часы приложения: те же получают подставные камера, кодер и экран (как метки у настоящего HAL).
    pub time: SharedTimeSource,
}

/// Ручки теста: то, что остаётся у него, когда части платформы уходят в сборку.
pub struct PlatformHandles {
    /// Отправитель очереди событий оболочки. Пока он жив, маршрутизатор приложения не кончается.
    pub events: Option<ShellEventSender>,
    pub output: OutputReader,
    pub operator: CameraOperator,
    pub recorder: RecorderReader,
    pub display: DisplayProbe,
    pub calls: CallLog,
}

/// Собирает ПК-платформу. Необязательных частей у неё нет: вторая камера, части RAW-сцены и подсказки
/// производительности отвечают «нет» (так сборка проверяется на платформе без них).
pub fn pc_platform(options: PlatformOptions) -> (PlatformParts, PlatformHandles) {
    let calls = CallLog::default();
    let (events_sender, events_receiver) =
        shell_event_channel(ShellQueueConfig::default()).expect("очередь событий создаётся");
    let (scenario_output, output) = collecting_output();
    let operator = CameraOperator::new(FakeBackendControl::new());
    let recorder = PcVideoRecorder::new(options.clip, options.video_output_directory, Arc::clone(&options.time));
    let recorder_reader = recorder.reader();
    let display = DisplayProbe::default();
    let parts = PlatformParts {
        shell: Box::new(PcShellPlatform {
            events: events_receiver,
            video_recorder: Arc::new(recorder),
            // Микрофон на настоящих часах, как кадры камеры и пакеты кодера стенда: время кусков — от открытия потока
            // (старт записи), темп — реальный. Отсчёт от сборки платформы ставил куски раньше начала видео, и
            // муксер отбрасывал их как `dropped_negative_pts`: под нагрузкой — все, и в файле не было звука.
            microphone: Arc::new(FakeAudioCaptureService::live()),
            time: Arc::clone(&options.time),
            still: PcStillPorts::default(),
            refusal: options.shell_refusal,
            calls: calls.clone(),
        }),
        display: Box::new(PcDisplayPlatform {
            probe: display.clone(),
            calls: calls.clone(),
        }),
        camera: Box::new(PcCameraPlatform {
            operator: operator.clone(),
            calls: calls.clone(),
        }),
        performance_hints: PerformanceHintSupport::Absent,
        scenario_output: Box::new(scenario_output),
        time: options.time,
    };
    (
        parts,
        PlatformHandles {
            events: Some(events_sender),
            output,
            operator,
            recorder: recorder_reader,
            display,
            calls,
        },
    )
}
