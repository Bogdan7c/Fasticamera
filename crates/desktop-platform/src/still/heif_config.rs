//! Настройки сжатия HEIF на ПК: секция `still` конфига настольной сборки (`config/desktop.json`).
//!
//! Это настройки только ПК: телефону они не нужны, поэтому из конфига запуска приложения секция вынимается до
//! проверки (см. [`crate::app::config`]).

use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

/// Пределы ожидания программы, миллисекунды: меньше — даже маленький кадр не успеет, больше — зависшая программа
/// держит поток снимков дольше десяти минут.
const TIMEOUT_BOUNDS_MS: std::ops::RangeInclusive<u64> = 100..=600_000;

/// Пресет кодера x265: чем дальше по списку, тем дольше сжатие и чуть меньше потерь при том же качестве.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HeifPreset {
    /// Быстрее всего, файл кодируется заметно грубее.
    Ultrafast,
    /// Очень быстро.
    Superfast,
    /// Быстро.
    Veryfast,
    /// Чуть быстрее среднего.
    Faster,
    /// Быстрее среднего.
    Fast,
    /// Умолчание: кадр 12 Мп на 16 потоках — около полутора секунд (замер 24.12.2026).
    #[default]
    Medium,
    /// Медленно (умолчание самой программы): около двух с половиной секунд на 12 Мп.
    Slow,
}

impl HeifPreset {
    /// Имя пресета, как его понимает x265.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Ultrafast => "ultrafast",
            Self::Superfast => "superfast",
            Self::Veryfast => "veryfast",
            Self::Faster => "faster",
            Self::Fast => "fast",
            Self::Medium => "medium",
            Self::Slow => "slow",
        }
    }
}

/// Настройки снимка настольной сборки.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DesktopStillConfig {
    /// Программа сжатия HEIF: имя из `PATH` или полный путь.
    pub heif_enc_program: PathBuf,
    /// Пресет кодера.
    pub heif_preset: HeifPreset,
    /// Сколько ждать программу, миллисекунды; не уложилась — её убивают, снимок получает отказ.
    pub heif_timeout_ms: u64,
}

impl Default for DesktopStillConfig {
    fn default() -> Self {
        Self {
            heif_enc_program: PathBuf::from("heif-enc"),
            heif_preset: HeifPreset::default(),
            heif_timeout_ms: 30_000,
        }
    }
}

impl DesktopStillConfig {
    /// Проверка значений; причина отказа — словами.
    pub fn validate(&self) -> Result<(), String> {
        if self.heif_enc_program.as_os_str().is_empty() {
            return Err("heif_enc_program: пустое имя программы".to_owned());
        }
        if !TIMEOUT_BOUNDS_MS.contains(&self.heif_timeout_ms) {
            return Err(format!(
                "heif_timeout_ms: {} вне {}–{}",
                self.heif_timeout_ms,
                TIMEOUT_BOUNDS_MS.start(),
                TIMEOUT_BOUNDS_MS.end()
            ));
        }
        Ok(())
    }

    /// Предел ожидания программы.
    pub(crate) fn heif_timeout(&self) -> Duration {
        Duration::from_millis(self.heif_timeout_ms)
    }
}
