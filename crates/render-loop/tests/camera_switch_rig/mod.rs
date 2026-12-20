//! Стенд смены камеры посреди видеозаписи со стабилизатором и журналом (sim-04d): настоящий бэкенд (RADV), настоящий
//! поток кадров с журналом, каталог объективов, синтетические часы.
//!
//! Стенд знает два способа сменить камеру, как это делает приложение:
//! * [`SwitchBench::flip_to`] — переворот: прежний поток закрывается (`end_stream`), новый открывается заново
//!   (`begin_stream`), между ними поток «ушёл» и кодер получает размытый заполнитель;
//! * [`SwitchBench::swap_with_warm`] — обмен с тёплой камерой: новая эпоха начата заранее
//!   (`begin_standby_stream`) и атомарно становится показываемой (`promote_standby`), без ухода потока.
//!
//! Часы стенда синтетические: метка сенсора кадра, время показа тика и «сейчас» шагов видео — одна шкала, поэтому
//! сроки заполнителя и хвоста стопа проходят без сна и не зависят от скорости машины.

#![allow(
    dead_code,
    clippy::expect_used,
    clippy::panic,
    reason = "общий стенд интеграционных тестов смены камеры: падение сигнализирует о провале"
)]

use std::collections::BTreeSet;
use std::sync::Arc;

use camera_contract::fixtures::camera_id;
use camera_contract::geometry::{PixelSize, SensorOrientation};
use camera_contract::ids::LensFacing;
use camera_contract::ids::LensRole;
use camera_contract::lens_calibration::{OpticalAxis, UncalibratedReason};
use camera_contract::viewfinder_crop::{CropAspect, ZoomFactor};
use camera_contract::zoom::{LensGroup, LensZoomPoint, PreviewMirror, ZoomCatalog, ZoomFraming, ZoomRange, ZoomRatio};
use frame_journal::{JournalDesired, JournalLayer, LayerSet};
use raw_frame_stream::{StandbyBegin, StandbyPromotion};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, StabilizationRequest, VideoArmSpec, VideoProbeCommandOutcome, ViewfinderCommand,
    ViewfinderCommandOutcome, ViewfinderFraming,
};
use video_stabilization::VideoOrientationHint;

use crate::flight_journal_rig::{JournalFile, JournalProbe};
use crate::lens_flip_rig::{BACK_SIZE, FRONT_SIZE, offer_with_noise, passport_for, timing_at};
use crate::live_orientation_rig::{Bench, BenchSetup, FRAME_STEP_NS, LOOK_AHEAD, stabilized_spec};
use crate::video_path_rig::{RenderWithVideoSteps as _, arm};
use crate::viewfinder_rig::flush_encoder_presents;
use crate::vulkan_support::assert_presented_or_skipped;
use crate::vulkan_support::gpu_burner::GpuBurner;

/// Описание камеры стенда: идентификатор, размер сенсора, ориентация и сторона.
#[derive(Debug, Clone, Copy)]
pub struct StandCamera {
    pub id: &'static str,
    pub size: PixelSize,
    pub orientation: SensorOrientation,
    pub facing: LensFacing,
}

/// Задняя главная камера.
pub const BACK_2: StandCamera = StandCamera {
    id: "2",
    size: BACK_SIZE,
    orientation: SensorOrientation::Degrees90,
    facing: LensFacing::Back,
};
/// Вторая задняя камера (тёплая пара для обмена).
pub const BACK_3: StandCamera = StandCamera {
    id: "3",
    size: BACK_SIZE,
    orientation: SensorOrientation::Degrees90,
    facing: LensFacing::Back,
};
/// Фронтальная камера с идентификатором `1`.
pub const FRONT_1: StandCamera = StandCamera {
    id: "1",
    size: FRONT_SIZE,
    orientation: SensorOrientation::Degrees270,
    facing: LensFacing::Front,
};
/// Фронтальная камера с идентификатором, не равным `1`: на другом телефоне фронталка может быть любой.
pub const FRONT_5: StandCamera = StandCamera {
    id: "5",
    size: FRONT_SIZE,
    orientation: SensorOrientation::Degrees270,
    facing: LensFacing::Front,
};

