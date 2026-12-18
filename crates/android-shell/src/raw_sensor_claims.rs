//! Учёт занятых датчиков сцены: у каждого датчика одна подписка.
//!
//! Отдельный учёт рядом с `ClaimedSensor` оболочки: тот держит по флагу на фиксированный датчик
//! (гироскоп, ориентация, батарея), а датчики производителя берутся из конфига, поэтому ключом служит
//! сам вид датчика. Занятость акселерометра сцены НЕ задевает ориентацию, которая читает тот же
//! физический датчик на 50 Гц своей регистрацией, и наоборот: это независимые учёты.

use std::collections::BTreeSet;
use std::sync::{Mutex, PoisonError};

use shell_contract::raw_sensor::RawSensorKind;

/// Какие датчики сцены сейчас заняты подпиской.
#[derive(Debug, Default)]
pub struct RawSensorClaims {
    claimed: Mutex<BTreeSet<RawSensorKind>>,
}

impl RawSensorClaims {
    pub fn new() -> Self {
        Self::default()
    }

    /// Занимает датчик; `false` — он уже занят (подписка уже идёт).
    pub fn try_claim(&self, kind: &RawSensorKind) -> bool {
        self.lock().insert(kind.clone())
    }

    /// Освобождает датчик (вызывается при уничтожении подписки). Освободить свободный — ничего не меняет.
    pub fn release(&self, kind: &RawSensorKind) {
        self.lock().remove(kind);
    }

    /// Сколько датчиков занято сейчас.
    pub fn claimed_count(&self) -> usize {
        self.lock().len()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<RawSensorKind>> {
        // Под замком только вставка и удаление в множестве, паника внутри невозможна.
        self.claimed.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vendor(string_type: &str) -> RawSensorKind {
        RawSensorKind::Vendor {
            string_type: string_type.to_owned(),
        }
    }

    #[test]
    fn a_sensor_can_be_claimed_once_and_again_after_release() {
        let claims = RawSensorClaims::new();
        assert!(claims.try_claim(&RawSensorKind::Accelerometer));
        assert!(!claims.try_claim(&RawSensorKind::Accelerometer));
        claims.release(&RawSensorKind::Accelerometer);
        assert!(claims.try_claim(&RawSensorKind::Accelerometer));
    }

    #[test]
    fn different_sensors_and_different_vendor_types_do_not_block_each_other() {
        let claims = RawSensorClaims::new();
        assert!(claims.try_claim(&RawSensorKind::Accelerometer));
        assert!(claims.try_claim(&RawSensorKind::AccelerometerUncalibrated));
        assert!(claims.try_claim(&RawSensorKind::GyroscopeUncalibrated));
        assert!(claims.try_claim(&vendor("qti.sensor.light_rear")));
        assert!(claims.try_claim(&vendor("qti.sensor.rgb_rear")));
        assert!(!claims.try_claim(&vendor("qti.sensor.light_rear")));
        assert_eq!(claims.claimed_count(), 5);
        // Освобождение одного не трогает остальных.
        claims.release(&vendor("qti.sensor.light_rear"));
        assert_eq!(claims.claimed_count(), 4);
        assert!(!claims.try_claim(&RawSensorKind::Accelerometer));
    }

    #[test]
    fn releasing_a_free_sensor_changes_nothing() {
        let claims = RawSensorClaims::new();
        claims.release(&vendor("nothing"));
        assert_eq!(claims.claimed_count(), 0);
    }
}
