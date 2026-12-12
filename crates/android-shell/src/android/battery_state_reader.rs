//! Лёгкое чтение состояния батареи для журнала «чёрный ящик»: `BatteryStateSource` поверх `ShellPlatform`.
//!
//! # Поток
//! Читает ТОТ ПОТОК, который позвал `battery_state_now`: `call_platform` сам подключает его к JVM
//! (`attach_current_thread`, повторное подключение дёшево, отключение — при выходе потока) и открывает локальный
//! кадр JNI. Своего потока здесь нет и эксклюзивной заявки на «датчик батареи» тоже: `fasticamera-power` (замер
//! тока) этим чтением не занят и не мешается. Вызывающий обязан иметь собственный поток: вызов — binder
//! в `ActivityManager` (липкое намерение), на потоках маршрутизатора, камеры и рендера он недопустим.
//!
//! # Что читает Kotlin
//! Только `ACTION_BATTERY_CHANGED` (см. `ShellPlatform.readBatteryState`): ни тока, ни счётчика заряда, ни
//! `isCharging()`.

use jni::objects::{JLongArray, JObject};
use jni::{Env, jni_sig, jni_str};
use shell_contract::power::{BatteryState, BatteryStateError, BatteryStateSource};

use super::services::AndroidShellServices;
use super::still_jni::call_platform;
use crate::battery_state_wire::{BatteryStateWireError, decode_battery_state, slot};
use crate::platform_call_error::PlatformCallError;

/// Итог JNI-части: слоты нужной длины или нарушение раскладки (это не сбой JNI).
enum StateRead {
    Slots([i64; slot::COUNT]),
    Malformed(BatteryStateWireError),
}

impl BatteryStateSource for AndroidShellServices {
    fn battery_state_now(&self) -> Result<BatteryState, BatteryStateError> {
        let read = call_platform(self.runtime(), read_state_slots);
        match read {
            Ok(StateRead::Slots(slots)) => decode_battery_state(&slots).map_err(malformed),
            Ok(StateRead::Malformed(error)) => Err(malformed(error)),
            Err(PlatformCallError::NotAttached) => Err(BatteryStateError::NotAttached),
            Err(PlatformCallError::Failed(reason)) => Err(BatteryStateError::PlatformCallFailed { reason }),
        }
    }
}

fn malformed(error: BatteryStateWireError) -> BatteryStateError {
    BatteryStateError::Malformed {
        reason: error.to_string(),
    }
}

/// `ShellPlatform.readBatteryState()` → слоты.
fn read_state_slots(env: &mut Env<'_>, platform: &JObject<'_>) -> jni::errors::Result<StateRead> {
    let returned = env
        .call_method(platform, jni_str!("readBatteryState"), jni_sig!("()[J"), &[])?
        .l()?;
    if returned.is_null() {
        // Kotlin-метод объявлен с ненулевым `LongArray`: null — нарушение раскладки, а не JNI.
        return Ok(StateRead::Malformed(BatteryStateWireError::wrong_slot_count(0)));
    }
    let array = env.cast_local::<JLongArray>(returned)?;
    let length = array.len(env)?;
    if length != slot::COUNT {
        return Ok(StateRead::Malformed(BatteryStateWireError::wrong_slot_count(length)));
    }
    let mut slots = [0_i64; slot::COUNT];
    array.get_region(env, 0, &mut slots)?;
    Ok(StateRead::Slots(slots))
}
