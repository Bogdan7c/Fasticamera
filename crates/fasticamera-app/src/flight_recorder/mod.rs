//! Подключение журнала «чёрный ящик» (план `flight-recorder`, сессия 01, пакет P5a): composition root.
//!
//! Журнал пишет crate `frame-journal`; приложение только собирает его и раздаёт системам узкие ссылки. Модули:
//! * [`launch`] — секция `flight_recorder` конфига запуска (каталог, переопределения, `launch_override`);
//! * [`debug_mapping`] — единственное место, где слои и сетка настроек Debug связываются со слоями и сеткой журнала;
//! * [`control`] — управляющий поток: запросы с потока отрисовки (тумблер, очистка) идут через почтовый ящик;
//! * [`service_wiring`] — [`FlightRecorder`] (владелец жизни, создаётся при `initialize`) и [`FlightRecorderLink`]
//!   (то, что получают остальные части приложения);
//! * [`recording_journal`] — журнал одной записи видео: начало при нажатии «Запись», конец после закрытия файла;
//! * [`recording_header`] — заголовок журнала записи (`header`) из профиля видео и параметров старта;
//! * [`mux_packets`] — запись `muxer_packet` на каждый пакет файла (Rust-муксер);
//! * [`thermal`] — `thermal_changed` ровно на смену уровня нагрева и [`ThermalJournal`] — то, что маршрутизатор делает
//!   с каждым показанием монитора нагрева;
//! * [`environment`] — `power_sample` (нагрев + батарея) на КАЖДОЕ показание монитора и питание для заголовка;
//!   чтение батареи — на своём потоке ([`environment_worker`]), перевод в словарь журнала — в [`environment_mapping`];
//! * [`battery_current`] — `battery_current` (ток и напряжение батареи) раз в секунду, пока журнал включён: свой поток
//!   чтения, датчик батареи не занимается (сценарии замера тока работают независимо);
//! * [`thermal_source`] — уровень нагрева на старте записи для заголовка (читает `ThermalPolicy`, копии не держит);
//! * [`start_environment`] — нагрев, питание и режим подсказки системе на старте записи одним снимком.
//!
//! Правило сессии: журнал только наблюдает. Ни одна из этих частей не меняет решений записи; сбой журнала —
//! предупреждение в лог и исход, не паника и не отказ записи.

pub mod battery_current;
pub mod control;
mod debug_mapping;
pub mod environment;
mod environment_mapping;
mod environment_worker;
pub mod launch;
pub mod launch_environment;
pub mod mux_packets;
pub mod recording_header;
pub mod recording_journal;
pub mod service_wiring;
pub mod start_environment;
pub mod thermal;
pub mod thermal_source;

pub use battery_current::{
    BatteryCurrentConfig, BatteryCurrentConfigError, BatteryCurrentCounters, BatteryCurrentSampler,
    BatteryCurrentSection, BatteryCurrentSettings, DeviceCurrentConvention,
};
pub use control::{ControlHandle, ControlOutcome, PostOutcome};
pub use environment::{EnvironmentCounters, EnvironmentSampler, EnvironmentSettings};
pub use launch::{
    FlightRecorderConfigError, FlightRecorderLaunch, FlightRecorderSection, LaunchLayers, LaunchOverride,
};
pub use launch_environment::{EnvironmentConfig, EnvironmentConfigError, EnvironmentSection};
pub use mux_packets::{MuxPacketJournal, WrittenPacket, forced_step_us};
pub use recording_header::StartEnvironment;
pub use recording_journal::RecordingJournal;
pub use service_wiring::{FlightRecorder, FlightRecorderLink, RecorderIdentity};
pub use thermal::{ThermalJournal, note_thermal_reading};
pub use thermal_source::ThermalSource;

/// Журнал записи для рекордеров сценариев (E16: проверочные записи агент снимает сценарием, без нажатий на экране).
/// Берёт журнал процесса; до `initialize` или без журнала — «выключенный», рекордер работает как раньше.
pub fn scenario_recording_journal() -> RecordingJournal {
    crate::runtime::process_runtime()
        .flight_recorder()
        .map(FlightRecorderLink::recording_journal)
        .unwrap_or_default()
}

#[cfg(test)]
mod launch_overrides_tests;
#[cfg(test)]
mod recording_journal_tests;
#[cfg(test)]
mod service_wiring_tests;
#[cfg(test)]
pub(crate) mod test_support;
