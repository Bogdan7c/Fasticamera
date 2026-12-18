//! Датчики в читателе: общий доступ по номеру и прежние гироскоп и гравитация.
//!
//! Откуда берётся список датчиков: у закрытой сцены — из манифеста (там и описания), у сцены без итога — по именам
//! файлов в каталоге (известные виды и `sensor-*.jsonl`), у серии версии 1 — один гироскоп.

use std::path::Path;

use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySample;
use shell_contract::motion::GyroSample;

use super::{SceneReadError, SceneReader, SceneWarning, open_line_file};
use crate::gyro::{GyroPolicy, GyroSlice, slice_between};
use crate::scene::files::{GRAVITY_FILE_NAME, GYRO_FILE_NAME, ScenePlace, is_plain_file_name};
use crate::scene::manifest::SceneManifest;
use crate::scene::sensor::{SensorKind, SensorSample, SensorStreamId};
use crate::scene::sensor_reader::{SceneSensor, SensorEntry, SensorLines, SensorSource, SensorWindow};
use crate::scene::sensor_typed::{gravity_of_sample, gyro_of_sample};

/// Открывает датчики сцены версии 2.
pub(super) fn open_sensors(
    directory: &Path,
    manifest: &SceneManifest,
    is_abandoned: bool,
    warnings: &mut Vec<SceneWarning>,
) -> Result<Vec<SensorEntry>, SceneReadError> {
    if is_abandoned {
        return sensors_by_file_name(directory, warnings);
    }
    let mut sensors = Vec::new();
    for record in &manifest.sensors {
        if !is_plain_file_name(&record.file) {
            return Err(SceneReadError::Inconsistent {
                place: ScenePlace::whole(crate::place::MANIFEST_FILE_NAME),
                message: format!("файл датчика «{}» ведёт за пределы каталога сцены", record.file),
            });
        }
        let lines = open_line_file(directory, &record.file, false, warnings)?;
        sensors.push(SensorEntry {
            info: SceneSensor {
                file: record.file.clone(),
                kind: record.description.kind,
                description: Some(record.description.clone()),
                summary: Some(record.summary),
            },
            source: SensorSource::of_scene(lines, &record.file),
        });
    }
    Ok(sensors)
}

/// Сцена без итога: датчики находятся по файлам. Известные виды — в постоянном порядке, датчики производителя —
/// по имени. Описаний нет: они в итоговом манифесте.
fn sensors_by_file_name(
    directory: &Path,
    warnings: &mut Vec<SceneWarning>,
) -> Result<Vec<SensorEntry>, SceneReadError> {
    let to_error = |source| SceneReadError::io(ScenePlace::whole("."), source);
    let mut found: Vec<(SensorKind, String)> = Vec::new();
    for entry in std::fs::read_dir(directory).map_err(to_error)? {
        let file_name = entry.map_err(to_error)?.file_name();
        let sensor = file_name
            .to_str()
            .and_then(|name| SensorKind::of_file_name(name).map(|kind| (kind, name.to_owned())));
        found.extend(sensor);
    }
    // `SensorKind` упорядочен как перечисление (известные виды, затем `Vendor`), внутри вида — по имени файла.
    found.sort();
    let mut sensors = Vec::new();
    for (kind, file) in found {
        let lines = open_line_file(directory, &file, true, warnings)?;
        sensors.push(SensorEntry {
            source: SensorSource::of_scene(lines, &file),
            info: SceneSensor {
                file,
                kind,
                description: None,
                summary: None,
            },
        });
    }
    Ok(sensors)
}

impl SceneReader {
    /// Датчики сцены с номерами для запросов ниже.
    pub fn sensors(&self) -> Vec<(SensorStreamId, &SceneSensor)> {
        self.sensors
            .iter()
            .enumerate()
            .filter_map(|(position, entry)| Some((SensorStreamId(u16::try_from(position).ok()?), &entry.info)))
            .collect()
    }

    /// Первый датчик этого вида; `None` — такого в сцене нет.
    pub fn sensor_with_kind(&self, kind: SensorKind) -> Option<SensorStreamId> {
        self.sensors()
            .into_iter()
            .find(|(_, sensor)| sensor.kind == kind)
            .map(|(id, _)| id)
    }

    fn sensor_entry(&self, id: SensorStreamId) -> Result<&SensorEntry, SceneReadError> {
        self.sensors
            .get(id.position())
            .ok_or(SceneReadError::SensorAbsent { id })
    }

    /// Показания датчика в `[from, to]` и по соседу с каждой стороны.
    pub fn sensor_window(
        &self,
        id: SensorStreamId,
        from: BoottimeNanos,
        to: BoottimeNanos,
    ) -> Result<SensorWindow<SensorSample>, SceneReadError> {
        self.sensor_entry(id)?.source.window(from, to)
    }

    /// Все строки датчика по порядку, включая потери.
    pub fn sensor_lines(&self, id: SensorStreamId) -> Result<SensorLines, SceneReadError> {
        Ok(self.sensor_entry(id)?.source.lines())
    }

    /// Источник показаний датчика вида `kind`; у сцены без такого датчика — «не писали».
    fn source_of_kind(&self, kind: SensorKind) -> SensorSource {
        self.sensors
            .iter()
            .find(|entry| entry.info.kind == kind)
            .map_or(SensorSource::NotRecorded, |entry| entry.source.clone())
    }

    /// Показания гироскопа в `[from, to]` и покрытие интервала.
    pub fn gyro_between(
        &self,
        from: BoottimeNanos,
        to: BoottimeNanos,
        policy: GyroPolicy,
    ) -> Result<GyroSlice, SceneReadError> {
        let window = self
            .source_of_kind(SensorKind::Gyroscope)
            .window(from, to)?
            .map(|sample| gyro_of_sample(&sample, GYRO_FILE_NAME))?;
        // Соседи за краями интервала «держат» его края: с ними покрытие то же, что по всему файлу.
        let nearby: Vec<GyroSample> = window
            .before
            .into_iter()
            .chain(window.inside)
            .chain(window.after)
            .collect();
        Ok(slice_between(&nearby, from, to, policy))
    }

    /// Показания гравитации вокруг `[from, to]`.
    pub fn gravity_between(
        &self,
        from: BoottimeNanos,
        to: BoottimeNanos,
    ) -> Result<SensorWindow<GravitySample>, SceneReadError> {
        self.source_of_kind(SensorKind::Gravity)
            .window(from, to)?
            .map(|sample| gravity_of_sample(&sample, GRAVITY_FILE_NAME))
    }

    /// Все строки гироскопа по порядку, включая потери.
    pub fn gyro_lines(&self) -> SensorLines {
        self.source_of_kind(SensorKind::Gyroscope).lines()
    }

    /// Все строки гравитации по порядку, включая потери.
    pub fn gravity_lines(&self) -> SensorLines {
        self.source_of_kind(SensorKind::Gravity).lines()
    }
}
