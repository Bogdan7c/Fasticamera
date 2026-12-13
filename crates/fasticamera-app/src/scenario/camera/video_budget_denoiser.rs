//! Счётчики шумодава видоискателя за окно записи сценария `video-budget` (план `flight-recorder`, сессия 04, сверка
//! журнала с прежними счётчиками). Устроен так же, как раздел `stabilizer` (`video_budget_stabilizer`, сессия 03).
//!
//! Журнал слоя шумодава пишет по записи на каждый кадр (`denoise_frame`, `denoise_align`, `denoise_reset`, ...), а
//! прежняя диагностика считает то же накопительными счётчиками статуса рендера (`ViewfinderDenoiseDiagnostics`),
//! плюс переключения плана зума (`VideoZoomPlanDiagnostics.switches`) и число разрешённых наборов параметров кадра
//! (`ViewfinderCounters.params_resolved`). Модуль снимает счётчики три раза за запись и считает разности, чтобы
//! ПК-скрипт мог сверить число записей журнала с прежними числами.
//!
//! # К чему привязаны снимки
//! * `before` — тик, на котором сценарий нажал `Record` (до границы записи: граница старта ставится чуть позже);
//! * `at_stop` — тик, на котором выдержка записи кончилась и сценарий вот-вот нажмёт `Stop`;
//! * `after` — тик, на котором файл сохранён (хвост стопа уже учтён).
//!
//! Счётчики берутся из ПОСЛЕДНЕГО статуса рендера, который видел тик (статус обновляется раз в период опроса
//! диагностики, `RenderLoopConfig::diagnostics_poll_interval_ms`, умолчание `DEFAULT_DIAGNOSTICS_POLL_INTERVAL_MS`), а время `boottime_ns` — это `CLOCK_BOOTTIME` в
//! момент самого тика. Поэтому разность `delta` может на несколько кадров отличаться от подсчёта журнала по границам
//! `record_start`/`record_stop`. Насколько именно счётчики могут отставать, раздел говорит сам: `counters_max_age_ms` —
//! период опроса диагностики рендера (умолчание конфига: константа `render-loop`, а не число в сценарии; запуск с
//! переопределённым `diagnostics_poll_interval_ms` это поле не увидит); по нему ПК-инструмент ограничивает окно сверки. Стенд, который читает счётчики прямо из бэкенда без статуса, пишет там 0.
//!
//! # Перезапуск счётчиков
//! Шумодав пересоздаётся (смена размера, снятие видеопамяти), а переключения плана зума считаются «с начала взвода»
//! видеопути. Если у какого-то счётчика `after` оказался меньше `before`, он перезапускался внутри окна: разность
//! считается насыщающе, а в отчёте стоит `counters_restarted`.
//!
//! # Счётчик, которого нет
//! `zoom_plan_switches` — `Option`: у снимка, где проба видеопути плана не отдала (путь разоружён после Stop, не
//! взведён), значения НЕТ (в JSON `null`), а не 0. Отсутствующее значение не участвует ни в разности (разность с ним
//! тоже `null`), ни в признаке перезапуска: иначе 0 после разоружения читался бы как «счётчик перезапустился» всякий раз,
//! когда переключение плана случилось до нажатия Record.
//!
//! # Честное «нет шумодава»
//! Шумодав выключен (фактический режим `Off`, в том числе из-за подавления замером), либо проба плана зума не
//! подключена: тогда соответствующие счётчики не факт о работе, а нули «по умолчанию». Поэтому в каждом снимке есть
//! `active` (шумодав работал) и `zoom_plan_present` (проба плана зума отдала показание), а `presence` отчёта говорит
//! `no_denoiser`, когда шумодава не было ни на одном снимке: счётчики шумодава тогда сверять не с чем. Счётчик
//! `params_resolved` от шумодава не зависит и остаётся осмысленным и в этом случае.

use std::time::Duration;

use render_loop::config::ViewfinderDenoiseMode;
use render_loop::viewfinder::{VideoProbeSinkDiagnostics, ViewfinderCounters, ViewfinderDenoiseDiagnostics};
use serde::Serialize;

use crate::clock_offset::SystemClocks;

