//! Факты окружения серии: тепло и свободное место (в начале и в конце серии).

use raw_series::{EnvironmentFacts, ThermalFacts};
use shell_contract::thermal::HeadroomForecast;

use crate::worker::RecorderContext;

/// Собирает факты. То, что узнать не удалось, остаётся `None` с записью в журнал приложения:
/// серию из-за этого не прерываем, а читатель видит «не измерено», а не выдуманное число.
pub(crate) fn collect_facts(context: &RecorderContext) -> EnvironmentFacts {
    let thermal = match context.thermal.current_status() {
        Ok(status) => Some(ThermalFacts {
            status: status.name().to_owned(),
            headroom: context.thermal.headroom(HeadroomForecast::NOW).measured(),
        }),
        Err(error) => {
            tracing::warn!(%error, "рекордер серий: тепловой статус не получен, в серию пойдёт «не измерено»");
            None
        }
    };
    let free_space_bytes = match context.free_space.free_bytes(&context.series_root) {
        Ok(free) => Some(free),
        Err(error) => {
            tracing::warn!(%error, "рекордер серий: свободное место не получено, в серию пойдёт «не измерено»");
            None
        }
    };
    EnvironmentFacts {
        thermal,
        free_space_bytes,
    }
}
