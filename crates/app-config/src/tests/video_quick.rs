//! «Умолчание + быстрый выбор» для видео (решение владельца 09.12.2026, пункт A) через настоящий файл:
//! тесты сохраняют, закрывают хранилище (перезапуск приложения) и проверяют ДЕЙСТВУЮЩИЕ значения после открытия.

use std::fs;
use std::path::Path;

use serde_json::json;
use settings_contract::{
    AacBitrateKbps, AudioFormat, AudioFormatKind, HdrStandard, PcmBitDepth, Preserve, SettingChange, StabilizationMode,
    TorchVideoMode, VideoColorMode, VideoColorProfile, VideoFps, VideoQuickChoice, VideoResolution, VideoSettings,
    ViewAssistMode,
};

use super::{FILE_NAME, applied, open, read_json};
use crate::test_support::TempDir;
use crate::{ChangeOutcome, LoadOutcome};

/// Действующие видео-значения после «перезапуска» (повторного открытия того же каталога).
fn video_after_restart(dir: &Path) -> VideoSettings {
    open(dir).store.snapshot().settings.video.clone()
}

/// Умолчания `Settings → Video`, отличные от заводских, и живой быстрый выбор, отличный от умолчаний.
fn choose_defaults_and_different_live_values(dir: &Path) {
    let opened = open(dir);
    let store = &opened.store;
    applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
        VideoResolution::P1080,
    ))));
    applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::Fps(VideoFps::Fps30))));
    applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::ColorMode(
        VideoColorMode::Hdr,
    ))));
    applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::Stabilization(
        StabilizationMode::Action,
    ))));

    applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::Resolution(
        VideoResolution::Uhd4K,
    ))));
    // 24 к/с, а не 60: `Horizon` в 4K доступен только до 30 к/с (решение 10.12.2026), а ниже живым выбирается Horizon.
    applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps24))));
    applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::ColorMode(
        VideoColorMode::Log,
    ))));
    applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::ViewAssist(
        ViewAssistMode::Rec709Preview,
    ))));
    applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::Stabilization(
        StabilizationMode::Horizon,
    ))));

    // Быстрый выбор меняет действующее значение, но не умолчание.
    let settings = &store.snapshot().settings;
    assert_eq!(settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(settings.video.color, VideoColorProfile::LogAcescct);
    assert_eq!(settings.video_defaults.color, VideoColorProfile::Hdr10Hlg);
}

#[test]
fn reset_groups_start_from_defaults_after_restart() {
    let dir = TempDir::new("video-quick-reset");
    {
        let opened = open(dir.path());
        // Формат по умолчанию `Keep` (решение A2): выключаем — сценарий дефекта «Preserve off + 4K → снова 4K».
        applied(opened.store.apply(SettingChange::PreserveVideoFormat(Preserve::Reset)));
    }
    choose_defaults_and_different_live_values(dir.path());

    let video = video_after_restart(dir.path());
    assert_eq!(
        video.resolution,
        VideoResolution::P1080,
        "Reset: разрешение из умолчания"
    );
    assert_eq!(video.fps, VideoFps::Fps30, "Reset: FPS из умолчания");
    assert_eq!(video.color, VideoColorProfile::Hdr10Hlg, "Reset: цвет из умолчания");
    assert_eq!(
        video.view_assist,
        ViewAssistMode::FlatLog,
        "Reset: View Assist из умолчания"
    );
    assert_eq!(
        video.stabilization.mode,
        StabilizationMode::Action,
        "Reset: стабилизация из умолчания"
    );
}

#[test]
fn keep_groups_survive_restart_with_live_values() {
    let dir = TempDir::new("video-quick-keep");
    {
        let opened = open(dir.path());
        applied(opened.store.apply(SettingChange::PreserveVideoColor(Preserve::Keep)));
        applied(
            opened
                .store
                .apply(SettingChange::PreserveVideoStabilization(Preserve::Keep)),
        );
    }
    choose_defaults_and_different_live_values(dir.path());

    let reopened = open(dir.path());
    let settings = &reopened.store.snapshot().settings;
    assert_eq!(
        settings.video.resolution,
        VideoResolution::Uhd4K,
        "Keep: живое разрешение"
    );
    assert_eq!(settings.video.fps, VideoFps::Fps24, "Keep: живой FPS");
    assert_eq!(settings.video.color, VideoColorProfile::LogAcescct, "Keep: живой цвет");
    assert_eq!(
        settings.video.view_assist,
        ViewAssistMode::Rec709Preview,
        "Keep: живой View Assist"
    );
    assert_eq!(
        settings.video.stabilization.mode,
        StabilizationMode::Horizon,
        "Keep: живая стабилизация"
    );
    // Умолчания при этом не потеряны: экран настроек показывает их.
    assert_eq!(settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Action);
}

