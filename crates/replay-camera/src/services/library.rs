//! Дорожки датчиков, нагрева и звука, прочитанные из сцен один раз при открытии служб.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use frame_journal::input_reader::{InputLine, JournalInput};
use frame_journal::record::ThermalLevel;
use raw_series::scene::SensorLine;
use scene_inputs::{JournalInputsState, SceneInputs, SensorKind};
use shell_contract::gravity::GravityVector;
use shell_contract::motion::AngularVelocity;
use shell_contract::thermal::ThermalStatus;

use super::ServicesError;
use super::audio_track::AudioTrack;
use super::cursor::Stamped;
use crate::timeline::SceneName;

/// Сцена, из которой играют службы: то же имя, что у отрезков шкалы.
#[derive(Debug, Clone)]
pub struct ServiceScene {
    pub name: SceneName,
    pub directory: PathBuf,
}

/// Нагрев, записанный в сцене.
#[derive(Debug, Clone)]
pub(super) struct ThermalTrack {
    /// Статус в начале записи.
    pub(super) start: ThermalStatus,
    /// Запас до троттлинга в начале записи; при сменах статуса сцена его не пишет.
    pub(super) start_headroom: Option<f32>,
    /// Смены статуса по журналу сцены (схема 3).
    pub(super) changes: Vec<Stamped<ThermalStatus>>,
}

impl ThermalTrack {
    /// Статус в момент `scene_ns` и сколько смен к нему уже случилось.
    pub(super) fn status_at(&self, scene_ns: i64) -> (ThermalStatus, usize) {
        let passed = self.changes.partition_point(|change| change.scene_ns <= scene_ns);
        let status = passed
            .checked_sub(1)
            .map_or(self.start, |last| self.changes[last].value);
        (status, passed)
    }
}

/// Всё, что службы берут из одной сцены.
#[derive(Debug)]
pub(super) struct SceneTracks {
    pub(super) name: SceneName,
    pub(super) gyro: Vec<Stamped<AngularVelocity>>,
    pub(super) gravity: Vec<Stamped<GravityVector>>,
    pub(super) accelerometer: Vec<Stamped<[f32; 3]>>,
    pub(super) thermal: Option<ThermalTrack>,
    pub(super) audio: Option<Arc<AudioTrack>>,
    /// Метка кадра → до какой метки гироскоп видел телефон (пошаговый прогон); пусто — журнал отметок не писал.
    pub(super) gyro_marks: BTreeMap<i64, i64>,
}

impl SceneTracks {
    pub(super) fn load(scene: &ServiceScene) -> Result<Self, ServicesError> {
        let failure = |reason: String| ServicesError::Scene {
            directory: scene.directory.clone(),
            reason,
        };
        let inputs = SceneInputs::open(&scene.directory).map_err(|error| failure(error.to_string()))?;
        let triples = |kind| load_triples(&inputs, kind).map_err(failure);
        let gyro = triples(SensorKind::Gyroscope)?
            .into_iter()
            .map(|sample| Stamped {
                scene_ns: sample.scene_ns,
                value: AngularVelocity {
                    x_rad_per_s: sample.value[0],
                    y_rad_per_s: sample.value[1],
                    z_rad_per_s: sample.value[2],
                },
            })
            .collect();
        let gravity = triples(SensorKind::Gravity)?
            .into_iter()
            .map(|sample| Stamped {
                scene_ns: sample.scene_ns,
                value: GravityVector {
                    x: sample.value[0],
                    y: sample.value[1],
                    z: sample.value[2],
                },
            })
            .collect();
        let accelerometer = triples(SensorKind::Accelerometer)?;
        // Файлы звука писатель заводит и без микрофона: дорожка без единого блока — это «звука нет».
        let audio = match inputs.audio() {
            Some(audio) => Some(AudioTrack::load(audio.clone()).map_err(|error| failure(format!("звук: {error}")))?)
                .filter(|track| !track.blocks.is_empty())
                .map(Arc::new),
            None => None,
        };
        Ok(Self {
            name: scene.name.clone(),
            gyro,
            gravity,
            accelerometer,
            thermal: load_thermal(&inputs).map_err(failure)?,
            audio,
            gyro_marks: inputs.gyro_delivery_marks(),
        })
    }
}

