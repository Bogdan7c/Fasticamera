//! Автомат состояния адаптивной политики видоискателя и разрешение слоёв по контексту кадра.

use super::config::{AutoPolicyPreset, DenoisePolicyConfig, PolicyConfigError};
use crate::fused_reference::FusedSpatialMode;

/// Состояние отдельного слоя шумодава без позиционных `bool`-флагов.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LayerState {
    #[default]
    Enabled,
    Disabled,
}

impl LayerState {
    /// Включён ли слой.
    pub const fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    /// Пересечение двух состояний (`Enabled` только когда оба `Enabled`).
    pub const fn and(self, other: Self) -> Self {
        if self.is_enabled() && other.is_enabled() {
            Self::Enabled
        } else {
            Self::Disabled
        }
    }
}

/// Контекст конвейера, для которого определяются активные слои шумодава (`DN117`, `DN118`, `DN120`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenoiseContext {
    /// Живое превью видоискателя (`ScreenSize`, 60 к/с или переменный темп темноты).
    Viewfinder,
    /// Одиночный снимок (`StillSingle`) — всегда полный шумодав, без дневного bypass (`DN118`).
    StillSingle,
    /// Быстрая серия снимков (`StillBurst`) — сжатый разбег и разгрузка превью (`DN120`).
    StillBurst,
    /// Видеозапись `1080p` (`30` / `60` к/с): полный `Chroma 3×3 + Align` (`DN117`).
    Video1080p,
    /// Видеозапись `4K30`: полный `Chroma 3×3 + Align` (`DN117`).
    Video4k30,
    /// Видеозапись `4K60`: компромиссный `Temporal-only + InlineAlign` в бюджет `16,67 мс` (`DN117`).
    Video4k60,
}

/// Независимые ручные тумблеры 4 слоёв шумодава (`DN113`, `DN121`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ManualDenoiseLayers {
    pub hot_pixels: LayerState,
    pub temporal: LayerState,
    pub alignment: LayerState,
    pub spatial: LayerState,
}

impl ManualDenoiseLayers {
    /// Все четыре слоя включены.
    pub const ALL_ON: Self = Self {
        hot_pixels: LayerState::Enabled,
        temporal: LayerState::Enabled,
        alignment: LayerState::Enabled,
        spatial: LayerState::Enabled,
    };

    /// Все четыре слоя выключены.
    pub const ALL_OFF: Self = Self {
        hot_pixels: LayerState::Disabled,
        temporal: LayerState::Disabled,
        alignment: LayerState::Disabled,
        spatial: LayerState::Disabled,
    };
}

impl Default for ManualDenoiseLayers {
    fn default() -> Self {
        Self::ALL_ON
    }
}

/// Режим политики шумодава: автоматический выбор по сцене и контексту или ручное управление слоями.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DenoisePolicyMode {
    Auto(AutoPolicyPreset),
    Manual(ManualDenoiseLayers),
}

impl Default for DenoisePolicyMode {
    fn default() -> Self {
        Self::Auto(AutoPolicyPreset::Balanced)
    }
}

/// Итоговый набор активных слоёв шумодава на конкретном кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ActiveDenoiseLayers {
    pub hot_pixels: LayerState,
    pub temporal: LayerState,
    pub alignment: LayerState,
    pub spatial: FusedSpatialMode,
}

impl ActiveDenoiseLayers {
    /// Полный пропуск всех стадий шумодава (`dp_split` на видоискателе или прямой путь фото).
    pub const ALL_OFF: Self = Self {
        hot_pixels: LayerState::Disabled,
        temporal: LayerState::Disabled,
        alignment: LayerState::Disabled,
        spatial: FusedSpatialMode::Off,
    };

    /// Активен ли хотя бы один вычислительный слой `FusedDenoiser`.
    ///
    /// Совмещение `alignment` само по себе без `temporal` не имеет смысла и не требует `FusedDenoiser`.
    pub const fn is_any_active(self) -> bool {
        self.hot_pixels.is_enabled() || self.temporal.is_enabled() || !matches!(self.spatial, FusedSpatialMode::Off)
    }

    /// Нужен ли временной слой (`Anchored CR5`).
    pub const fn uses_temporal(self) -> bool {
        self.temporal.is_enabled()
    }

    /// Нужно ли GPU-совмещение по картинке (`InlineAlignmentSession`), возможно только вместе с `temporal`.
    pub const fn uses_alignment(self) -> bool {
        self.temporal.is_enabled() && self.alignment.is_enabled()
    }
}

