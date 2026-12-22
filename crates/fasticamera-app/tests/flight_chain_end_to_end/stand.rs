//! Стенд сквозной проверки «чёрного ящика» автоматики (flight-recorder 05, пакет P9).
//!
//! НАСТОЯЩИЙ движок камеры (`CameraRuntime` на fake-бэкенде, собранный продуктовым `start_camera_with_links`, наш AE
//! `ExposureControllerKind::Own`) + НАСТОЯЩИЙ рендер (RADV headless, полная validation; видоискатель или шаги видео) на
//! общих ящиках + НАСТОЯЩИЙ журнал (`JournalService` пишет файл) + НАСТОЯЩИЙ `raw-frame-stream` с подключённым журналом
//! (отсюда `camera_frame`, `exposure_frame`, `white_hint`). Тест играет только камеру (сенсор и колбэки бэкенда).
//!
//! # Что стенд делает вместо камеры
//! Каждый кадр стенд снимает повторяющийся запрос, стоящий у fake-бэкенда (номер, выдержка, ISO, метка), и кладёт его в
//! линию задержки. Кадр `g` несёт запрос, стоявший `lag` кадров назад, и результат кадра возвращает ЭХО ЭТОГО запроса:
//! его номер, метку и числа, как настоящая таблица происхождений camera-android (`RequestOriginTable`). Яркость сцены на
//! кадре пропорциональна применённым «выдержке × ISO».
//!
//! # Что такое «задержка в кадрах»
//! Её определяет инструмент (`flight_recorder.py exposure`): `номер кадра первого кадра с запросом T` минус `номер кадра
//! последнего результата, который видел движок при отправке T` (`ae_request.last_result`). Предложение рендера
//! публикуется на кадре `f` и БУДИТ движок раньше, чем результат кадра `f` придёт в его ящик (полоса пробуждения старше
//! полосы результатов кадров): запрос уходит с якорем «результат кадра `f−1`» и стоит у бэкенда с начала кадра `f+1`.
//! Поэтому кадр `g` несёт запрос из начала кадра `g − (D − 2)`, и инструмент называет ровно `D` (см. [`PipelineDelay`]).
//!
//! # Подложенные сбои ([`CameraFault`])
//! Сбой действует на ПЕРВЫЙ запрос, появившийся после взвода, и только на его кадры; стенд помнит, что и на каком кадре
//! подложил ([`FaultedFrame`]), чтобы тест сверил слова инструмента с тем, что реально сделано.

use std::sync::Arc;
use std::time::Duration;

use camera_android::BackendDiagnostics;
use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::frame_passport::FrameCaptureDetails;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::three_a::{PointOfInterest, RequestOrigin, SensorPoint};
use camera_core::CameraHandle;
use camera_core::backend::BackendEvent;
use camera_core::fake::FakeBackendControl;
use camera_core::request_controls::ExposurePlan;
use camera_core::status::CameraStatus;
use fasticamera::auto_exposure_link::ExposureControllerKind;
use fasticamera::camera_config::CameraConfig;
use fasticamera::camera_service::CameraServices;
use fasticamera::camera_wiring::{CameraBackendParts, CameraLinks, start_camera_with_links};
use fasticamera::raw_stream_services::RawStreamServices;
use frame_journal::{JournalLayer, LayerSet};
use raw_frame_stream::JournalAttachment;
use render_loop::config::AutoExposureConfig;
use render_loop::viewfinder::{
    AutoExposureLinks, VideoProbeColorMode, VideoProbeTargetExtent, ViewfinderDiagnostics, WhiteLinks,
};
use serde_json::{Value, json};
use video_contract::VideoFps;

use super::ae_rig::{
    AeRig, FIRST_TS, RigSetup, RigStream, SCENE_SCALE, SceneLayout, manual_lamp_white, rig_with_links_journaled, timing,
};
use super::awb_support::stream_passport;
use super::flight_journal_rig::{JournalFile, JournalProbe};
use super::support::Journal;
use super::video_path_rig::{RenderWithVideoSteps as _, arm, arm_spec, disarm_and_settle};
use super::vulkan_support::assert_presented_or_skipped;
use shell_contract::time_source::SystemTimeSource;

