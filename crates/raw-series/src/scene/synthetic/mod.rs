//! Синтетическая сцена: маленькая запись настоящего формата, собранная без камеры (E62).
//!
//! # Зачем
//! Настоящие сцены весят гигабайты и лежат вне репозитория. Общим проверкам и стендам симулятора нужна
//! запись того же формата, про которую заранее известно всё: какие кадры, где дыры, что услышал микрофон.
//!
//! # Как устроено
//! Сценарий сцены — список действий ([`SyntheticAct`]). Генератор ведёт часы, пишет настоящим писателем
//! ([`SceneWriter`]) и возвращает [`SyntheticTruth`] — что именно записано. Содержимое кадра — функция от
//! потока и номера ([`SyntheticFrameLayout::frame_bytes`]): его можно вычислить заново и сравнить побитово.
//!
//! Всё детерминировано: один сценарий даёт один и тот же каталог байт в байт.

mod appearance;
mod content;
mod plan;

use std::num::NonZeroU64;
use std::path::Path;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, MissingCaptureMeta};
use camera_contract::three_a::RequestOrigin;
use shell_contract::clock::BoottimeNanos;

use self::appearance::gyro_model;
pub use self::appearance::{
    NumberStrip, SyntheticAppearance, SyntheticAxis, SyntheticCalibration, SyntheticColor, SyntheticMatrix,
    SyntheticMotion, SyntheticPicture, SyntheticTint, SyntheticWhite,
};
use self::content::{
    AUDIO_BLOCK_FRAMES, FRAME_RATE, accelerometer_at, accelerometer_uncalibrated_at, audio_block, audio_format,
    capture_for, gravity_at, gyro_uncalibrated_from, rear_light_at, stream_source,
};
pub use self::content::{SyntheticFrameLayout, camera_description_blob, raw_result_blob, sensor_descriptor};
pub use self::plan::{SyntheticAct, SyntheticContent, SyntheticScenePlan};
use super::audio_line::{AudioGap, AudioGapCause, AudioTimeSource};
use super::audio_writer::AudioBlockHeader;
use super::config_part::{ConfigPart, ProfileName};
use super::error::SceneWriteError;
use super::files::ScenePlace;
use super::frame_line::CameraLossBefore;
use super::memory::{KeptReason, MemoryKept, MemoryOwner, MemoryReset, SceneFrameRef};
use super::recording::{JournalAtClosing, SceneClosing, SceneFrameHeader, SceneFrameOutcome, SceneStart, SceneSummary};
use super::segment::{FramesNotRecorded, SceneStream};
use super::sensor::{SensorDescriptor, SensorKind, SensorSample, SensorSlug, SensorStreamId};
use super::sensor_line::SensorLoss;
use super::writer::SceneWriter;
use crate::manifest::{
    EnvironmentFacts, InterruptionCause, RecordingEnvironment, SeriesOrigin, SeriesStamp, ThermalFacts,
};
use crate::writer::FrameHeader;

/// Журнал-заглушка сцены, которой свой журнал не дали.
const STUB_JOURNAL: &str = "{\"k\":\"header\"}\n{\"k\":\"footer\"}\n";
/// Время первого кадра сцены.
const FIRST_FRAME_NANOS: i64 = 5_000_000_000;
/// За сколько до первого кадра начинаются датчики.
const SENSOR_LEAD_NANOS: i64 = 100_000_000;
/// Шаг гироскопа: 400 Гц, как у телефона.
const GYRO_STEP_NANOS: i64 = 2_500_000;
/// Шаг датчика гравитации: 50 Гц.
const GRAVITY_STEP_NANOS: i64 = 20_000_000;
/// Шаг акселерометра и необработанных датчиков: 100 Гц (у телефона 400, но эталон в репозитории должен быть мал).
const MOTION_STEP_NANOS: i64 = 10_000_000;
/// Шаг датчика света производителя: 10 Гц.
const LIGHT_STEP_NANOS: i64 = 100_000_000;
/// Имена камер, чьи описания кладёт сцена с описаниями.
const DESCRIBED_CAMERAS: [&str; 3] = ["1", "2", "3"];
/// Владельцы памяти синтетической описи: сброшены на первом кадре.
const RESET_OWNERS: [&str; 3] = ["denoise_history", "stabilizer_memory", "auto_exposure"];
/// Оставленная память синтетической описи: вход, а не память алгоритма.
const KEPT_OWNER: &str = "white";
/// На сколько кадры второй камеры позже кадров основной.
const SECONDARY_LAG_NANOS: i64 = 3_000_000;