/// Каталог объективов по камерам стенда: каждая получает свою точку на шкале своей стороны.
pub fn catalog_of(cameras: &[StandCamera]) -> Arc<ZoomCatalog> {
    let group_of = |facing: LensFacing, max_zoom: f32| {
        let lenses: Vec<LensZoomPoint> = cameras
            .iter()
            .filter(|camera| camera.facing == facing)
            .enumerate()
            .map(|(index, camera)| LensZoomPoint {
                camera: camera_id(camera.id),
                role: if facing == LensFacing::Front {
                    LensRole::Front
                } else {
                    LensRole::Wide
                },
                native_ratio: ZoomRatio::new(1.0 + index as f32).expect("кратность"),
                equivalent_focal_mm: 24.0,
                optical_axis: OpticalAxis::Uncalibrated {
                    reason: UncalibratedReason::NotReported,
                },
                active_array: camera.size,
                preview_mirror: if facing == LensFacing::Front {
                    PreviewMirror::Horizontal
                } else {
                    PreviewMirror::None
                },
                max_digital_zoom: ZoomFactor::new(max_zoom).expect("предел зума"),
            })
            .collect();
        (!lenses.is_empty()).then(|| LensGroup {
            facing,
            range: ZoomRange {
                min: ZoomRatio::ONE,
                max: ZoomRatio::new(max_zoom).expect("предел шкалы"),
            },
            lenses,
            stops: vec![],
        })
    };
    Arc::new(ZoomCatalog {
        back: group_of(LensFacing::Back, 10.0),
        front: group_of(LensFacing::Front, 3.0),
    })
}

/// Стенд: [`Bench`] со стабилизатором, журналом (включая слой стабилизации) и каталогом объективов.
pub struct SwitchBench {
    pub bench: Bench,
    pub spec: VideoArmSpec,
    catalog: Arc<ZoomCatalog>,
    pub camera: StandCamera,
}

impl SwitchBench {
    /// Журнал со слоем стабилизации: слой нужен записям `stab_input`, основа (`camera_frame`, `video_step`,
    /// `frame_lost`, `frame_discarded`) пишется всегда.
    pub fn journal_probe(label: &str) -> JournalProbe {
        let desired = JournalDesired::enabled(LayerSet::empty().with(JournalLayer::Stabilization));
        JournalProbe::recording_with(label, desired, JournalProbe::quick_config())
    }

    /// Стенд на камере `start`, без записи (подключать кодер — [`Self::start_recording`]). `None` — нет Vulkan.
    pub fn start(probe: &JournalProbe, start: StandCamera, cameras: &[StandCamera]) -> Option<Self> {
        let bench = Bench::start_with(Self::bench_setup(probe, start))?;
        Some(Self::arm_on(
            bench,
            probe,
            start,
            cameras,
            stabilized_spec(VideoOrientationHint::Landscape0),
        ))
    }

    /// То же, но стабилизация выключена (окна «взгляда вперёд» нет, первый кадр новой камеры сразу идёт на шаг), а
    /// картинки камер готовы заранее: GPU можно занять ([`Self::tick_on_a_busy_gpu`]).
    pub fn start_without_stabilization(
        probe: &JournalProbe,
        start: StandCamera,
        cameras: &[StandCamera],
    ) -> Option<Self> {
        let spec = VideoArmSpec {
            stabilization: StabilizationRequest::Off,
            ..stabilized_spec(VideoOrientationHint::Landscape0)
        };
        let sizes = cameras.iter().map(|camera| camera.size).collect();
        let bench = Bench::start_with_prebuilt_images(Self::bench_setup(probe, start), sizes)?;
        Some(Self::arm_on(bench, probe, start, cameras, spec))
    }

    fn bench_setup(probe: &JournalProbe, start: StandCamera) -> BenchSetup {
        BenchSetup {
            sensor_size: start.size,
            journal: Some(probe.sink()),
            look_ahead_frames: LOOK_AHEAD,
            motion: crate::denoise_rig::FakeMotionSource::new(true),
        }
    }

    /// Взводит собранный стенд на камере `start` по спецификации `spec`.
    fn arm_on(
        bench: Bench,
        probe: &JournalProbe,
        start: StandCamera,
        cameras: &[StandCamera],
        spec: VideoArmSpec,
    ) -> Self {
        // Поток кадров сам пишет `camera_frame`: без этого проверка «у каждого кадра есть судьба» прошла бы вхолостую.
        let attached = bench.stream.attach_journal(probe.sink());
        assert!(
            matches!(attached, raw_frame_stream::JournalAttachment::Attached),
            "журнал потока подключается разово: {attached:?}"
        );
        // Стенд стартует с эпохой камеры «2»; если задана другая — перезапускаем поток на нужной камере.
        let mut stand = Self {
            bench,
            spec,
            catalog: catalog_of(cameras),
            camera: BACK_2,
        };
        if start.id != BACK_2.id {
            stand.bench.stream.producer().end_stream(stand.bench.epoch);
            stand.bench.epoch = stand
                .bench
                .stream
                .producer()
                .begin_stream(Arc::new(passport_for(start.id, start.size, start.orientation)))
                .epoch;
            stand.camera = start;
        }
        stand.set_framing(stand.camera.facing);
        arm(&mut stand.bench.backend, stand.spec);
        stand
    }