/// Сколько ждём реакции движка (он живёт на своём потоке).
const WAIT: Duration = Duration::from_secs(10);
/// Размер файла видеоцепочки стенда (сенсор стенда 64×48, файл — окно 16:9 внутри него).
const VIDEO_FILE: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 64, height: 36 };
/// Во сколько раз подложенный сбой урезает ISO запроса.
const ISO_CLIP_DIVISOR: u32 = 2;
/// Сколько кадров подряд сбой «потеря метки» оставляет без номера и метки.
pub const LOST_STAMP_FRAMES: usize = 3;

/// Задержка конвейера сенсора в кадрах — ровно в том смысле, в каком её называет инструмент (см. заголовок модуля).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PipelineDelay(usize);

impl PipelineDelay {
    /// Наименьшая задержка, которую стенд умеет изобразить: запрос по предложению виден с кадра `f+1`, а якорь — `f−1`.
    pub const MIN_FRAMES: usize = 2;

    /// `frames` — задержка в кадрах по определению инструмента; меньше [`Self::MIN_FRAMES`] стенд не изображает.
    pub fn frames(frames: usize) -> Self {
        assert!(
            frames >= Self::MIN_FRAMES,
            "стенд изображает задержку не меньше {} кадров",
            Self::MIN_FRAMES
        );
        Self(frames)
    }

    /// На сколько кадров назад смотрит кадр: какой запрос из линии задержки он несёт.
    fn lag(self) -> usize {
        self.0 - Self::MIN_FRAMES
    }
}

/// Как стенд связывает белую рендера с движком.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WhiteWiring {
    /// Белая задана стендом заранее (лампа 2800 К): кадры не прячутся холодным стартом, меняется только экспозиция.
    HeldLamp,
    /// Ящики белой — продуктовые: указания пишет движок (`white_state`), рендер читает (`white_frame`).
    EngineOwned,
}

/// Каким путём рендер обрабатывает кадры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenderPath {
    /// Видоискатель (кадр экрана).
    Viewfinder,
    /// Шаги видео (`UnifiedVideoIsp`, 60 к/с) перед кадром экрана, как в записи.
    VideoSteps,
}

/// Что собирает стенд.
pub struct ChainSetup {
    pub label: &'static str,
    pub delay: PipelineDelay,
    pub layers: &'static [JournalLayer],
    pub render_path: RenderPath,
    pub white: WhiteWiring,
    /// Как часто автоматика меряет кадр (`statistics_every_n_frames`).
    pub statistics_every_n_frames: u32,
    pub layout: SceneLayout,
}

impl ChainSetup {
    /// Умолчание: все три слоя, видоискатель, замер на каждом кадре, ровная сцена, белая лампа.
    pub fn new(label: &'static str, delay: PipelineDelay) -> Self {
        Self {
            label,
            delay,
            layers: &[JournalLayer::Exposure, JournalLayer::White, JournalLayer::Focus],
            render_path: RenderPath::Viewfinder,
            white: WhiteWiring::HeldLamp,
            statistics_every_n_frames: 1,
            layout: SceneLayout::Uniform,
        }
    }
}

/// Повторяющийся запрос, как он стоял у бэкенда в начале кадра стенда.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StandingRequest {
    pub ticket: RequestTicket,
    pub exposure_time: Duration,
    pub iso: u32,
    pub stamp: ExposureStamp,
}

impl StandingRequest {
    /// «Выдержка × ISO», с·ISO.
    fn product(&self) -> f64 {
        self.exposure_time.as_secs_f64() * f64::from(self.iso)
    }
}

/// Сбой камеры, который стенд подкладывает на запрос, появившийся после взвода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraFault {
    /// Камера применяет ISO вдвое меньше запрошенного (обрезала по своему потолку) и честно сообщает применённое.
    IsoClippedByHalf,
    /// Колбэк бэкенда не нашёл запись запроса: первые [`LOST_STAMP_FRAMES`] кадров запроса идут без метки и номера.
    StampLost,
}

/// Что стенд подложил на одном кадре (сверка с тем, что назвал инструмент).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FaultedFrame {
    pub sensor_ns: i64,
    pub frame_number: i64,
    pub ticket: RequestTicket,
    pub requested_iso: u32,
    pub applied_iso: u32,
    pub requested_exposure_time: Duration,
}