/// Записанный кадр: то, что обязан вернуть читатель.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticFrame {
    pub stream: SceneStream,
    pub header: SceneFrameHeader,
}

/// Что на самом деле лежит в сцене.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticTruth {
    /// Кадры в том порядке, в котором их писали.
    pub frames: Vec<SyntheticFrame>,
    /// Датчики в порядке открытия с показаниями, которые в них записаны.
    pub sensors: Vec<SyntheticSensorTruth>,
    /// Кадр, на котором кончился разгон; `None` — разгон не кончился.
    pub warm_up_end: Option<SceneFrameRef>,
    /// Сбросы памяти, записанные в опись.
    pub memory_resets: Vec<MemoryReset>,
    /// Имя файла журнала-заглушки в каталоге сцены.
    pub journal_file_name: String,
    pub summary: SceneSummary,
}

/// Что записано в файл одного датчика.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticSensorTruth {
    pub file: String,
    pub descriptor: SensorDescriptor,
    pub samples: Vec<SensorSample>,
}

impl SyntheticTruth {
    /// Кадры одного потока по порядку: номер в списке — номер кадра в сцене.
    pub fn frames_of(&self, stream: SceneStream) -> Vec<&SyntheticFrame> {
        self.frames.iter().filter(|frame| frame.stream == stream).collect()
    }
}

/// Пишет сцену по сценарию в каталог `directory` (его создаёт писатель).
pub fn write_synthetic_scene(directory: &Path, plan: &SyntheticScenePlan) -> Result<SyntheticTruth, SceneWriteError> {
    write_synthetic_scene_with_inputs(directory, plan, &SyntheticInputs::default())
}

