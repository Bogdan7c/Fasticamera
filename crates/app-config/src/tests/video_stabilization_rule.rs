//! Правило «`Horizon` в `4K` — только до `30 к/с`» (решение владельца 10.12.2026) через настоящее хранилище:
//! отказ прямого выбора, перевод при смене формата, нормализация старого файла при чтении.

use std::fs;

use serde_json::json;
use settings_contract::{
    Preserve, RejectionReason, SettingChange, SettingItem, StabilizationMode, StabilizationUnavailable, VideoFps,
    VideoQuickChoice, VideoResolution,
};

use super::{FILE_NAME, applied, open, read_json};
use crate::test_support::TempDir;
use crate::{ChangeOutcome, FlushOutcome};

/// Отказ владельца с причиной-типом (значение не менялось — это проверяет сам тест по снимку).
fn assert_rejected_as_unavailable(outcome: ChangeOutcome, item: SettingItem) {
    match outcome {
        ChangeOutcome::Rejected(rejected) => {
            assert_eq!(rejected.item, item);
            assert_eq!(
                rejected.reason,
                RejectionReason::StabilizationUnavailable(StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K)
            );
        }
        other => panic!("ожидали отказ, получили {other:?}"),
    }
}

fn live(choice: VideoQuickChoice) -> SettingChange {
    SettingChange::VideoQuick(choice)
}

fn default_of(choice: VideoQuickChoice) -> SettingChange {
    SettingChange::VideoDefault(choice)
}

#[test]
fn live_horizon_is_rejected_at_4k60_and_the_state_is_untouched() {
    let dir = TempDir::new("stab-rule-live-reject");
    let opened = open(dir.path());
    let before = opened.store.snapshot();
    // Заводской формат — 4K60.
    assert_eq!(before.settings.video.resolution, VideoResolution::Uhd4K);
    assert_eq!(before.settings.video.fps, VideoFps::Fps60);

    assert_rejected_as_unavailable(
        opened
            .store
            .apply(live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
        SettingItem::VideoStabilizationMode,
    );
    assert_rejected_as_unavailable(
        opened
            .store
            .apply(SettingChange::VideoStabilizationMode(StabilizationMode::Horizon)),
        SettingItem::VideoStabilizationMode,
    );
    let after = opened.store.snapshot();
    assert_eq!(after.generation, before.generation, "отказ не растит поколение");
    assert_eq!(after.settings, before.settings, "отказ не трогает настройки");
}

#[test]
fn live_horizon_is_accepted_at_4k30_and_at_1080p60() {
    let dir = TempDir::new("stab-rule-live-accept");
    let opened = open(dir.path());
    applied(opened.store.apply(live(VideoQuickChoice::Fps(VideoFps::Fps30))));
    let at_4k30 = applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
    );
    assert_eq!(at_4k30.settings.video.stabilization.mode, StabilizationMode::Horizon);

    applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Stabilization(StabilizationMode::Standard))),
    );
    applied(opened.store.apply(live(VideoQuickChoice::Fps(VideoFps::Fps60))));
    applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Resolution(VideoResolution::P1080))),
    );
    let at_1080p60 = applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
    );
    assert_eq!(at_1080p60.settings.video.stabilization.mode, StabilizationMode::Horizon);
}

#[test]
fn switching_a_horizon_recording_to_4k60_falls_back_to_standard_and_does_not_come_back() {
    let dir = TempDir::new("stab-rule-fallback");
    let opened = open(dir.path());
    applied(opened.store.apply(live(VideoQuickChoice::Fps(VideoFps::Fps30))));
    let at_30 = applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
    );

    let at_60 = applied(opened.store.apply(live(VideoQuickChoice::Fps(VideoFps::Fps60))));
    assert_eq!(at_60.settings.video.fps, VideoFps::Fps60);
    assert_eq!(
        at_60.settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "выбор 4K60 перевёл Horizon на ближайший доступный режим"
    );
    // Экран узнаёт о переводе сравнением соседних снимков: перевод назван, причина — тип.
    let fallback = at_60
        .settings
        .video
        .stabilization_fallback_since(&at_30.settings.video)
        .expect("перевод Horizon → Standard замечен");
    assert_eq!(fallback.from, StabilizationMode::Horizon);
    assert_eq!(fallback.to, StabilizationMode::Standard);
    assert_eq!(fallback.reason, StabilizationUnavailable::HorizonNeeds30FpsOrLessIn4K);

    let back_at_30 = applied(opened.store.apply(live(VideoQuickChoice::Fps(VideoFps::Fps30))));
    assert_eq!(
        back_at_30.settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "возврат на допустимый формат Horizon не возвращает (без скрытой памяти)"
    );
}

