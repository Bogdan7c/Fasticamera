//! Вектор гравитации — наклон телефона в нейтральном виде (сессия 11).
//!
//! Нужен блику материала стекла: направление света следует за наклоном телефона
//! (`docs/ios-camera/glass.md`, раздел 1, WWDC25 219, 11:29). Классификатор ориентации (решение 29)
//! сводит акселерометр к четырём положениям и наружу сырых показаний не отдаёт, а блику нужен
//! непрерывный вектор — поэтому отдельный словарь.
//!
//! Оси — как у `SensorEvent` Android в естественной (портретной) ориентации телефона:
//! x — вправо, y — вверх, z — из экрана к зрителю. Единицы — м/с². Телефон лежит экраном вверх →
//! вектор ≈ (0, 0, +9,81); стоит вертикально в портрете → ≈ (0, +9,81, 0).
//!
//! Время — шкала датчика `BOOTTIME`, а не `MONOTONIC` (UI и vsync): сглаживание по времени
//! делает потребитель, переводя шкалы явно (см. `clock`).

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::clock::BoottimeNanos;
use crate::sensor_ring::{RingReader, RingSample, RingStats, SampleRing};

/// Вектор гравитации в осях телефона, м/с².
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GravityVector {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

/// Одно показание: вектор и время датчика.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GravitySample {
    pub time: BoottimeNanos,
    pub vector: GravityVector,
}

impl RingSample for GravitySample {
    fn time(&self) -> BoottimeNanos {
        self.time
    }

    fn is_finite(&self) -> bool {
        self.vector.x.is_finite() && self.vector.y.is_finite() && self.vector.z.is_finite()
    }
}

/// Что сейчас лежит в ящике гравитации.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GravityReading {
    /// Датчик ещё не прислал ни одного показания.
    NoSampleYet,
    /// Самое свежее показание и сколько всего показаний принято с запуска.
    Latest {
        sample: GravitySample,
        samples_received: u64,
    },
}

/// Сколько показаний истории держит ящик, созданный через [`GravitySlot::new`] (тесты и подставные
/// источники): 500 при 50 Гц — около десяти секунд. Источник телефона берёт ёмкость из конфига
/// (`GravitySlot::with_history_capacity`).
const DEFAULT_HISTORY_CAPACITY: usize = 500;

/// Ящик гравитации: «самое свежее показание» для блика плюс кольцо истории для записи сцены.
/// Один писатель (поток датчика), любые читатели.
///
/// Блику нужна только текущая поза ([`Self::read`]), история ему не нужна. Запись сцены берёт ВСЕ
/// показания курсором ([`Self::history_reader_from_oldest`]) и узнаёт о потере явно (`crate::sensor_ring`).
#[derive(Debug)]
pub struct GravitySlot {
    state: Mutex<GravitySlotState>,
    history: Arc<SampleRing<GravitySample>>,
}

#[derive(Debug, Default)]
struct GravitySlotState {
    latest: Option<GravitySample>,
    samples_received: u64,
}

impl Default for GravitySlot {
    fn default() -> Self {
        Self::new()
    }
}

impl GravitySlot {
    /// Ящик с историей по умолчанию ([`DEFAULT_HISTORY_CAPACITY`] показаний).
    pub fn new() -> Self {
        Self::with_history_capacity(NonZeroUsize::new(DEFAULT_HISTORY_CAPACITY).unwrap_or(NonZeroUsize::MIN))
    }

    /// Ящик, чья история хранит последние `history_capacity` показаний.
    pub fn with_history_capacity(history_capacity: NonZeroUsize) -> Self {
        Self {
            state: Mutex::new(GravitySlotState::default()),
            history: Arc::new(SampleRing::new(history_capacity)),
        }
    }

