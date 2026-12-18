//! Факты окружения сцены: тепло и свободное место (в начале и в конце сцены).

use std::path::Path;

use raw_series::{EnvironmentFacts, ThermalFacts};
use shell_contract::thermal::{HeadroomForecast, ThermalSource};

use crate::ports::FreeSpacePort;

/// Собирает факты. То, что узнать не удалось, остаётся `None` с записью в журнал приложения:
/// сцену из-за этого не прерываем, а читатель видит «не измерено», а не выдуманное число.
pub(crate) fn collect_facts(
    thermal: &dyn ThermalSource,
    free_space: &dyn FreeSpacePort,
    scenes_root: &Path,
) -> EnvironmentFacts {
    let thermal = match thermal.current_status() {
        Ok(status) => Some(ThermalFacts {
            status: status.name().to_owned(),
            headroom: thermal.headroom(HeadroomForecast::NOW).measured(),
        }),
        Err(error) => {
            tracing::warn!(%error, "рекордер сцены: тепловой статус не получен, в сцену пойдёт «не измерено»");
            None
        }
    };
    let free_space_bytes = match free_space.free_bytes(scenes_root) {
        Ok(free) => Some(free),
        Err(error) => {
            tracing::warn!(%error, "рекордер сцены: свободное место не получено, в сцену пойдёт «не измерено»");
            None
        }
    };
    EnvironmentFacts {
        thermal,
        free_space_bytes,
    }
}
