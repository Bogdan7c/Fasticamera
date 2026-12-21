//! Профиль экрана телефона (E157): размер surface и безопасные зоны из файла
//! `device-profiles/oneplus-cph2447/screen.json`. До этого числа были зашиты в тестах.
//!
//! Файл читается один раз и проверяется целиком ([`PhoneScreenProfile::from_json`]): настольная
//! сборка не должна стартовать с экраном, на котором раскладка камеры откажет. Математика окна
//! (вписывание, масштаб, перевод курсора) — в [`crate::window_fit`].
//!
//! Формат версионируется строкой `schema` (так устроены остальные файлы `device-profiles/`):
//! `fasticamera.phone-screen/1`; блок `provenance` — свободный информационный.

use std::path::{Path, PathBuf};

use serde::Deserialize;
use shell_contract::edge_insets::{EdgeInsetsError, RawEdgeInsetsPx};
use shell_contract::safe_area::SafeAreaInsets;
use shell_contract::surface::SurfaceSize;
use shell_contract::system_gesture::SystemGestureZones;

/// Значение поля `schema`, которое понимает этот читатель.
pub const SCREEN_PROFILE_SCHEMA: &str = "fasticamera.phone-screen/1";

/// Наименьшее отношение высоты к ширине, при котором раскладка экрана камеры не откажет.
///
/// Источник: `camera-screen::layout::ScreenLayout::new` сдвигает кадр 16:9 на `высота_pt − 956`
/// от эталонной раскладки (ширина 440 pt), а верх кадра 16:9 по умолчанию стоит на 75,7 pt, поэтому
/// кадр выходит за верх экрана при высоте меньше 880,3 pt, то есть при отношении 2,0007.
/// Условие ПРИБЛИЖЁННОЕ: точное значение зависит от `LayoutConfig` (его числа менялись и могут меняться),
/// последнее слово — за `ScreenLayout::new`. Берём 2,001: профиль с отношением 2,0 раскладка уже не примет.
pub const MIN_HEIGHT_TO_WIDTH_RATIO: f64 = 2.001;

/// Профиль не загрузился или не прошёл проверку.
#[derive(Debug, thiserror::Error)]
pub enum ScreenProfileError {
    #[error("не удалось прочитать профиль экрана {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("профиль экрана не разобран: {0}")]
    Parse(#[from] serde_json::Error),
    #[error("неизвестная версия профиля экрана {found:?}, читатель понимает {expected:?}")]
    UnsupportedSchema { found: String, expected: &'static str },
    #[error("размер экрана {width_px}x{height_px} px: обе стороны должны быть больше нуля")]
    EmptySize { width_px: u32, height_px: u32 },
    #[error(
        "экран {width_px}x{height_px} px слишком широкий: высота должна быть не меньше {minimum_ratio} ширины, \
         иначе раскладка экрана камеры откажет"
    )]
    TooWide {
        width_px: u32,
        height_px: u32,
        minimum_ratio: f64,
    },
    #[error("полосы «{kind}» ({sum_px} px) не помещаются в сторону экрана {side_px} px")]
    InsetsDoNotFit {
        kind: &'static str,
        sum_px: u64,
        side_px: u32,
    },
    #[error("полосы «{kind}»: {source}")]
    InvalidInsets {
        kind: &'static str,
        #[source]
        source: EdgeInsetsError,
    },
    #[error("полоса «{kind}» слишком толстая: {thickness_px} px")]
    InsetTooLarge { kind: &'static str, thickness_px: u32 },
}

/// Толщины полос по краям в файле (все неотрицательные).
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct InsetsFile {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeviceFile {
    manufacturer: String,
    model: String,
}

/// Файл как он есть, до проверки. Неизвестные поля запрещены везде, кроме `provenance`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ScreenProfileFile {
    schema: String,
    device: DeviceFile,
    width_px: u32,
    height_px: u32,
    safe_area_px: InsetsFile,
    system_gesture_zones_px: InsetsFile,
    // Содержимое информационное: читатель его не разбирает (README `device-profiles/`).
    #[serde(rename = "provenance")]
    _provenance: serde_json::Value,
}

/// Проверенный профиль экрана телефона.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhoneScreenProfile {
    manufacturer: String,
    model: String,
    surface: SurfaceSize,
    safe_area: SafeAreaInsets,
    system_gesture_zones: SystemGestureZones,
}

