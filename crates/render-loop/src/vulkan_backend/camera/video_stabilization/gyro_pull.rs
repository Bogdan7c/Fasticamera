//! Подача гироскопа стабилизатору на кадре: одно чтение кольца, из которого питаются и стабилизатор, и журнал.

use camera_motion::{CameraGeometry, FrameTiming};
use frame_journal::record::SensorWindow;
use shell_contract::clock::BoottimeNanos;
use shell_contract::motion::GyroSubscription;

use super::{GYRO_LOOKAHEAD_MARGIN_NS, GYRO_LOOKBACK_MARGIN_NS, StabilizerCore};
use crate::vulkan_backend::camera::journal::sensor_delivery::GyroDeliveryFacts;
use crate::vulkan_backend::camera::look_ahead::ReleasableLease;

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Читает из кольца окно гироскопа кадра и подаёт его стабилизатору. Отвечает, каким окном ответило кольцо:
    /// целым, урезанным вытеснением или пустым (кольца нет либо окно этого кадра пусто по времени).
    pub(super) fn pull_gyro_into_stabilizer(
        &mut self,
        timing: &FrameTiming,
        geometry: &CameraGeometry,
    ) -> SensorWindow {
        let Some(ring) = self
            .gyro
            .as_ref()
            .map(GyroSubscription::ring)
            .or(self.shared_gyro_ring.as_ref())
        else {
            return GyroDeliveryFacts::NOTHING_READ.window;
        };
        let clock = geometry.clock_offset();
        let start_ns = timing
            .exposure_start()
            .as_nanos()
            .saturating_add(clock.as_nanos())
            .saturating_sub(GYRO_LOOKBACK_MARGIN_NS);
        let end_ns = timing
            .row_mid_exposure_nanos(f64::from(timing.rows().saturating_sub(1)), clock)
            .round() as i64;
        let query_to = end_ns.saturating_add(GYRO_LOOKAHEAD_MARGIN_NS);
        let query_from = self.last_gyro_ns.map_or(start_ns, |prev| prev.min(start_ns));
        if query_to < query_from {
            return GyroDeliveryFacts::NOTHING_READ.window;
        }
        // ОДНО чтение кольца на кадр: те же отсчёты идут и стабилизатору, и в журнал (иначе они увидели бы
        // разное, а «высокая вода» стала бы неверной). Это ровно то, что делает `VideoStabilizer::ingest_gyro_ring`.
        // Признак «начало окна вытеснено» берётся тем же чтением, под тем же замком кольца.
        let delivered = ring.read_window(
            BoottimeNanos::from_nanos(query_from),
            BoottimeNanos::from_nanos(query_to),
        );
        self.stabilizer.ingest_gyro_samples(&delivered.samples);
        self.tape.note_gyro_delivered(&delivered.samples);
        self.last_gyro_ns = Some(query_to);
        GyroDeliveryFacts::of_window(&delivered).window
    }
}