    /// Подключает кодер (запись идёт с любого кадра) после нескольких кадров разогрева.
    pub fn start_recording(&mut self) {
        self.ticks(8);
        assert_eq!(
            self.bench
                .attach_with_file_orientation(&self.spec, VideoOrientationHint::Landscape0),
            VideoProbeCommandOutcome::Applied
        );
    }

    /// Кадрирование каталога для стороны `facing` (так экран сообщает рендеру, какая камера нужна).
    pub fn set_framing(&mut self, facing: LensFacing) {
        let outcome = self
            .bench
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetFraming(ViewfinderFraming {
                crop: FramingCrop::Zoom(ZoomFraming {
                    aspect: CropAspect::LongToShort { long: 16, short: 9 },
                    facing,
                    ratio: ZoomRatio::ONE,
                    catalog: Arc::clone(&self.catalog),
                }),
                destination: FramingDestination::Configured,
            }));
        assert!(
            matches!(
                outcome,
                ViewfinderCommandOutcome::Applied | ViewfinderCommandOutcome::AlreadyInEffect
            ),
            "кадрирование не принято: {outcome:?}"
        );
    }

    /// Один период кадра: кадр камеры (если он есть) и тик рендера со шагами видео на синтетических часах.
    fn step(&mut self, offer_frame: bool) {
        self.render_one_tick(offer_frame);
        flush_encoder_presents(&mut self.bench.backend, self.bench.now_ns);
    }

    /// Один период с кадром камеры, пока GPU занят чужой работой на `busy_for`: всё, что отправлено в этом тике, стоит в
    /// очереди GPU за нагрузкой, и места кольца шагов не освобождаются. Затем нагрузка кончается, и кадры доходят до
    /// кодера.
    pub fn tick_on_a_busy_gpu(&mut self, burner: &mut GpuBurner, busy_for: std::time::Duration) {
        burner.hold_gpu_for(busy_for);
        // Проверка ДО тика: заполнитель и выбор места кадра идут в самом его начале. Дальше тик вправе дождаться конца
        // нагрузки сам (первый шаг новой камеры готовит ресурсы), поэтому после него GPU может быть уже свободен.
        assert!(burner.is_still_running(), "сценарий честен: к началу тика GPU занят");
        self.render_one_tick(true);
        burner.finish();
        flush_encoder_presents(&mut self.bench.backend, self.bench.now_ns);
    }

    fn render_one_tick(&mut self, offer_frame: bool) {
        let bench = &mut self.bench;
        bench.now_ns += FRAME_STEP_NS;
        if offer_frame {
            bench.motion.push_zero_gyro_up_to(bench.now_ns);
            offer_with_noise(
                &bench.stream,
                bench.epoch,
                bench.now_ns,
                bench.sequence,
                &bench.returned,
            );
            bench.sequence += 1;
        }
        assert_presented_or_skipped(
            bench
                .backend
                .render_with_video_steps_at_presentation_time(timing_at(bench.frame_index, bench.now_ns)),
        );
        bench.frame_index += 1;
    }

    /// `count` периодов с кадром камеры в каждом.
    pub fn ticks(&mut self, count: usize) {
        for _ in 0..count {
            self.step(true);
        }
    }

    /// `count` кадров камеры, отданных потоку БЕЗ тиков рендера: рендер «стоит», очередь видоискателя копит кадры и
    /// вытесняет самые старые при переполнении.
    pub fn camera_delivers_without_render(&mut self, count: usize) {
        let bench = &mut self.bench;
        for _ in 0..count {
            bench.now_ns += FRAME_STEP_NS;
            bench.motion.push_zero_gyro_up_to(bench.now_ns);
            offer_with_noise(
                &bench.stream,
                bench.epoch,
                bench.now_ns,
                bench.sequence,
                &bench.returned,
            );
            bench.sequence += 1;
        }
    }

    /// `count` периодов БЕЗ кадров камеры (поток ушёл или камера молчит): тики рендера и заполнитель идут.
    pub fn silent_ticks(&mut self, count: usize) {
        for _ in 0..count {
            self.step(false);
        }
    }

    /// Дожидается, пока рендер разберёт очередь видоискателя: кадры, которые камера уже отдала, дошли до шагов, и
    /// перед сменой камеры в очереди ничего не лежит (иначе их судьбу называет не рендер, а очередь потока).
    pub fn drain_viewfinder_queue(&mut self) {
        let bench = &mut self.bench;
        crate::video_path_rig::wake_until_viewfinder_queue_is_empty(&bench.stream, || {
            flush_encoder_presents(&mut bench.backend, bench.now_ns);
        });
    }

    /// Поток камеры ушёл и новый ещё не начат (середина переворота): очередь видоискателя разобрана, дальше идут
    /// только тики рендера ([`Self::silent_ticks`]) и заполнитель.
    pub fn lose_stream(&mut self) {
        self.drain_viewfinder_queue();
        self.bench.stream.producer().end_stream(self.bench.epoch);
    }

    /// Пауза записи на текущем кадре стенда: кадры с меткой `>= now` в файл не идут. Возвращает границу паузы.
    pub fn pause_now(&mut self) -> i64 {
        let at = self.bench.now_ns;
        assert_eq!(
            self.bench.command(render_loop::viewfinder::VideoProbeCommand::Pause {
                at: render_loop::viewfinder::RecordBoundary::from_nanos(at)
            }),
            VideoProbeCommandOutcome::Applied
        );
        at
    }

    /// Возобновление записи на текущем кадре стенда со сдвигом, равным длине паузы `[paused_at, now]`.
    pub fn resume_now(&mut self, paused_at: i64) {
        let at = self.bench.now_ns;
        assert_eq!(
            self.bench.command(render_loop::viewfinder::VideoProbeCommand::Resume {
                at: render_loop::viewfinder::RecordBoundary::from_nanos(at),
                paused_offset: render_loop::viewfinder::PausedOffset::from_nanos(at - paused_at),
            }),
            VideoProbeCommandOutcome::Applied
        );
    }

    /// Новый поток камеры `to` после ухода прежнего ([`Self::lose_stream`]).
    pub fn begin_stream_of(&mut self, to: StandCamera) {
        self.set_framing(to.facing);
        self.bench.epoch = self
            .bench
            .stream
            .producer()
            .begin_stream(Arc::new(passport_for(to.id, to.size, to.orientation)))
            .epoch;
        self.camera = to;
    }

    /// Переворот: прежний поток закрыт, `silent_periods` периодов поток «ушёл», затем открыт поток камеры `to`.
    pub fn flip_to(&mut self, to: StandCamera, silent_periods: usize) {
        self.drain_viewfinder_queue();
        self.bench.stream.producer().end_stream(self.bench.epoch);
        self.silent_ticks(silent_periods);
        self.set_framing(to.facing);
        self.bench.epoch = self
            .bench
            .stream
            .producer()
            .begin_stream(Arc::new(passport_for(to.id, to.size, to.orientation)))
            .epoch;
        self.camera = to;
    }

    /// Обмен с тёплой камерой `to`: её эпоха начата заранее и становится показываемой без ухода потока.
    pub fn swap_with_warm(&mut self, to: StandCamera) {
        self.drain_viewfinder_queue();
        self.set_framing(to.facing);
        let StandbyBegin::Started(start) =
            self.bench
                .stream
                .producer()
                .begin_standby_stream(Arc::new(passport_for(to.id, to.size, to.orientation)))
        else {
            panic!("тёплая эпоха не началась");
        };
        let StandbyPromotion::Promoted {
            shown,
            demoted_to_standby: Some(demoted),
        } = self.bench.stream.producer().promote_standby(start.epoch)
        else {
            panic!("обмен не выполнен");
        };
        self.bench.epoch = shown;
        self.camera = to;
        // Бывшая показываемая камера больше не нужна: тёплую пару не держим.
        self.bench.stream.producer().end_standby_stream(demoted);
    }

    /// Штатный стоп на последнем кадре; хвост дописывают следующие кадры камеры.
    pub fn stop_with_frames(&mut self) {
        let ends_at = render_loop::viewfinder::RecordBoundary::from_nanos(self.bench.now_ns);
        assert_eq!(
            self.bench
                .command(render_loop::viewfinder::VideoProbeCommand::DetachEncoder { ends_at }),
            VideoProbeCommandOutcome::Applied
        );
    }

    /// Стоп на последнем кадре и кадры камеры, пока кодер не закроется (не больше 40 периодов).
    pub fn stop_normally(&mut self) {
        self.stop_with_frames();
        for _ in 0..40 {
            if self.bench.probe().phase == render_loop::viewfinder::VideoPathPhase::Armed {
                return;
            }
            self.ticks(1);
        }
        panic!("кодер не закрылся за 40 периодов после стопа");
    }

    /// Снимает взвод, закрывает стенд и отдаёт прочитанный журнал.
    pub fn finish(self, probe: JournalProbe) -> JournalFile {
        self.bench.finish();
        probe.finish()
    }
}