/// Входы сцены, которые задаёт сам тест: настоящие на вид описания камер и части конфигурации.
///
/// Встроенные описания синтетической сцены — случайные записи: разбор характеристик камеры их не принимает.
/// Описания отсюда требуют `content.camera_descriptions == false`, иначе писатель откажет повтором камеры.
#[derive(Debug, Clone, Default)]
pub struct SyntheticInputs {
    /// (камера, капля описания).
    pub camera_descriptions: Vec<(&'static str, Vec<u8>)>,
    /// (часть конфигурации, её текст).
    pub configs: Vec<(ConfigPart, String)>,
    /// Текст журнала сцены; `None` — заглушка: она доказывает связь по имени и сумме, но читать в ней нечего.
    pub journal: Option<String>,
}

/// Как [`write_synthetic_scene`], но с описаниями камер и частями конфигурации вызывающего.
pub fn write_synthetic_scene_with_inputs(
    directory: &Path,
    plan: &SyntheticScenePlan,
    inputs: &SyntheticInputs,
) -> Result<SyntheticTruth, SceneWriteError> {
    let mut recording = SyntheticRecording::start(directory, plan)?;
    for (camera, description) in &inputs.camera_descriptions {
        recording.writer.store_camera_description(camera, description)?;
    }
    for (part, text) in &inputs.configs {
        recording.writer.store_config(part.clone(), text)?;
    }
    for act in &plan.acts {
        recording.perform(act)?;
    }
    recording.finish(directory, plan, inputs.journal.as_deref().unwrap_or(STUB_JOURNAL))
}

/// Показание датчика как функция времени.
type SensorModel = Box<dyn Fn(i64) -> SensorSample>;

/// Датчик, который ведёт генератор: номер в сцене, шаг, следующий момент и что уже записано.
struct SyntheticSensor {
    id: SensorStreamId,
    descriptor: SensorDescriptor,
    step_nanos: i64,
    next_nanos: i64,
    sample_at: SensorModel,
    written: Vec<SensorSample>,
}

impl SyntheticSensor {
    /// Время последнего записанного показания: потеря называет его в `after`.
    fn last_written(&self) -> Option<BoottimeNanos> {
        self.written.last().map(|sample| sample.time)
    }
}

/// Ход записи: часы, открытые потоки и то, что уже записано.
struct SyntheticRecording {
    writer: SceneWriter,
    layout: SyntheticFrameLayout,
    /// Время следующего кадра основной камеры.
    now_nanos: i64,
    /// Номера кадров камеры: у каждого потока свои.
    next_sequence: [u64; 2],
    secondary_is_open: bool,
    /// Сколько кадров основная камера потеряла перед следующим.
    pending_loss: CameraLossBefore,
    with_audio: bool,
    with_raw_results: bool,
    appearance: SyntheticAppearance,
    /// Камера каждого потока сейчас: от неё зависит картинка.
    stream_cameras: [&'static str; 2],
    /// Датчики; гироскоп всегда первый, гравитация второй.
    sensors: Vec<SyntheticSensor>,
    next_audio_frame: u64,
    frames: Vec<SyntheticFrame>,
    warm_up_end: Option<SceneFrameRef>,
    memory_resets: Vec<MemoryReset>,
}

impl SyntheticRecording {
    fn start(directory: &Path, plan: &SyntheticScenePlan) -> Result<Self, SceneWriteError> {
        let mut writer = SceneWriter::create(directory, scene_start(plan))?;
        writer.store_config(ConfigPart::AppSettings, "{\"video\":{\"fps\":60}}")?;
        if let Ok(name) = ProfileName::new("noise") {
            writer.store_config(ConfigPart::DeviceProfile { name }, "{\"scale\":1.5e-4}")?;
        }
        if plan.content.white {
            writer.store_config(
                ConfigPart::White,
                "{\"kelvin\":5200,\"origin\":\"phone\",\"auto\":false}",
            )?;
        }
        if plan.content.camera_descriptions {
            for camera in DESCRIBED_CAMERAS {
                writer.store_camera_description(camera, &camera_description_blob(camera))?;
            }
        }
        writer.open_stream(
            SceneStream::Main,
            stream_source(
                plan.layout,
                "2",
                plan.appearance.active_array(plan.layout),
                plan.appearance.color_calibration(),
            ),
        )?;
        if plan.with_audio {
            writer.open_audio(audio_format())?;
        }
        let first = FIRST_FRAME_NANOS - SENSOR_LEAD_NANOS;
        let mut sensors = Vec::new();
        let gyro = gyro_model(plan.appearance.motion);
        let mut open = |kind, rate_hz, step_nanos, sample_at: SensorModel| -> Result<(), SceneWriteError> {
            let descriptor = sensor_descriptor(kind, Some(rate_hz));
            sensors.push(SyntheticSensor {
                id: writer.open_sensor(descriptor.clone())?,
                descriptor,
                step_nanos,
                next_nanos: first,
                sample_at,
                written: Vec::new(),
            });
            Ok(())
        };
        open(SensorKind::Gyroscope, 400.0, GYRO_STEP_NANOS, Box::new(gyro))?;
        open(SensorKind::Gravity, 50.0, GRAVITY_STEP_NANOS, Box::new(gravity_at))?;
        if plan.content.extra_sensors {
            open(
                SensorKind::Accelerometer,
                100.0,
                MOTION_STEP_NANOS,
                Box::new(accelerometer_at),
            )?;
            open(
                SensorKind::GyroscopeUncalibrated,
                100.0,
                MOTION_STEP_NANOS,
                Box::new(move |time| gyro_uncalibrated_from(gyro(time))),
            )?;
            open(
                SensorKind::AccelerometerUncalibrated,
                100.0,
                MOTION_STEP_NANOS,
                Box::new(accelerometer_uncalibrated_at),
            )?;
            open(SensorKind::Vendor, 10.0, LIGHT_STEP_NANOS, Box::new(rear_light_at))?;
        }
        Ok(Self {
            writer,
            layout: plan.layout,
            now_nanos: FIRST_FRAME_NANOS,
            next_sequence: [100, 0],
            secondary_is_open: false,
            pending_loss: CameraLossBefore::NotJudged,
            with_audio: plan.with_audio,
            with_raw_results: plan.content.raw_results,
            appearance: plan.appearance,
            stream_cameras: ["2", "1"],
            sensors,
            next_audio_frame: 0,
            frames: Vec::new(),
            warm_up_end: None,
            memory_resets: Vec::new(),
        })
    }

