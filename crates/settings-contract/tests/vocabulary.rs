//! Словарь настроек: умолчания по решениям, проверка значений, таблица «когда применяется».
// Вспомогательные функции интеграционного теста вне #[test]: падение здесь и есть сообщение о провале.
#![allow(clippy::expect_used)]

use serde::Serialize;
use serde::de::DeserializeOwned;
use settings_contract::*;

/// Записывает значение в JSON и читает обратно: должно вернуться то же самое.
fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(value: T) -> String {
    let text = serde_json::to_string(&value).expect("сериализация");
    let back: T = serde_json::from_str(&text).expect("чтение");
    assert_eq!(back, value, "после записи и чтения значение изменилось: {text}");
    text
}

#[test]
fn defaults_match_decisions() {
    let settings = AppSettings::default();
    assert_eq!(settings.photo.format, PhotoFormat::Heif, "решение 11");
    assert_eq!(settings.photo.heif_quality.value(), 95, "решение 148");
    assert_eq!(settings.photo.mirror_front, FrontMirror::AsSensor);
    assert_eq!(settings.exposure.flicker, FlickerProtection::Off, "решение 77");
    assert_eq!(settings.exposure.ev_step, EvStep::Third);
    assert_eq!(settings.exposure.ev_range, EvRange::TwoStops);
    assert_eq!(
        settings.exposure.low_light_priority,
        LowLightPrioritySetting::FrameRateFirst
    );
    assert_eq!(settings.exposure.low_light_iso_threshold, LowLightIsoThreshold::Iso800);
    assert_eq!(settings.exposure.low_light_iso_threshold.as_iso(), 800);
    assert_eq!(settings.exposure.low_light_max_shutter, LowLightMaxShutter::Fps20);
    assert_eq!(settings.exposure.low_light_max_shutter.duration_ms(), 50);
    assert_eq!(settings.white.on_return, WhiteOnReturn::TakeFromPhone, "WB37");
    assert_eq!(settings.white.follow_speed.transition_ms(), 300, "WB45");
    assert_eq!(settings.white.button_side, ThumbSide::Right, "WB35");
    assert_eq!(settings.look.startup, StartupPreset::LastUsed, "решение 349");
    let timer = settings.timer;
    assert_eq!(
        (
            timer.short().seconds(),
            timer.medium().seconds(),
            timer.long().seconds()
        ),
        (3, 5, 10)
    );
    assert_eq!(settings.preserve.aspect, Preserve::Reset, "решение 348");
    assert_eq!(settings.preserve.raw, Preserve::Reset);
    assert_eq!(settings.preserve.exposure, Preserve::Reset);
    assert_eq!(settings.aids.grid, Aid::Off);
    assert_eq!(settings.aids.level, Aid::Off);
    assert_eq!(settings.feedback.haptics, Haptics::On);
    assert_eq!(settings.advanced.jpeg_quality.value(), 95);
    assert_eq!(
        settings.advanced.lens_shading,
        LensShadingSetting::On(ShadingStrength::Full),
        "решение 173"
    );
    assert_eq!(settings.advanced.metering, MeteringOwner::Ours, "решение 63");
    assert_eq!(settings.advanced.media_folder.relative_path(), "DCIM/Camera");
    assert_eq!(settings.recorder.series_length, SeriesLength::ThreeSeconds, "DN18");
    let memory = ShootingMemory::default();
    assert_eq!(memory.aspect, RememberedAspect::FourByThree);
    assert_eq!(memory.raw, RememberedRaw::Off);
    assert_eq!(memory.exposure_bias.value(), 0.0);
}

