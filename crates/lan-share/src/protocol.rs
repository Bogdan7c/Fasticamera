//! Константы протокола v1, видимые клиенту.

/// Версия протокола: растёт только при несовместимом изменении.
pub const PROTOCOL_VERSION: u32 = 1;
/// Имя службы в ответе `/v1/info`: по нему ПК узнаёт, что за портом именно раздача сцен Fasticamera.
pub const SERVICE_NAME: &str = "fasticamera-lan-share";