#[test]
fn mixed_groups_follow_their_own_toggle_and_file_keeps_only_kept_live_values() {
    let dir = TempDir::new("video-quick-mixed");
    {
        let opened = open(dir.path());
        // Формат: Keep (умолчание), цвет: Reset (умолчание), стабилизация: Keep.
        applied(
            opened
                .store
                .apply(SettingChange::PreserveVideoStabilization(Preserve::Keep)),
        );
    }
    choose_defaults_and_different_live_values(dir.path());

    // В файле живые значения — только у групп с `Keep`; у цвета уже лежит умолчание.
    let saved = read_json(dir.path());
    assert_eq!(saved["settings"]["video"]["resolution"], json!("uhd4_k"));
    assert_eq!(saved["settings"]["video"]["color"], json!("hdr10_hlg"));
    assert_eq!(saved["settings"]["video"]["stabilization"]["mode"], json!("horizon"));

    let video = video_after_restart(dir.path());
    assert_eq!(video.resolution, VideoResolution::Uhd4K);
    assert_eq!(video.color, VideoColorProfile::Hdr10Hlg);
    assert_eq!(video.stabilization.mode, StabilizationMode::Horizon);
}

#[test]
fn changing_a_default_also_sets_the_live_value() {
    let dir = TempDir::new("video-quick-default-wins");
    let opened = open(dir.path());
    applied(
        opened
            .store
            .apply(SettingChange::VideoQuick(VideoQuickChoice::Resolution(
                VideoResolution::P720,
            ))),
    );
    let snapshot = applied(
        opened
            .store
            .apply(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
                VideoResolution::P1080,
            ))),
    );
    assert_eq!(snapshot.settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(
        snapshot.settings.video.resolution,
        VideoResolution::P1080,
        "экран сразу видит новое умолчание"
    );

    // Повтор того же умолчания при том же живом значении — ничего не меняется.
    assert!(matches!(
        opened
            .store
            .apply(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
                VideoResolution::P1080
            ))),
        ChangeOutcome::AlreadyInState
    ));
}

#[test]
fn hdr_standard_survives_sdr_and_log_round_trips_and_restart() {
    let dir = TempDir::new("video-quick-hdr");
    {
        let opened = open(dir.path());
        let store = &opened.store;
        applied(store.apply(SettingChange::PreserveVideoColor(Preserve::Keep)));
        applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::ColorMode(
            VideoColorMode::Hdr,
        ))));
        let snapshot = applied(store.apply(SettingChange::VideoHdrStandard(HdrStandard::Pq)));
        assert_eq!(
            snapshot.settings.video.color,
            VideoColorProfile::Hdr10Pq,
            "живой HDR перешёл на PQ"
        );
        assert_eq!(
            snapshot.settings.video_defaults.color,
            VideoColorProfile::Hdr10Pq,
            "умолчание тоже"
        );

        applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::ColorMode(
            VideoColorMode::Sdr,
        ))));
        let back = applied(store.apply(SettingChange::VideoDefault(VideoQuickChoice::ColorMode(
            VideoColorMode::Hdr,
        ))));
        assert_eq!(
            back.settings.video_defaults.color,
            VideoColorProfile::Hdr10Pq,
            "PQ → SDR → HDR = PQ"
        );

        applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::ColorMode(
            VideoColorMode::Log,
        ))));
        let quick = applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::ColorMode(
            VideoColorMode::Hdr,
        ))));
        assert_eq!(
            quick.settings.video.color,
            VideoColorProfile::Hdr10Pq,
            "PQ → LOG → HDR = PQ"
        );
        applied(store.apply(SettingChange::VideoQuick(VideoQuickChoice::ColorMode(
            VideoColorMode::Sdr,
        ))));
    }

    let reopened = open(dir.path());
    let settings = &reopened.store.snapshot().settings;
    assert_eq!(settings.video.color, VideoColorProfile::Sdr8Rec709);
    assert_eq!(
        settings.video.hdr_standard,
        HdrStandard::Pq,
        "предпочтение пережило перезапуск в режиме SDR"
    );
    let back = applied(
        reopened
            .store
            .apply(SettingChange::VideoQuick(VideoQuickChoice::ColorMode(
                VideoColorMode::Hdr,
            ))),
    );
    assert_eq!(back.settings.video.color, VideoColorProfile::Hdr10Pq);
}