#[test]
fn default_horizon_is_judged_by_the_default_format_not_the_live_one() {
    let dir = TempDir::new("stab-rule-default-format");
    let opened = open(dir.path());
    // Живой формат подходит (1080p), но формат умолчаний заводской (4K60): Horizon в умолчаниях недоступен.
    applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Resolution(VideoResolution::P1080))),
    );
    assert_rejected_as_unavailable(
        opened
            .store
            .apply(default_of(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
        SettingItem::VideoStabilizationMode,
    );

    // Умолчание 1080p: Horizon в умолчаниях доступен; живой формат — снова 4K60, живой Horizon не получает.
    applied(
        opened
            .store
            .apply(default_of(VideoQuickChoice::Resolution(VideoResolution::P1080))),
    );
    applied(
        opened
            .store
            .apply(live(VideoQuickChoice::Resolution(VideoResolution::Uhd4K))),
    );
    let chosen = applied(
        opened
            .store
            .apply(default_of(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
    );
    assert_eq!(chosen.settings.video_defaults.stabilization, StabilizationMode::Horizon);
    assert_eq!(
        chosen.settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "живой формат 4K60 не пускает Horizon, хотя умолчание его получило"
    );
}

#[test]
fn choosing_a_4k60_default_format_moves_the_default_horizon_to_standard() {
    let dir = TempDir::new("stab-rule-default-fallback");
    let opened = open(dir.path());
    applied(
        opened
            .store
            .apply(default_of(VideoQuickChoice::Resolution(VideoResolution::P1080))),
    );
    applied(
        opened
            .store
            .apply(default_of(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
    );
    let at_4k = applied(
        opened
            .store
            .apply(default_of(VideoQuickChoice::Resolution(VideoResolution::Uhd4K))),
    );
    assert_eq!(at_4k.settings.video_defaults.stabilization, StabilizationMode::Standard);
    assert_eq!(at_4k.settings.video.stabilization.mode, StabilizationMode::Standard);
}

#[test]
fn a_saved_4k60_horizon_file_is_normalised_on_load_for_live_and_default_values() {
    let dir = TempDir::new("stab-rule-load");
    {
        let opened = open(dir.path());
        // Допустимое сегодня сочетание: 1080p60 + Horizon; формат помнится по умолчанию (`Keep`), стабилизацию
        // включаем помнить явно.
        applied(
            opened
                .store
                .apply(SettingChange::PreserveVideoStabilization(Preserve::Keep)),
        );
        applied(
            opened
                .store
                .apply(default_of(VideoQuickChoice::Resolution(VideoResolution::P1080))),
        );
        applied(
            opened
                .store
                .apply(default_of(VideoQuickChoice::Stabilization(StabilizationMode::Horizon))),
        );
        assert_eq!(opened.store.flush(), FlushOutcome::Completed);
    }
    // Файл, записанный сборкой до правила: тот же Horizon, но формат 4K60 (живой и умолчаний).
    let mut saved = read_json(dir.path());
    saved["settings"]["video"]["resolution"] = json!("uhd4_k");
    saved["settings"]["video"]["fps"] = json!("fps60");
    saved["settings"]["video"]["stabilization"]["mode"] = json!("horizon");
    saved["settings"]["video_defaults"]["resolution"] = json!("uhd4_k");
    saved["settings"]["video_defaults"]["fps"] = json!("fps60");
    saved["settings"]["video_defaults"]["stabilization"] = json!("horizon");
    fs::write(dir.path().join(FILE_NAME), serde_json::to_vec(&saved).expect("JSON")).expect("запись файла");

    let reopened = open(dir.path());
    let settings = &reopened.store.snapshot().settings;
    assert_eq!(settings.video.resolution, VideoResolution::Uhd4K, "формат как в файле");
    assert_eq!(settings.video.fps, VideoFps::Fps60, "формат как в файле");
    assert_eq!(
        settings.video.stabilization.mode,
        StabilizationMode::Standard,
        "живое Horizon при чтении приведено правилом"
    );
    assert_eq!(
        settings.video_defaults.stabilization,
        StabilizationMode::Standard,
        "умолчание Horizon при чтении приведено правилом"
    );
}