/// Накопительные счётчики шумодава, плана зума и параметров кадра из статуса рендера.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct DenoiserCounters {
    /// Кадры, сложенные с памятью шумодава (журнал: `denoise_frame{outcome: folded}`).
    pub frames_folded: u64,
    /// Перезапуски временной памяти (журнал: `denoise_frame{outcome: restarted}`).
    pub frames_restarted: u64,
    /// Кадры смены сетки превью, где память перенесена, а не сброшена (журнал: `fold.grid_carry`).
    pub frames_grid_carried: u64,
    /// Кадры, где движение не сошлось или было недоступно (журнал: перезапуск по причине движения).
    pub frames_motion_unavailable: u64,
    /// Мягкие перевязки без сброса памяти (журнал: `denoise_align.soft_rebase`).
    pub soft_rebases: u64,
    /// Сбросы памяти на GPU (журнал: `denoise_align{status: fallback_reset}`).
    pub gpu_fallback_resets: u64,
    /// Переключения скользящего ключевого кадра (журнал: `denoise_align.promoted_keyframe`).
    pub keyframe_promotions: u64,
    /// Успешные фолбэки на сдвиг (журнал: статистика решателя).
    pub translation_fallbacks: u64,
    /// Переключения плана зума «широкий ↔ чёткий» с начала взвода (журнал: `zoom_plan_changed`). `None` — проба плана
    /// на этом снимке ничего не отдала: значение неизвестно, а не нулевое.
    pub zoom_plan_switches: Option<u64>,
    /// Разрешённые наборы параметров кадра (журнал: `processing_params`).
    pub params_resolved: u64,
}

impl DenoiserCounters {
    /// Разность `self - earlier` и признак «хоть один счётчик стал меньше»: так видно перезапуск шумодава (или
    /// видеопути) внутри окна. Разность насыщающая: отчёт не паникует и не пишет отрицательных кадров. Счётчик, которого
    /// нет хотя бы в одном из снимков, не сравнивается: его разность тоже отсутствует и перезапуском не считается.
    pub fn since(&self, earlier: &Self) -> (Self, bool) {
        let zoom_plan_restarted = matches!(
            (self.zoom_plan_switches, earlier.zoom_plan_switches),
            (Some(now), Some(before)) if now < before
        );
        let restarted = self.frames_folded < earlier.frames_folded
            || self.frames_restarted < earlier.frames_restarted
            || self.frames_grid_carried < earlier.frames_grid_carried
            || self.frames_motion_unavailable < earlier.frames_motion_unavailable
            || self.soft_rebases < earlier.soft_rebases
            || self.gpu_fallback_resets < earlier.gpu_fallback_resets
            || self.keyframe_promotions < earlier.keyframe_promotions
            || self.translation_fallbacks < earlier.translation_fallbacks
            || zoom_plan_restarted
            || self.params_resolved < earlier.params_resolved;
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
            zoom_plan_switches: self
                .zoom_plan_switches
                .zip(earlier.zoom_plan_switches)
                .map(|(now, before)| now.saturating_sub(before)),
            params_resolved: self.params_resolved.saturating_sub(earlier.params_resolved),
        };
        (delta, restarted)
    }
}

/// Состояние автомата политики шумодава (копия `ViewfinderPolicyState` с отчётным именем в JSON).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoisePolicyState {
    /// Шумодав работает в обычном активном режиме.
    #[default]
    Active,
    /// Дневной bypass авто-политики.
    DaylightBypass,
    /// Bypass на время быстрой серии снимков.
    BurstBypass,
    /// Пользователь выключил все слои шумодава.
    ManualOff,
}

impl DenoisePolicyState {
    /// Состояние по диагностике шумодава. Полный `match` без `_`: новое состояние автомата не пройдёт мимо отчёта.
    fn of(state: denoise_model::ViewfinderPolicyState) -> Self {
        use denoise_model::ViewfinderPolicyState as State;
        match state {
            State::Active => Self::Active,
            State::DaylightBypass => Self::DaylightBypass,
            State::BurstBypass => Self::BurstBypass,
            State::ManualOff => Self::ManualOff,
        }
    }
}

/// Что рендер сообщил о шумодаве на одном тике (кладётся в `MeasureObs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenoiserReading {
    /// Шумодав работает: фактический режим не `Off` (режим `Off` и снятие подавлением замера дают `false`).
    pub active: bool,
    /// Фактический режим шумодава на тике.
    pub effective_mode: ViewfinderDenoiseMode,
    /// Состояние автомата политики на тике.
    pub policy_state: DenoisePolicyState,
    /// Проба видеопути отдала план зума (`false` — путь не взведён или кадр ещё не обработан).
    pub zoom_plan_present: bool,
    /// Накопительные счётчики.
    pub counters: DenoiserCounters,
    /// Насколько счётчики могут быть старше «сейчас», мс: период опроса диагностики рендера (0 — читаются без статуса).
    pub counters_max_age_ms: u64,
}

