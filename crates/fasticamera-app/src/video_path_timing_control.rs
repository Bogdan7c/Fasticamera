//! Команды сценариев постоянному измерителю видеопути рендера (сессия video 11a).
//!
//! Отдельный модуль, а не продолжение `viewfinder_control.rs`: тот уже велик, а измеритель — самостоятельный
//! владелец своего состояния (окно замера). Окно замера НЕ меняет поведение рендера и ничего не подавляет, поэтому
//! учёта «сценарий трогал, конец сценария возвращает» (`RenderScenarioClaim`) здесь нет: возвращать нечего.

use render_loop::path_timing::TimingCommand;

use crate::gpu_services::GpuServices;
use crate::viewfinder_control::ControlDelivery;

impl GpuServices {
    /// Сценарий: начать новое окно замера видеопути. Сводки измерителя обнуляются, номер окна
    /// (`RenderStatus::video_path_timing.window.number`) растёт на 1; накопительные счётчики потерь записи окном не
    /// затрагиваются. Доставка — не применение: применение сценарий проверяет по номеру окна в статусе.
    pub fn start_video_path_timing_window(&self) -> ControlDelivery {
        self.control.timing_command(TimingCommand::StartWindow)
    }
}

#[cfg(test)]
#[path = "video_path_timing_control_tests.rs"]
mod tests;
