//! Тесты адаптивной политики шумодава: гистерезис, тени, VRAM, `StillSingle`/`StillBurst`, видео-контексты.

use super::*;
use crate::FusedSpatialMode;

const MS: u64 = 1_000_000;

fn facts(iso: Option<u32>, shadow_fraction: Option<f32>, time_ms: u64) -> PolicyFrameFacts {
    PolicyFrameFacts {
        iso,
        shadows: match shadow_fraction {
            Some(deep_shadow_fraction) => ShadowObservation::Available(ShadowHistogramSummary {
                deep_shadow_fraction,
                usable_tiles: 768,
            }),
            None => ShadowObservation::Unavailable,
        },
        timestamp_ns: time_ms * MS,
    }
}

#[test]
fn balanced_daylight_bypass_respects_hysteresis_dwell_and_vram_retention() {
    let mut tracker = ViewfinderPolicyTracker::new(DenoisePolicyConfig::default()).expect("валидный конфиг");
    let mode = DenoisePolicyMode::Auto(AutoPolicyPreset::Balanced);
    let spatial = FusedSpatialMode::ChromaOnlyHalfRes3x3;

    // 1. Яркий свет (ISO 100, тени 5 %), но удержание ещё не набрало 1500 мс.
    let d0 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.05), 0));
    assert_eq!(d0.state, ViewfinderPolicyState::Active);
    assert!(d0.layers.is_any_active());
    assert_eq!(d0.vram, VramRetention::KeepAllocated);

    let d1 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(125), Some(0.10), 1_400));
    assert_eq!(d1.state, ViewfinderPolicyState::Active);
    assert!(d1.layers.is_any_active());

    // 2. Через 1500 мс уходит в DaylightBypass, но VRAM остаётся тёплой (`KeepAllocated`).
    let d2 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(160), Some(0.25), 1_500));
    assert_eq!(d2.state, ViewfinderPolicyState::DaylightBypass);
    assert_eq!(d2.layers, ActiveDenoiseLayers::ALL_OFF);
    assert_eq!(d2.vram, VramRetention::KeepAllocated);

    // 3. Зона гистерезиса ISO 200 (между 160 и 250) не мигает обратно.
    let d3 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(200), Some(0.30), 3_000));
    assert_eq!(d3.state, ViewfinderPolicyState::DaylightBypass);
    assert_eq!(d3.vram, VramRetention::KeepAllocated);

    // 4. Выход при ISO 250 требует удержания 300 мс, затем возвращается в Active с чистым сбросом.
    let d4 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(250), Some(0.10), 4_000));
    assert_eq!(d4.state, ViewfinderPolicyState::DaylightBypass);
    let d5 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(250), Some(0.10), 4_300));
    assert_eq!(d5.state, ViewfinderPolicyState::Active);
    assert!(d5.layers.is_any_active());
    assert!(d5.reset_on_resume);
    assert_eq!(d5.vram, VramRetention::KeepAllocated);
}

#[test]
fn backlit_deep_shadows_prevent_daylight_bypass_and_trigger_fast_exit() {
    let mut tracker = ViewfinderPolicyTracker::new(DenoisePolicyConfig::default()).expect("валидный конфиг");
    let mode = DenoisePolicyMode::Auto(AutoPolicyPreset::Balanced);
    let spatial = FusedSpatialMode::ChromaOnlyHalfRes3x3;

    // Контровый свет: ISO 100, но 40 % глубоких теней -> не уходим в bypass даже за 5 с.
    for t in [0, 1_500, 3_000, 5_000] {
        let d = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.40), t));
        assert_eq!(d.state, ViewfinderPolicyState::Active);
        assert!(d.layers.is_any_active());
    }

    // Без теней входим в bypass через 1.5 с, затем при провале в тени (0.35) выходим за 300 мс.
    tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.10), 6_000));
    let entered = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.10), 7_500));
    assert_eq!(entered.state, ViewfinderPolicyState::DaylightBypass);

    let still_wait = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.35), 8_000));
    assert_eq!(still_wait.state, ViewfinderPolicyState::DaylightBypass);
    let exited = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.35), 8_300));
    assert_eq!(exited.state, ViewfinderPolicyState::Active);
    assert!(exited.reset_on_resume);
}

