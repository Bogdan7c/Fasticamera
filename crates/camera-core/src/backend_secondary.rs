//! Граница вторичной камеры для `Dual-Cam` (`VD17`): вторая активная камера работает
//! полноценным производителем RAW-кадров параллельно с основной и не закрывается при
//! холодной смене задних объективов (`0.6× ↔ 1×`).
//!
//! В отличие от `StandbyCamera` (13b), вторичная камера не обменивается ролями с основной
//! и доставляет свои кадры в отдельный `RawFrameStream` (через `secondary_producer`), а её
//! собственные 3A-настройки (вендорские AE/AWB) живут автономно от основной камеры.

use camera_contract::control::CaptureIntent;
use camera_contract::ids::CameraId;
use camera_contract::request_ticket::RequestTicket;
use camera_contract::stream::{ConfiguredStream, ResolvedStream};

use crate::backend::{ConfigureFailure, DeviceGeneration, OpenFailure, RequestFailure, SessionGeneration};
use crate::request_controls::RequestControls;

/// Поддерживает ли бэкенд одновременную вторичную камеру (`Dual-Cam`).
pub enum SecondarySupport<'a> {
    Available(&'a mut dyn SecondaryCamera),
    Unsupported,
}

/// Вторичная камера (`Dual-Cam`): открывается, конфигурируется и стримит параллельно основной.
///
/// Контракт:
/// * вызовы приходят только с потока камеры;
/// * результаты кадров вторичной уходят в её собственный `RawFrameProducer` (никогда в основной);
/// * закрытие основной (`close_device`) вторичную не закрывает; закрывает только `close_secondary`
///   или разрушение самого бэкенда.
pub trait SecondaryCamera {
    /// Открыть устройство вторичной камеры; события устройства помечаются `generation`.
    fn open_secondary_device(&mut self, camera: &CameraId, generation: DeviceGeneration) -> Result<(), OpenFailure>;

    /// Сконфигурировать сессию вторичной камеры под поток `stream`.
    fn configure_secondary_session(
        &mut self,
        stream: &ResolvedStream,
        generation: SessionGeneration,
    ) -> Result<ConfiguredStream, ConfigureFailure>;

    /// Поставить (или обновить) повторяющийся запрос вторичной камеры.
    /// `ticket` — номер запроса из общего счётчика движка (FR40), смысл тот же, что у основной камеры.
    fn set_secondary_repeating_request(
        &mut self,
        intent: CaptureIntent,
        controls: &RequestControls,
        ticket: RequestTicket,
    ) -> Result<(), RequestFailure>;

    /// Закрыть сессию и устройство вторичной камеры. Идемпотентно.
    fn close_secondary(&mut self);
}