    /// Положить новое показание (заменяет прежнее «свежее» и дописывается в историю). История
    /// отвергает не-число и метку не позже последней (счётчики — [`Self::history_stats`]); «свежее»
    /// заменяется всегда, как и раньше.
    pub fn publish(&self, sample: GravitySample) {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.latest = Some(sample);
            state.samples_received = state.samples_received.saturating_add(1);
        }
        // Результат записи в историю несёт только счётчики кольца; решения по нему писатель не принимает.
        let _ = self.history.push(sample);
    }

    /// Прочитать самое свежее показание (без ожидания).
    pub fn read(&self) -> GravityReading {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match state.latest {
            None => GravityReading::NoSampleYet,
            Some(sample) => GravityReading::Latest {
                sample,
                samples_received: state.samples_received,
            },
        }
    }

    /// Читатель истории с самого старого показания, что сейчас в кольце, и дальше.
    pub fn history_reader_from_oldest(&self) -> RingReader<GravitySample> {
        self.history.reader_from_oldest()
    }

    /// Читатель истории с первого показания, чья метка не раньше `from` (запас до метки первого кадра сцены).
    pub fn history_reader_from_time(&self, from: BoottimeNanos) -> RingReader<GravitySample> {
        self.history.reader_from_time(from)
    }

    /// Читатель истории «с этого момента»: только показания, пришедшие после вызова.
    pub fn history_reader_from_now(&self) -> RingReader<GravitySample> {
        self.history.reader_from_now()
    }

    /// Счётчики истории (принято, вытеснено, отброшено).
    pub fn history_stats(&self) -> RingStats {
        self.history.stats()
    }
}

/// Откуда берётся вектор гравитации (для диагностики: путь выбирается на устройстве, и от него
/// зависит шум и задержка блика).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GravitySource {
    /// Источник не сообщил путь (значение по умолчанию у [`GravitySubscription::new`]).
    Unspecified,
    /// Готовый датчик гравитации платформы (`ASENSOR_TYPE_GRAVITY`).
    DedicatedSensor,
    /// Акселерометр с нашим низкочастотным фильтром (на телефоне нет датчика гравитации).
    FilteredAccelerometer,
    /// Подставленный извне источник (тесты, fake-оболочка).
    Injected,
}

/// Работающая подписка на гравитацию. Датчик выключается, когда подписка уничтожена.
pub struct GravitySubscription {
    slot: Arc<GravitySlot>,
    source: GravitySource,
    _stop_on_drop: Box<dyn Send>,
}

impl GravitySubscription {
    /// `stop_on_drop` — объект источника, чей `Drop` останавливает датчик.
    pub fn new(slot: Arc<GravitySlot>, stop_on_drop: Box<dyn Send>) -> Self {
        Self {
            slot,
            source: GravitySource::Unspecified,
            _stop_on_drop: stop_on_drop,
        }
    }

    /// Указывает, каким путём получен вектор (диагностика).
    #[must_use]
    pub fn with_source(mut self, source: GravitySource) -> Self {
        self.source = source;
        self
    }

    /// Каким путём получен вектор.
    pub fn source(&self) -> GravitySource {
        self.source
    }

