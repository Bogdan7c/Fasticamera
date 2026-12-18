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

mod content;

use std::num::NonZeroU64;
use std::path::Path;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, MissingCaptureMeta};
use camera_contract::three_a::RequestOrigin;
use shell_contract::clock::BoottimeNanos;

use self::content::{
    AUDIO_BLOCK_FRAMES, FRAME_RATE, accelerometer_at, accelerometer_uncalibrated_at, audio_block, audio_format,
    capture_for, gravity_at, gyro_at, gyro_uncalibrated_at, rear_light_at, stream_source,
};
pub use self::content::{SyntheticFrameLayout, camera_description_blob, raw_result_blob, sensor_descriptor};
use super::audio_line::{AudioGap, AudioGapCause, AudioTimeSource};
use super::audio_writer::AudioBlockHeader;
use super::config_part::{ConfigPart, ProfileName};
use super::error::SceneWriteError;
use super::files::ScenePlace;
use super::frame_line::CameraLossBefore;
use super::manifest::{SceneEnding, SceneId, SceneLimits};
use super::memory::{KeptReason, MemoryKept, MemoryOwner, MemoryReset, SceneFrameRef};
use super::recording::{JournalAtClosing, SceneClosing, SceneFrameHeader, SceneFrameOutcome, SceneStart, SceneSummary};
use super::segment::{FramesNotRecorded, SceneStream};
use super::sensor::{SensorDescriptor, SensorKind, SensorSample, SensorSlug, SensorStreamId};
use super::sensor_line::SensorLoss;
use super::warm_up::WarmUpPlan;
use super::writer::SceneWriter;
use crate::manifest::{
    EnvironmentFacts, InterruptionCause, RecordingEnvironment, SeriesOrigin, SeriesStamp, ThermalFacts,
};
use crate::writer::FrameHeader;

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

/// Что происходит в сцене.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyntheticAct {
    /// Столько шагов подряд; на каждом шаге каждый открытый поток снимает по кадру.
    Frames(u32),
    /// Один шаг, на котором основная камера снимает кадр по разовому запросу.
    OneShot(RequestOrigin),
    /// Один шаг, на котором у кадра основной камеры нет ответа камеры.
    FrameWithoutCapture,
    /// Основная камера теряет столько кадров: в метках дыра, следующий кадр несёт пометку.
    CameraLoss(std::num::NonZeroU32),
    /// Основной поток переключается на другую камеру. `unrecorded_frames` — сколько кадров старой камеры лежало в
    /// очереди рекордера и выброшено при смене (0 — очередь была пуста); они названы в заголовке нового сегмента.
    SwitchCamera {
        camera: &'static str,
        cause: InterruptionCause,
        unrecorded_frames: u32,
    },
    /// Открывается вторая камера.
    OpenSecondary,
    /// Запись стоит на паузе столько шагов кадра; камера работает дальше.
    Pause { steps: u32 },
    /// Кольцо гироскопа вытеснило показания за столько шагов кадра.
    GyroLoss { steps: u32 },
    /// Микрофон замолчал на один шаг звука.
    AudioGap,
    /// Разгон кончился на последнем записанном кадре основной камеры.
    EndWarmUp,
    /// Опись памяти: у владельцев `RESET_OWNERS` память сброшена на первом кадре основной камеры, `KEPT_OWNER`
    /// оставлена.
    RecordMemory,
}

/// Что кроме кадров, гироскопа, гравитации и звука кладёт синтетическая сцена. По умолчанию — ничего.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyntheticContent {
    /// Акселерометр, необработанные гироскоп и акселерометр и датчик света производителя.
    pub extra_sensors: bool,
    /// Полный ответ камеры («капля») у каждого кадра, у которого есть ответ камеры.
    pub raw_results: bool,
    /// Описания камер целиком («1», «2», «3»).
    pub camera_descriptions: bool,
    /// Часть конфигурации «белое».
    pub white: bool,
}

impl SyntheticContent {
    /// Всё, что умеет формат.
    pub const ALL: Self = Self {
        extra_sensors: true,
        raw_results: true,
        camera_descriptions: true,
        white: true,
    };
}

/// Сценарий синтетической сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct SyntheticScenePlan {
    pub scene_id: SceneId,
    pub layout: SyntheticFrameLayout,
    pub limits: SceneLimits,
    pub acts: Vec<SyntheticAct>,
    /// Писать ли звук.
    pub with_audio: bool,
    pub content: SyntheticContent,
    pub warm_up: WarmUpPlan,
    pub ending: SceneEnding,
    /// Сколько раз приёмник кадров камеры упёрся в предел пула (пишется в итог сцены; у обычной сцены — ноль).
    pub reader_pool_exhaustions: u64,
}