#[test]
fn missing_iso_or_shadows_never_enter_bypass() {
    let mut tracker = ViewfinderPolicyTracker::new(DenoisePolicyConfig::default()).expect("валидный конфиг");
    let mode = DenoisePolicyMode::Auto(AutoPolicyPreset::Eco);
    let spatial = FusedSpatialMode::ChromaOnlyHalfRes3x3;

    let d1 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(None, Some(0.0), 0));
    let d2 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(None, Some(0.0), 5_000));
    let d3 = tracker.evaluate(mode, spatial, LayerState::Enabled, facts(Some(100), None, 10_000));
    assert_eq!(d1.state, ViewfinderPolicyState::Active);
    assert_eq!(d2.state, ViewfinderPolicyState::Active);
    assert_eq!(d3.state, ViewfinderPolicyState::Active);
}

#[test]
fn vram_releases_after_long_idle_daylight_bypass_or_immediate_manual_off() {
    let mut tracker = ViewfinderPolicyTracker::new(DenoisePolicyConfig::default()).expect("валидный конфиг");
    let auto_mode = DenoisePolicyMode::Auto(AutoPolicyPreset::Balanced);
    let spatial = FusedSpatialMode::ChromaOnlyHalfRes3x3;

    tracker.evaluate(auto_mode, spatial, LayerState::Enabled, facts(Some(100), Some(0.05), 0));
    let entered = tracker.evaluate(
        auto_mode,
        spatial,
        LayerState::Enabled,
        facts(Some(100), Some(0.05), 1_500),
    );
    assert_eq!(entered.state, ViewfinderPolicyState::DaylightBypass);
    assert_eq!(entered.vram, VramRetention::KeepAllocated);

    let before_idle = tracker.evaluate(
        auto_mode,
        spatial,
        LayerState::Enabled,
        facts(Some(100), Some(0.05), 21_499),
    );
    assert_eq!(before_idle.vram, VramRetention::KeepAllocated);

    let after_idle = tracker.evaluate(
        auto_mode,
        spatial,
        LayerState::Enabled,
        facts(Some(100), Some(0.05), 21_500),
    );
    assert_eq!(after_idle.state, ViewfinderPolicyState::DaylightBypass);
    assert_eq!(after_idle.vram, VramRetention::Release);

    // Явное ручное отключение всех слоёв освобождает VRAM сразу.
    let manual_off = tracker.evaluate(
        DenoisePolicyMode::Manual(ManualDenoiseLayers::ALL_OFF),
        spatial,
        LayerState::Enabled,
        facts(Some(1600), Some(0.80), 22_000),
    );
    assert_eq!(manual_off.state, ViewfinderPolicyState::ManualOff);
    assert_eq!(manual_off.vram, VramRetention::Release);
}

#[test]
fn burst_bypass_pauses_viewfinder_with_warm_vram_and_extends_on_repeat_tap() {
    let mut tracker = ViewfinderPolicyTracker::new(DenoisePolicyConfig::default()).expect("валидный конфиг");
    let auto_mode = DenoisePolicyMode::Auto(AutoPolicyPreset::Balanced);
    let spatial = FusedSpatialMode::ChromaOnlyHalfRes3x3;

    tracker.notify_burst(1_000 * MS);
    let b1 = tracker.evaluate(
        auto_mode,
        spatial,
        LayerState::Enabled,
        facts(Some(800), Some(0.5), 1_100),
    );
    assert_eq!(b1.state, ViewfinderPolicyState::BurstBypass);
    assert_eq!(b1.layers, ActiveDenoiseLayers::ALL_OFF);
    assert_eq!(b1.vram, VramRetention::KeepAllocated);

    // Повторное нажатие на 2000 мс продлевает bypass до 3500 мс.
    tracker.notify_burst(2_000 * MS);
    let b2 = tracker.evaluate(
        auto_mode,
        spatial,
        LayerState::Enabled,
        facts(Some(800), Some(0.5), 2_600),
    );
    assert_eq!(b2.state, ViewfinderPolicyState::BurstBypass);

    let resumed = tracker.evaluate(
        auto_mode,
        spatial,
        LayerState::Enabled,
        facts(Some(800), Some(0.5), 3_500),
    );
    assert_eq!(resumed.state, ViewfinderPolicyState::Active);
    assert!(resumed.layers.is_any_active());
    assert!(resumed.reset_on_resume);
}