/// Номера кадров `(seq, sensor_ns)` всех записей вида `kind` журнала.
pub fn keys_of(file: &JournalFile, kind: &str) -> BTreeSet<(u64, i64)> {
    file.of_kind(kind)
        .iter()
        .map(|record| {
            (
                record["seq"].as_u64().expect("seq"),
                record["sensor_ns"].as_i64().expect("sensor_ns"),
            )
        })
        .collect()
}

/// Метки сенсора кадров, названных событием `name` (`frame_lost`, `frame_discarded`) — у события может не быть `seq`.
pub fn event_sensor_marks(file: &JournalFile, name: &str) -> BTreeSet<i64> {
    file.events(name)
        .iter()
        .filter_map(|record| record["sensor_ns"].as_i64())
        .collect()
}

/// Кадры, у которых между первым и последним шагом видео нет судьбы: `camera_frame` есть, а ни `video_step`, ни
/// `frame_lost`, ни `frame_discarded` с той же меткой сенсора нет. Пустой список — инвариант «у каждого кадра есть
/// судьба» держится.
pub fn frames_without_fate(file: &JournalFile) -> Vec<(u64, i64)> {
    let frames = keys_of(file, "camera_frame");
    let steps = keys_of(file, "video_step");
    let (Some(first), Some(last)) = (steps.iter().map(|key| key.1).min(), steps.iter().map(|key| key.1).max()) else {
        return frames.into_iter().collect();
    };
    let stepped: BTreeSet<i64> = steps.iter().map(|key| key.1).collect();
    let lost = event_sensor_marks(file, "frame_lost");
    let discarded = event_sensor_marks(file, "frame_discarded");
    frames
        .into_iter()
        .filter(|&(_, sensor_ns)| sensor_ns >= first && sensor_ns <= last)
        .filter(|&(_, sensor_ns)| {
            !stepped.contains(&sensor_ns) && !lost.contains(&sensor_ns) && !discarded.contains(&sensor_ns)
        })
        .collect()
}