    fn perform(&mut self, act: &SyntheticAct) -> Result<(), SceneWriteError> {
        let step = FRAME_RATE.frame_interval_nanos;
        match act {
            SyntheticAct::Frames(count) => {
                for _ in 0..*count {
                    self.step(Some(RequestOrigin::Repeating))?;
                }
            }
            SyntheticAct::OneShot(origin) => self.step(Some(*origin))?,
            SyntheticAct::FrameWithoutCapture => self.step(None)?,
            SyntheticAct::CameraLoss(frames) => {
                self.now_nanos += step * i64::from(frames.get());
                self.pending_loss = CameraLossBefore::Lost {
                    frames: (*frames).into(),
                };
            }
            SyntheticAct::SwitchCamera {
                camera,
                cause,
                unrecorded_frames,
            } => self.switch_camera(camera, cause, *unrecorded_frames)?,
            SyntheticAct::OpenSecondary => {
                let active_array = self.appearance.active_array(self.layout);
                let source = stream_source(self.layout, "1", active_array, self.appearance.color_calibration());
                self.writer.open_stream(SceneStream::Secondary, source)?;
                self.secondary_is_open = true;
            }
            SyntheticAct::Pause { steps } => {
                self.writer.pause(BoottimeNanos::from_nanos(self.now_nanos))?;
                self.now_nanos += step * i64::from(*steps);
                for next_sequence in &mut self.next_sequence {
                    *next_sequence += u64::from(*steps);
                }
                self.writer.resume(BoottimeNanos::from_nanos(self.now_nanos - 1))?;
            }
            SyntheticAct::GyroLoss { steps } => {
                let lost_until = self.now_nanos + step * i64::from(*steps);
                let gyro = &mut self.sensors[0];
                let lost = (lost_until - gyro.next_nanos) / gyro.step_nanos + 1;
                gyro.next_nanos += lost * gyro.step_nanos;
                let loss = SensorLoss {
                    after: gyro.last_written(),
                    before: BoottimeNanos::from_nanos(gyro.next_nanos),
                    samples: Some(lost.unsigned_abs()),
                };
                let id = gyro.id;
                self.writer.record_sensor_loss(id, loss)?;
                for _ in 0..*steps {
                    self.step(Some(RequestOrigin::Repeating))?;
                }
            }
            SyntheticAct::AudioGap => {
                if self.with_audio {
                    self.next_audio_frame += u64::from(AUDIO_BLOCK_FRAMES);
                    self.writer.record_audio_gap(AudioGap {
                        cause: AudioGapCause::CaptureFailed {
                            message: "синтетический разрыв".to_owned(),
                        },
                        lost_frames: Some(u64::from(AUDIO_BLOCK_FRAMES)),
                    })?;
                }
            }
            SyntheticAct::EndWarmUp => {
                let frame = self.last_frame_ref(SceneStream::Main)?;
                self.writer.mark_warm_up_end(frame)?;
                self.warm_up_end = Some(frame);
            }
            SyntheticAct::RecordMemory => self.record_memory()?,
        }
        Ok(())
    }

    /// Ссылка на последний записанный кадр потока.
    fn last_frame_ref(&self, stream: SceneStream) -> Result<SceneFrameRef, SceneWriteError> {
        let last = self
            .frames
            .iter()
            .rev()
            .find(|frame| frame.stream == stream)
            .ok_or(SceneWriteError::StreamNotOpened { stream })?;
        Ok(frame_ref(last))
    }

    /// Сбросы памяти на первом кадре основной камеры и вход, который не сбрасывали.
    fn record_memory(&mut self) -> Result<(), SceneWriteError> {
        let first = self
            .frames
            .iter()
            .find(|frame| frame.stream == SceneStream::Main)
            .map(frame_ref)
            .ok_or(SceneWriteError::StreamNotOpened {
                stream: SceneStream::Main,
            })?;
        for owner in RESET_OWNERS {
            let reset = MemoryReset {
                owner: memory_owner(owner),
                frame: first,
            };
            self.writer.record_memory_reset(reset.clone())?;
            self.memory_resets.push(reset);
        }
        self.writer.record_memory_kept(MemoryKept {
            owner: memory_owner(KEPT_OWNER),
            reason: KeptReason::Input,
        })
    }