/// Сводка глубоких теней кадра из сетки плиток AE (0 доп. мс на GPU).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShadowHistogramSummary {
    /// Доля непустых плиток с линейной яркостью `Y_tile < shadow_tile_luminance` в `[0.0, 1.0]`.
    pub deep_shadow_fraction: f32,
    /// Сколько плиток несли полезные отсчёты.
    pub usable_tiles: u32,
}

/// Наличие сводки теней для текущего кадра.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ShadowObservation {
    Available(ShadowHistogramSummary),
    #[default]
    Unavailable,
}

/// Входные факты кадра для автомата политики видоискателя.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolicyFrameFacts {
    /// Чувствительность сенсора из спаренного результата (`None`, если метаданные отсутствуют).
    pub iso: Option<u32>,
    /// Последняя сводка теней из статистики AE.
    pub shadows: ShadowObservation,
    /// Монотонное время кадра, нс.
    pub timestamp_ns: u64,
}

/// Текущее состояние автомата политики видоискателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ViewfinderPolicyState {
    /// Шумодав работает в обычном активном режиме.
    #[default]
    Active,
    /// Авто-политика увела видоискатель в дневной bypass (`dp_split`, экономия `~335 мА`).
    DaylightBypass,
    /// Видоискатель временно переведён в bypass на время быстрой серии фото (`StillBurst`).
    BurstBypass,
    /// Пользователь явно выключил все слои в `Manual` или выбрал `Preview = Off`.
    ManualOff,
}

/// Нужно ли удерживать аллокации VRAM `FusedDenoiser` / `InlineAlignmentSession` во время bypass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VramRetention {
    /// Держать буферы живыми (нулевой риск фризов переаллокации на границе гистерезиса).
    KeepAllocated,
    /// Освободить память GPU после ухода текущих слотов (ручной `Off` или долгая пауза в bypass).
    Release,
}

/// Решение автомата политики на один кадр видоискателя.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewfinderPolicyDecision {
    pub state: ViewfinderPolicyState,
    pub layers: ActiveDenoiseLayers,
    pub vram: VramRetention,
    /// Был ли выход из bypass/Off обратно в активный режим — тогда временную память нужно начать чисто.
    pub reset_on_resume: bool,
}

/// Разрешает активные слои шумодава для статичного/негистерезисного контекста (`Still`, `Video*`, или активного `Viewfinder`).
pub fn resolve_context_layers(
    context: DenoiseContext,
    policy: DenoisePolicyMode,
    configured_preview_spatial: FusedSpatialMode,
    configured_photo_spatial: FusedSpatialMode,
    configured_alignment: LayerState,
) -> ActiveDenoiseLayers {
    match policy {
        DenoisePolicyMode::Manual(manual) => {
            let base_spatial = match context {
                DenoiseContext::StillSingle | DenoiseContext::StillBurst => configured_photo_spatial,
                DenoiseContext::Viewfinder
                | DenoiseContext::Video1080p
                | DenoiseContext::Video4k30
                | DenoiseContext::Video4k60 => configured_preview_spatial,
            };
            if base_spatial == FusedSpatialMode::Off {
                return ActiveDenoiseLayers::ALL_OFF;
            }
            let spatial = if manual.spatial.is_enabled() {
                base_spatial
            } else {
                FusedSpatialMode::Off
            };
            let alignment = manual.temporal.and(manual.alignment).and(configured_alignment);
            let resolved = ActiveDenoiseLayers {
                hot_pixels: manual.hot_pixels,
                temporal: manual.temporal,
                alignment,
                spatial,
            };
            if resolved.is_any_active() {
                resolved
            } else {
                ActiveDenoiseLayers::ALL_OFF
            }
        }
        DenoisePolicyMode::Auto(_) => match context {
            DenoiseContext::Viewfinder | DenoiseContext::Video1080p | DenoiseContext::Video4k30 => {
                if configured_preview_spatial == FusedSpatialMode::Off {
                    ActiveDenoiseLayers::ALL_OFF
                } else {
                    ActiveDenoiseLayers {
                        hot_pixels: LayerState::Enabled,
                        temporal: LayerState::Enabled,
                        alignment: configured_alignment,
                        spatial: configured_preview_spatial,
                    }
                }
            }
            // В 4K60 по решению DN117 отключаем только тяжёлый пространственный фильтр,
            // оставляя `HotPixels + Temporal CR5 + InlineAlign` в бюджет 16,67 мс.
            DenoiseContext::Video4k60 => {
                if configured_preview_spatial == FusedSpatialMode::Off {
                    ActiveDenoiseLayers::ALL_OFF
                } else {
                    ActiveDenoiseLayers {
                        hot_pixels: LayerState::Enabled,
                        temporal: LayerState::Enabled,
                        alignment: configured_alignment,
                        spatial: FusedSpatialMode::Off,
                    }
                }
            }
            // Одиночное фото (DN118): всегда полный шумодав без дневного bypass.
            DenoiseContext::StillSingle => {
                if configured_photo_spatial == FusedSpatialMode::Off {
                    ActiveDenoiseLayers::ALL_OFF
                } else {
                    ActiveDenoiseLayers {
                        hot_pixels: LayerState::Enabled,
                        temporal: LayerState::Enabled,
                        alignment: configured_alignment,
                        spatial: configured_photo_spatial,
                    }
                }
            }
            // Быстрая серия (DN120): отключаем 4-кадровый временной разбег, оставляя быстрый 1-кадровый проход.
            DenoiseContext::StillBurst => {
                if configured_photo_spatial == FusedSpatialMode::Off {
                    ActiveDenoiseLayers::ALL_OFF
                } else {
                    ActiveDenoiseLayers {
                        hot_pixels: LayerState::Enabled,
                        temporal: LayerState::Disabled,
                        alignment: LayerState::Disabled,
                        spatial: configured_photo_spatial,
                    }
                }
            }
        },
    }
}