#[test]
fn each_audio_format_keeps_its_own_quality_across_format_switches_and_restart() {
    let dir = TempDir::new("video-quick-audio");
    {
        let opened = open(dir.path());
        let store = &opened.store;
        applied(store.apply(SettingChange::VideoAacBitrate(AacBitrateKbps::Kbps320)));
        applied(store.apply(SettingChange::VideoAudioFormatKind(AudioFormatKind::WavLpcm)));
        let wav = applied(store.apply(SettingChange::VideoWavBitDepth(PcmBitDepth::Bits16)));
        assert_eq!(
            wav.settings.video.audio.format,
            AudioFormat::WavLpcm {
                bits: PcmBitDepth::Bits16
            }
        );

        let aac = applied(store.apply(SettingChange::VideoAudioFormatKind(AudioFormatKind::Aac)));
        assert_eq!(
            aac.settings.video.audio.format,
            AudioFormat::Aac {
                bitrate_kbps: AacBitrateKbps::Kbps320
            },
            "WAV → AAC вернул выбранные 320 кбит/с, а не умолчание"
        );
    }

    let reopened = open(dir.path());
    let wav_again = applied(
        reopened
            .store
            .apply(SettingChange::VideoAudioFormatKind(AudioFormatKind::WavLpcm)),
    );
    assert_eq!(
        wav_again.settings.video.audio.format,
        AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits16
        },
        "AAC → WAV после перезапуска вернул 16 бит, а не умолчание"
    );
}

#[test]
fn video_torch_is_off_after_restart() {
    let dir = TempDir::new("video-quick-torch");
    {
        let opened = open(dir.path());
        let snapshot = applied(opened.store.apply(SettingChange::VideoTorch(TorchVideoMode::On)));
        assert_eq!(
            snapshot.settings.video.torch,
            TorchVideoMode::On,
            "в сессии фонарик горит"
        );
    }
    assert_eq!(
        read_json(dir.path())["settings"]["video"]["torch"],
        json!("off"),
        "в файл не попал"
    );
    assert_eq!(video_after_restart(dir.path()).torch, TorchVideoMode::Off);
}

#[test]
fn v2_file_with_audio_preserve_toggle_and_video_memory_migrates_to_defaults_plus_live() {
    let dir = TempDir::new("video-quick-migrate-v2");
    let v2_bytes = br#"{
        "schema_version": 2,
        "settings": {
            "preserve": { "video_format": "reset", "video_color": "keep", "video_audio": "keep" },
            "video": {
                "resolution": "p1080",
                "fps": "fps24",
                "color": "hdr10_pq",
                "stabilization": { "mode": "action" },
                "audio": { "format": { "wav_lpcm": { "bits": "bits16" } } }
            }
        },
        "video_shooting": {
            "format": { "resolution": "p1080", "fps": "fps24" },
            "audio_pipeline": "vendor"
        },
        "imported": { "legacy_white": true }
    }"#;
    fs::write(dir.path().join(FILE_NAME), v2_bytes).expect("запись v2");

    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(2) });
    let settings = &opened.store.snapshot().settings;
    // Выбор пользователя из v2 стал умолчаниями `Settings`.
    assert_eq!(settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(settings.video_defaults.fps, VideoFps::Fps24);
    assert_eq!(settings.video_defaults.color, VideoColorProfile::Hdr10Pq);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Action);
    // Действующие значения совпадают с ними, PQ стал предпочтением HDR, WAV 16 — запомненным качеством WAV.
    assert_eq!(settings.video.resolution, VideoResolution::P1080);
    assert_eq!(settings.video.color, VideoColorProfile::Hdr10Pq);
    assert_eq!(settings.video.hdr_standard, HdrStandard::Pq);
    assert_eq!(settings.video.audio_quality.wav_depth, PcmBitDepth::Bits16);
    assert_eq!(settings.preserve.video_color, Preserve::Keep);

    applied(
        opened
            .store
            .apply(SettingChange::VideoQuick(VideoQuickChoice::Fps(VideoFps::Fps60))),
    );
    drop(opened);
    let saved = read_json(dir.path());
    assert_eq!(saved["schema_version"], json!(crate::CURRENT_SCHEMA_VERSION));
    assert!(saved.get("video_shooting").is_none());
    assert!(saved["settings"]["preserve"].get("video_audio").is_none());
    assert_eq!(saved["settings"]["video_defaults"]["fps"], json!("fps24"));
}