#[test]
fn context_resolution_enforces_dn117_dn118_and_manual_layers() {
    let auto = DenoisePolicyMode::Auto(AutoPolicyPreset::Balanced);

    // DN118: StillSingle всегда полный, даже в Auto.
    let still_single = resolve_context_layers(
        DenoiseContext::StillSingle,
        auto,
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        FusedSpatialMode::Bilateral3x3,
        LayerState::Enabled,
    );
    assert_eq!(still_single.hot_pixels, LayerState::Enabled);
    assert_eq!(still_single.temporal, LayerState::Enabled);
    assert_eq!(still_single.alignment, LayerState::Enabled);
    assert_eq!(still_single.spatial, FusedSpatialMode::Bilateral3x3);

    // DN120: StillBurst отключает temporal + alignment, оставляет HotPixels + Spatial.
    let still_burst = resolve_context_layers(
        DenoiseContext::StillBurst,
        auto,
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        FusedSpatialMode::Bilateral3x3,
        LayerState::Enabled,
    );
    assert_eq!(still_burst.hot_pixels, LayerState::Enabled);
    assert_eq!(still_burst.temporal, LayerState::Disabled);
    assert!(!still_burst.uses_alignment());
    assert_eq!(still_burst.spatial, FusedSpatialMode::Bilateral3x3);

    // DN117: Video1080p / Video4k30 полные, а Video4k60 = Temporal-only + InlineAlign.
    let vid_4k30 = resolve_context_layers(
        DenoiseContext::Video4k30,
        auto,
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        FusedSpatialMode::Bilateral3x3,
        LayerState::Enabled,
    );
    assert_eq!(vid_4k30.spatial, FusedSpatialMode::ChromaOnlyHalfRes3x3);
    assert!(vid_4k30.uses_alignment());

    let vid_4k60 = resolve_context_layers(
        DenoiseContext::Video4k60,
        auto,
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        FusedSpatialMode::Bilateral3x3,
        LayerState::Enabled,
    );
    assert_eq!(vid_4k60.hot_pixels, LayerState::Enabled);
    assert_eq!(vid_4k60.temporal, LayerState::Enabled);
    assert!(vid_4k60.uses_alignment());
    assert_eq!(vid_4k60.spatial, FusedSpatialMode::Off);

    // Manual: отключение temporal автоматически отключает alignment.
    let manual_no_temp = resolve_context_layers(
        DenoiseContext::Viewfinder,
        DenoisePolicyMode::Manual(ManualDenoiseLayers {
            hot_pixels: LayerState::Disabled,
            temporal: LayerState::Disabled,
            alignment: LayerState::Enabled,
            spatial: LayerState::Enabled,
        }),
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        FusedSpatialMode::Bilateral3x3,
        LayerState::Enabled,
    );
    assert_eq!(manual_no_temp.hot_pixels, LayerState::Disabled);
    assert!(!manual_no_temp.uses_temporal());
    assert!(!manual_no_temp.uses_alignment());
    assert_eq!(manual_no_temp.spatial, FusedSpatialMode::ChromaOnlyHalfRes3x3);
}

