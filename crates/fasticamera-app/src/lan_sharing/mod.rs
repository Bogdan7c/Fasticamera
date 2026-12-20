//! Раздача RAW-сцен по домашней сети (план flight-recorder, сессия sim-04b): владелец включения, адрес и связь с
//! экраном. Сам сервер — crate `lan-share`; полка сцен — `scene_recording::SceneCatalog`.
//!
//! # Кто чем владеет
//! * [`SceneSharingHandle`] — единственный владелец «включено ли, на экране ли приложение, есть ли сервер»; живёт
//!   на процесс, ручка клонируется. Намерение живёт до закрытия приложения и в `settings.json` не пишется.
//! * `control` — общее состояние под одним замком и правило поколений; `runner` — нить, которая существует только
//!   пока сервер нужен (выключено — ни потока, ни порта).
//! * [`ScreenSharingLink`] — связь одного экрана: просьбы экрана владельцу, факты владельца экрану.
//! * [`NetworkAddresses`] — адрес Wi-Fi (`getifaddrs`); `sigpipe` — явное игнорирование `SIGPIPE`.
//!
//! # Инварианты
//! * Сервер работает, только когда намерение «вкл» И приложение на экране. Пауза приложения закрывает порт ДО
//!   заморозки процесса (ограниченное ожидание), возврат открывает снова.
//! * Запуск и остановка не блокируют поток рендера и маршрутизатор событий; единственное ожидание — пауза
//!   приложения, и оно ограничено.
//! * Экрану всегда уходит последний актуальный факт (поколения не дают запоздавшему `Ready` прежнего включения
//!   перекрыть новое).
//! * Правило «ждём съёмку» принадлежит полке сцен ([`lan_share::SceneShelf::readiness`]), а не владельцу.

mod addresses;
mod assembly;
mod control;
mod handle;
mod journal;
mod runner;
mod screen_link;
mod section;
mod services;
mod sigpipe;
mod telemetry;

#[cfg(test)]
#[path = "owner_tests.rs"]
mod owner_tests;
#[cfg(test)]
#[path = "owner_transfer_tests.rs"]
mod owner_transfer_tests;
#[cfg(test)]
#[path = "screen_link_tests.rs"]
mod screen_link_tests;
#[cfg(test)]
pub(crate) mod test_support;

pub use addresses::{InterfaceAddress, NetworkAddresses, SystemNetworkAddresses, choose_address, read_interfaces};
pub use assembly::assemble_scene_sharing;
pub use control::SharingParts;
pub use handle::SceneSharingHandle;
pub use journal::SharingJournalFeed;
pub use screen_link::ScreenSharingLink;
pub use section::{
    DEFAULT_NETWORK_CHECK_MS, DEFAULT_PAUSE_CLOSE_WAIT_MS, LanShareSection, LanShareSectionError, SharingSettings,
    SharingStartPin,
};
pub use sigpipe::sigpipe_is_ignored;
pub use telemetry::{SharingPhase, SharingTelemetry};