impl SyntheticScenePlan {
    /// Простая сцена: одна камера, `frames` кадров подряд, один сегмент.
    pub fn plain(scene_id: SceneId, frames: u32) -> Self {
        Self {
            scene_id,
            layout: SyntheticFrameLayout::SMALL,
            limits: SceneLimits {
                scene_bytes: u64::MAX,
                segment_bytes: u64::MAX,
            },
            acts: vec![SyntheticAct::Frames(frames)],
            with_audio: false,
            content: SyntheticContent::default(),
            warm_up: WarmUpPlan {
                duration_nanos: 3_000_000_000,
            },
            ending: SceneEnding::Stopped,
            reader_pool_exhaustions: 0,
        }
    }

    /// Сцена, в которой есть всё, что умеет формат: разрез по размеру, смена объектива, вторая камера, пауза,
    /// потеря камеры, вспышка, кадр без ответа камеры, дыры датчиков и звука.
    pub fn everything(scene_id: SceneId) -> Self {
        use camera_contract::flash::FlashShotId;
        let layout = SyntheticFrameLayout::SMALL;
        Self {
            limits: SceneLimits {
                scene_bytes: u64::MAX,
                // Шесть кадров на файл: длинные отрезки ниже режутся по размеру.
                segment_bytes: layout.frame_length() * 6,
            },
            acts: vec![
                SyntheticAct::Frames(8),
                SyntheticAct::RecordMemory,
                SyntheticAct::EndWarmUp,
                SyntheticAct::CameraLoss(std::num::NonZeroU32::MIN),
                SyntheticAct::Frames(2),
                SyntheticAct::OneShot(RequestOrigin::FlashStill { shot: FlashShotId(7) }),
                SyntheticAct::FrameWithoutCapture,
                SyntheticAct::SwitchCamera {
                    camera: "3",
                    cause: InterruptionCause::CameraSwitched,
                    unrecorded_frames: 2,
                },
                SyntheticAct::Frames(3),
                SyntheticAct::OpenSecondary,
                SyntheticAct::Frames(4),
                SyntheticAct::Pause { steps: 5 },
                SyntheticAct::Frames(3),
                SyntheticAct::GyroLoss { steps: 2 },
                SyntheticAct::AudioGap,
                SyntheticAct::Frames(2),
            ],
            with_audio: true,
            content: SyntheticContent::ALL,
            ..Self::plain(scene_id, 0)
        }
    }
}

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
    let mut recording = SyntheticRecording::start(directory, plan)?;
    for act in &plan.acts {
        recording.perform(act)?;
    }
    recording.finish(directory, plan)
}

/// Датчик, который ведёт генератор: номер в сцене, шаг, следующий момент и что уже записано.
struct SyntheticSensor {
    id: SensorStreamId,
    descriptor: SensorDescriptor,
    step_nanos: i64,
    next_nanos: i64,
    sample_at: fn(i64) -> SensorSample,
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
        writer.open_stream(SceneStream::Main, stream_source(plan.layout, "2"))?;
        if plan.with_audio {
            writer.open_audio(audio_format())?;
        }
        let first = FIRST_FRAME_NANOS - SENSOR_LEAD_NANOS;
        let mut sensors = Vec::new();
        let mut open = |kind, rate_hz, step_nanos, sample_at: fn(i64) -> SensorSample| -> Result<(), SceneWriteError> {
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
        open(SensorKind::Gyroscope, 400.0, GYRO_STEP_NANOS, gyro_at)?;
        open(SensorKind::Gravity, 50.0, GRAVITY_STEP_NANOS, gravity_at)?;
        if plan.content.extra_sensors {
            open(SensorKind::Accelerometer, 100.0, MOTION_STEP_NANOS, accelerometer_at)?;
            open(
                SensorKind::GyroscopeUncalibrated,
                100.0,
                MOTION_STEP_NANOS,
                gyro_uncalibrated_at,
            )?;
            open(
                SensorKind::AccelerometerUncalibrated,
                100.0,
                MOTION_STEP_NANOS,
                accelerometer_uncalibrated_at,
            )?;
            open(SensorKind::Vendor, 10.0, LIGHT_STEP_NANOS, rear_light_at)?;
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
                self.writer
                    .open_stream(SceneStream::Secondary, stream_source(self.layout, "1"))?;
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
        let source = stream_source(self.layout, camera);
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
        let capture = origin.map_or(
            FrameCaptureMeta::Missing {
                reason: MissingCaptureMeta::PairingTimedOut,
            },
            |origin| capture_for(sequence, sensor_timestamp, origin),
        );
        let header = SceneFrameHeader {
            frame: FrameHeader {
                sequence,
                sensor_timestamp,
                capture,
            },
            camera_loss_before,
        };
        let bytes = self.layout.frame_bytes(stream, sequence);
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

    fn finish(self, directory: &Path, plan: &SyntheticScenePlan) -> Result<SyntheticTruth, SceneWriteError> {
        // Формата журнала этот crate не знает: заглушка доказывает связь по имени и сумме.
        let journal_file_name = format!("{}.journal.jsonl", plan.scene_id);
        std::fs::write(
            directory.join(&journal_file_name),
            "{\"k\":\"header\"}\n{\"k\":\"footer\"}\n",
        )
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
