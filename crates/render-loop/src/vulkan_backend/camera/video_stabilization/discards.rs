//! Названные потери окна «взгляда вперёд» стабилизатора (sim-04d, пункт 2): кадр принят и лежит в очереди, но
//! стабилизатор его не выдаст. Каждый такой кадр обязан получить строку журнала с ключом (`seq`, метка сенсора), иначе
//! между `camera_frame` и `video_step` остаётся дыра без имени.
//!
//! Здесь только то, что решает сам стабилизатор. Сброс очереди уходом потока или закрытием пути называет вызывающий
//! (`abort_and_release` отдаёт ключи): причину «поток ушёл» или «путь закрыт» знает он, а не стабилизатор.

use frame_journal::record::FrameDiscardCause;

use super::StabilizerCore;
use crate::vulkan_backend::camera::look_ahead::{QueuedFrameKey, ReleasableLease};

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Кадр с направлением `facing` вот-вот подаётся стабилизатору. Если направление сменилось, он начнёт план заново, и
    /// все кадры, ждущие выхода в окне, никогда не выйдут: отпускаем их камере сейчас и называем `facing_changed`.
    pub(super) fn release_frames_before_plan_restart(&mut self, facing: camera_contract::ids::LensFacing) {
        if !self.plan_restart.observe(facing) {
            return;
        }
        for frame in self.queue.clear_and_release() {
            self.tape.note_frame_discarded(frame, FrameDiscardCause::FacingChanged);
        }
    }

    /// Кадры-сироты: стабилизатор выдал более новый кадр, а эти остались в очереди. Запасной путь: обычно их
    /// отпускает [`Self::release_frames_before_plan_restart`] сразу при смене направления; сироты появляются, только если
    /// стабилизатор начал план заново по другому условию. Единственная известная причина — смена направления.
    pub(super) fn report_orphaned_frames(&self, orphaned: &[QueuedFrameKey]) {
        for frame in orphaned {
            self.tape.note_frame_discarded(*frame, FrameDiscardCause::FacingChanged);
        }
    }

    /// Кадры, вытесненные из очереди переполнением. В словаре выбросов для них причины нет: окно рассчитано на глубину
    /// взгляда вперёд плюс запас, и переполниться оно не должно (сирот смены направления отпускают сразу). Если всё же
    /// случилось, это нехватка места, то есть потеря `queue_overflow`, а не выброс по решению.
    pub(super) fn report_evicted_frames(&self, evicted: &[QueuedFrameKey]) {
        for frame in evicted {
            self.tape.note_frame_lost_by_overflow(*frame);
        }
    }
}