/// Автомат гистерезиса, удержания по времени (`dwell time`), удержания VRAM и паузы при `StillBurst`.
#[derive(Debug, Clone)]
pub struct ViewfinderPolicyTracker {
    config: DenoisePolicyConfig,
    state: ViewfinderPolicyState,
    last_context: DenoiseContext,
    enter_candidate_since_ns: Option<u64>,
    exit_candidate_since_ns: Option<u64>,
    bypass_since_ns: Option<u64>,
    burst_bypass_until_ns: Option<u64>,
}

impl Default for ViewfinderPolicyTracker {
    fn default() -> Self {
        Self::from_validated_config(DenoisePolicyConfig::default())
    }
}

impl ViewfinderPolicyTracker {
    /// Создаёт трекер политики с проверкой порогов.
    pub fn new(config: DenoisePolicyConfig) -> Result<Self, PolicyConfigError> {
        config.validate()?;
        Ok(Self::from_validated_config(config))
    }

    fn from_validated_config(config: DenoisePolicyConfig) -> Self {
        Self {
            config,
            state: ViewfinderPolicyState::Active,
            last_context: DenoiseContext::Viewfinder,
            enter_candidate_since_ns: None,
            exit_candidate_since_ns: None,
            bypass_since_ns: None,
            burst_bypass_until_ns: None,
        }
    }

    pub const fn config(&self) -> &DenoisePolicyConfig {
        &self.config
    }

    pub const fn state(&self) -> ViewfinderPolicyState {
        self.state
    }

    /// Активирует или продлевает временный bypass видоискателя на время быстрой серии снимков (`StillBurst`).
    pub fn notify_burst(&mut self, now_ns: u64) {
        let until = now_ns.saturating_add(ms_to_ns(self.config.burst_viewfinder_bypass_ms));
        self.burst_bypass_until_ns = Some(self.burst_bypass_until_ns.map_or(until, |prev| prev.max(until)));
    }

    /// Сбрасывает таймеры гистерезиса (например, при перезапуске потока или смене камеры), сохраняя конфиг.
    pub fn reset_timers(&mut self) {
        self.enter_candidate_since_ns = None;
        self.exit_candidate_since_ns = None;
        self.bypass_since_ns = None;
        self.burst_bypass_until_ns = None;
        self.state = ViewfinderPolicyState::Active;
    }

    /// Принимает решение по политике видоискателя для очередного кадра в контексте [`DenoiseContext::Viewfinder`].
    pub fn evaluate(
        &mut self,
        policy: DenoisePolicyMode,
        configured_spatial: FusedSpatialMode,
        configured_alignment: LayerState,
        facts: PolicyFrameFacts,
    ) -> ViewfinderPolicyDecision {
        self.evaluate_for_context(
            DenoiseContext::Viewfinder,
            policy,
            configured_spatial,
            configured_alignment,
            facts,
        )
    }

