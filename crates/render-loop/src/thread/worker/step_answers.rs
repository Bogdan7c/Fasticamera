//! Ответы видеокарты перед сном потока рендера (пошаговый режим, только ПК; `sim-10`, E167).
//!
//! В живом режиме поток узнаёт о конце работы GPU, когда тот закончит: на следующем пробуждении, по опросу. В
//! пошаговом «когда» не должно зависеть от загрузки ПК: всё, что отдано видеокарте в этом ходу, учитывается в этом же
//! ходу — до того как поток уснёт и ход уйдёт другому. Водитель о слотах и кадрах в полёте не знает ничего.
//!
//! На телефоне [`turns::driven_by_steps`] — постоянное `false`, и тела метода нет.

use super::super::frame_clock::FrameClock;
use super::RenderWorker;
use crate::backend::DisplayBackend;

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Зовётся перед каждым сном потока (на ящике и на часах кадров): бэкенд учитывает все ответы GPU на уже отданную
    /// работу и статус публикуется — водитель, получив ход обратно, видит итог этого хода, а не прошлого.
    pub(super) fn settle_answers_before_sleep(&mut self) {
        #[cfg(not(target_os = "android"))]
        if shell_contract::turns::driven_by_steps() {
            self.guarded(DisplayBackend::await_frame_answers);
            self.publish_now();
        }
    }
}