impl PhoneScreenProfile {
    /// Разбирает и проверяет текст файла профиля.
    pub fn from_json(text: &str) -> Result<Self, ScreenProfileError> {
        let file: ScreenProfileFile = serde_json::from_str(text)?;
        if file.schema != SCREEN_PROFILE_SCHEMA {
            return Err(ScreenProfileError::UnsupportedSchema {
                found: file.schema,
                expected: SCREEN_PROFILE_SCHEMA,
            });
        }
        let (width_px, height_px) = (file.width_px, file.height_px);
        if width_px == 0 || height_px == 0 {
            return Err(ScreenProfileError::EmptySize { width_px, height_px });
        }
        if f64::from(height_px) < MIN_HEIGHT_TO_WIDTH_RATIO * f64::from(width_px) {
            return Err(ScreenProfileError::TooWide {
                width_px,
                height_px,
                minimum_ratio: MIN_HEIGHT_TO_WIDTH_RATIO,
            });
        }
        let safe_area_raw = checked_insets("безопасная зона", file.safe_area_px, width_px, height_px)?;
        let gesture_raw = checked_insets(
            "зоны системных жестов",
            file.system_gesture_zones_px,
            width_px,
            height_px,
        )?;
        Ok(Self {
            manufacturer: file.device.manufacturer,
            model: file.device.model,
            surface: SurfaceSize { width_px, height_px },
            safe_area: SafeAreaInsets::try_from_insets(safe_area_raw).map_err(|source| {
                ScreenProfileError::InvalidInsets {
                    kind: "безопасная зона",
                    source,
                }
            })?,
            system_gesture_zones: SystemGestureZones::try_from_insets(gesture_raw).map_err(|source| {
                ScreenProfileError::InvalidInsets {
                    kind: "зоны системных жестов",
                    source,
                }
            })?,
        })
    }

    /// Читает и проверяет файл профиля.
    pub fn load(path: &Path) -> Result<Self, ScreenProfileError> {
        let text = std::fs::read_to_string(path).map_err(|source| ScreenProfileError::Read {
            path: path.to_owned(),
            source,
        })?;
        Self::from_json(&text)
    }

    /// Размер surface экрана телефона: кадр рисуется ВСЕГДА в нём целиком (FR114).
    pub fn surface_size(&self) -> SurfaceSize {
        self.surface
    }

    /// Безопасная зона (вырез камеры, системные панели) — для события `ShellEvent::SafeArea`.
    pub fn safe_area(&self) -> SafeAreaInsets {
        self.safe_area
    }

    /// Зоны системных жестов — для события `ShellEvent::SystemGestureZones`.
    pub fn system_gesture_zones(&self) -> SystemGestureZones {
        self.system_gesture_zones
    }

    /// Название устройства для заголовка окна и журнала.
    pub fn device_label(&self) -> String {
        format!("{} {}", self.manufacturer, self.model)
    }
}

/// Переводит полосы файла в словарь шва и проверяет, что они помещаются в экран.
fn checked_insets(
    kind: &'static str,
    insets: InsetsFile,
    width_px: u32,
    height_px: u32,
) -> Result<RawEdgeInsetsPx, ScreenProfileError> {
    let to_i32 = |thickness_px: u32| {
        i32::try_from(thickness_px).map_err(|_| ScreenProfileError::InsetTooLarge { kind, thickness_px })
    };
    let horizontal = u64::from(insets.left) + u64::from(insets.right);
    if horizontal >= u64::from(width_px) {
        return Err(ScreenProfileError::InsetsDoNotFit {
            kind,
            sum_px: horizontal,
            side_px: width_px,
        });
    }
    let vertical = u64::from(insets.top) + u64::from(insets.bottom);
    if vertical >= u64::from(height_px) {
        return Err(ScreenProfileError::InsetsDoNotFit {
            kind,
            sum_px: vertical,
            side_px: height_px,
        });
    }
    Ok(RawEdgeInsetsPx {
        left: to_i32(insets.left)?,
        top: to_i32(insets.top)?,
        right: to_i32(insets.right)?,
        bottom: to_i32(insets.bottom)?,
    })
}

#[cfg(test)]
#[path = "screen_profile_tests.rs"]
mod tests;
