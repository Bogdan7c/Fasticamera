//! Окно стенда (`egui`): справа ручки и наборы, слева кадр, снизу проигрывание и числа.
//!
//! # Слои
//! * [`state`] — состояние окна и переходы без egui (проверяются тестами): сравнение, наборы, вид, шторка.
//!   Команды движку копятся в очереди и уходят в конце кадра окна.
//! * Чистая логика: [`view_math`] (масштаб, сдвиг, колесо, шторка), [`knob_scale`] (ползунок ручки),
//!   [`comparison_mode`], [`settings_edit`], [`settings_files`], [`format`] (русские подписи).
//! * Рисование и ввод: [`panel`] и [`knobs`] (правая панель), [`frame_view`] и [`frame_texture`] (кадр),
//!   [`transport`] и [`facts`] (низ), [`keys`] (клавиши). Они ничего не решают сами — зовут методы состояния.
//! * [`app`] — собирает всё в приложение `eframe` и отправляет команды движку.

mod alignment_format;
mod alignment_panel;
mod app;
mod comparison_mode;
mod facts;
mod format;
mod frame_texture;
mod frame_view;
mod keys;
mod knob_scale;
mod knobs;
mod measures_format;
mod measures_panel;
mod panel;
mod scopes_view;
mod settings_edit;
mod settings_files;
mod snapshot_text;
mod stage_outcome_format;
mod state;
mod transport;
mod view_math;

pub use app::LabApp;
pub use settings_files::{SettingsFileError, load_settings};
pub use snapshot_text::{ProcessingSpeed, SnapshotRun, snapshot_comparison, snapshot_text};
pub use state::start_isp_path;