    /// Один шаг: кадр каждого открытого потока и всё, что за это время пришло с датчиков и микрофона.
    /// `origin` — чем снят кадр основной камеры; `None` — ответа камеры у него нет.
    /// Смена объектива: кадры, лежавшие в очереди рекордера, выброшены и названы в заголовке нового сегмента.
    fn switch_camera(
        &mut self,
        camera: &'static str,
        cause: &InterruptionCause,
        unrecorded_frames: u32,
    ) -> Result<(), SceneWriteError> {
        let step = FRAME_RATE.frame_interval_nanos;
        let first_unrecorded = self.next_sequence[0];
        // Выброшенные кадры были приняты камерой, поэтому тратят номера и время.
        self.next_sequence[0] += u64::from(unrecorded_frames);
        self.now_nanos += step * i64::from(unrecorded_frames);
        self.pending_loss = CameraLossBefore::NotJudged;
        let active_array = self.appearance.active_array(self.layout);
        let source = stream_source(self.layout, camera, active_array, self.appearance.color_calibration());
        self.stream_cameras[SceneStream::Main as usize] = camera;
        match NonZeroU64::new(u64::from(unrecorded_frames)) {
            Some(count) => {
                let last_unrecorded = first_unrecorded + count.get() - 1;
                let unrecorded =
                    FramesNotRecorded::new(count, FrameSequence(first_unrecorded), FrameSequence(last_unrecorded))?;
                self.writer
                    .change_stream_after_unrecorded_frames(SceneStream::Main, source, cause.clone(), unrecorded)
            }
            None => self.writer.change_stream(SceneStream::Main, source, cause.clone()),
        }
    }

    fn step(&mut self, origin: Option<RequestOrigin>) -> Result<(), SceneWriteError> {
        let loss = std::mem::replace(&mut self.pending_loss, CameraLossBefore::OnPace);
        self.write_frame(SceneStream::Main, self.now_nanos, origin, loss)?;
        if self.secondary_is_open {
            let time = self.now_nanos + SECONDARY_LAG_NANOS;
            self.write_frame(
                SceneStream::Secondary,
                time,
                Some(RequestOrigin::Repeating),
                CameraLossBefore::NotJudged,
            )?;
        }
        self.now_nanos += FRAME_RATE.frame_interval_nanos;
        self.write_sensors()?;
        self.write_audio()
    }

    fn write_frame(
        &mut self,
        stream: SceneStream,
        time_nanos: i64,
        origin: Option<RequestOrigin>,
        camera_loss_before: CameraLossBefore,
    ) -> Result<(), SceneWriteError> {
        let counter = &mut self.next_sequence[stream as usize];
        let sequence = FrameSequence(*counter);
        *counter += 1;
        let sensor_timestamp = SensorTimestamp::from_nanos(time_nanos);
        let mut capture = origin.map_or(
            FrameCaptureMeta::Missing {
                reason: MissingCaptureMeta::PairingTimedOut,
            },
            |origin| capture_for(sequence, sensor_timestamp, origin),
        );
        self.appearance.breathe_white(&mut capture, sequence);
        let header = SceneFrameHeader {
            frame: FrameHeader {
                sequence,
                sensor_timestamp,
                capture,
            },
            camera_loss_before,
        };
        let camera = self.stream_cameras[stream as usize];
        let bytes = self.appearance.frame_bytes(self.layout, stream, camera, sequence);
        // Капля ответа камеры есть у кадра, у которого есть сам ответ.
        let has_raw_result = self.with_raw_results && matches!(capture, FrameCaptureMeta::Paired(_));
        let outcome = if has_raw_result {
            let raw_result = raw_result_blob(stream, sequence);
            self.writer
                .write_frame_with_raw_result(stream, header, &bytes, &raw_result)?
        } else {
            self.writer.write_frame(stream, header, &bytes)?
        };
        match outcome {
            SceneFrameOutcome::Written(_) => self.frames.push(SyntheticFrame { stream, header }),
            // Предел объёма из сценария: дальше сцена просто не растёт, как у настоящего рекордера.
            SceneFrameOutcome::SceneFull => {}
        }
        Ok(())
    }

    fn write_sensors(&mut self) -> Result<(), SceneWriteError> {
        for sensor in &mut self.sensors {
            let mut batch = Vec::new();
            while sensor.next_nanos <= self.now_nanos {
                batch.push((sensor.sample_at)(sensor.next_nanos));
                sensor.next_nanos += sensor.step_nanos;
            }
            self.writer.append_sensor(sensor.id, &batch)?;
            sensor.written.extend(batch);
        }
        Ok(())
    }