/// v2-файл с РАЗНЫМИ умолчаниями (`settings.video`) и запомненными живыми значениями (`video_shooting`):
/// формат — `keep` (заводской тумблер v2, ключ опущен), цвет — явный `reset`, стабилизация — `keep`.
const V2_DIVERGING_FILE: &str = r#"{
    "schema_version": 2,
    "settings": {
        "preserve": { "video_color": "reset", "video_stabilization": "keep", "video_audio": "keep" },
        "video": {
            "resolution": "p1080",
            "fps": "fps30",
            "color": "sdr8_rec709",
            "view_assist": "flat_log",
            "stabilization": { "mode": "standard" }
        }
    },
    "video_shooting": {
        "format": { "resolution": "uhd4_k", "fps": "fps60" },
        "color": { "color": "log_acescct", "view_assist": "rec709_preview" },
        "stabilization": "horizon",
        "audio_pipeline": "vendor"
    }
}"#;

#[test]
fn v2_migration_keeps_defaults_and_remembered_live_values_apart_for_kept_groups() {
    let dir = TempDir::new("video-quick-migrate-v2-diverging");
    fs::write(dir.path().join(FILE_NAME), V2_DIVERGING_FILE).expect("запись v2");

    let opened = open(dir.path());
    assert_eq!(opened.outcome, LoadOutcome::Loaded { migrated_from: Some(2) });
    let settings = &opened.store.snapshot().settings;
    // Умолчания = то, что стояло в `Settings → Video` v2.
    assert_eq!(settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(settings.video_defaults.fps, VideoFps::Fps30);
    assert_eq!(settings.video_defaults.color, VideoColorProfile::Sdr8Rec709);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Standard);
    // Группы с `keep` (формат, стабилизация) вернули запомненное живое значение, а не умолчание.
    assert_eq!(
        settings.video.resolution,
        VideoResolution::Uhd4K,
        "формат keep: живое 4K"
    );
    assert_eq!(settings.video.fps, VideoFps::Fps60, "формат keep: живое 60");
    // В файле v2 лежит `4K60 + Horizon`: недопустимое сочетание при чтении приводится правилом владельца
    // (решение 10.12.2026), миграция файла не нужна. Формат (keep) остаётся как был, меняется только режим.
    assert_eq!(
        settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "стабилизация keep: Horizon в 4K на 60 к/с при загрузке стал Standard"
    );
    // Группа `reset` (цвет): запомненный LOG не воскресает, живое = умолчание.
    assert_eq!(settings.video.color, VideoColorProfile::Sdr8Rec709);
    assert_eq!(settings.video.view_assist, ViewAssistMode::FlatLog);

    // Первая запись после миграции и «перезапуск» сохраняют ту же картину.
    applied(
        opened
            .store
            .apply(SettingChange::VideoQuick(VideoQuickChoice::ViewAssist(
                ViewAssistMode::Rec709Preview,
            ))),
    );
    drop(opened);
    let reopened = open(dir.path());
    let settings = &reopened.store.snapshot().settings;
    assert_eq!(settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(settings.video.fps, VideoFps::Fps60);
    assert_eq!(
        settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "нормализованное значение записалось и пережило перезапуск"
    );
    assert_eq!(settings.video_defaults.resolution, VideoResolution::P1080);
    assert_eq!(settings.video_defaults.stabilization, StabilizationMode::Standard);
}

/// Прогоняет шаг v2 → v3 на JSON без загрузки: видно, что именно переносится в `settings.video` (после
/// загрузки группы `reset` всё равно заменяются умолчанием и ошибка переноса осталась бы незаметной).
fn migrate_v2_json(source: &str) -> serde_json::Value {
    let step = crate::PRODUCT_MIGRATIONS
        .iter()
        .find(|migration| migration.from_version == 2)
        .expect("шаг v2 → v3 есть в таблице")
        .step;
    step(serde_json::from_str(source).expect("JSON v2")).expect("миграция v2 → v3")
}

#[test]
fn v2_migration_does_not_apply_reset_groups_and_drops_audio_pipeline_memory() {
    let migrated = migrate_v2_json(V2_DIVERGING_FILE);
    let video = &migrated["settings"]["video"];
    assert_eq!(video["resolution"], json!("uhd4_k"), "keep: живое");
    assert_eq!(video["stabilization"]["mode"], json!("horizon"), "keep: живое");
    assert_eq!(video["color"], json!("sdr8_rec709"), "reset: запомненное не применено");
    assert_eq!(
        video["view_assist"],
        json!("flat_log"),
        "reset: запомненное не применено"
    );
    // Умолчания взяты из `settings.video` v2 ДО наложения живых значений.
    let defaults = &migrated["settings"]["video_defaults"];
    assert_eq!(defaults["resolution"], json!("p1080"));
    assert_eq!(defaults["stabilization"], json!("standard"));
    // Память аудио-профиля не переносится: профиль живёт в `settings.video.audio.pipeline`.
    assert!(migrated.get("video_shooting").is_none());
    assert!(
        video["audio"].is_null(),
        "audio_pipeline из памяти не создаёт настройку звука"
    );
}

#[test]
fn v2_migration_without_preserve_keys_uses_v2_factory_toggles() {
    // Тумблеров нет: формат — `keep` (заводской v2), цвет и стабилизация — `reset`.
    let migrated = migrate_v2_json(
        r#"{
            "schema_version": 2,
            "settings": { "video": { "resolution": "p720", "color": "sdr8_rec709" } },
            "video_shooting": {
                "format": { "resolution": "uhd4_k", "fps": "fps60" },
                "color": { "color": "log_acescct", "view_assist": "rec709_preview" },
                "stabilization": "action"
            }
        }"#,
    );
    let video = &migrated["settings"]["video"];
    assert_eq!(video["resolution"], json!("uhd4_k"));
    assert_eq!(video["fps"], json!("fps60"));
    assert_eq!(video["color"], json!("sdr8_rec709"));
    assert!(video.get("stabilization").is_none(), "reset: стабилизацию не трогаем");
    assert_eq!(migrated["settings"]["video_defaults"]["resolution"], json!("p720"));
}