/// Что известно о подложенном сбое.
#[derive(Debug, Default)]
struct FaultState {
    /// Взведённый сбой и номер запроса, стоявшего на кадрах в момент взвода (он не жертва).
    armed: Option<(CameraFault, Option<RequestTicket>)>,
    /// Запрос-жертва и сбой на нём.
    victim: Option<(CameraFault, RequestTicket)>,
    /// Кадров жертвы уже обработано (для сбоя на первых кадрах).
    victim_frames_done: usize,
    /// Что подложено, по кадрам.
    faulted: Vec<FaultedFrame>,
}

/// Показания счётчиков всех источников на одном моменте (для сверки с журналом).
#[derive(Debug, Clone)]
pub struct CountersSnapshot {
    /// `CLOCK_BOOTTIME`, нс: те же часы, что у журнала.
    pub boottime_ns: i64,
    pub auto_exposure: Value,
    pub statistics: Value,
    pub engine: Value,
    pub android: Value,
}

pub struct ChainStand {
    pub rig: AeRig,
    probe: JournalProbe,
    journal: Arc<Journal>,
    camera: CameraServices,
    control: Arc<FakeBackendControl>,
    delay: PipelineDelay,
    render_path: RenderPath,
    /// Запросы в начале каждого кадра стенда (индекс — номер кадра стенда).
    standing: Vec<StandingRequest>,
    /// «Выдержка × ISO», с·ISO, реально стоявшие на каждом кадре стенда (с учётом подложенного сбоя).
    applied_products: Vec<f64>,
    fault: FaultState,
    /// Сколько кадров стенд оставил без метки (то, что у телефона считает `lost_exposure_stamps` бэкенда).
    stamps_lost_by_camera: u64,
}

impl ChainStand {
    /// `None` — GPU недоступен и тест осознанно пропущен (`FASTICAMERA_SKIP_GPU_TESTS=1`).
    pub fn start(setup: ChainSetup) -> Option<Self> {
        let probe = JournalProbe::recording_with_layers(
            setup.label,
            setup
                .layers
                .iter()
                .fold(LayerSet::empty(), |set, layer| set.with(*layer)),
            8,
        );
        let links = CameraLinks {
            journal: probe.sink(),
            ..CameraLinks::default()
        };
        let render_side = links.render_side(ExposureControllerKind::Own);
        let exposure_end = render_side.auto_exposure.expect("наш AE: у рендера есть ящики");
        let white: WhiteLinks = match setup.white {
            WhiteWiring::HeldLamp => manual_lamp_white(),
            WhiteWiring::EngineOwned => render_side.white,
        };
        let (mut rig, journal) = rig_with_links_journaled(
            RigSetup {
                auto_exposure: Some(AutoExposureConfig {
                    statistics_every_n_frames: setup.statistics_every_n_frames,
                    ..AutoExposureConfig::default()
                }),
                white_balance: Some(white),
                scene: "checker_bb2800",
                start_product: 1.0,
                scene_scale: SCENE_SCALE,
                allow_clipping: true,
                layout: setup.layout,
                stream: RigStream::Reference,
            },
            Some(AutoExposureLinks {
                directives: exposure_end.directives,
                proposals: exposure_end.proposals,
            }),
            Some(probe.sink()),
        )?;
        // Поток кадров пишет `camera_frame`/`exposure_frame`/`white_hint` в тот же журнал, что и движок с рендером.
        assert_eq!(
            rig.stream.attach_journal(probe.sink()),
            JournalAttachment::Attached,
            "журнал подключён к потоку кадров"
        );
        if setup.render_path == RenderPath::VideoSteps {
            arm(
                &mut rig.backend,
                arm_spec(
                    VIDEO_FILE,
                    VideoProbeColorMode::Sdr8,
                    VideoFps::Fps60,
                    render_loop::viewfinder::VideoProbeChainMode::UnifiedVideoIsp,
                ),
            );
        }
        let control = FakeBackendControl::new();
        let camera = start_camera_with_links(
            &CameraConfig::default(),
            CameraBackendParts {
                factory: control.factory(),
                diagnostics: Arc::new(BackendDiagnostics::new(4)),
                raw_stream: RawStreamServices::detached(),
            },
            links,
            SystemTimeSource::shared(),
        );
        Some(Self {
            rig,
            probe,
            journal,
            camera,
            control,
            delay: setup.delay,
            render_path: setup.render_path,
            standing: Vec::new(),
            applied_products: Vec::new(),
            fault: FaultState::default(),
            stamps_lost_by_camera: 0,
        })
    }