    pub fn slot(&self) -> &Arc<GravitySlot> {
        &self.slot
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(time_ns: i64, z: f32) -> GravitySample {
        GravitySample {
            time: BoottimeNanos::from_nanos(time_ns),
            vector: GravityVector { x: 0.0, y: 0.0, z },
        }
    }

    #[test]
    fn subscription_defaults_to_unspecified_source_and_exposes_the_chosen_one() {
        let slot = Arc::new(GravitySlot::new());
        let plain = GravitySubscription::new(Arc::clone(&slot), Box::new(()));
        assert_eq!(plain.source(), GravitySource::Unspecified);
        let tagged = plain.with_source(GravitySource::DedicatedSensor);
        assert_eq!(tagged.source(), GravitySource::DedicatedSensor);
        // Подписка отдаёт именно тот ящик, куда пишет источник.
        slot.publish(sample(7, 9.81));
        assert_eq!(
            tagged.slot().read(),
            GravityReading::Latest {
                sample: sample(7, 9.81),
                samples_received: 1
            }
        );
    }

    #[test]
    fn empty_slot_reports_no_sample_yet() {
        assert_eq!(GravitySlot::new().read(), GravityReading::NoSampleYet);
    }

    #[test]
    fn latest_sample_replaces_previous_and_counts_all() {
        let slot = GravitySlot::new();
        slot.publish(sample(1, 1.0));
        slot.publish(sample(2, 9.81));
        assert_eq!(
            slot.read(),
            GravityReading::Latest {
                sample: sample(2, 9.81),
                samples_received: 2
            }
        );
    }

    #[test]
    fn history_keeps_every_sample_while_latest_keeps_only_the_newest() {
        let slot = GravitySlot::new();
        let mut reader = slot.history_reader_from_oldest();
        for time in 1..=3 {
            slot.publish(sample(time, time as f32));
        }
        let batch = reader.read_available();
        assert_eq!(
            batch
                .samples
                .iter()
                .map(|sample| sample.time.as_nanos())
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        assert_eq!(batch.loss, None);
        // Нынешние потребители по-прежнему видят одно последнее значение и счётчик принятых.
        assert_eq!(
            slot.read(),
            GravityReading::Latest {
                sample: sample(3, 3.0),
                samples_received: 3
            }
        );
        assert!(reader.read_available().is_empty());
    }

    #[test]
    fn history_capacity_is_configurable_and_overflow_is_reported_to_a_slow_reader() {
        let slot = GravitySlot::with_history_capacity(NonZeroUsize::new(2).expect("ёмкость"));
        let mut reader = slot.history_reader_from_oldest();
        for time in 1..=5 {
            slot.publish(sample(time, 9.81));
        }
        let batch = reader.read_available();
        assert_eq!(batch.loss.map(|loss| loss.lost_samples), Some(3));
        assert_eq!(batch.samples.len(), 2);
        assert_eq!(slot.history_stats().evicted, 3);
        // «Последнее» не зависит от истории: оно всё равно самое свежее.
        assert!(matches!(slot.read(), GravityReading::Latest { sample: s, .. } if s == sample(5, 9.81)));
    }

    #[test]
    fn history_rejects_non_finite_but_latest_keeps_old_behaviour_and_counts_it() {
        let slot = GravitySlot::new();
        slot.publish(sample(1, 9.81));
        slot.publish(sample(2, f32::NAN));
        assert_eq!(slot.history_stats().rejected_non_finite, 1);
        assert_eq!(slot.history_stats().stored, 1);
        // Поведение ящика для блика не изменено: он принимает показание как раньше (фильтр — у источника).
        assert!(matches!(
            slot.read(),
            GravityReading::Latest {
                samples_received: 2,
                ..
            }
        ));
    }

    #[test]
    fn history_readers_start_where_they_say_and_are_independent() {
        let slot = GravitySlot::new();
        slot.publish(sample(1, 1.0));
        let mut from_oldest = slot.history_reader_from_oldest();
        let mut from_now = slot.history_reader_from_now();
        slot.publish(sample(2, 2.0));
        assert_eq!(from_oldest.read_available().samples.len(), 2);
        assert_eq!(from_now.read_available().samples.len(), 1);
    }

    #[test]
    fn history_reader_from_time_skips_samples_older_than_the_margin() {
        let slot = GravitySlot::new();
        for time in [10, 20, 30] {
            slot.publish(sample(time, 9.81));
        }
        let batch = slot
            .history_reader_from_time(BoottimeNanos::from_nanos(15))
            .read_available();
        assert_eq!(
            batch
                .samples
                .iter()
                .map(|sample| sample.time.as_nanos())
                .collect::<Vec<_>>(),
            vec![20, 30]
        );
    }
}
