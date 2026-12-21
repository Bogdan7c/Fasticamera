//! Записи слоя `stabilization` из файла журнала в виде, удобном тесту: кадры экземпляра по порядку, числа и векторы
//! полей, сырые отсчёты гироскопа и время «момента кадра», по которому стабилизатор берёт позу камеры.

use serde_json::Value;

use crate::flight_journal_rig::JournalFile;
use crate::motion_rig::scenario::GyroScenario;

/// Вид записей слоя `stabilization` поверх прочитанного файла журнала.
pub struct StabRecords<'a> {
    file: &'a JournalFile,
}

/// Число из поля записи (целое или с плавающей точкой); иное — провал теста с понятным сообщением.
pub fn number(record: &Value, field: &str) -> f64 {
    record[field]
        .as_f64()
        .unwrap_or_else(|| panic!("поле `{field}` не число в {record}"))
}

/// Целое поле записи.
pub fn integer(record: &Value, field: &str) -> i64 {
    record[field]
        .as_i64()
        .unwrap_or_else(|| panic!("поле `{field}` не целое в {record}"))
}

/// Вектор из трёх чисел (`correction`, `limiter`, `step_rotation`) в поле `field` объекта `record`.
pub fn triple(record: &Value, field: &str) -> [f64; 3] {
    let values = record[field]
        .as_array()
        .unwrap_or_else(|| panic!("поле `{field}` не массив в {record}"));
    assert_eq!(values.len(), 3, "в `{field}` три числа: {record}");
    std::array::from_fn(|index| {
        values[index]
            .as_f64()
            .unwrap_or_else(|| panic!("в `{field}` не число: {record}"))
    })
}

impl<'a> StabRecords<'a> {
    pub fn of(file: &'a JournalFile) -> Self {
        Self { file }
    }

    /// Номер экземпляра, который записал `stab_config{recording_start}` (ровно один на запись).
    pub fn recording_instance(&self) -> u64 {
        let starts: Vec<&Value> = self
            .file
            .of_kind("stab_config")
            .into_iter()
            .filter(|record| record["reason"] == "recording_start")
            .collect();
        assert_eq!(starts.len(), 1, "старт записи — одна запись настроек");
        starts[0]["instance"].as_u64().expect("номер экземпляра")
    }

    /// `stab_input` экземпляра по возрастанию `frame_id`.
    pub fn inputs(&self, instance: u64) -> Vec<&'a Value> {
        self.sorted_of_instance("stab_input", instance)
    }

    /// `stab_frame` (выходные кадры) экземпляра по возрастанию `frame_id`.
    pub fn frames(&self, instance: u64) -> Vec<&'a Value> {
        self.sorted_of_instance("stab_frame", instance)
    }

    fn sorted_of_instance(&self, kind: &str, instance: u64) -> Vec<&'a Value> {
        let mut records: Vec<&Value> = self
            .file
            .of_kind(kind)
            .into_iter()
            .filter(|record| record["instance"].as_u64() == Some(instance))
            .collect();
        records.sort_by_key(|record| record["frame_id"].as_u64().expect("frame_id"));
        records
    }

    /// Вход кадра `frame_id` экземпляра.
    pub fn input_of(&self, instance: u64, frame_id: u64) -> &'a Value {
        self.inputs(instance)
            .into_iter()
            .find(|record| record["frame_id"].as_u64() == Some(frame_id))
            .unwrap_or_else(|| panic!("нет stab_input кадра {frame_id} экземпляра {instance}"))
    }

    /// Все отсчёты `gyro_samples` в порядке файла: `(время нс, [x, y, z])`.
    pub fn gyro_samples(&self) -> Vec<(i64, [f32; 3])> {
        let mut samples = Vec::new();
        for record in self.file.of_kind("gyro_samples") {
            let times = record["ts"].as_array().expect("ts");
            let axis = |name: &str, index: usize| {
                record[name].as_array().expect("ось")[index]
                    .as_f64()
                    .unwrap_or_else(|| panic!("в `{name}` не число: {record}")) as f32
            };
            assert_eq!(
                record["count"].as_u64(),
                Some(times.len() as u64),
                "count совпадает с ts: {record}"
            );
            for (index, time) in times.iter().enumerate() {
                samples.push((
                    time.as_i64().expect("время отсчёта"),
                    [axis("x", index), axis("y", index), axis("z", index)],
                ));
            }
        }
        samples
    }

    /// «Момент кадра», секунды сценария: середина экспозиции средней строки (`начало + выдержка/2 + перекос/2`), с
    /// которой стабилизатор берёт позу камеры. Числа — из `stab_input` того же кадра (после подстановки из памяти потока).
    pub fn frame_center_s(input: &Value) -> f64 {
        let timing = &input["timing"];
        let start_ns = integer(timing, "exposure_start_ns");
        let exposure_ns = integer(timing, "exposure_ns");
        let skew_ns = integer(timing, "readout_skew_ns");
        let center_ns = start_ns as f64 + exposure_ns as f64 / 2.0 + skew_ns as f64 / 2.0;
        (center_ns - crate::viewfinder_rig::GRAY_TS as f64) / 1e9
    }

    /// Поза камеры сценария на момент кадра `input`, рад (оси камеры).
    pub fn scenario_pose_at(scenario: &GyroScenario, input: &Value) -> [f64; 3] {
        scenario.camera_pose_rad(Self::frame_center_s(input))
    }
}