    pub fn handle(&self) -> CameraHandle {
        self.camera.running().expect("движок запущен").handle().clone()
    }

    pub fn status(&self) -> CameraStatus {
        self.handle().status()
    }

    pub fn wait_status(&self, what: &str, matches: impl Fn(&CameraStatus) -> bool) -> CameraStatus {
        self.handle()
            .wait_until_status(WAIT, matches)
            .unwrap_or_else(|| panic!("не дождались: {what}; статус {:?}", self.status().three_a))
    }

    /// Возобновление приложения: движок открывает камеру и начинает поток; рендер получает новый поток кадров.
    pub fn resume(&mut self) {
        self.handle().enter_foreground().expect("команда принята");
        self.wait_status("поток движка идёт", |status| {
            status.state.name() == "streaming"
        });
        self.rig.epoch = self
            .rig
            .stream
            .producer()
            .begin_stream(Arc::new(stream_passport()))
            .epoch;
    }

    /// Номер запроса, стоящего у бэкенда сейчас, и числа в нём.
    fn requested_now(&self) -> StandingRequest {
        let (_, controls) = self
            .control
            .repeating_request()
            .expect("у бэкенда стоит повторяющийся запрос");
        let ticket = self.control.repeating_ticket().expect("у запроса есть номер");
        match controls.exposure {
            ExposurePlan::Sensor { exposure_time, iso } => StandingRequest {
                ticket,
                exposure_time: exposure_time.duration(),
                iso: iso.value(),
                stamp: controls.exposure_stamp,
            },
            other => panic!("наш AE обязан ставить ручной запрос сенсора, а не {other:?}"),
        }
    }

    /// Взводит сбой: он ляжет на первый запрос, который появится после этого момента.
    pub fn arm_fault(&mut self, fault: CameraFault) {
        assert!(
            self.fault.armed.is_none() && self.fault.victim.is_none(),
            "сбой уже взведён"
        );
        let standing_now = self.standing.last().map(|request| request.ticket);
        self.fault.armed = Some((fault, standing_now));
    }

    /// Что подложено, по кадрам.
    pub fn faulted_frames(&self) -> &[FaultedFrame] {
        &self.fault.faulted
    }

    /// Применённое камерой ISO кадра `carried` с учётом сбоя и признак «метку и номер потеряли».
    fn apply_fault(&mut self, carried: StandingRequest) -> (u32, bool) {
        if let Some((fault, before)) = self.fault.armed
            && Some(carried.ticket) != before
        {
            self.fault.victim = Some((fault, carried.ticket));
            self.fault.armed = None;
        }
        match self.fault.victim {
            Some((CameraFault::IsoClippedByHalf, ticket)) if ticket == carried.ticket => {
                (carried.iso / ISO_CLIP_DIVISOR, false)
            }
            Some((CameraFault::StampLost, ticket))
                if ticket == carried.ticket && self.fault.victim_frames_done < LOST_STAMP_FRAMES =>
            {
                self.fault.victim_frames_done += 1;
                (carried.iso, true)
            }
            _ => (carried.iso, false),
        }
    }

    /// Рисует кадр экрана (или шаги видео и кадр экрана).
    fn render(&mut self) {
        match self.render_path {
            RenderPath::Viewfinder => {
                let _shown = self.rig.render();
            }
            RenderPath::VideoSteps => {
                assert_presented_or_skipped(self.rig.backend.render_with_video_steps(timing(self.rig.render_index)));
                self.rig.render_index += 1;
            }
        }
    }

