//! Где у проигрывателя начинается материал записанной сцены (только ПК, sim-11).
//!
//! Телефон на первом кадре сцены начинает память алгоритмов заново (E99). Проигрыватель до первого кадра материала
//! показывает стоп-кадры и другие потоки предпросмотра, и без той же границы их память досталась бы сцене. Камера
//! симулятора называет метку первого кадра (на ЧАСАХ ПРОГОНА) до того, как его отдать, рендер забирает её на приёме
//! этого кадра и делает те же сбросы, что телефон.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

/// Значение, когда объявленного начала нет: меток сенсора таких не бывает.
const NOTHING_ANNOUNCED: i64 = i64::MIN;

/// Объявленное начало материала, общее для камеры симулятора и рендера.
#[derive(Debug, Clone)]
pub struct MaterialStart {
    announced_ns: Arc<AtomicI64>,
}

impl Default for MaterialStart {
    fn default() -> Self {
        Self {
            announced_ns: Arc::new(AtomicI64::new(NOTHING_ANNOUNCED)),
        }
    }
}

impl MaterialStart {
    /// Следующий отдаваемый кадр с меткой `sensor_ns` — первый кадр материала (в том числе нового витка).
    pub fn announce(&self, sensor_ns: i64) {
        self.announced_ns.store(sensor_ns, Ordering::Release);
    }

    /// Дошёл ли рендер до объявленного начала кадром с меткой `sensor_ns`. Начало забирается один раз; кадры раньше
    /// него (стоп-кадры, ещё стоящие в очереди) объявление не трогают.
    pub fn take_reached(&self, sensor_ns: i64) -> bool {
        self.announced_ns
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |announced| {
                (announced != NOTHING_ANNOUNCED && sensor_ns >= announced).then_some(NOTHING_ANNOUNCED)
            })
            .is_ok()
    }
}