impl Default for DenoiserReading {
    /// «Шумодава нет»: режим `Off` (а не умолчание конфига), счётчики нулевые, пробы плана зума нет.
    fn default() -> Self {
        Self {
            active: false,
            effective_mode: ViewfinderDenoiseMode::Off,
            policy_state: DenoisePolicyState::default(),
            zoom_plan_present: false,
            counters: DenoiserCounters::default(),
            counters_max_age_ms: 0,
        }
    }
}

impl DenoiserReading {
    /// Показание по трём частям статуса видоискателя: диагностика шумодава, общие счётчики и проба видеопути.
    /// `diagnostics_poll_interval` — период опроса диагностики рендера: так давно, самое большее, обновлялись счётчики.
    pub fn of(
        denoise: &ViewfinderDenoiseDiagnostics,
        counters: &ViewfinderCounters,
        video_probe: &VideoProbeSinkDiagnostics,
        diagnostics_poll_interval: Duration,
    ) -> Self {
        let zoom_plan = video_probe.video_zoom_plan;
        Self {
            active: denoise.effective_mode != ViewfinderDenoiseMode::Off,
            effective_mode: denoise.effective_mode,
            policy_state: DenoisePolicyState::of(denoise.policy_state),
            zoom_plan_present: zoom_plan.is_some(),
            counters: DenoiserCounters {
                frames_folded: denoise.frames_folded,
                frames_restarted: denoise.frames_restarted,
                frames_grid_carried: denoise.frames_grid_carried,
                frames_motion_unavailable: denoise.frames_motion_unavailable,
                soft_rebases: denoise.soft_rebases,
                gpu_fallback_resets: denoise.gpu_fallback_resets,
                keyframe_promotions: denoise.keyframe_promotions,
                translation_fallbacks: denoise.translation_fallbacks,
                // Пробы нет — счётчика нет (`None`, в JSON `null`), а не 0: иначе разоружение пробы после Stop читалось бы
                // как перезапуск счётчика.
                zoom_plan_switches: zoom_plan.map(|plan| plan.switches),
                params_resolved: counters.params_resolved,
            },
            counters_max_age_ms: u64::try_from(diagnostics_poll_interval.as_millis()).unwrap_or(u64::MAX),
        }
    }
}

/// Один снимок: показание рендера и время тика по `CLOCK_BOOTTIME`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DenoiserSnapshot {
    /// Момент тика сценария, `CLOCK_BOOTTIME`, нс (те же часы, что у журнала). `None` — часы не прочитались.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boottime_ns: Option<i64>,
    /// Шумодав работал на этом тике.
    pub active: bool,
    /// Фактический режим шумодава на этом тике.
    pub effective_mode: ViewfinderDenoiseMode,
    /// Состояние автомата политики на этом тике.
    pub policy_state: DenoisePolicyState,
    /// Проба видеопути отдала план зума на этом тике (иначе `zoom_plan_switches` — не факт).
    pub zoom_plan_present: bool,
    /// Счётчики на этом тике.
    #[serde(flatten)]
    pub counters: DenoiserCounters,
    /// Давность счётчиков тика, самое большее, мс (в отчёт уходит наибольшая по трём снимкам, отдельным полем раздела).
    #[serde(skip)]
    pub counters_max_age_ms: u64,
}

impl Default for DenoiserSnapshot {
    /// Пустой снимок без времени: шумодава нет (как [`DenoiserReading::default`]).
    fn default() -> Self {
        Self::at(DenoiserReading::default(), None)
    }
}

impl DenoiserSnapshot {
    /// Снимок «сейчас»: показание рендера и текущее `CLOCK_BOOTTIME`.
    pub fn take(reading: DenoiserReading) -> Self {
        Self::at(reading, SystemClocks::now_boottime().ok().map(|time| time.as_nanos()))
    }

    /// Снимок с заданным временем (для проверок и для `take`).
    pub fn at(reading: DenoiserReading, boottime_ns: Option<i64>) -> Self {
        Self {
            boottime_ns,
            active: reading.active,
            effective_mode: reading.effective_mode,
            policy_state: reading.policy_state,
            zoom_plan_present: reading.zoom_plan_present,
            counters: reading.counters,
            counters_max_age_ms: reading.counters_max_age_ms,
        }
    }
}

/// Три снимка одной записи (кладутся в `RecordingMeasurement`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DenoiserWindow {
    /// Тик нажатия `Record`.
    pub before: DenoiserSnapshot,
    /// Тик перед нажатием `Stop`.
    pub at_stop: DenoiserSnapshot,
    /// Тик сохранения файла.
    pub after: DenoiserSnapshot,
}