    /// Один кадр камеры: запрос в линию задержки, кадр с эхом запроса, показ, результат кадра в движок.
    pub fn step(&mut self) -> FrameCaptureDetails {
        let frame = usize::try_from(self.rig.frame).expect("кадр");
        self.standing.push(self.requested_now());
        let carried = self.standing[frame.saturating_sub(self.delay.lag())];
        let (applied_iso, stamp_lost) = self.apply_fault(carried);
        let applied_product = carried.exposure_time.as_secs_f64() * f64::from(applied_iso);
        self.rig.sensor_product = applied_product;
        self.applied_products.push(applied_product);

        let sensor_ts = self.rig.timestamp();
        self.rig.insert_scene(sensor_ts, applied_product);
        self.rig.sensor_stamp = carried.stamp;
        let mut details = self
            .rig
            .result_with(sensor_ts, applied_product, RequestOrigin::Repeating);
        details.result.exposure_time = Some(carried.exposure_time);
        details.result.sensitivity_iso = Some(applied_iso);
        if stamp_lost {
            // Как настоящий бэкенд при вытесненной записи: ни метки, ни номера (`unreported` = метка потеряна).
            details.result.three_a.exposure_stamp = FrameExposureStamp::Lost;
            details.result.three_a.request_ticket = None;
            self.stamps_lost_by_camera += 1;
        } else {
            details.result.three_a = details.result.three_a.with_request_ticket(carried.ticket);
        }
        if applied_iso != carried.iso || stamp_lost {
            self.fault.faulted.push(FaultedFrame {
                sensor_ns: sensor_ts,
                frame_number: details.result.frame_number.0,
                ticket: carried.ticket,
                requested_iso: carried.iso,
                applied_iso,
                requested_exposure_time: carried.exposure_time,
            });
        }
        self.rig.offer(sensor_ts, Some(details));
        self.render();
        self.feed_engine(details);
        self.rig.frame += 1;
        details
    }

    /// Результат кадра в движок и ожидание, пока движок его разобрал.
    fn feed_engine(&self, details: FrameCaptureDetails) {
        let before = self.status().stream.results_completed;
        let session = self
            .control
            .current_session_generation()
            .expect("сессия камеры открыта");
        self.control.send_event(BackendEvent::CaptureCompleted {
            session,
            result: details.result,
        });
        self.wait_status("движок принял результат кадра", |status| {
            status.stream.results_completed > before
        });
    }

    pub fn run(&mut self, frames: usize) {
        for _ in 0..frames {
            self.step();
        }
    }

    /// Номер кадра стенда, на котором запрос с номером `ticket` ВПЕРВЫЕ стоял у бэкенда (в начале кадра).
    pub fn first_frame_standing(&self, ticket: RequestTicket) -> Option<usize> {
        self.standing.iter().position(|request| request.ticket == ticket)
    }

    /// На сколько кадров назад смотрит кадр стенда: первый кадр запроса идёт через столько кадров после того, как он встал.
    pub fn carry_lag_frames(&self) -> usize {
        self.delay.lag()
    }

    /// «Выдержка × ISO», стоявшие на кадре стенда `frame`.
    pub fn applied_product_of_frame(&self, frame: usize) -> f64 {
        self.applied_products[frame]
    }

    /// Намерение объектива от экрана (жест зума или кнопка): его получает движок и записывает как вход человека.
    pub fn publish_lens_intent(&self, intent: camera_contract::zoom::LensIntent) {
        self.camera.lens_intents().publish(intent);
    }

    /// Тап по точке кадра.
    pub fn tap(&self, x: f32, y: f32) {
        self.handle()
            .focus_and_expose_at(SensorPoint::new(x, y).expect("точка в кадре"))
            .expect("команда принята");
    }

    /// Долгий тап (блокировка AE/AF по точке).
    pub fn long_tap(&self, x: f32, y: f32) {
        self.handle()
            .lock_focus_and_exposure_at(SensorPoint::new(x, y).expect("точка в кадре"))
            .expect("команда принята");
    }

    /// Ждёт, пока движок примет тап: точка встала в указание.
    pub fn wait_point_held(&self) {
        self.wait_status("точка тапа принята движком", |status| {
            matches!(status.three_a.point, PointOfInterest::Point { .. })
        });
    }

    /// Диагностика видоискателя рендера (счётчики AE и расписания).
    pub fn render_diagnostics(&mut self) -> ViewfinderDiagnostics {
        self.rig.viewfinder()
    }

    /// Показания всех источников счётчиков сейчас, с временем по часам журнала. Вызывать, когда стенд «стоит»: движок
    /// разобрал последний результат, а рендер вернул кадр.
    pub fn counters_snapshot(&mut self) -> CountersSnapshot {
        let boottime_ns = i64::try_from(frame_journal::boottime_ns()).expect("часы журнала помещаются в i64");
        let diagnostics = self.render_diagnostics();
        let statistics = diagnostics.statistics.expect("расписание статистики есть");
        CountersSnapshot {
            boottime_ns,
            auto_exposure: serde_json::to_value(diagnostics.auto_exposure.expect("наш AE включён").counters)
                .expect("счётчики AE"),
            statistics: json!({
                "requested": statistics.requested,
                "skipped_by_period": statistics.skipped_by_period,
            }),
            engine: serde_json::to_value(self.status().three_a.counters).expect("счётчики движка"),
            // Роль бэкенда камеры играет стенд: он знает, сколько меток потерял сам.
            android: json!({ "lost_exposure_stamps": self.stamps_lost_by_camera }),
        }
    }