    /// Принимает решение по политике с учётом рабочего контекста (`Viewfinder` или `Video1080p`/`Video4k30`/`Video4k60`).
    ///
    /// В видео-контекстах (`DN117`, `16b`) дневной и burst-bypass отключены (чтобы шумоподавление видео не дёргалось
    /// при съёмке днём), `Video4k60` работает в облегчённом режиме `HotPixels + Temporal + InlineAlign + Spatial::Off`,
    /// а смена контекста между видоискателем и видео сбрасывает таймеры гистерезиса.
    pub fn evaluate_for_context(
        &mut self,
        context: DenoiseContext,
        policy: DenoisePolicyMode,
        configured_spatial: FusedSpatialMode,
        configured_alignment: LayerState,
        facts: PolicyFrameFacts,
    ) -> ViewfinderPolicyDecision {
        if self.last_context != context {
            self.enter_candidate_since_ns = None;
            self.exit_candidate_since_ns = None;
            self.burst_bypass_until_ns = None;
            self.last_context = context;
        }
        // В ручном режиме или при явном Preview = Off гистерезис и burst-пауза не действуют.
        match policy {
            DenoisePolicyMode::Manual(_) => {
                self.enter_candidate_since_ns = None;
                self.exit_candidate_since_ns = None;
                self.burst_bypass_until_ns = None;
                let layers = resolve_context_layers(
                    context,
                    policy,
                    configured_spatial,
                    configured_spatial,
                    configured_alignment,
                );
                self.finish_explicit_or_active(layers)
            }
            DenoisePolicyMode::Auto(_) if configured_spatial == FusedSpatialMode::Off => {
                self.enter_candidate_since_ns = None;
                self.exit_candidate_since_ns = None;
                self.burst_bypass_until_ns = None;
                self.finish_explicit_or_active(ActiveDenoiseLayers::ALL_OFF)
            }
            DenoisePolicyMode::Auto(_) if context != DenoiseContext::Viewfinder => {
                self.enter_candidate_since_ns = None;
                self.exit_candidate_since_ns = None;
                self.burst_bypass_until_ns = None;
                let layers = resolve_context_layers(
                    context,
                    policy,
                    configured_spatial,
                    configured_spatial,
                    configured_alignment,
                );
                self.finish_explicit_or_active(layers)
            }
            DenoisePolicyMode::Auto(preset) => {
                self.evaluate_auto(preset, configured_spatial, configured_alignment, facts)
            }
        }
    }

    fn finish_explicit_or_active(&mut self, layers: ActiveDenoiseLayers) -> ViewfinderPolicyDecision {
        if !layers.is_any_active() {
            self.bypass_since_ns = None;
            self.state = ViewfinderPolicyState::ManualOff;
            return ViewfinderPolicyDecision {
                state: ViewfinderPolicyState::ManualOff,
                layers: ActiveDenoiseLayers::ALL_OFF,
                vram: VramRetention::Release,
                reset_on_resume: false,
            };
        }
        let was_bypass = self.state != ViewfinderPolicyState::Active;
        self.bypass_since_ns = None;
        self.state = ViewfinderPolicyState::Active;
        ViewfinderPolicyDecision {
            state: ViewfinderPolicyState::Active,
            layers,
            vram: VramRetention::KeepAllocated,
            reset_on_resume: was_bypass,
        }
    }

