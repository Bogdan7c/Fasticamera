//! `gyro_samples`: сырые отсчёты гироскопа, каждый ровно один раз за журнал (FR15, E27).
//!
//! Отсчёты идут пачками до [`GYRO_SAMPLES_PER_RECORD`] штук, в порядке времени. Окна соседних кадров стабилизатора
//! перекрываются, поэтому отсчёты пишутся отдельным потоком со своим курсором, а не копией внутри каждого кадра.

use serde::{Deserialize, Serialize};

use super::bounded::BoundedSeq;
use super::error::StabRecordError;

/// Сколько отсчётов гироскопа в одной записи.
pub const GYRO_SAMPLES_PER_RECORD: usize = 32;

/// Один сырой отсчёт: время и угловая скорость вокруг осей УСТРОЙСТВА (до перевода в оси камеры).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GyroSample {
    /// Время отсчёта, нс.
    pub t_ns: i64,
    /// Угловая скорость, рад/с.
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Запись `gyro_samples`. Четыре массива одной длины `n`; собрать запись с разной длиной нельзя.
///
/// Массив времён называется `ts`, а не `t`: ключ `t` в строке журнала уже занят меткой момента отдачи записи, и
/// второй `t` в одном объекте JSON потерял бы одно из двух значений.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct GyroSamplesRecord {
    /// Число отсчётов. В строке пишется как `count`, а не `n`: с схемы 3 ключ `n` занят сквозным номером записи
    /// (в схемах 1–2 это число называлось `n`).
    #[serde(rename = "count")]
    n: u32,
    ts: BoundedSeq<i64, GYRO_SAMPLES_PER_RECORD>,
    x: BoundedSeq<f32, GYRO_SAMPLES_PER_RECORD>,
    y: BoundedSeq<f32, GYRO_SAMPLES_PER_RECORD>,
    z: BoundedSeq<f32, GYRO_SAMPLES_PER_RECORD>,
}

impl GyroSamplesRecord {
    /// Собирает запись из отсчётов по порядку; больше [`GYRO_SAMPLES_PER_RECORD`] — ошибка (продюсер режет пачки).
    pub fn from_samples(samples: &[GyroSample]) -> Result<Self, StabRecordError> {
        let mut times = [0i64; GYRO_SAMPLES_PER_RECORD];
        let mut xs = [0f32; GYRO_SAMPLES_PER_RECORD];
        let mut ys = [0f32; GYRO_SAMPLES_PER_RECORD];
        let mut zs = [0f32; GYRO_SAMPLES_PER_RECORD];
        if samples.len() > GYRO_SAMPLES_PER_RECORD {
            return Err(StabRecordError::GyroSamples(super::error::CapacityExceeded {
                capacity: GYRO_SAMPLES_PER_RECORD,
                requested: samples.len(),
            }));
        }
        for (index, sample) in samples.iter().enumerate() {
            times[index] = sample.t_ns;
            xs[index] = sample.x;
            ys[index] = sample.y;
            zs[index] = sample.z;
        }
        let used = samples.len();
        Self::from_parts(&times[..used], &xs[..used], &ys[..used], &zs[..used])
    }

    /// Собирает запись из четырёх колонок одной длины (так же она лежит в JSON).
    fn from_parts(t: &[i64], x: &[f32], y: &[f32], z: &[f32]) -> Result<Self, StabRecordError> {
        let seq_error = StabRecordError::GyroSamples;
        Ok(Self {
            n: u32::try_from(t.len()).unwrap_or(u32::MAX),
            ts: BoundedSeq::new(t).map_err(seq_error)?,
            x: BoundedSeq::new(x).map_err(seq_error)?,
            y: BoundedSeq::new(y).map_err(seq_error)?,
            z: BoundedSeq::new(z).map_err(seq_error)?,
        })
    }

    /// Сколько отсчётов в записи.
    pub fn len(&self) -> usize {
        self.ts.len()
    }

    /// Пуста ли запись.
    pub fn is_empty(&self) -> bool {
        self.ts.is_empty()
    }

    /// Отсчёты по порядку.
    pub fn samples(&self) -> impl Iterator<Item = GyroSample> + '_ {
        self.ts
            .as_slice()
            .iter()
            .zip(self.x.as_slice())
            .zip(self.y.as_slice())
            .zip(self.z.as_slice())
            .map(|(((&t_ns, &x), &y), &z)| GyroSample { t_ns, x, y, z })
    }
}

/// Форма записи в JSON при чтении: длины сверяются с `count` до того, как запись станет значением.
///
/// В журналах схем 1–2 число отсчётов называлось `n`, а с схемы 3 `n` — сквозной номер записи (не число отсчётов), поэтому
/// ключ `n` здесь не читается вовсе: число отсчётов старых журналов следует из длины массивов. `count`, если он есть
/// (схема 3), сверяется с массивами.
#[derive(Deserialize)]
struct GyroSamplesWire {
    #[serde(default)]
    count: Option<u32>,
    ts: BoundedSeq<i64, GYRO_SAMPLES_PER_RECORD>,
    x: BoundedSeq<f32, GYRO_SAMPLES_PER_RECORD>,
    y: BoundedSeq<f32, GYRO_SAMPLES_PER_RECORD>,
    z: BoundedSeq<f32, GYRO_SAMPLES_PER_RECORD>,
}

impl<'de> Deserialize<'de> for GyroSamplesRecord {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;
        let wire = GyroSamplesWire::deserialize(deserializer)?;
        let held = wire.ts.len();
        let count = match wire.count {
            Some(count) => usize::try_from(count).map_err(D::Error::custom)?,
            None => held,
        };
        if [wire.ts.len(), wire.x.len(), wire.y.len(), wire.z.len()] != [count; 4] {
            return Err(D::Error::custom(format!(
                "gyro_samples: count = {count}, but arrays hold {}/{}/{}/{} values",
                wire.ts.len(),
                wire.x.len(),
                wire.y.len(),
                wire.z.len()
            )));
        }
        Ok(Self {
            n: u32::try_from(held).map_err(D::Error::custom)?,
            ts: wire.ts,
            x: wire.x,
            y: wire.y,
            z: wire.z,
        })
    }
}