    /// Завершение: видеопуть снят, поток рендера закрыт, validation без ошибок, движок остановлен, журнал дописан.
    pub fn finish(self) -> ChainRun {
        let Self {
            mut rig,
            probe,
            journal,
            camera,
            render_path,
            ..
        } = self;
        if render_path == RenderPath::VideoSteps {
            disarm_and_settle(&mut rig.backend);
        }
        rig.finish(&journal);
        drop(camera);
        let (file, text) = probe.finish_with_text();
        ChainRun::new(file, text)
    }
}

/// Расширение файла раздела `three_a`, который стенд кладёт рядом с журналом.
pub const THREE_A_SECTION_SUFFIX: &str = "three_a.json";

/// Готовый журнал стенда: разобранные строки и файл на диске (его читает инструмент).
pub struct ChainRun {
    pub file: JournalFile,
    path: std::path::PathBuf,
}

impl ChainRun {
    fn new(file: JournalFile, text: String) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "flight-chain-{}-{}.journal.jsonl",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::write(&path, text).expect("журнал стенда записан для инструмента");
        Self { file, path }
    }

    /// Путь файла журнала для инструмента.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Записывает JSON рядом с журналом (раздел отчёта для `--three-a`).
    pub fn write_next_to(&self, suffix: &str, value: &Value) -> std::path::PathBuf {
        let path = self.path.with_extension(suffix);
        std::fs::write(&path, serde_json::to_string(value).expect("JSON")).expect("файл записан");
        path
    }
}

impl Drop for ChainRun {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
        let _ = std::fs::remove_file(self.path.with_extension(THREE_A_SECTION_SUFFIX));
    }
}

/// Раздел `three_a` отчёта `video-budget` по двум снимкам счётчиков стенда (форма — по `video_budget_three_a.rs`; модуль
/// приложения закрыт для интеграционных тестов, поэтому раздел собирается здесь по описанной форме).
pub fn three_a_section(before: &CountersSnapshot, at_stop: &CountersSnapshot) -> Value {
    let snapshot = |counters: &CountersSnapshot| {
        json!({
            "boottime_ns": counters.boottime_ns,
            "auto_exposure": counters.auto_exposure,
            "statistics": counters.statistics,
            "engine": counters.engine,
            "android": counters.android,
        })
    };
    json!({
        "presence": "own_auto_exposure",
        "before": snapshot(before),
        "at_stop": snapshot(at_stop),
        "delta_until_stop": {
            "auto_exposure": difference(&at_stop.auto_exposure, &before.auto_exposure),
            "statistics": difference(&at_stop.statistics, &before.statistics),
            "engine": difference(&at_stop.engine, &before.engine),
            "android": difference(&at_stop.android, &before.android),
        },
        "counters_restarted": {
            "render_auto_exposure": false, "render_statistics": false, "render_white": false,
            "engine": false, "android": false,
        },
        // Стенд читает счётчики синхронно: показания не старше момента снимка.
        "counters_max_age_ms": { "render": 0, "engine": 0, "android": 0 },
    })
}

/// Разность числовых полей двух объектов счётчиков.
fn difference(later: &Value, earlier: &Value) -> Value {
    let later = later.as_object().expect("объект счётчиков");
    let earlier = earlier.as_object().expect("объект счётчиков");
    Value::Object(
        later
            .iter()
            .filter_map(|(name, value)| {
                let now = value.as_u64()?;
                let was = earlier.get(name)?.as_u64()?;
                Some((name.clone(), json!(now - was)))
            })
            .collect(),
    )
}

/// Время сенсора кадра стенда `frame` (то же, что у записей журнала).
pub fn sensor_ns_of_frame(frame: i64) -> i64 {
    FIRST_TS + frame * super::ae_rig::FRAME_NANOS
}
