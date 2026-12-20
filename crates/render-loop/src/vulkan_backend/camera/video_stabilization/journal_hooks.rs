//! Крючки журнала `StabilizerCore`: короткие методы, которыми ядро отдаёт записи ленты ([`super::journal_tape`]) в
//! местах, где рождается состояние. Логики стабилизации здесь нет, как нет и значений, от которых зависело бы решение
//! стабилизатора (журнал только наблюдает).

use std::sync::Arc;

use camera_motion::FrameTiming;
use frame_journal::record::{StabControlOp, StabIngest};
use shell_contract::gravity::GravitySample;
use shell_contract::motion::MotionRing;

use super::geometry_source::ResolvedGeometry;
use super::ingest_stream::IngestEpoch;
use super::journal_tape::{InputFacts, TimingSource, duration_ns};
use super::timing_memory::ResolvedFrameTiming;
use super::{StabilizerCore, StabilizerFrameMeta};
use crate::vulkan_backend::camera::look_ahead::ReleasableLease;
use camera_contract::geometry::PixelSize;

/// Кадр, ПОДАННЫЙ стабилизатору: всё, что ушло в `push_frame`, для записи `stab_input`.
pub(super) struct PushedFrame<'a> {
    pub frame_id: u64,
    pub meta: &'a StabilizerFrameMeta,
    /// Эпоха потока на приёме (та же, что ушла в ключ потока стабилизатора).
    pub epoch: IngestEpoch,
    pub geometry: &'a ResolvedGeometry,
    pub timing: &'a FrameTiming,
    pub output_extent: PixelSize,
    pub gravity: Option<GravitySample>,
}

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Запись `stab_input` принятого кадра (после возврата `push_frame`).
    pub(super) fn note_pushed_input(&self, pushed: &PushedFrame<'_>) {
        self.tape.note_input(|| InputFacts {
            ingest: StabIngest::Pushed,
            frame_id: pushed.frame_id,
            meta: pushed.meta,
            epoch: pushed.epoch,
            exposure_ns: duration_ns(pushed.timing.exposure()),
            readout_skew_ns: duration_ns(pushed.timing.readout_skew()),
            timing_source: TimingSource::ResolvedFromStreamMemory,
            geometry: Some(pushed.geometry),
            output_extent: [pushed.output_extent.width, pushed.output_extent.height],
            gravity: pushed.gravity,
            push: self.stabilizer.last_push_report(),
            stabilizer: &self.stabilizer,
        });
    }

    /// Запись `stab_input` кадра, который стабилизатору НЕ подан. `resolved` — время ПОСЛЕ подстановки из памяти потока
    /// (у `bad_timing` оно уже посчитано); `None` — у `no_geometry` память потока не трогалась, пишутся значения
    /// паспорта (нет значения — нуль): подстановка ради журнала поменяла бы поведение (E10).
    pub(super) fn note_rejected_input(
        &self,
        ingest: StabIngest,
        frame_id: u64,
        meta: &StabilizerFrameMeta,
        epoch: IngestEpoch,
        geometry: Option<&ResolvedGeometry>,
        resolved: Option<ResolvedFrameTiming>,
    ) {
        let (exposure_ns, readout_skew_ns, timing_source) = match resolved {
            Some(timing) => (
                duration_ns(timing.exposure),
                duration_ns(timing.readout_skew),
                TimingSource::ResolvedFromStreamMemory,
            ),
            None => (
                meta.exposure.map_or(0, duration_ns),
                meta.readout_skew.map_or(0, duration_ns),
                TimingSource::PassportOnly,
            ),
        };
        self.tape.note_input(|| InputFacts {
            ingest,
            frame_id,
            meta,
            epoch,
            exposure_ns,
            readout_skew_ns,
            timing_source,
            geometry,
            output_extent: [meta.target_extent.width.max(2), meta.target_extent.height.max(2)],
            gravity: None,
            push: None,
            stabilizer: &self.stabilizer,
        });
    }

    /// Пришло не то кольцо, что стабилизатор держит сейчас (`sync_gyro_ring` зовут на каждом кадре: смена кольца —
    /// это другой `Arc`, а не сам вызов).
    pub(super) fn is_other_ring_than_shared(&self, ring: &Arc<MotionRing>) -> bool {
        self.shared_gyro_ring
            .as_ref()
            .is_none_or(|current| !Arc::ptr_eq(current, ring))
    }

    /// Запись `stab_control{ring_swapped}`: перед подачей следующего кадра стабилизатор читает другое кольцо.
    pub(super) fn note_ring_swapped(&self) {
        self.tape
            .note_control(StabControlOp::RingSwapped, None, self.next_frame_id);
    }
}

impl<L: ReleasableLease> Drop for StabilizerCore<L> {
    /// Экземпляр снят (разоружение видео, пересборка): журналу нужно знать, что память этого номера закончилась.
    fn drop(&mut self) {
        self.tape.note_control(StabControlOp::Dropped, None, self.next_frame_id);
    }
}
