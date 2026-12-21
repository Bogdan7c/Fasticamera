//! Запись-вход `sensor_delivery` стабилизатора (E143): что стабилизатор получил от датчиков на кадре.
//!
//! Пишется на каждый кадр, который стабилизатор реально принял в работу (прочитал гироскоп и гравитацию и подал
//! кадр в `push_frame`), при ЛЮБЫХ слоях журнала (FR108). Стабилизатор выключен (`Off`) — записей нет: он ничего не
//! читает. Журнал выключен — ничего не собирается.

use frame_journal::record::{SensorConsumer, SensorWindow, StabMode};
use shell_contract::gravity::GravitySample;

use super::{FrameKey, StabilizerJournalTape};
use crate::vulkan_backend::camera::journal::sensor_delivery::{
    GyroDeliveryFacts, SensorDeliveryFacts, emit_sensor_delivery,
};

impl StabilizerJournalTape {
    /// Кадр `key` принят стабилизатором: `window` — каким окном ответило кольцо гироскопа на этом кадре, `gravity` —
    /// показание гравитации, отданное кадру (то, что ушло в `push_frame`).
    ///
    /// «До какой метки прочитан гироскоп» — это отметка доставки журнала: время последнего отсчёта, поданного
    /// стабилизатору за всё время (кадр без новых отсчётов её не меняет), то же число, что `gyro_hwm_ns` записи
    /// `stab_input` при включённом слое.
    pub(in crate::vulkan_backend::camera::video_stabilization) fn note_sensor_delivery(
        &self,
        key: FrameKey,
        window: SensorWindow,
        gravity: Option<GravitySample>,
    ) {
        if self.mode == StabMode::Off {
            return;
        }
        emit_sensor_delivery(
            &self.sink,
            SensorDeliveryFacts {
                consumer: SensorConsumer::Stabilizer,
                seq: key.seq,
                sensor_ns: key.sensor_ns,
                gyro: GyroDeliveryFacts {
                    until_ns: self.gyro_cursor.last_delivered_ns(),
                    window,
                },
                gravity_t_ns: gravity.map(|sample| sample.time.as_nanos()),
            },
        );
    }
}
