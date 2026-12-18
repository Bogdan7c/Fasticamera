//! Мост между общими показаниями датчиков сцены и типами `shell-contract` для гироскопа и гравитации.
//!
//! Читатель отдаёт гироскоп и гравитацию так, как их знают потребители (`GyroSample`, `GravitySample`), хотя в
//! файле это общие показания с тремя числами.

use shell_contract::gravity::{GravitySample, GravityVector};
use shell_contract::motion::{AngularVelocity, GyroSample};

use super::error::SceneReadError;
use super::files::ScenePlace;
use super::sensor::{SensorSample, SensorValues};

/// Гироскоп серии версии 1 на языке общих показаний: x, y, z.
pub(super) fn sample_of_gyro(gyro: &GyroSample) -> SensorSample {
    let velocity = gyro.velocity;
    SensorSample {
        time: gyro.time,
        values: SensorValues::triple(velocity.x_rad_per_s, velocity.y_rad_per_s, velocity.z_rad_per_s),
    }
}

/// Три числа показания; у датчика с другим числом значений — противоречие в самой сцене.
fn three_numbers(sample: &SensorSample, file: &str) -> Result<[f32; 3], SceneReadError> {
    match sample.values.as_slice() {
        [x, y, z] => Ok([*x, *y, *z]),
        other => Err(SceneReadError::Inconsistent {
            place: ScenePlace::whole(file),
            message: format!("в показании {} чисел, а датчику нужны три", other.len()),
        }),
    }
}

pub(super) fn gyro_of_sample(sample: &SensorSample, file: &str) -> Result<GyroSample, SceneReadError> {
    let [x, y, z] = three_numbers(sample, file)?;
    Ok(GyroSample {
        time: sample.time,
        velocity: AngularVelocity {
            x_rad_per_s: x,
            y_rad_per_s: y,
            z_rad_per_s: z,
        },
    })
}

pub(super) fn gravity_of_sample(sample: &SensorSample, file: &str) -> Result<GravitySample, SceneReadError> {
    let [x, y, z] = three_numbers(sample, file)?;
    Ok(GravitySample {
        time: sample.time,
        vector: GravityVector { x, y, z },
    })
}