/// Показания трёхосного датчика; у сцены без него — пусто. Строки потерь пропускаются: дыра остаётся дырой по меткам.
fn load_triples(inputs: &SceneInputs, kind: SensorKind) -> Result<Vec<Stamped<[f32; 3]>>, String> {
    let Some(id) = inputs.sensor_with_kind(kind) else {
        return Ok(Vec::new());
    };
    let lines = inputs.sensor_lines(id).map_err(|error| error.to_string())?;
    let mut samples = Vec::new();
    for line in lines {
        let line = line.map_err(|error| format!("датчик {kind:?}: {error}"))?;
        let SensorLine::Sample(sample) = line else { continue };
        let [x, y, z, ..] = sample.values.as_slice() else {
            return Err(format!("датчик {kind:?}: в показании меньше трёх чисел"));
        };
        samples.push(Stamped {
            scene_ns: sample.time.as_nanos(),
            value: [*x, *y, *z],
        });
    }
    Ok(samples)
}

fn load_thermal(inputs: &SceneInputs) -> Result<Option<ThermalTrack>, String> {
    let Some(facts) = &inputs.start_facts().thermal else {
        return Ok(None);
    };
    let start = thermal_status_named(&facts.status)
        .ok_or_else(|| format!("неизвестный статус нагрева «{}» в манифесте", facts.status))?;
    let changes = match inputs.journal() {
        JournalInputsState::Available(journal) => thermal_changes(&journal.lines),
        // Нет входов (журнал схем 1–2, нет журнала): известен только стартовый статус.
        JournalInputsState::PredatesInputs { .. }
        | JournalInputsState::Absent(_)
        | JournalInputsState::Unreadable(_) => Vec::new(),
    };
    Ok(Some(ThermalTrack {
        start,
        start_headroom: facts.headroom,
        changes,
    }))
}

/// Смены нагрева из записей-входов по времени телефона.
pub(super) fn thermal_changes(lines: &[InputLine]) -> Vec<Stamped<ThermalStatus>> {
    let mut changes: Vec<_> = lines
        .iter()
        .filter_map(|line| match line.input {
            JournalInput::ThermalChanged(change) => Some(Stamped {
                scene_ns: i64::try_from(line.t_ns).unwrap_or(i64::MAX),
                value: status_of_level(change.to),
            }),
            _ => None,
        })
        .collect();
    changes.sort_by_key(|change| change.scene_ns);
    changes
}

fn status_of_level(level: ThermalLevel) -> ThermalStatus {
    match level {
        ThermalLevel::None => ThermalStatus::None,
        ThermalLevel::Light => ThermalStatus::Light,
        ThermalLevel::Moderate => ThermalStatus::Moderate,
        ThermalLevel::Severe => ThermalStatus::Severe,
        ThermalLevel::Critical => ThermalStatus::Critical,
        ThermalLevel::Emergency => ThermalStatus::Emergency,
        ThermalLevel::Shutdown => ThermalStatus::Shutdown,
    }
}

fn thermal_status_named(name: &str) -> Option<ThermalStatus> {
    [
        ThermalStatus::None,
        ThermalStatus::Light,
        ThermalStatus::Moderate,
        ThermalStatus::Severe,
        ThermalStatus::Critical,
        ThermalStatus::Emergency,
        ThermalStatus::Shutdown,
    ]
    .into_iter()
    .find(|status| status.name() == name)
}

#[cfg(test)]
mod tests {
    use frame_journal::record::ThermalChangedInput;

    use super::*;

    fn change(t_ns: u64, to: ThermalLevel) -> InputLine {
        InputLine {
            n: t_ns,
            t_ns,
            input: JournalInput::ThermalChanged(ThermalChangedInput {
                from: ThermalLevel::None,
                to,
            }),
        }
    }

    #[test]
    fn journal_thermal_changes_take_effect_at_their_recorded_time() {
        let track = ThermalTrack {
            start: ThermalStatus::Light,
            start_headroom: None,
            changes: thermal_changes(&[change(300, ThermalLevel::Severe), change(100, ThermalLevel::Moderate)]),
        };
        assert_eq!(track.status_at(99), (ThermalStatus::Light, 0));
        assert_eq!(track.status_at(100), (ThermalStatus::Moderate, 1));
        assert_eq!(track.status_at(299), (ThermalStatus::Moderate, 1));
        assert_eq!(track.status_at(10_000), (ThermalStatus::Severe, 2));
    }
}
