//! Настройки повторяемого экземпляра: из `stab_config.spec` (собственная форма стабилизатора, E32) и,
//! для режима настройки, с изменениями из файла `--spec-override`.

use frame_journal::record::{StabConfigRecord, StabMode};
use serde_json::Value;
use video_contract::StabilizationMode;
use video_stabilization::{ALGORITHM_VERSION, StabilizerConfig, StabilizerConfigSpec};

use crate::error::ReplayError;

/// Готовые к повтору настройки экземпляра.
#[derive(Debug, Clone, Copy)]
pub struct ReplayConfig {
    /// Номер экземпляра.
    pub instance: u32,
    /// Настройки стабилизатора.
    pub config: StabilizerConfig,
    /// Режим стабилизации по настройкам (после переопределения).
    pub mode: StabMode,
    /// Бюджет задержки look-ahead, нс (из записи: он уже учтён в глубине очереди).
    pub latency_budget_ns: i64,
    /// Настройки изменены `--spec-override`.
    pub overridden: bool,
}

/// Режим стабилизации настроек → слово журнала.
pub fn stab_mode_of(mode: StabilizationMode) -> StabMode {
    match mode {
        StabilizationMode::Off => StabMode::Off,
        StabilizationMode::Standard => StabMode::Standard,
        StabilizationMode::Action => StabMode::Action,
        StabilizationMode::Horizon => StabMode::Horizon,
    }
}

/// Накладывает `overlay` на `base`: объекты сливаются по ключам вглубь, всё остальное заменяется целиком.
fn merge_override(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_fields), Value::Object(overlay_fields)) => {
            for (key, overlay_value) in overlay_fields {
                match base_fields.get_mut(key) {
                    Some(base_value) => merge_override(base_value, overlay_value),
                    None => {
                        base_fields.insert(key.clone(), overlay_value.clone());
                    }
                }
            }
        }
        (base_value, overlay_value) => *base_value = overlay_value.clone(),
    }
}

/// Собирает настройки экземпляра из записи журнала.
///
/// Версия алгоритма сверяется ЗДЕСЬ и отказывает явно: журнал другой версии повторять текущим кодом
/// бессмысленно (расхождение пришлось бы читать как поломку, хотя это другой алгоритм).
pub fn load_config(record: &StabConfigRecord, overlay: Option<&Value>) -> Result<ReplayConfig, ReplayError> {
    if record.algorithm_version != ALGORITHM_VERSION {
        return Err(ReplayError::AlgorithmVersionMismatch {
            instance: record.instance,
            journal: record.algorithm_version,
            current: ALGORITHM_VERSION,
        });
    }
    let bad_config = |message: String| ReplayError::BadConfig {
        instance: record.instance,
        message,
    };
    let mut spec_value = record.spec.as_value().clone();
    if let Some(overlay) = overlay {
        merge_override(&mut spec_value, overlay);
    }
    // `StabilizerConfigSpec` закрыта `deny_unknown_fields`: опечатка в переопределении — явная ошибка.
    let spec: StabilizerConfigSpec =
        serde_json::from_value(spec_value).map_err(|error| bad_config(error.to_string()))?;
    let config = StabilizerConfig::new(spec).map_err(|error| bad_config(error.to_string()))?;
    Ok(ReplayConfig {
        instance: record.instance,
        config,
        mode: stab_mode_of(config.settings().mode),
        latency_budget_ns: record.latency_budget_ns,
        overridden: overlay.is_some(),
    })
}
