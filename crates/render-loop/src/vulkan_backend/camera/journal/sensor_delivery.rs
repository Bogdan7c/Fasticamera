//! Отметки доставки датчиков потребителям кольца гироскопа (`sensor_delivery`, flight-recorder sim-05, E143).
//!
//! # Зачем
//! Кольцо гироскопа читают двое окном по времени и без курсора: стабилизатор и шумодав. Что именно они увидели на
//! кадре, зависит от того, какие отсчёты успели лечь в кольцо и не вытеснило ли кольцо начало окна. Порт на ПК
//! обязан подать потребителю те же отсчёты, поэтому на каждый обработанный кадр потребителя пишется запись-вход
//! с этими фактами. Она не зависит от слоёв журнала (FR108): живёт в основе.
//!
//! # Чьё это
//! Запись отдаёт ВЛАДЕЛЕЦ потребителя в месте, где кадр обработан: стабилизатор — свой кадр на подаче, шумодав — кадр
//! после успешной отправки шага. Здесь лежат только общие части: вид фактов о прочитанном окне и сборка записи.
//!
//! # Инварианты
//! * Журнал только наблюдает (E10): факты считаются из того же чтения кольца, что кормит потребителя, лишних чтений
//!   нет, на решения они не влияют.
//! * Журнал выключен — `emit_base` не зовёт замыкание: записи не собираются.

use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, SensorConsumer, SensorDeliveryRecord, SensorWindow};
use shell_contract::motion::GyroSample;
use shell_contract::sensor_ring::{RingWindow, WindowStart};

/// Что потребитель получил от кольца гироскопа на кадре: до какой метки и целым ли окном.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct GyroDeliveryFacts {
    /// Метка последнего отсчёта, отданного потребителю; `None` — отсчётов не было.
    pub until_ns: Option<i64>,
    /// Целое ли окно.
    pub window: SensorWindow,
}

impl GyroDeliveryFacts {
    /// Чтения кольца не было вовсе (кольца нет или окно кадра пусто по времени): потребитель ничего не получил.
    pub(in crate::vulkan_backend::camera) const NOTHING_READ: Self = Self {
        until_ns: None,
        window: SensorWindow::Empty,
    };

    /// Факты по окну, прочитанному из кольца ([`shell_contract::sensor_ring::SampleRing::read_window`]).
    ///
    /// Урезание важнее пустоты: вытесненное начало окна — потеря, о которой порт должен знать, даже если от окна
    /// не осталось ни одного отсчёта.
    pub(in crate::vulkan_backend::camera) fn of_window(window: &RingWindow<GyroSample>) -> Self {
        let kind = match (window.start, window.samples.is_empty()) {
            (WindowStart::Evicted, _) => SensorWindow::Truncated,
            (WindowStart::Intact, true) => SensorWindow::Empty,
            (WindowStart::Intact, false) => SensorWindow::Complete,
        };
        Self {
            // Отсчёты кольца идут по возрастанию времени: последний — самый свежий из отданных.
            until_ns: window.samples.last().map(|sample| sample.time.as_nanos()),
            window: kind,
        }
    }
}

/// Одна доставка датчиков потребителю на кадре: всё, что нужно записи `sensor_delivery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct SensorDeliveryFacts {
    pub consumer: SensorConsumer,
    /// Кадр, на котором доставлено (ключ кадра в журнале).
    pub seq: u64,
    pub sensor_ns: i64,
    pub gyro: GyroDeliveryFacts,
    /// Метка показания гравитации, отданного кадру; `None` — не читалась или показаний нет.
    pub gravity_t_ns: Option<i64>,
}

/// Отдаёт запись-вход `sensor_delivery` в основу журнала. Журнал выключен — ничего не собирается.
pub(in crate::vulkan_backend::camera) fn emit_sensor_delivery(sink: &JournalSink, delivery: SensorDeliveryFacts) {
    sink.emit_base(|| {
        BaseRecord::SensorDelivery(SensorDeliveryRecord {
            consumer: delivery.consumer,
            seq: delivery.seq,
            sensor_ns: delivery.sensor_ns,
            gyro_until_ns: delivery.gyro.until_ns,
            gravity_t_ns: delivery.gravity_t_ns,
            window: delivery.gyro.window,
        })
    });
}

impl super::RenderJournal {
    /// Шумодав обработал кадр (шаг отправлен) и читал гироскоп: запись-вход `sensor_delivery` потребителя «шумодав».
    /// `None` — окно гироскопа на этом кадре не читалось (нет опоры, нет базы, шум не готов): записи нет. Гравитацию
    /// шумодав не читает, поэтому метки гравитации в записи нет.
    pub(super) fn note_denoise_gyro_delivery(&self, key: super::steps::StepKey, gyro: Option<GyroDeliveryFacts>) {
        let Some(gyro) = gyro else {
            return;
        };
        emit_sensor_delivery(
            &self.sink,
            SensorDeliveryFacts {
                consumer: SensorConsumer::Denoise,
                seq: key.sequence,
                sensor_ns: key.sensor_timestamp_ns,
                gyro,
                gravity_t_ns: None,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use shell_contract::clock::BoottimeNanos;
    use shell_contract::motion::AngularVelocity;

    use super::*;

    fn gyro(time_ns: i64) -> GyroSample {
        GyroSample {
            time: BoottimeNanos::from_nanos(time_ns),
            velocity: AngularVelocity {
                x_rad_per_s: 0.0,
                y_rad_per_s: 0.0,
                z_rad_per_s: 0.0,
            },
        }
    }

    #[test]
    fn a_whole_window_reports_its_last_sample_as_the_delivery_end() {
        let window = RingWindow {
            samples: vec![gyro(10), gyro(20), gyro(30)],
            start: WindowStart::Intact,
        };
        let facts = GyroDeliveryFacts::of_window(&window);
        assert_eq!(facts.until_ns, Some(30));
        assert_eq!(facts.window, SensorWindow::Complete);
    }

    #[test]
    fn a_window_that_lost_its_start_is_truncated_even_when_nothing_is_left() {
        let short = RingWindow {
            samples: vec![gyro(40)],
            start: WindowStart::Evicted,
        };
        assert_eq!(GyroDeliveryFacts::of_window(&short).window, SensorWindow::Truncated);
        assert_eq!(GyroDeliveryFacts::of_window(&short).until_ns, Some(40));

        let gone = RingWindow::<GyroSample> {
            samples: Vec::new(),
            start: WindowStart::Evicted,
        };
        let facts = GyroDeliveryFacts::of_window(&gone);
        assert_eq!(facts.window, SensorWindow::Truncated, "потеря важнее пустоты");
        assert_eq!(facts.until_ns, None);
    }

    #[test]
    fn an_intact_window_without_samples_is_empty_and_has_no_end() {
        let window = RingWindow::<GyroSample> {
            samples: Vec::new(),
            start: WindowStart::Intact,
        };
        assert_eq!(GyroDeliveryFacts::of_window(&window), GyroDeliveryFacts::NOTHING_READ);
    }
}
