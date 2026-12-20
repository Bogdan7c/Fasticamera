//! Стоп при ушедшем потоке камеры (sim-04d, пункт 12а): ждать кадра границы некому, файл закрывается сразу.
//!
//! Когда владелец нажимает стоп посреди переворота (прежний поток закрыт, новый ещё не дал кадров), кадра границы
//! больше не будет: камера, которая должна его отдать, не стреляет. Раньше кодер ждал срок хвоста и отключался с
//! `stop_tail_timeout`, то есть нормальный стоп выглядел сбоем. Теперь на пробуждении, где поток «ушёл», а стоп принят,
//! заполнитель дописывает слоты до границы стопа (не дальше неё), и кодер закрывается сразу, без срока.
//!
//! Условие — «поток ушёл» ([`VideoPathController::is_stream_inactive`]), а не «окно заполнителя открыто»: заполнитель
//! может не иметь слотов (граница уже достигнута, пауза, нет картинки), а закрыть файл всё равно нужно. Порядок событий
//! («стоп, затем поток ушёл» и «поток ушёл, затем стоп») не важен: проверка идёт на каждом пробуждении.

use shell_contract::clock::MonotonicNanos;

use super::super::pipelines::CameraPipelines;
use super::CameraSession;

impl CameraSession {
    /// Если стоп принят, а поток ушёл: дописывает заполнитель до границы и закрывает стоп. Ничего не делает, пока поток
    /// жив (там кадр границы придёт сам, срок хвоста защищает от зависания) и пока ведёт фронталка `Dual-Cam`
    /// (файл кормят её шаги).
    pub(super) fn close_stop_when_stream_is_gone(&mut self, pipelines: &CameraPipelines, now: MonotonicNanos) {
        if !self.video_path.is_stream_inactive() || self.dual_cam.front_leads() {
            return;
        }
        let primary_initial = self.primary_encoder_initial_orientation(pipelines);
        loop {
            let Some(encoder) = self.video_path.encoder_mut() else {
                return;
            };
            if encoder.is_failed() || !encoder.feed().is_stopping() || encoder.feed().is_finished() {
                return;
            }
            let due = encoder.feed().due_filler_for_gone_stream(now.as_nanos());
            let Some(first) = due.first().copied() else {
                // Слотов нет (дописано, пауза, нет якоря): файл закрывается как есть.
                encoder.feed_mut().close_stop_for_gone_stream();
                return;
            };
            let extent = encoder.target_extent();
            let Some(source) = self.filler_encoder_source(pipelines, extent, primary_initial, first.blur_radius_px)
            else {
                // Показывать нечего (кадров на экран не выходило): ждать картинку бессмысленно.
                if let Some(encoder) = self.video_path.encoder_mut() {
                    encoder.feed_mut().close_stop_for_gone_stream();
                }
                return;
            };
            let slot = match self.video_path.armed().map(|armed| armed.try_next_step_slot()) {
                Some(Ok(Some(slot))) => slot,
                // Нет свободного слота шага: дописываем на следующем пробуждении, срок хвоста остаётся страховкой.
                _ => return,
            };
            if !self.submit_filler_step(slot, &source, &due, now) {
                return;
            }
        }
    }
}
