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

use std::path::Path;

use camera_contract::capture_result::SensorTimestamp;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, MissingCaptureMeta};
use camera_contract::three_a::RequestOrigin;
use shell_contract::clock::BoottimeNanos;

pub use self::content::SyntheticFrameLayout;
use self::content::{
    AUDIO_BLOCK_FRAMES, FRAME_RATE, audio_block, audio_format, capture_for, gravity_at, gyro_at, stream_source,
};
use super::audio_line::{AudioGap, AudioGapCause, AudioTimeSource};
use super::audio_writer::AudioBlockHeader;
use super::config_part::{ConfigPart, ProfileName};
use super::error::SceneWriteError;
use super::files::ScenePlace;
use super::frame_line::CameraLossBefore;
use super::manifest::{GpuMemoryAtStart, SceneEnding, SceneId, SceneLimits};
use super::recording::{JournalAtClosing, SceneClosing, SceneFrameHeader, SceneFrameOutcome, SceneStart, SceneSummary};
use super::segment::SceneStream;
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
    /// Основной поток переключается на другую камеру.
    SwitchCamera {
        camera: &'static str,
        cause: InterruptionCause,
    },
    /// Открывается вторая камера.
    OpenSecondary,
    /// Запись стоит на паузе столько шагов кадра; камера работает дальше.
    Pause { steps: u32 },
    /// Кольцо гироскопа вытеснило показания за столько шагов кадра.
    GyroLoss { steps: u32 },
    /// Микрофон замолчал на один шаг звука.
    AudioGap,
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
    pub ending: SceneEnding,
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
            ending: SceneEnding::Stopped,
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
                SyntheticAct::CameraLoss(std::num::NonZeroU32::MIN),
                SyntheticAct::Frames(2),
                SyntheticAct::OneShot(RequestOrigin::FlashStill { shot: FlashShotId(7) }),
                SyntheticAct::FrameWithoutCapture,
                SyntheticAct::SwitchCamera {
                    camera: "3",
                    cause: InterruptionCause::CameraSwitched,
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
    /// Имя файла журнала-заглушки в каталоге сцены.
    pub journal_file_name: String,
    pub summary: SceneSummary,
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
    next_gyro_nanos: i64,
    next_gravity_nanos: i64,
    next_audio_frame: u64,
    frames: Vec<SyntheticFrame>,
}

impl SyntheticRecording {
    fn start(directory: &Path, plan: &SyntheticScenePlan) -> Result<Self, SceneWriteError> {
        let mut writer = SceneWriter::create(directory, scene_start(plan))?;
        writer.store_config(ConfigPart::AppSettings, "{\"video\":{\"fps\":60}}")?;
        if let Ok(name) = ProfileName::new("noise") {
            writer.store_config(ConfigPart::DeviceProfile { name }, "{\"scale\":1.5e-4}")?;
        }
        writer.open_stream(SceneStream::Main, stream_source(plan.layout, "2"))?;
        if plan.with_audio {
            writer.open_audio(audio_format())?;
        }
        Ok(Self {
            writer,
            layout: plan.layout,
            now_nanos: FIRST_FRAME_NANOS,
            next_sequence: [100, 0],
            secondary_is_open: false,
            pending_loss: CameraLossBefore::NotJudged,
            with_audio: plan.with_audio,
            next_gyro_nanos: FIRST_FRAME_NANOS - SENSOR_LEAD_NANOS,
            next_gravity_nanos: FIRST_FRAME_NANOS - SENSOR_LEAD_NANOS,
            next_audio_frame: 0,
            frames: Vec::new(),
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
            SyntheticAct::SwitchCamera { camera, cause } => {
                // Кадры, снятые во время смены, до записи не дошли: номер камеры уходит вперёд.
                self.next_sequence[0] += 2;
                self.now_nanos += step * 2;
                self.pending_loss = CameraLossBefore::NotJudged;
                self.writer
                    .change_stream(SceneStream::Main, stream_source(self.layout, camera), cause.clone())?;
            }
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
                let lost = (lost_until - self.next_gyro_nanos) / GYRO_STEP_NANOS + 1;
                self.next_gyro_nanos += lost * GYRO_STEP_NANOS;
                self.writer
                    .record_gyro_loss(BoottimeNanos::from_nanos(self.next_gyro_nanos), lost.unsigned_abs())?;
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
        }
        Ok(())
    }

    /// Один шаг: кадр каждого открытого потока и всё, что за это время пришло с датчиков и микрофона.
    /// `origin` — чем снят кадр основной камеры; `None` — ответа камеры у него нет.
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
        match self.writer.write_frame(stream, header, &bytes)? {
            SceneFrameOutcome::Written(_) => self.frames.push(SyntheticFrame { stream, header }),
            // Предел объёма из сценария: дальше сцена просто не растёт, как у настоящего рекордера.
            SceneFrameOutcome::SceneFull => {}
        }
        Ok(())
    }

    fn write_sensors(&mut self) -> Result<(), SceneWriteError> {
        let mut gyro = Vec::new();
        while self.next_gyro_nanos <= self.now_nanos {
            gyro.push(gyro_at(self.next_gyro_nanos));
            self.next_gyro_nanos += GYRO_STEP_NANOS;
        }
        self.writer.append_gyro(&gyro)?;
        let mut gravity = Vec::new();
        while self.next_gravity_nanos <= self.now_nanos {
            gravity.push(gravity_at(self.next_gravity_nanos));
            self.next_gravity_nanos += GRAVITY_STEP_NANOS;
        }
        self.writer.append_gravity(&gravity)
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
            reader_pool_exhaustions: 0,
        })?;
        Ok(SyntheticTruth {
            frames: self.frames,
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
        gpu_memory: GpuMemoryAtStart::ResetBeforeFirstFrame,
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
