//! Форматирование подписей видеорежима (`00:00:00`, остаток места, формат и цвета).
//!
//! Все строки используют только символы из `crates/ui-draw/assets/bake.json` (ASCII + `·` + `•`).

use video_contract::{StabilizationUnavailable, VideoColorProfile, VideoFps, VideoResolution};

/// Форматирует длительность активной записи в `HH:MM:SS` (без учёта паузы).
pub fn format_recording_timer(duration_us: u64) -> String {
    let total_seconds = duration_us / 1_000_000;
    let hours = total_seconds / 3_600;
    let minutes = (total_seconds % 3_600) / 60;
    let seconds = total_seconds % 60;
    format!("{hours:02}:{minutes:02}:{seconds:02}")
}

/// Форматирует оставшееся время записи с опциональной пометкой `USB`.
pub fn format_remaining_time(remaining_seconds: u64, is_usb: bool) -> String {
    let time = if remaining_seconds < 60 {
        "<1m".to_owned()
    } else if remaining_seconds < 3_600 {
        format!("{}m", remaining_seconds / 60)
    } else {
        let hours = remaining_seconds / 3_600;
        let minutes = (remaining_seconds % 3_600) / 60;
        if minutes == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {minutes}m")
        }
    };
    if is_usb { format!("USB · {time}") } else { time }
}

/// Короткая подпись разрешения для верхней плашки и поповера (`720p / HD / 4K`).
pub const fn resolution_short_label(resolution: VideoResolution) -> &'static str {
    match resolution {
        VideoResolution::P720 => "720p",
        VideoResolution::P1080 => "HD",
        VideoResolution::Uhd4K => "4K",
    }
}

/// Подпись частоты кадров (`24 / 30 / 50 / 60 / 120`).
pub const fn fps_label(fps: VideoFps) -> &'static str {
    match fps {
        VideoFps::Fps24 => "24",
        VideoFps::Fps30 => "30",
        VideoFps::Fps50 => "50",
        VideoFps::Fps60 => "60",
        VideoFps::Fps120 => "120",
    }
}

/// Короткий тег цветового профиля для верхней плашки (`HDR` / `LOG`) или `None` для SDR.
pub const fn color_badge_label(profile: VideoColorProfile) -> Option<&'static str> {
    match profile {
        VideoColorProfile::Sdr8Rec709 => None,
        VideoColorProfile::Hdr10Hlg | VideoColorProfile::Hdr10Pq => Some("HDR"),
        VideoColorProfile::LogAcescct => Some("LOG"),
    }
}

/// Короткая подпись цветового профиля в поповере формата (`SDR / HDR / LOG`).
pub const fn color_popover_label(profile: VideoColorProfile) -> &'static str {
    match profile {
        VideoColorProfile::Sdr8Rec709 => "SDR",
        VideoColorProfile::Hdr10Hlg | VideoColorProfile::Hdr10Pq => "HDR",
        VideoColorProfile::LogAcescct => "LOG",
    }
}

/// Подпись «почему режим стабилизации неактивен» (английский, как весь UI). Один источник для карточки STAB над
/// затвором и для страницы `Settings → Video`, чтобы формулировка не разошлась.
pub const fn stabilization_unavailable_caption(reason: StabilizationUnavailable) -> &'static str {
    match reason {
        StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K => "Available up to 30 fps or in 1080p",
    }
}