#[test]
fn empty_object_reads_as_defaults_and_unknown_field_is_rejected() {
    let from_empty: AppSettings = serde_json::from_str("{}").expect("пустой объект");
    assert_eq!(from_empty, AppSettings::default());
    assert!(serde_json::from_str::<AppSettings>(r#"{"photo":{"colour":1}}"#).is_err());
    assert!(serde_json::from_str::<AppSettings>(r#"{"unknown":{}}"#).is_err());
}

#[test]
fn every_enum_value_survives_json_round_trip_with_stable_names() {
    assert_eq!(round_trip(PhotoFormat::Jpeg), r#""jpeg""#);
    assert_eq!(round_trip(FrontMirror::LikePreview), r#""like_preview""#);
    assert_eq!(round_trip(FlickerProtection::Mains50Hz), r#""mains_50_hz""#);
    assert_eq!(round_trip(FlickerProtection::Mains60Hz), r#""mains_60_hz""#);
    for step in [EvStep::Third, EvStep::Half, EvStep::Whole] {
        round_trip(step);
    }
    for range in [EvRange::TwoStops, EvRange::ThreeStops] {
        round_trip(range);
    }
    for priority in [
        LowLightPrioritySetting::FrameRateFirst,
        LowLightPrioritySetting::ShutterFirst,
    ] {
        round_trip(priority);
    }
    for iso in [
        LowLightIsoThreshold::Iso200,
        LowLightIsoThreshold::Iso400,
        LowLightIsoThreshold::Iso800,
        LowLightIsoThreshold::Iso1600,
    ] {
        round_trip(iso);
    }
    for (limit, expected_json) in [
        (LowLightMaxShutter::Fps30, r#""fps_30""#),
        (LowLightMaxShutter::Fps20, r#""fps_20""#),
        (LowLightMaxShutter::Fps15, r#""fps_15""#),
        (LowLightMaxShutter::Fps10, r#""fps_10""#),
        (LowLightMaxShutter::Fps5, r#""fps_5""#),
    ] {
        assert_eq!(round_trip(limit), expected_json);
    }
    assert_eq!(round_trip(WhiteOnReturn::KeepLast), r#""keep_last""#);
    for speed in WhiteFollowSpeed::ALL {
        round_trip(speed);
    }
    round_trip(ThumbSide::Left);
    round_trip(StartupPreset::LastUsed);
    assert_eq!(
        round_trip(StartupPreset::Builtin(BuiltinLook::AsEye)),
        r#"{"builtin":"as_eye"}"#
    );
    assert_eq!(round_trip(StartupPreset::User(UserPresetKey(7))), r#"{"user":7}"#);
    for flag in [Preserve::Reset, Preserve::Keep] {
        round_trip(flag);
    }
    for aid in [Aid::Off, Aid::On] {
        round_trip(aid);
    }
    round_trip(Haptics::Off);
    round_trip(LensShadingSetting::Off);
    for strength in [
        ShadingStrength::Quarter,
        ShadingStrength::Half,
        ShadingStrength::ThreeQuarters,
        ShadingStrength::Full,
    ] {
        round_trip(LensShadingSetting::On(strength));
    }
    round_trip(MeteringOwner::Phone);
    for folder in [
        MediaFolder::DcimCamera,
        MediaFolder::DcimFasticamera,
        MediaFolder::PicturesFasticamera,
    ] {
        round_trip(folder);
    }
    for aspect in [
        RememberedAspect::FourByThree,
        RememberedAspect::SixteenByNine,
        RememberedAspect::Square,
    ] {
        round_trip(aspect);
    }
    round_trip(RememberedRaw::On);
    assert_eq!(round_trip(SeriesLength::FiveSeconds), r#""five_seconds""#);
    for length in SeriesLength::ALL {
        round_trip(length);
    }
}

#[test]
fn series_length_durations_are_one_three_and_five_seconds() {
    let seconds: Vec<u64> = SeriesLength::ALL
        .iter()
        .map(|length| length.duration().as_secs())
        .collect();
    assert_eq!(seconds, [1, 3, 5]);
    assert_eq!(SeriesLength::default().duration(), std::time::Duration::from_secs(3));
}

#[test]
fn recorder_group_reads_from_file_and_rejects_unknown_length() {
    let five: AppSettings = serde_json::from_str(r#"{"recorder":{"series_length":"five_seconds"}}"#).expect("файл");
    assert_eq!(five.recorder.series_length, SeriesLength::FiveSeconds);
    assert!(serde_json::from_str::<AppSettings>(r#"{"recorder":{"series_length":"ten_seconds"}}"#).is_err());
}

#[test]
fn full_settings_round_trip_with_non_default_values() {
    let changed = AppSettings {
        photo: PhotoSettings {
            format: PhotoFormat::Jpeg,
            heif_quality: EncoderQuality::try_from(80).expect("80"),
            mirror_front: FrontMirror::LikePreview,
            dng_mode: DngModeSetting::Cleaned,
        },
        timer: TimerSlots::try_from(TimerSlotsDraft {
            short: TimerSeconds::try_from(2).expect("2"),
            medium: TimerSeconds::try_from(15).expect("15"),
            long: TimerSeconds::try_from(30).expect("30"),
        })
        .expect("слоты"),
        look: LookSettings {
            startup: StartupPreset::User(UserPresetKey(3)),
        },
        ..AppSettings::default()
    };
    round_trip(changed);
}

#[test]
fn follow_speed_maps_nearest_value_and_prefers_faster_on_tie() {
    assert_eq!(WhiteFollowSpeed::nearest_to_ms(0), WhiteFollowSpeed::Ms100);
    assert_eq!(WhiteFollowSpeed::nearest_to_ms(500), WhiteFollowSpeed::Ms600);
    assert_eq!(
        WhiteFollowSpeed::nearest_to_ms(200),
        WhiteFollowSpeed::Ms100,
        "ничья 100/300 — быстрее"
    );
    assert_eq!(WhiteFollowSpeed::nearest_to_ms(10_000), WhiteFollowSpeed::Ms1000);
}

#[test]
fn timer_seconds_accept_only_allowed_row() {
    for seconds in ALLOWED_TIMER_SECONDS {
        assert_eq!(TimerSeconds::try_from(seconds).expect("из ряда").seconds(), seconds);
    }
    for bad in [0, 1, 4, 7, 25, 31, 255] {
        assert_eq!(TimerSeconds::try_from(bad), Err(TimerSecondsError { value: bad }));
    }
    assert!(
        serde_json::from_str::<TimerSeconds>("4").is_err(),
        "файл с 4 секундами должен отвергаться"
    );
}

#[test]
fn timer_slots_must_strictly_increase() {
    let slot = |seconds: u8| TimerSeconds::try_from(seconds).expect("из ряда");
    let draft = |short, medium, long| TimerSlotsDraft {
        short: slot(short),
        medium: slot(medium),
        long: slot(long),
    };
    assert!(TimerSlots::try_from(draft(2, 3, 5)).is_ok());
    for (short, medium, long) in [(5, 5, 10), (10, 5, 3), (3, 10, 5), (3, 3, 3)] {
        assert_eq!(
            TimerSlots::try_from(draft(short, medium, long)),
            Err(TimerSlotsError(draft(short, medium, long)))
        );
    }
    assert!(
        serde_json::from_str::<TimerSlots>(r#"{"short":10,"medium":5,"long":3}"#).is_err(),
        "порядок слотов проверяется и при чтении файла"
    );
}

#[test]
fn encoder_quality_rejects_zero_and_over_hundred() {
    assert_eq!(EncoderQuality::try_from(0), Err(EncoderQualityError { value: 0 }));
    assert_eq!(EncoderQuality::try_from(101), Err(EncoderQualityError { value: 101 }));
    assert_eq!(EncoderQuality::try_from(1).expect("1").value(), 1);
    assert_eq!(EncoderQuality::try_from(100).expect("100").value(), 100);
    assert!(serde_json::from_str::<EncoderQuality>("0").is_err());
    assert!(serde_json::from_str::<EncoderQuality>("101").is_err());
    assert!(
        serde_json::from_str::<EncoderQuality>("300").is_err(),
        "число шире u8 тоже ошибка"
    );
}

#[test]
fn exposure_bias_rejects_non_finite_and_out_of_range() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 3.01, -3.01, 100.0] {
        assert!(ExposureBiasEv::try_from(bad).is_err(), "{bad} должно отвергаться");
    }
    for good in [0.0, 3.0, -3.0, 0.33] {
        assert_eq!(ExposureBiasEv::try_from(good).expect("допустимо").value(), good);
    }
    assert!(serde_json::from_str::<ExposureBiasEv>("4.5").is_err());
}

#[test]
fn apply_moment_table_matches_plan() {
    use SettingItem::*;
    for item in [
        PhotoFormat,
        HeifQuality,
        JpegQuality,
        MirrorFront,
        MediaFolder,
        SeriesLength,
    ] {
        assert_eq!(item.apply_moment(), ApplyMoment::NextShot, "{item:?}");
    }
    for item in [Metering, StartupPreset] {
        assert_eq!(item.apply_moment(), ApplyMoment::NextLaunch, "{item:?}");
    }
    for item in [
        Flicker,
        EvStep,
        EvRange,
        LowLightPriority,
        LowLightIsoThreshold,
        LowLightMaxShutter,
        WhiteOnReturn,
        WhiteFollowSpeed,
        WhiteButtonSide,
        TimerSlots,
        PreserveAspect,
        PreserveRaw,
        PreserveExposure,
        Grid,
        Level,
        Haptics,
        LensShading,
    ] {
        assert_eq!(item.apply_moment(), ApplyMoment::Immediately, "{item:?}");
    }
}

#[test]
fn change_reports_its_item() {
    assert_eq!(SettingChange::Grid(Aid::On).item(), SettingItem::Grid);
    assert_eq!(SettingChange::Level(Aid::On).item(), SettingItem::Level);
    assert_eq!(
        SettingChange::JpegQuality(EncoderQuality::DEFAULT).item(),
        SettingItem::JpegQuality
    );
    assert_eq!(
        SettingChange::HeifQuality(EncoderQuality::DEFAULT).item(),
        SettingItem::HeifQuality
    );
    assert_eq!(
        SettingChange::SeriesLength(SeriesLength::OneSecond).item(),
        SettingItem::SeriesLength
    );
    assert_eq!(
        SettingChange::PreserveExposure(Preserve::Keep).item(),
        SettingItem::PreserveExposure
    );
    assert_eq!(
        SettingChange::LowLightPriority(LowLightPrioritySetting::ShutterFirst).item(),
        SettingItem::LowLightPriority
    );
    assert_eq!(
        SettingChange::LowLightIsoThreshold(LowLightIsoThreshold::Iso1600).item(),
        SettingItem::LowLightIsoThreshold
    );
    assert_eq!(
        SettingChange::LowLightMaxShutter(LowLightMaxShutter::Fps5).item(),
        SettingItem::LowLightMaxShutter
    );
}

#[test]
fn generation_grows_by_one() {
    assert_eq!(SettingsGeneration::INITIAL.next().value(), 1);
    assert!(SettingsGeneration::INITIAL < SettingsGeneration::INITIAL.next());
}
