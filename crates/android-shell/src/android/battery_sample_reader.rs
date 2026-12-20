//! Однократное чтение ПОЛНОГО показания батареи (с током) для журнала «чёрный ящик»: `BatterySampleSource` поверх
//! `ShellPlatform.readBatterySnapshot()`.
//!
//! # Чем отличается от `power_sampler`
//! `power_sampler` — длинная подписка со своим потоком и эксклюзивной заявкой на датчик батареи
//! (`ClaimedSensor::BatteryPower`): она нужна сценариям замера тока. Здесь заявки НЕТ: читает тот поток, который позвал
//! `battery_sample_now`, один раз, и сразу возвращает показание. Поэтому журнал, читающий ток раз в секунду, не
//! мешает сценарию замера занять датчик (`AlreadySampling` ему не грозит) и сам не ждёт его освобождения. Kotlin-метод
//! тот же (`readBatterySnapshot`), раскладка и разбор — те же (`battery_snapshot`): второй копии толкования тока и
//! единиц нет.
//!
//! # Поток
//! `call_platform` сам подключает вызывающий поток к JVM и открывает локальный кадр JNI. Вызов — несколько
//! binder-вызовов в системные службы: на потоках маршрутизатора, камеры и рендера он недопустим, вызывающий обязан
//! иметь свой поток (у журнала это `fasticamera-journal-current`).

use shell_contract::power::{BatterySample, BatterySampleSource, BatteryStateError, CurrentNowUnit};

use super::power_sampler::{SnapshotRead, read_snapshot_slots};
use super::services::AndroidShellServices;
use super::still_jni::call_platform;
use crate::battery_snapshot::decode_battery_snapshot;
use crate::platform_call_error::PlatformCallError;

impl BatterySampleSource for AndroidShellServices {
    fn battery_sample_now(&self, current_now_unit: CurrentNowUnit) -> Result<BatterySample, BatteryStateError> {
        match call_platform(self.runtime(), read_snapshot_slots) {
            Ok(SnapshotRead::Slots(slots)) => {
                decode_battery_snapshot(&slots, current_now_unit).map_err(|error| BatteryStateError::Malformed {
                    reason: error.to_string(),
                })
            }
            Ok(SnapshotRead::Malformed(error)) => Err(BatteryStateError::Malformed {
                reason: error.to_string(),
            }),
            Err(PlatformCallError::NotAttached) => Err(BatteryStateError::NotAttached),
            Err(PlatformCallError::Failed(reason)) => Err(BatteryStateError::PlatformCallFailed { reason }),
        }
    }
}
