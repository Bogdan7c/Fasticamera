//! Тесты секции `still`: умолчания проходят проверку, JSON без ключей не ломается, лишние ключи отвергаются,
//! каждая граница диапазона ловится именно своим полем.

use super::*;

#[test]
fn defaults_are_valid_and_carry_the_owner_decisions() {
    let config = StillDevelopConfig::default();
    assert_eq!(config.validate(), Ok(()));
    // Решение 140: очередь ждущих снимков — 10; решение 137: одна полоса на кадр видоискателя.
    assert_eq!(config.queue_capacity, 10);
    assert_eq!(config.slices_per_frame, 1);
    assert_eq!(config.denoise.runup_frames, 4);
    assert_eq!(config.denoise.denoise_step_timeout_ms, 5_000);
    // Решение 150: без экрана снимки шагают с периодом кадра 60 Гц (решение 36) — темп тот же, что с экраном.
    assert_eq!(
        config.step_interval_without_display(),
        std::time::Duration::from_millis(16)
    );
}

#[test]
fn json_without_keys_is_the_default_and_partial_json_keeps_the_rest() {
    let empty: StillDevelopConfig = serde_json::from_str("{}").expect("пустая секция");
    assert_eq!(empty, StillDevelopConfig::default());
    let partial: StillDevelopConfig = serde_json::from_str(r#"{"queue_capacity": 4}"#).expect("частичная секция");
    assert_eq!(partial.queue_capacity, 4);
    assert_eq!(
        partial.target_timeout_ms,
        StillDevelopConfig::default().target_timeout_ms
    );
}

#[test]
fn unknown_keys_are_rejected() {
    assert!(serde_json::from_str::<StillDevelopConfig>(r#"{"queue_capasity": 4}"#).is_err());
}

#[test]
fn every_field_is_checked_with_its_own_name() {
    type Break = fn(&mut StillDevelopConfig);
    let cases: [(&str, Break); 13] = [
        ("queue_capacity", |c| c.queue_capacity = 0),
        ("presentation_wait_ms", |c| {
            c.presentation_wait_ms = MAX_STILL_WAIT_MS + 1
        }),
        ("target_timeout_ms", |c| c.target_timeout_ms = 0),
        ("encoder_present_timeout_ms", |c| c.encoder_present_timeout_ms = 0),
        ("capture_timeout_ms", |c| c.capture_timeout_ms = 0),
        ("develop_timeout_ms", |c| c.develop_timeout_ms = MAX_STILL_WAIT_MS + 1),
        ("max_slices_in_flight", |c| c.max_slices_in_flight = 0),
        ("retired_present_capacity", |c| c.retired_present_capacity = 0),
        ("slices_per_frame", |c| c.slices_per_frame = 0),
        ("step_interval_without_display_ms", |c| {
            c.step_interval_without_display_ms = 0
        }),
        ("step_interval_without_display_ms", |c| {
            c.step_interval_without_display_ms = MAX_STEP_INTERVAL_WITHOUT_DISPLAY_MS + 1
        }),
        ("frame_params_capacity", |c| c.frame_params_capacity = 0),
        ("present_log_capacity", |c| {
            c.present_log_capacity = MAX_STILL_LOG_CAPACITY + 1
        }),
    ];
    for (field, break_it) in cases {
        let mut config = StillDevelopConfig::default();
        break_it(&mut config);
        match config.validate() {
            Err(StillConfigError::OutOfRange { field: reported, .. }) => assert_eq!(reported, field),
            other => panic!("{field}: ожидали отказ по полю, получили {other:?}"),
        }
    }
}

#[test]
fn broken_photo_settings_are_reported_as_photo() {
    let mut config = StillDevelopConfig::default();
    config.photo.slice_rows = 3;
    assert!(matches!(config.validate(), Err(StillConfigError::Photo(_))));
}

/// Верхняя оценка «снимок впереди держит кодер», мс (та же оценка в `fasticamera-app::photo_config`).
const ESTIMATED_MS_PER_QUEUED_STILL: u32 = 2_000;

#[test]
fn default_target_timeout_covers_the_wait_of_the_last_queued_still() {
    let config = StillDevelopConfig::default();
    // Цель кодера выдаётся по мере освобождения мест: последний снимок очереди ждёт всех впереди.
    let worst_wait_ms = (config.queue_capacity - 1) * ESTIMATED_MS_PER_QUEUED_STILL;
    assert!(
        config.target_timeout_ms >= worst_wait_ms,
        "срок цели {} мс короче худшего ожидания очереди {worst_wait_ms} мс",
        config.target_timeout_ms
    );
}

#[test]
fn flash_settings_have_validated_ranges_and_the_wait_covers_the_camera_worst_case() {
    let defaults = StillDevelopConfig::default();
    // Худший срок движка камеры от нажатия до кадра со вспышкой (док поля): рендер ждёт дольше.
    assert!(defaults.flash_frame_wait_ms > 1_000);
    let mut zero_wait = defaults;
    zero_wait.flash_frame_wait_ms = 0;
    assert!(matches!(
        zero_wait.validate(),
        Err(StillConfigError::OutOfRange {
            field: "flash_frame_wait_ms",
            ..
        })
    ));
    let mut zero_stride = defaults;
    zero_stride.flash_lit_sample_stride_cells = 0;
    assert!(matches!(
        zero_stride.validate(),
        Err(StillConfigError::OutOfRange {
            field: "flash_lit_sample_stride_cells",
            ..
        })
    ));
    for broken in [0.0, 1.5, f32::NAN, -0.1] {
        let mut config = defaults;
        config.flash_lit_min_fraction_of_predicted = broken;
        assert!(
            matches!(config.validate(), Err(StillConfigError::FractionOutOfRange { field, .. }) if field == "flash_lit_min_fraction_of_predicted"),
            "{broken}"
        );
        let mut config = defaults;
        config.flash_lit_check_min_predicted_share = broken;
        assert!(
            matches!(config.validate(), Err(StillConfigError::FractionOutOfRange { field, .. }) if field == "flash_lit_check_min_predicted_share"),
            "{broken}"
        );
    }
}

#[test]
fn denoise_config_validates_runup_and_timeout_bounds() {
    let mut config = StillDevelopConfig::default();
    config.denoise.runup_frames = 0;
    assert_eq!(config.validate(), Ok(()));
    config.denoise.runup_frames = MAX_STILL_DENOISE_RUNUP_FRAMES + 1;
    assert!(matches!(
        config.validate(),
        Err(StillConfigError::OutOfRange {
            field: "denoise.runup_frames",
            ..
        })
    ));
    config.denoise.runup_frames = 4;
    config.denoise.denoise_step_timeout_ms = 0;
    assert!(matches!(
        config.validate(),
        Err(StillConfigError::OutOfRange {
            field: "denoise.denoise_step_timeout_ms",
            ..
        })
    ));
}