/// Сколько раз ключ потока `(camera, epoch)` менялся в записях `stab_input` (по порядку файла).
pub fn stream_key_changes(file: &JournalFile) -> usize {
    let keys: Vec<(String, u64)> = file
        .of_kind("stab_input")
        .iter()
        .map(|record| {
            (
                record["stream"]["camera"].as_str().expect("camera").to_owned(),
                record["stream"]["epoch"].as_u64().expect("epoch"),
            )
        })
        .collect();
    keys.windows(2).filter(|pair| pair[0] != pair[1]).count()
}

/// Все ключи потока `stab_input` по порядку первого появления.
pub fn stream_keys(file: &JournalFile) -> Vec<(String, u64)> {
    let mut seen: Vec<(String, u64)> = Vec::new();
    for record in file.of_kind("stab_input") {
        let key = (
            record["stream"]["camera"].as_str().expect("camera").to_owned(),
            record["stream"]["epoch"].as_u64().expect("epoch"),
        );
        if seen.last() != Some(&key) {
            seen.push(key);
        }
    }
    seen
}

/// Подачи в кодер (`encoder_submit`) с исходом «принято»: `(pts_ns, kind)` по порядку файла.
pub fn queued_encoder_submits(file: &JournalFile) -> Vec<(i64, String)> {
    file.of_kind("encoder_submit")
        .iter()
        .filter(|record| record["outcome"] == "queued")
        .map(|record| {
            (
                record["pts_ns"].as_i64().expect("pts_ns"),
                record["kind"].as_str().expect("kind").to_owned(),
            )
        })
        .collect()
}