    fn evaluate_auto(
        &mut self,
        preset: AutoPolicyPreset,
        configured_spatial: FusedSpatialMode,
        configured_alignment: LayerState,
        facts: PolicyFrameFacts,
    ) -> ViewfinderPolicyDecision {
        // 1. Временная разгрузка превью на время активного StillBurst (удерживаем VRAM тёплой).
        if let Some(until) = self.burst_bypass_until_ns {
            if facts.timestamp_ns < until {
                self.enter_candidate_since_ns = None;
                self.exit_candidate_since_ns = None;
                let bypass_start = *self.bypass_since_ns.get_or_insert(facts.timestamp_ns);
                let vram =
                    vram_retention_for_bypass(facts.timestamp_ns, bypass_start, self.config.vram_idle_release_ms);
                self.state = ViewfinderPolicyState::BurstBypass;
                return ViewfinderPolicyDecision {
                    state: ViewfinderPolicyState::BurstBypass,
                    layers: ActiveDenoiseLayers::ALL_OFF,
                    vram,
                    reset_on_resume: false,
                };
            }
            self.burst_bypass_until_ns = None;
        }

        let thresholds = self.config.thresholds_for(preset);
        let active_layers = resolve_context_layers(
            DenoiseContext::Viewfinder,
            DenoisePolicyMode::Auto(preset),
            configured_spatial,
            configured_spatial,
            configured_alignment,
        );

        let can_enter_daylight = match (facts.iso, facts.shadows) {
            (Some(iso), ShadowObservation::Available(shadows)) => {
                iso <= thresholds.enter_max_iso
                    && shadows.usable_tiles > 0
                    && shadows.deep_shadow_fraction.is_finite()
                    && shadows.deep_shadow_fraction <= thresholds.enter_max_shadow_fraction
            }
            _ => false,
        };

        let must_exit_daylight = match (facts.iso, facts.shadows) {
            (Some(iso), ShadowObservation::Available(shadows)) => {
                iso >= thresholds.exit_min_iso
                    || shadows.usable_tiles == 0
                    || !shadows.deep_shadow_fraction.is_finite()
                    || shadows.deep_shadow_fraction >= thresholds.exit_min_shadow_fraction
            }
            // При потере ISO или статистики теней безопасно возвращаем шумодав.
            _ => true,
        };

        match self.state {
            ViewfinderPolicyState::DaylightBypass => {
                if must_exit_daylight {
                    let since = *self.exit_candidate_since_ns.get_or_insert(facts.timestamp_ns);
                    if facts.timestamp_ns.saturating_sub(since) >= ms_to_ns(thresholds.exit_dwell_ms) {
                        self.exit_candidate_since_ns = None;
                        self.enter_candidate_since_ns = None;
                        self.bypass_since_ns = None;
                        self.state = ViewfinderPolicyState::Active;
                        return ViewfinderPolicyDecision {
                            state: ViewfinderPolicyState::Active,
                            layers: active_layers,
                            vram: VramRetention::KeepAllocated,
                            reset_on_resume: true,
                        };
                    }
                } else {
                    self.exit_candidate_since_ns = None;
                }
                let bypass_start = *self.bypass_since_ns.get_or_insert(facts.timestamp_ns);
                let vram =
                    vram_retention_for_bypass(facts.timestamp_ns, bypass_start, self.config.vram_idle_release_ms);
                ViewfinderPolicyDecision {
                    state: ViewfinderPolicyState::DaylightBypass,
                    layers: ActiveDenoiseLayers::ALL_OFF,
                    vram,
                    reset_on_resume: false,
                }
            }
            ViewfinderPolicyState::Active | ViewfinderPolicyState::BurstBypass | ViewfinderPolicyState::ManualOff => {
                let was_bypass = self.state != ViewfinderPolicyState::Active;
                if can_enter_daylight {
                    let since = *self.enter_candidate_since_ns.get_or_insert(facts.timestamp_ns);
                    if facts.timestamp_ns.saturating_sub(since) >= ms_to_ns(thresholds.enter_dwell_ms) {
                        self.enter_candidate_since_ns = None;
                        self.exit_candidate_since_ns = None;
                        let bypass_start = *self.bypass_since_ns.get_or_insert(facts.timestamp_ns);
                        let vram = vram_retention_for_bypass(
                            facts.timestamp_ns,
                            bypass_start,
                            self.config.vram_idle_release_ms,
                        );
                        self.state = ViewfinderPolicyState::DaylightBypass;
                        return ViewfinderPolicyDecision {
                            state: ViewfinderPolicyState::DaylightBypass,
                            layers: ActiveDenoiseLayers::ALL_OFF,
                            vram,
                            reset_on_resume: false,
                        };
                    }
                } else {
                    self.enter_candidate_since_ns = None;
                }
                self.exit_candidate_since_ns = None;
                self.bypass_since_ns = None;
                self.state = ViewfinderPolicyState::Active;
                ViewfinderPolicyDecision {
                    state: ViewfinderPolicyState::Active,
                    layers: active_layers,
                    vram: VramRetention::KeepAllocated,
                    reset_on_resume: was_bypass,
                }
            }
        }
    }
}

const fn ms_to_ns(ms: u32) -> u64 {
    (ms as u64) * 1_000_000
}

const fn vram_retention_for_bypass(now_ns: u64, bypass_start_ns: u64, release_ms: u32) -> VramRetention {
    if now_ns.saturating_sub(bypass_start_ns) >= ms_to_ns(release_ms) {
        VramRetention::Release
    } else {
        VramRetention::KeepAllocated
    }
}
