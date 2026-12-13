//! Повтор стабилизатора на ПК по журналу чёрного ящика (план flight-recorder, сессия 03; FR15, E28, E33).
//!
//! Журнал слоя `stabilization` хранит всё, что стабилизатору подавали на телефоне: настройки (`stab_config`),
//! каждый кадр (`stab_input`), сырые отсчёты гироскопа (`gyro_samples`), управляющие вызовы (`stab_control`) и то,
//! что стабилизатор выдал (`stab_frame`, по желанию полная сетка `stab_grid`). Этот crate читает журнал теми же
//! типами, что пишут его (`frame-journal`), прогоняет НАСТОЯЩИЙ `VideoStabilizer` теми же вызовами и сравнивает
//! результат с записанным в допуске (телефон и ПК считают математические функции чуть по-разному, E28).
//!
//! Карта модулей:
//! * [`journal_reader`], [`journal_log`], [`gyro_pool`] — чтение журнала;
//! * [`replay_config`], [`frame_input`] — настройки и вход кадра из записей;
//! * [`engine`] — сам повтор экземпляра (порядок вызовов, прогрев, восстановление памяти);
//! * [`record_mapping`] — результат стабилизатора в слова журнала;
//! * [`compare`], [`tolerances`], [`verify`], [`verdict`], [`report`], [`text_report`] — сравнение и отчёт;
//! * [`run`], [`cli`] — запуск.
//!
//! Только ПК: от этого crate-а не зависит никто, он не зависит от Android, GPU и продукта
//! (правило `stab-replay-pc-analysis-only`).

pub mod cli;
pub mod compare;
pub mod engine;
pub mod error;
pub mod frame_input;
pub mod frame_rows;
pub mod gyro_pool;
pub mod journal_log;
pub mod journal_reader;
pub mod policy;
pub mod record_mapping;
pub mod replay_config;
pub mod report;
pub mod run;
pub mod text_report;
pub mod tolerances;
pub mod verdict;
pub mod verify;
