//! Пошаговые прогоны сцены без окна (план flight-recorder, `sim-10`).
//!
//! Приложение ведёт водитель `desktop_platform::stepping`, поэтому прогон повторяется побитово. Команды:
//! * `play` — сыграть сцену или отрезок и сложить журнал, суммы кадров и итог в папку прогона;
//! * `steps` — то же, но шагает и нажимает агент ([`interactive`]);
//! * `verify` — сыграть дважды (второй раз можно с помехами) и сравнить;
//! * `compare` — сравнить две готовые папки прогонов.
//!
//! Части: [`args`] — разбор команд, [`commands`] — команда целиком, [`config`] — пределы из `tool.json`, [`sums_file`] — суммы кадров в файлы,
//! [`play`] — прогон целиком,
//! [`export`] — выгрузка отдельных кадров без потерь,
//! [`preparation`] — вход в режим, журнал и запись, [`human`] — действия человека сцены, [`reference_dump`] — кадры порта на метках эталонов телефона, [`session`] — приложение под водителем, [`interference`] — помехи, [`verify`] — «дважды и сравнить».

pub mod args;
pub mod commands;
pub mod config;
pub mod export;
pub mod human;
pub mod interactive;
pub mod interference;
pub mod play;
pub mod preparation;
pub mod reference_dump;
pub mod session;
pub mod sums_file;
pub mod verify;
