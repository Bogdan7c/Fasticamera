//! Показания старых диагностик шумодава (`RenderStatus.viewfinder.denoise`, число переключений плана зума, число
//! разрешённых наборов параметров) в моменты «нажали Record», «вот-вот Stop» и «файл сохранён» и раздел `denoiser`
//! отчёта `video-budget` в ТОЧНОЙ его форме (`scenario/camera/video_budget_denoiser.rs`): тест кормит ПК-инструмент тем
//! же JSON, который напишет сценарий на телефоне.

use denoise_model::ViewfinderPolicyState;
use frame_journal::boottime_ns;
use render_loop::backend::DisplayBackend as _;
use render_loop::config::ViewfinderDenoiseMode;
use serde_json::{Value, json};

use crate::zoom_switch_rig::SwitchBench;

/// Накопительные счётчики на момент снимка (имена и порядок — как у `DenoiserCounters`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub frames_folded: u64,
    pub frames_restarted: u64,
    pub frames_grid_carried: u64,
    pub frames_motion_unavailable: u64,
    pub soft_rebases: u64,
    pub gpu_fallback_resets: u64,
    pub keyframe_promotions: u64,
    pub translation_fallbacks: u64,
    pub zoom_plan_switches: u64,
    pub params_resolved: u64,
}

impl Counters {
    fn names_and_values(&self) -> [(&'static str, u64); 10] {
        [
            ("frames_folded", self.frames_folded),
            ("frames_restarted", self.frames_restarted),
            ("frames_grid_carried", self.frames_grid_carried),
            ("frames_motion_unavailable", self.frames_motion_unavailable),
            ("soft_rebases", self.soft_rebases),
            ("gpu_fallback_resets", self.gpu_fallback_resets),
            ("keyframe_promotions", self.keyframe_promotions),
            ("translation_fallbacks", self.translation_fallbacks),
            ("zoom_plan_switches", self.zoom_plan_switches),
            ("params_resolved", self.params_resolved),
        ]
    }

    /// Разность `self - earlier` (насыщающая) и признак «хоть один счётчик стал меньше» — как `DenoiserCounters::since`.
    pub fn since(&self, earlier: &Self) -> (Self, bool) {
        let restarted = self
            .names_and_values()
            .iter()
            .zip(earlier.names_and_values())
            .any(|((_, now), (_, before))| *now < before);
        let delta = Self {
            frames_folded: self.frames_folded.saturating_sub(earlier.frames_folded),
            frames_restarted: self.frames_restarted.saturating_sub(earlier.frames_restarted),
            frames_grid_carried: self.frames_grid_carried.saturating_sub(earlier.frames_grid_carried),
            frames_motion_unavailable: self
                .frames_motion_unavailable
                .saturating_sub(earlier.frames_motion_unavailable),
            soft_rebases: self.soft_rebases.saturating_sub(earlier.soft_rebases),
            gpu_fallback_resets: self.gpu_fallback_resets.saturating_sub(earlier.gpu_fallback_resets),
            keyframe_promotions: self.keyframe_promotions.saturating_sub(earlier.keyframe_promotions),
            translation_fallbacks: self.translation_fallbacks.saturating_sub(earlier.translation_fallbacks),
            zoom_plan_switches: self.zoom_plan_switches.saturating_sub(earlier.zoom_plan_switches),
            params_resolved: self.params_resolved.saturating_sub(earlier.params_resolved),
        };
        (delta, restarted)
    }

    /// Счётчики в виде плоского JSON-объекта (как `#[serde(flatten)]` у снимка).
    fn json_fields(&self) -> serde_json::Map<String, Value> {
        self.names_and_values()
            .into_iter()
            .map(|(name, value)| (name.to_owned(), json!(value)))
            .collect()
    }
}

/// Один снимок: время тика (`CLOCK_BOOTTIME`, как у журнала) и показание рендера.
#[derive(Debug, Clone, Copy)]
pub struct CounterSnapshot {
    pub boottime_ns: u64,
    pub effective_mode: ViewfinderDenoiseMode,
    pub policy_state: ViewfinderPolicyState,
    pub counters: Counters,
}

impl CounterSnapshot {
    /// Снимок «сейчас»: прямое показание бэкенда рендера (не опубликованный с задержкой статус потока).
    pub fn take(rig: &mut SwitchBench) -> Self {
        let diagnostics = rig
            .bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("диагностика видоискателя");
        let denoise = diagnostics.denoise;
        Self {
            boottime_ns: boottime_ns(),
            effective_mode: denoise.effective_mode,
            policy_state: denoise.policy_state,
            counters: Counters {
                frames_folded: denoise.frames_folded,
                frames_restarted: denoise.frames_restarted,
                frames_grid_carried: denoise.frames_grid_carried,
                frames_motion_unavailable: denoise.frames_motion_unavailable,
                soft_rebases: denoise.soft_rebases,
                gpu_fallback_resets: denoise.gpu_fallback_resets,
                keyframe_promotions: denoise.keyframe_promotions,
                translation_fallbacks: denoise.translation_fallbacks,
                // Стенд всегда взводит видеопуть: пробы плана зума нет — сбой стенда, а не «ноль» (в отчёте стоит
                // `zoom_plan_present: true`, и 0 выдавал бы себя за факт).
                zoom_plan_switches: diagnostics
                    .video_probe
                    .video_zoom_plan
                    .expect("проба плана зума отдала показание на стенде")
                    .switches,
                params_resolved: diagnostics.counters.params_resolved,
            },
        }
    }