#[test]
fn presets_differ_and_invalid_hysteresis_is_rejected() {
    let mut cfg = DenoisePolicyConfig::default();
    assert!(cfg.validate().is_ok());

    let mut q = ViewfinderPolicyTracker::new(cfg).expect("valid");
    // ISO 140 не пускает Quality (порог 125), но пускает Eco (порог 250).
    q.evaluate(
        DenoisePolicyMode::Auto(AutoPolicyPreset::Quality),
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        LayerState::Enabled,
        facts(Some(140), Some(0.05), 0),
    );
    let q_stay = q.evaluate(
        DenoisePolicyMode::Auto(AutoPolicyPreset::Quality),
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        LayerState::Enabled,
        facts(Some(140), Some(0.05), 3_000),
    );
    assert_eq!(q_stay.state, ViewfinderPolicyState::Active);

    let mut eco = ViewfinderPolicyTracker::new(cfg).expect("valid");
    eco.evaluate(
        DenoisePolicyMode::Auto(AutoPolicyPreset::Eco),
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        LayerState::Enabled,
        facts(Some(220), Some(0.30), 0),
    );
    let eco_enter = eco.evaluate(
        DenoisePolicyMode::Auto(AutoPolicyPreset::Eco),
        FusedSpatialMode::ChromaOnlyHalfRes3x3,
        LayerState::Enabled,
        facts(Some(220), Some(0.30), 1_000),
    );
    assert_eq!(eco_enter.state, ViewfinderPolicyState::DaylightBypass);

    cfg.balanced.enter_max_iso = 300;
    cfg.balanced.exit_min_iso = 250;
    assert!(cfg.validate().is_err());
}

#[test]
fn video_contexts_skip_daylight_and_burst_bypass_and_preserve_reset_on_switch() {
    let mut tracker = ViewfinderPolicyTracker::new(DenoisePolicyConfig::default()).expect("valid");
    let auto = DenoisePolicyMode::Auto(AutoPolicyPreset::Eco);
    let chroma = FusedSpatialMode::ChromaOnlyHalfRes3x3;

    // В видоискателе уходим в DaylightBypass при ISO 100.
    tracker.evaluate(auto, chroma, LayerState::Enabled, facts(Some(100), Some(0.05), 0));
    let bypassed = tracker.evaluate(auto, chroma, LayerState::Enabled, facts(Some(100), Some(0.05), 1_500));
    assert_eq!(bypassed.state, ViewfinderPolicyState::DaylightBypass);

    // Переключение на Video4k60 мгновенно выходит из bypass с reset_on_resume, отключает Spatial,
    // оставляет HotPixels + Temporal + InlineAlign и игнорирует яркий день / burst.
    tracker.notify_burst(1_600 * MS);
    let v4k60 = tracker.evaluate_for_context(
        DenoiseContext::Video4k60,
        auto,
        chroma,
        LayerState::Enabled,
        facts(Some(100), Some(0.0), 1_700),
    );
    assert_eq!(v4k60.state, ViewfinderPolicyState::Active);
    assert!(v4k60.reset_on_resume);
    assert_eq!(v4k60.vram, VramRetention::KeepAllocated);
    assert_eq!(v4k60.layers.hot_pixels, LayerState::Enabled);
    assert_eq!(v4k60.layers.temporal, LayerState::Enabled);
    assert!(v4k60.layers.uses_alignment());
    assert_eq!(v4k60.layers.spatial, FusedSpatialMode::Off);

    // На Video4k30 и Video1080p пространственный Chroma3x3 активен даже днём при ISO 100.
    for ctx in [DenoiseContext::Video4k30, DenoiseContext::Video1080p] {
        let d = tracker.evaluate_for_context(
            ctx,
            auto,
            chroma,
            LayerState::Enabled,
            facts(Some(100), Some(0.0), 4_000),
        );
        assert_eq!(d.state, ViewfinderPolicyState::Active);
        assert_eq!(d.layers.spatial, FusedSpatialMode::ChromaOnlyHalfRes3x3);
        assert!(d.layers.uses_alignment());
    }

    // При configured_spatial == Off и в видео всё выключено и VRAM освобождается.
    let off = tracker.evaluate_for_context(
        DenoiseContext::Video4k60,
        auto,
        FusedSpatialMode::Off,
        LayerState::Enabled,
        facts(Some(800), Some(0.5), 5_000),
    );
    assert_eq!(off.state, ViewfinderPolicyState::ManualOff);
    assert_eq!(off.layers, ActiveDenoiseLayers::ALL_OFF);
    assert_eq!(off.vram, VramRetention::Release);

    // Возврат к Viewfinder при ярком дне начинает чистый отсчёт dwell (сброшенный при смене контекста).
    let back = tracker.evaluate(auto, chroma, LayerState::Enabled, facts(Some(100), Some(0.0), 5_100));
    assert_eq!(back.state, ViewfinderPolicyState::Active);
    assert!(back.reset_on_resume);
}
