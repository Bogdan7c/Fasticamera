//! Выбор отката с учётом возможностей камеры (видео 11): фронт на ровной половине, если она
//! заявлена точным диапазоном; иначе запасная из конфига, а неровные дубли помечены для счётчика.

use camera_contract::capabilities::{CameraCapabilities, FpsRange};
use camera_contract::fixtures::{front_camera, main_wide_camera};
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, StreamMode, TargetFrameRate};

use super::{FallbackDoublingCadence, FrameRateFallbackChoice, choose_frame_rate_fallback};
use crate::backend::{ConfigureFailure, UnsupportedStream};
use crate::config::FrameRateFallback;

/// Запасная частота из конфига по умолчанию.
const CONFIGURED: FrameRateFallback = FrameRateFallback::To { fps: 30 };

fn mode_at(fps: u32) -> StreamMode {
    StreamMode {
        raw_format: RawFormat::Raw10,
        readout: ReadoutAspect::SixteenByNine,
        frame_rate: TargetFrameRate::new(fps).expect("валидная частота"),
    }
}

fn not_achievable(fps: u32) -> ConfigureFailure {
    ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable {
        requested: TargetFrameRate::new(fps).expect("валидная частота"),
    })
}

/// Фронт OnePlus 11 с заданным списком диапазонов автоэкспозиции.
fn front_with(ranges: Vec<FpsRange>) -> CameraCapabilities {
    let mut capabilities = front_camera().capabilities;
    capabilities.ae_fps_ranges = ranges;
    capabilities
}

fn exact(fps: u32) -> FpsRange {
    FpsRange { min: fps, max: fps }
}

#[test]
fn front_at_50_uses_advertised_exact_25() {
    let front = front_with(vec![FpsRange { min: 15, max: 30 }, exact(25), exact(30)]);
    let choice = choose_frame_rate_fallback(mode_at(50), &not_achievable(50), CONFIGURED, Some(&front));
    assert_eq!(choice, FrameRateFallbackChoice::EvenHalfRate { mode: mode_at(25) });
    assert_eq!(
        choice.fallback_mode(),
        Some(mode_at(25)),
        "формат и вырезка не меняются"
    );
    assert!(!choice.is_front_uneven_doubling());
}

#[test]
fn front_at_50_without_exact_25_falls_back_to_configured_30_and_is_marked_uneven() {
    // Диапазон [15, 30] содержит 25, но не фиксирует частоту — ровной половиной не считается.
    let front = front_with(vec![FpsRange { min: 15, max: 30 }, exact(30)]);
    let choice = choose_frame_rate_fallback(mode_at(50), &not_achievable(50), CONFIGURED, Some(&front));
    assert_eq!(
        choice,
        FrameRateFallbackChoice::Configured {
            mode: mode_at(30),
            cadence: FallbackDoublingCadence::FrontUnevenDoubling,
        }
    );
    assert!(choice.is_front_uneven_doubling());
}

#[test]
fn rear_camera_never_halves_even_with_exact_25_advertised() {
    let mut rear = main_wide_camera().capabilities;
    rear.ae_fps_ranges = vec![exact(25), exact(30)];
    let choice = choose_frame_rate_fallback(mode_at(50), &not_achievable(50), CONFIGURED, Some(&rear));
    assert_eq!(
        choice,
        FrameRateFallbackChoice::Configured {
            mode: mode_at(30),
            cadence: FallbackDoublingCadence::NotFrontCamera,
        }
    );
    assert!(!choice.is_front_uneven_doubling());
}

#[test]
fn front_at_60_gets_30_with_or_without_exact_30() {
    let with_exact_30 = front_with(vec![FpsRange { min: 15, max: 30 }, exact(30)]);
    assert_eq!(
        choose_frame_rate_fallback(mode_at(60), &not_achievable(60), CONFIGURED, Some(&with_exact_30)),
        FrameRateFallbackChoice::EvenHalfRate { mode: mode_at(30) }
    );
    // Без [30, 30] — запасная 30, и она сама делит 60 нацело: дубли ровные, счётчик не нужен.
    let without_exact_30 = front_with(vec![FpsRange { min: 15, max: 30 }]);
    let choice = choose_frame_rate_fallback(mode_at(60), &not_achievable(60), CONFIGURED, Some(&without_exact_30));
    assert_eq!(
        choice,
        FrameRateFallbackChoice::Configured {
            mode: mode_at(30),
            cadence: FallbackDoublingCadence::FrontEvenDoubling,
        }
    );
    assert!(!choice.is_front_uneven_doubling());
}

#[test]
fn front_at_24_or_30_never_falls_back_even_if_half_is_advertised() {
    let front = front_with(vec![exact(12), exact(15), exact(30)]);
    for fps in [24, 30] {
        assert_eq!(
            choose_frame_rate_fallback(mode_at(fps), &not_achievable(fps), CONFIGURED, Some(&front)),
            FrameRateFallbackChoice::NoFallback,
            "{fps} к/с не выше запасной — отката нет"
        );
    }
}

#[test]
fn disabled_policy_or_other_failure_means_no_fallback_even_for_front() {
    let front = front_with(vec![exact(25)]);
    assert_eq!(
        choose_frame_rate_fallback(
            mode_at(50),
            &not_achievable(50),
            FrameRateFallback::Disabled,
            Some(&front)
        ),
        FrameRateFallbackChoice::NoFallback
    );
    let rejected = ConfigureFailure::RejectedByHal { detail: "x".to_owned() };
    assert_eq!(
        choose_frame_rate_fallback(mode_at(50), &rejected, CONFIGURED, Some(&front)),
        FrameRateFallbackChoice::NoFallback
    );
}

#[test]
fn unknown_camera_is_treated_as_not_front() {
    assert_eq!(
        choose_frame_rate_fallback(mode_at(50), &not_achievable(50), CONFIGURED, None),
        FrameRateFallbackChoice::Configured {
            mode: mode_at(30),
            cadence: FallbackDoublingCadence::NotFrontCamera,
        }
    );
}