/// Копилка снимков шага записи: нажатие и остановка снимаются по ходу, итог собирается при сохранении файла.
#[derive(Debug, Default)]
pub struct DenoiserWindowRecorder {
    before: Option<DenoiserSnapshot>,
    at_stop: Option<DenoiserSnapshot>,
}

impl DenoiserWindowRecorder {
    /// Снимок на тике нажатия `Record`.
    pub fn note_record_pressed(&mut self, snapshot: DenoiserSnapshot) {
        self.before = Some(snapshot);
    }

    /// Снимок на тике перед нажатием `Stop`.
    pub fn note_stop_due(&mut self, snapshot: DenoiserSnapshot) {
        self.at_stop = Some(snapshot);
    }

    /// Итог при сохранении файла. `None` — нажатие или остановка не снимались (внутренняя ошибка шага, как и у
    /// стабилизатора: шаг по этой причине не принимает запись, а не пишет отчёт без окна).
    pub fn finish(&mut self, after: DenoiserSnapshot) -> Option<DenoiserWindow> {
        Some(DenoiserWindow {
            before: self.before.take()?,
            at_stop: self.at_stop.take()?,
            after,
        })
    }
}

/// Есть ли шумодав в этом прогоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiserPresence {
    /// Шумодав работал на каком-то из снимков: его счётчики осмысленны.
    Active,
    /// Шумодава не было ни на одном снимке (режим `Off` и тому подобное): счётчики шумодава сверять не с чем.
    /// `params_resolved` и (при `zoom_plan_present`) `zoom_plan_switches` от шумодава не зависят.
    NoDenoiser,
}

/// Раздел `denoiser` отчёта `video-budget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DenoiserReport {
    /// Был ли шумодав.
    pub presence: DenoiserPresence,
    /// Снимок на нажатии `Record`.
    pub before: DenoiserSnapshot,
    /// Снимок перед нажатием `Stop`.
    pub at_stop: DenoiserSnapshot,
    /// Снимок на сохранении файла.
    pub after: DenoiserSnapshot,
    /// Разность `after - before`: сколько событий каждого вида набралось за окно записи.
    pub delta: DenoiserCounters,
    /// Разность `at_stop - before`: то же до нажатия остановки (без хвоста стопа).
    pub delta_until_stop: DenoiserCounters,
    /// Какой-то счётчик стал меньше: шумодав или видеопуть пересоздавались внутри окна, разности занижены.
    pub counters_restarted: bool,
    /// Насколько счётчики снимков могли быть старше своего `boottime_ns`, мс (наибольшая по трём снимкам давность): ПК-инструмент
    /// по нему ограничивает окно сверки. 0 — счётчики читались без отставания статуса.
    pub counters_max_age_ms: u64,
    /// К чему привязаны снимки (для читателя отчёта).
    pub binding: &'static str,
}

/// Как привязаны снимки к окну записи (см. описание модуля).
const BINDING: &str = "before: тик нажатия Record (до границы записи); at_stop: тик перед нажатием Stop; after: тик \
                       сохранения файла (хвост стопа учтён); boottime_ns: CLOCK_BOOTTIME в момент тика, счётчики из \
                       последнего статуса рендера (отстаёт не более counters_max_age_ms раздела); active: шумодав работал (режим не off); \
                       zoom_plan_present: проба плана зума отдала показание (иначе zoom_plan_switches = null: значения нет, не 0)";

impl DenoiserReport {
    /// Раздел отчёта по трём снимкам записи.
    pub fn of(window: &DenoiserWindow) -> Self {
        let any_active = window.before.active || window.at_stop.active || window.after.active;
        let (delta, restarted_to_after) = window.after.counters.since(&window.before.counters);
        let (delta_until_stop, restarted_to_stop) = window.at_stop.counters.since(&window.before.counters);
        Self {
            presence: if any_active {
                DenoiserPresence::Active
            } else {
                DenoiserPresence::NoDenoiser
            },
            before: window.before,
            at_stop: window.at_stop,
            after: window.after,
            delta,
            delta_until_stop,
            counters_restarted: restarted_to_after || restarted_to_stop,
            counters_max_age_ms: window
                .before
                .counters_max_age_ms
                .max(window.at_stop.counters_max_age_ms)
                .max(window.after.counters_max_age_ms),
            binding: BINDING,
        }
    }
}

#[cfg(test)]
#[path = "video_budget_denoiser_tests.rs"]
mod tests;
