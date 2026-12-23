//! `fasticamera-desktop` — настольная сборка Fasticamera на ПК (план flight-recorder, сессия `sim-07`).
//!
//! Инструмент — тонкая оболочка над приложением из `desktop-platform` (E155): окно, цикл событий, перевод событий
//! winit в нейтральные типы, сокет агента и PNG. Логики приложения здесь нет.
//!
//! * [`cli`] — разбор командной строки (запуск и подкоманда `ctl`);
//! * [`run`], [`headless`], [`window`] — запуск в выбранном режиме; [`runtime`], [`host`] — общая часть режимов;
//! * [`agent_socket`] — сокет агента: протокол, исполнитель, сервер, клиент;
//! * [`stepped`] — пошаговые прогоны сцены: `play`, `verify`, `compare`; [`compare`] — сравнитель;
//! * [`reconcile`] — сверка прогона порта с журналом телефона;
//! * [`simulator`] — камера симулятора: сцены, план устройства, настройки панели;
//! * [`png_io`] — PNG снимков; [`logging`] — логи процесса; [`test_dirs`] — помощники проверок.

pub mod agent_socket;
pub mod cli;
pub mod compare;
pub mod headless;
pub mod host;
pub mod log_bridge;
pub mod logging;
pub mod png_io;
pub mod reconcile;
pub mod run;
pub mod runtime;
pub mod scene_color;
pub mod simulator;
pub mod stepped;
pub mod test_dirs;
pub mod window;
