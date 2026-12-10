//! Тесты политики опроса носителя: только в `VIDEO` и на экране, по событиям, редко по таймеру для съёмных,
//! пересчёт остатка без опроса при свежих свободных байтах.

use std::time::{Duration, Instant};

use video_contract::{
    AacBitrateKbps, AudioFormat, LowSpaceWarningThreshold, StorageDestination, UriRef, VideoBitrateKbps,
};
use video_output::{StoragePreflightReport, StoragePreflightSnapshot, StorageVerdict};

use super::*;

const RECHECK: Duration = Duration::from_secs(5);
const FRESH: Duration = Duration::from_secs(30);

fn usb() -> StorageDestination {
    StorageDestination::UsbOtgSaf(UriRef::try_from("content://usb/1".to_owned()).expect("uri"))
}

fn conditions(destination: StorageDestination, mode: ScreenVideoMode, presence: AppPresence) -> WatchConditions {
    WatchConditions {
        destination,
        screen_mode: mode,
        presence,
    }
}

fn key(video_mbps: u32) -> SpaceBudgetKey {
    SpaceBudgetKey {
        video_bitrate: VideoBitrateKbps::new_kbps(video_mbps * 1_000).expect("битрейт"),
        audio_format: AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps192,
        },
        records_audio: true,
        warning_threshold: LowSpaceWarningThreshold::default(),
    }
}

fn ready(destination: StorageDestination) -> StoragePreflightSnapshot {
    StoragePreflightSnapshot {
        destination,
        verdict: StorageVerdict::Ready(StoragePreflightReport {
            free_bytes: 20 * 1024 * 1024 * 1024,
            total_bytes: 0,
            label: "USB".into(),
            is_removable_usb: true,
        }),
        space_estimate: None,
    }
}

#[test]
fn never_probes_in_photo_or_background() {
    let watch = StorageWatch::new(RECHECK, FRESH);
    let now = Instant::now();
    for blocked in [
        conditions(usb(), ScreenVideoMode::OtherMode, AppPresence::Foreground),
        conditions(usb(), ScreenVideoMode::VideoMode, AppPresence::Background),
    ] {
        assert_eq!(
            watch.decide(now, &blocked, key(50)),
            StorageAction::Nothing,
            "{blocked:?}"
        );
    }
    let video = conditions(usb(), ScreenVideoMode::VideoMode, AppPresence::Foreground);
    assert_eq!(
        watch.decide(now, &video, key(50)),
        StorageAction::Probe,
        "первый вход в VIDEO — опрос"
    );
}

#[test]
fn removable_storage_is_rechecked_slowly_but_dcim_only_by_events() {
    let now = Instant::now();
    let mut watch = StorageWatch::new(RECHECK, FRESH);
    let video_usb = conditions(usb(), ScreenVideoMode::VideoMode, AppPresence::Foreground);
    watch.observe(&video_usb);
    watch.store_probe(ready(usb()), now, key(50));
    assert_eq!(
        watch.decide(now + Duration::from_secs(1), &video_usb, key(50)),
        StorageAction::Nothing
    );
    assert_eq!(watch.decide(now + RECHECK, &video_usb, key(50)), StorageAction::Probe);

    let dcim = StorageDestination::DefaultMediaStore;
    let video_dcim = conditions(dcim.clone(), ScreenVideoMode::VideoMode, AppPresence::Foreground);
    watch.observe(&video_dcim);
    watch.store_probe(ready(dcim), now, key(50));
    assert_eq!(
        watch.decide(now + RECHECK * 10, &video_dcim, key(50)),
        StorageAction::Nothing,
        "DCIM по таймеру не опрашивается"
    );
}

#[test]
fn events_request_a_probe_destination_video_entry_and_resume() {
    let now = Instant::now();
    let mut watch = StorageWatch::new(RECHECK, FRESH);
    let photo = conditions(
        StorageDestination::DefaultMediaStore,
        ScreenVideoMode::OtherMode,
        AppPresence::Foreground,
    );
    let video = conditions(
        StorageDestination::DefaultMediaStore,
        ScreenVideoMode::VideoMode,
        AppPresence::Foreground,
    );
    watch.observe(&video);
    watch.store_probe(ready(StorageDestination::DefaultMediaStore), now, key(50));
    assert_eq!(watch.decide(now, &video, key(50)), StorageAction::Nothing);

    // Вход в VIDEO из PHOTO.
    watch.observe(&photo);
    watch.observe(&video);
    assert_eq!(watch.decide(now, &video, key(50)), StorageAction::Probe);
    watch.store_probe(ready(StorageDestination::DefaultMediaStore), now, key(50));

    // Возвращение из фона.
    let background = conditions(
        StorageDestination::DefaultMediaStore,
        ScreenVideoMode::VideoMode,
        AppPresence::Background,
    );
    watch.observe(&background);
    watch.observe(&video);
    assert_eq!(watch.decide(now, &video, key(50)), StorageAction::Probe);
    watch.store_probe(ready(StorageDestination::DefaultMediaStore), now, key(50));

    // Конец записи / отказ старта.
    watch.request_refresh();
    assert_eq!(watch.decide(now, &video, key(50)), StorageAction::Probe);
}

#[test]
fn bitrate_change_recomputes_without_probe_while_free_bytes_are_fresh() {
    let now = Instant::now();
    let mut watch = StorageWatch::new(Duration::from_secs(600), FRESH);
    let video = conditions(
        StorageDestination::DefaultMediaStore,
        ScreenVideoMode::VideoMode,
        AppPresence::Foreground,
    );
    watch.observe(&video);
    watch.store_probe(ready(StorageDestination::DefaultMediaStore), now, key(50));
    assert_eq!(
        watch.decide(now + Duration::from_secs(1), &video, key(80)),
        StorageAction::Recompute,
        "свежие байты: только пересчёт"
    );
    assert_eq!(
        watch.decide(now + FRESH, &video, key(80)),
        StorageAction::Probe,
        "устаревшие байты: настоящий опрос"
    );
    watch.store_recompute(ready(StorageDestination::DefaultMediaStore), key(80));
    assert_eq!(
        watch.decide(now + Duration::from_secs(1), &video, key(80)),
        StorageAction::Nothing
    );
}

#[test]
fn snapshot_of_another_destination_is_not_reported() {
    let mut watch = StorageWatch::new(RECHECK, FRESH);
    watch.store_probe(ready(usb()), Instant::now(), key(50));
    assert!(watch.snapshot_for(&usb()).is_some());
    assert!(
        watch.snapshot_for(&StorageDestination::DefaultMediaStore).is_none(),
        "знание о USB не выдаётся за знание о DCIM"
    );
}