    /// Имя состояния политики в JSON отчёта (`DenoisePolicyState`, `snake_case`).
    fn policy_state_label(&self) -> &'static str {
        match self.policy_state {
            ViewfinderPolicyState::Active => "active",
            ViewfinderPolicyState::DaylightBypass => "daylight_bypass",
            ViewfinderPolicyState::BurstBypass => "burst_bypass",
            ViewfinderPolicyState::ManualOff => "manual_off",
        }
    }

    fn json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("boottime_ns".to_owned(), json!(self.boottime_ns));
        object.insert(
            "active".to_owned(),
            json!(self.effective_mode != ViewfinderDenoiseMode::Off),
        );
        object.insert(
            "effective_mode".to_owned(),
            serde_json::to_value(self.effective_mode).expect("режим сериализуется"),
        );
        object.insert("policy_state".to_owned(), json!(self.policy_state_label()));
        object.insert("zoom_plan_present".to_owned(), json!(true));
        object.extend(self.counters.json_fields());
        Value::Object(object)
    }
}

/// Три снимка одной записи.
#[derive(Debug, Clone, Copy)]
pub struct CounterWindow {
    pub before: CounterSnapshot,
    pub at_stop: CounterSnapshot,
    pub after: CounterSnapshot,
}

impl CounterWindow {
    /// Раздел `denoiser` отчёта `video-budget`: ключи `presence`, `before`, `at_stop`, `after`, `delta`,
    /// `delta_until_stop`, `counters_restarted`, `counters_max_age_ms`, `binding` — как в `DenoiserReport`.
    pub fn denoiser_section(&self) -> Value {
        let (delta, restarted_to_after) = self.after.counters.since(&self.before.counters);
        let (delta_until_stop, restarted_to_stop) = self.at_stop.counters.since(&self.before.counters);
        let any_active = [&self.before, &self.at_stop, &self.after]
            .iter()
            .any(|snapshot| snapshot.effective_mode != ViewfinderDenoiseMode::Off);
        json!({
            "presence": if any_active { "active" } else { "no_denoiser" },
            "before": self.before.json(),
            "at_stop": self.at_stop.json(),
            "after": self.after.json(),
            "delta": Value::Object(delta.json_fields()),
            "delta_until_stop": Value::Object(delta_until_stop.json_fields()),
            "counters_restarted": restarted_to_after || restarted_to_stop,
            // Счётчики читаются прямо из бэкенда, без статуса рендера: давности нет.
            "counters_max_age_ms": 0,
            "binding": "e2e-стенд: снимки прямо из бэкенда рендера (без отставания статуса)",
        })
    }
}