#[test]
fn v2_migration_applies_remembered_live_values_even_when_video_defaults_already_exist() {
    // `video_defaults` уже есть (файл частично в новой форме): умолчания не пересобираем, а память `keep` — переносим.
    let migrated = migrate_v2_json(
        r#"{
            "schema_version": 2,
            "settings": {
                "video": { "resolution": "p720" },
                "video_defaults": { "resolution": "p1080" }
            },
            "video_shooting": { "format": { "resolution": "uhd4_k", "fps": "fps60" } }
        }"#,
    );
    assert_eq!(migrated["settings"]["video_defaults"]["resolution"], json!("p1080"));
    assert_eq!(migrated["settings"]["video"]["resolution"], json!("uhd4_k"));
}

#[test]
fn repeating_the_current_default_keeps_the_live_value_and_reports_no_change() {
    let dir = TempDir::new("video-quick-default-repeat");
    let opened = open(dir.path());
    applied(
        opened
            .store
            .apply(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
                VideoResolution::P1080,
            ))),
    );
    applied(
        opened
            .store
            .apply(SettingChange::VideoQuick(VideoQuickChoice::Resolution(
                VideoResolution::Uhd4K,
            ))),
    );
    let generation = opened.store.snapshot().generation;

    let outcome = opened
        .store
        .apply(SettingChange::VideoDefault(VideoQuickChoice::Resolution(
            VideoResolution::P1080,
        )));

    assert!(matches!(outcome, ChangeOutcome::AlreadyInState), "{outcome:?}");
    let snapshot = opened.store.snapshot();
    assert_eq!(snapshot.generation, generation, "новое поколение снимка не выпущено");
    assert_eq!(
        snapshot.settings.video.resolution,
        VideoResolution::Uhd4K,
        "живое 4K цело"
    );
}
