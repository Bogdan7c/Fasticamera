//! Датчики в тестах сцены: обёртка над общим механизмом, которая помнит последнее записанное время.
//!
//! Потеря в формате называет последнее записанное показание (`after`), а тесты хотят говорить «потеряно до такого-то
//! момента». Обёртка подставляет `after` сама.

use raw_series::DurableWrite;
use raw_series::scene::synthetic::sensor_descriptor;
use raw_series::scene::{SceneWriter, SensorKind, SensorLoss, SensorSample, SensorStreamId, SensorValues};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySample;
use shell_contract::motion::GyroSample;

/// Открытый в писателе датчик и время его последнего показания.
pub struct TestSensor {
    id: SensorStreamId,
    last: Option<BoottimeNanos>,
}

impl TestSensor {
    /// Открывает датчик вида `kind` с описанием, как у телефона.
    pub fn open<W: DurableWrite>(writer: &mut SceneWriter<W>, kind: SensorKind) -> Self {
        let id = writer
            .open_sensor(sensor_descriptor(kind, None))
            .expect("датчик открывается");
        Self { id, last: None }
    }

    pub fn id(&self) -> SensorStreamId {
        self.id
    }

    /// Дописывает показания; результат отдаётся тесту, который проверяет и отказы.
    pub fn try_append<W: DurableWrite>(
        &mut self,
        writer: &mut SceneWriter<W>,
        samples: &[SensorSample],
    ) -> Result<(), raw_series::scene::SceneWriteError> {
        writer.append_sensor(self.id, samples)?;
        self.last = samples.last().map(|sample| sample.time).or(self.last);
        Ok(())
    }

    pub fn append<W: DurableWrite>(&mut self, writer: &mut SceneWriter<W>, samples: &[SensorSample]) {
        self.try_append(writer, samples).expect("показания записываются");
    }

    /// Потеря: показания возобновятся не раньше `before`; число потерянных — как назвала платформа.
    pub fn try_lose<W: DurableWrite>(
        &self,
        writer: &mut SceneWriter<W>,
        before: BoottimeNanos,
        samples: Option<u64>,
    ) -> Result<(), raw_series::scene::SceneWriteError> {
        writer.record_sensor_loss(
            self.id,
            SensorLoss {
                after: self.last,
                before,
                samples,
            },
        )
    }

    pub fn lose<W: DurableWrite>(&self, writer: &mut SceneWriter<W>, before: BoottimeNanos, samples: u64) {
        self.try_lose(writer, before, Some(samples))
            .expect("потеря записывается");
    }
}

/// Отсчёт гироскопа в общем виде.
pub fn gyro_as_sample(sample: &GyroSample) -> SensorSample {
    SensorSample {
        time: sample.time,
        values: SensorValues::triple(
            sample.velocity.x_rad_per_s,
            sample.velocity.y_rad_per_s,
            sample.velocity.z_rad_per_s,
        ),
    }
}

pub fn gyro_as_samples(samples: &[GyroSample]) -> Vec<SensorSample> {
    samples.iter().map(gyro_as_sample).collect()
}

/// Отсчёт гравитации в общем виде.
pub fn gravity_as_sample(sample: &GravitySample) -> SensorSample {
    SensorSample {
        time: sample.time,
        values: SensorValues::triple(sample.vector.x, sample.vector.y, sample.vector.z),
    }
}

pub fn gravity_as_samples(samples: &[GravitySample]) -> Vec<SensorSample> {
    samples.iter().map(gravity_as_sample).collect()
}