    fn write_audio(&mut self) -> Result<(), SceneWriteError> {
        let rate = i64::from(audio_format().sample_rate_hz);
        while self.with_audio {
            let first_frame = i64::try_from(self.next_audio_frame).unwrap_or(i64::MAX);
            let time = FIRST_FRAME_NANOS + first_frame * 1_000_000_000 / rate;
            if time > self.now_nanos {
                break;
            }
            let header = AudioBlockHeader {
                time: BoottimeNanos::from_nanos(time),
                time_source: AudioTimeSource::Platform,
                frames: AUDIO_BLOCK_FRAMES,
            };
            self.writer.append_audio(header, &audio_block(self.next_audio_frame))?;
            self.next_audio_frame += u64::from(AUDIO_BLOCK_FRAMES);
        }
        Ok(())
    }

    /// `journal` пишется как есть: формата журнала этот crate не знает.
    fn finish(
        self,
        directory: &Path,
        plan: &SyntheticScenePlan,
        journal: &str,
    ) -> Result<SyntheticTruth, SceneWriteError> {
        let journal_file_name = format!("{}.journal.jsonl", plan.scene_id);
        std::fs::write(directory.join(&journal_file_name), journal)
            .map_err(|source| SceneWriteError::from_io(ScenePlace::whole(&journal_file_name), source))?;
        let summary = self.writer.finish(SceneClosing {
            ending: plan.ending.clone(),
            end_facts: environment_facts("light", 0.75),
            journal: JournalAtClosing::InSceneDirectory {
                file_name: journal_file_name.clone(),
            },
            reader_pool_exhaustions: plan.reader_pool_exhaustions,
        })?;
        let sensors = self
            .sensors
            .into_iter()
            .map(|sensor| SyntheticSensorTruth {
                file: sensor_file_name(&sensor.descriptor),
                descriptor: sensor.descriptor,
                samples: sensor.written,
            })
            .collect();
        Ok(SyntheticTruth {
            frames: self.frames,
            sensors,
            warm_up_end: self.warm_up_end,
            memory_resets: self.memory_resets,
            journal_file_name,
            summary,
        })
    }
}

fn scene_start(plan: &SyntheticScenePlan) -> SceneStart {
    SceneStart {
        scene_id: plan.scene_id.clone(),
        origin: SeriesOrigin::Scenario {
            name: "synthetic".to_owned(),
        },
        environment: RecordingEnvironment {
            app_build: "synthetic 0.1.0".to_owned(),
            device: "synthetic-device".to_owned(),
        },
        build_revision: Some("0123abcd".to_owned()),
        started: SeriesStamp {
            boottime: BoottimeNanos::from_nanos(FIRST_FRAME_NANOS - SENSOR_LEAD_NANOS),
            wall_clock_millis: 1_800_000_000_000,
        },
        start_facts: environment_facts("none", 0.5),
        limits: plan.limits,
        warm_up: plan.warm_up,
    }
}

fn environment_facts(thermal_status: &str, headroom: f32) -> EnvironmentFacts {
    EnvironmentFacts {
        thermal: Some(ThermalFacts {
            status: thermal_status.to_owned(),
            headroom: Some(headroom),
        }),
        free_space_bytes: Some(100_000_000_000),
    }
}

fn frame_ref(frame: &SyntheticFrame) -> SceneFrameRef {
    SceneFrameRef {
        stream: frame.stream,
        sequence: frame.header.frame.sequence,
        sensor_timestamp: frame.header.frame.sensor_timestamp,
    }
}

/// Владелец памяти из литерала генератора.
#[expect(
    clippy::expect_used,
    reason = "литералы генератора: неверный идентификатор — ошибка самого генератора"
)]
fn memory_owner(owner: &str) -> MemoryOwner {
    MemoryOwner::new(owner).expect("идентификатор владельца памяти из литерала годится")
}

/// Имя файла датчика, под которым его запишет писатель (первый датчик такого типа).
fn sensor_file_name(descriptor: &SensorDescriptor) -> String {
    descriptor.kind.fixed_file_name().map_or_else(
        || {
            SensorSlug::from_platform_type(&descriptor.platform_string_type)
                .map(|slug| slug.file_name(1))
                .unwrap_or_default()
        },
        str::to_owned,
    )
}
