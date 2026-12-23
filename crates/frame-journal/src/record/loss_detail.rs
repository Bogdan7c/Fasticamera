//! Как потерянная запись называет себя (E139): ключ кадра и описание потери в событии `journal_records_lost`.

use serde::{Deserialize, Serialize};

/// Ключ кадра на шкале сенсора: наш порядковый номер принятого кадра и время сенсора. Им записи слоёв называют кадр, к
/// которому относятся.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameKey {
    pub seq: u64,
    pub sensor_ns: i64,
}

/// Что известно о потерянных записях одной полосы за такт потока записи.
///
/// Границы — наименьшие и наибольшие значения среди потерянных записей, а не «первая и последняя по времени»: потеря
/// фиксируется без замков атомарными `fetch_min`/`fetch_max`, и записи разных потоков могут терять места не по порядку.
/// Поэтому границы кадров (`first_frame`, `last_frame`) собираются раздельно по `seq` и по `sensor_ns` и означают
/// «потери лежат внутри этого отрезка кадров».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct LostRecordsDetail {
    /// Наименьший номер `n` среди потерянных записей, у которых он был.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_n: Option<u64>,
    /// Наибольший номер `n` среди потерянных записей.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_n: Option<u64>,
    /// Начало отрезка кадров потерянных записей, у которых был ключ кадра.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_frame: Option<FrameKey>,
    /// Конец отрезка кадров потерянных записей.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_frame: Option<FrameKey>,
    /// Сколько потерянных записей ключа кадра не имели (или запись не собралась вовсе).
    #[serde(skip_serializing_if = "is_zero")]
    pub without_frame_key: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl LostRecordsDetail {
    /// Подробностей нет: ни номеров, ни кадров (так выглядит потеря без сведений о записях, например сбой диска).
    pub const fn none() -> Self {
        Self {
            first_n: None,
            last_n: None,
            first_frame: None,
            last_frame: None,
            without_frame_key: 0,
        }
    }
}
