//! Счётчики стабилизатора за окно записи сценария `video-budget` (план `flight-recorder`, сессия 03, критерий выхода 1).
//!
//! Журнал слоя `stabilization` пишет по записи на каждый кадр, а прежняя диагностика видеопути считает то же самое
//! накопительными счётчиками статуса рендера (`VideoProbeSinkDiagnostics`: кадры в деградированном виде, у предела
//! границы, у предела горизонта, без вертикали, с достроенными метаданными). Этот модуль снимает счётчики три раза
//! за запись и считает разности, чтобы ПК-скрипт мог сверить журнал с прежними числами.
//!
//! # К чему привязаны снимки
//! * `before` — тик, на котором сценарий нажал `Record` (до границы записи: граница старта ставится чуть позже);
//! * `at_stop` — тик, на котором выдержка записи кончилась и сценарий вот-вот нажмёт `Stop` (граница остановки
//!   близка к нему: хвост стопа ещё допишется);
//! * `after` — тик, на котором файл сохранён (хвост стопа уже учтён).
//!
//! Счётчики берутся из ПОСЛЕДНЕГО статуса рендера, который видел тик (статус публикуется с задержкой до ~250 мс), а
//! время `boottime_ns` — это `CLOCK_BOOTTIME` в момент самого тика сценария. Поэтому снимок привязан к границам
//! записи с точностью до периода публикации статуса, и разность `delta` может на несколько кадров отличаться от
//! подсчёта журнала по границам `record_start`/`record_stop`; сверять надо с запасом на это окно.
//!
//! Счётчики живут в стабилизаторе, который пересоздаётся (смена камеры, переоткрытие пути). Если у какого-то счётчика
//! `after` оказался меньше `before`, стабилизатор перезапускался внутри окна: разность считается насыщающе, а в
//! отчёте стоит `counters_restarted`.

use render_loop::viewfinder::VideoProbeSinkDiagnostics;
use serde::Serialize;

use crate::clock_offset::SystemClocks;

/// Накопительные счётчики стабилизатора из статуса рендера.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct StabilizerCounters {
    /// Кадры, выданные в деградированном безопасном виде (дыра гироскопа и тому подобное).
    pub degraded_frames: u64,
    /// Кадры с сеткой искажения, зажатой границей кадра.
    pub frames_at_bounds_limit: u64,
    /// Кадры, у которых выравнивание горизонта упёрлось в предел угла.
    pub frames_at_horizon_limit: u64,
    /// Кадры режима с горизонтом, у которых не было ни одного показания гравитации.
    pub frames_without_vertical_reference: u64,
    /// Кадры без парных метаданных захвата: время кадра достроено.
    pub frames_with_fallback_metadata: u64,
}

impl StabilizerCounters {
    /// Разность `self - earlier` и признак «хоть один счётчик стал меньше»: так видно перезапуск стабилизатора
    /// внутри окна. Разность насыщающая: отчёт не паникует и не пишет отрицательных кадров.
    pub fn since(&self, earlier: &Self) -> (Self, bool) {
        let restarted = self.degraded_frames < earlier.degraded_frames
            || self.frames_at_bounds_limit < earlier.frames_at_bounds_limit
            || self.frames_at_horizon_limit < earlier.frames_at_horizon_limit
            || self.frames_without_vertical_reference < earlier.frames_without_vertical_reference
            || self.frames_with_fallback_metadata < earlier.frames_with_fallback_metadata;
        let delta = Self {
            degraded_frames: self.degraded_frames.saturating_sub(earlier.degraded_frames),
            frames_at_bounds_limit: self
                .frames_at_bounds_limit
                .saturating_sub(earlier.frames_at_bounds_limit),
            frames_at_horizon_limit: self
                .frames_at_horizon_limit
                .saturating_sub(earlier.frames_at_horizon_limit),
            frames_without_vertical_reference: self
                .frames_without_vertical_reference
                .saturating_sub(earlier.frames_without_vertical_reference),
            frames_with_fallback_metadata: self
                .frames_with_fallback_metadata
                .saturating_sub(earlier.frames_with_fallback_metadata),
        };
        (delta, restarted)
    }
}

/// Что рендер сообщил о стабилизаторе на одном тике (кладётся в `MeasureObs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StabilizerReading {
    /// Живая видеостабилизация активна (режим `Off` и путь без стабилизатора — `false`).
    pub active: bool,
    /// Накопительные счётчики.
    pub counters: StabilizerCounters,
}

impl StabilizerReading {
    /// Показание по диагностике видеопути из статуса рендера.
    pub fn of(probe: &VideoProbeSinkDiagnostics) -> Self {
        let health = &probe.stabilizer_health;
        Self {
            active: probe.stabilization_active,
            counters: StabilizerCounters {
                degraded_frames: probe.stabilizer_degraded_frames,
                frames_at_bounds_limit: health.frames_at_bounds_limit(),
                frames_at_horizon_limit: health.frames_at_horizon_limit(),
                frames_without_vertical_reference: health.frames_without_vertical_reference(),
                frames_with_fallback_metadata: health.frames_with_fallback_metadata(),
            },
        }
    }
}

/// Один снимок: показание рендера и время тика по `CLOCK_BOOTTIME`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct StabilizerSnapshot {
    /// Момент тика сценария, `CLOCK_BOOTTIME`, нс (те же часы, что у журнала). `None` — часы не прочитались.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boottime_ns: Option<i64>,
    /// Стабилизатор был активен на этом тике.
    pub active: bool,
    /// Счётчики на этом тике.
    #[serde(flatten)]
    pub counters: StabilizerCounters,
}

impl StabilizerSnapshot {
    /// Снимок «сейчас»: показание рендера и текущее `CLOCK_BOOTTIME`.
    pub fn take(reading: StabilizerReading) -> Self {
        Self::at(reading, SystemClocks::now_boottime().ok().map(|time| time.as_nanos()))
    }

    /// Снимок с заданным временем (для проверок и для `take`).
    pub fn at(reading: StabilizerReading, boottime_ns: Option<i64>) -> Self {
        Self {
            boottime_ns,
            active: reading.active,
            counters: reading.counters,
        }
    }
}

/// Три снимка одной записи (кладутся в `RecordingMeasurement`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StabilizerWindow {
    /// Тик нажатия `Record`.
    pub before: StabilizerSnapshot,
    /// Тик перед нажатием `Stop`.
    pub at_stop: StabilizerSnapshot,
    /// Тик сохранения файла.
    pub after: StabilizerSnapshot,
}

/// Копилка снимков шага записи: нажатие и остановка снимаются по ходу, итог собирается при сохранении файла.
#[derive(Debug, Default)]
pub struct StabilizerWindowRecorder {
    before: Option<StabilizerSnapshot>,
    at_stop: Option<StabilizerSnapshot>,
}

impl StabilizerWindowRecorder {
    /// Снимок на тике нажатия `Record`.
    pub fn note_record_pressed(&mut self, snapshot: StabilizerSnapshot) {
        self.before = Some(snapshot);
    }

    /// Снимок на тике перед нажатием `Stop`.
    pub fn note_stop_due(&mut self, snapshot: StabilizerSnapshot) {
        self.at_stop = Some(snapshot);
    }

    /// Итог при сохранении файла. `None` — нажатие или остановка не снимались (внутренняя ошибка шага).
    pub fn finish(&mut self, after: StabilizerSnapshot) -> Option<StabilizerWindow> {
        Some(StabilizerWindow {
            before: self.before.take()?,
            at_stop: self.at_stop.take()?,
            after,
        })
    }
}

/// Есть ли стабилизатор в этом прогоне.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StabilizerPresence {
    /// Стабилизатор был активен на каком-то из снимков: счётчики осмысленны.
    Active,
    /// Стабилизатора не было ни на одном снимке (режим `Off` и тому подобное): разности нулевые, судить нечем.
    NoStabilizer,
}

/// Раздел `stabilizer` отчёта `video-budget`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct StabilizerReport {
    /// Был ли стабилизатор.
    pub presence: StabilizerPresence,
    /// Снимок на нажатии `Record`.
    pub before: StabilizerSnapshot,
    /// Снимок перед нажатием `Stop`.
    pub at_stop: StabilizerSnapshot,
    /// Снимок на сохранении файла.
    pub after: StabilizerSnapshot,
    /// Разность `after - before`: сколько кадров каждой причины набралось за окно записи.
    pub delta: StabilizerCounters,
    /// Разность `at_stop - before`: то же до нажатия остановки (без хвоста стопа).
    pub delta_until_stop: StabilizerCounters,
    /// Какой-то счётчик стал меньше: стабилизатор перезапускался внутри окна, разности занижены.
    pub counters_restarted: bool,
    /// К чему привязаны снимки (для читателя отчёта).
    pub binding: &'static str,
}

/// Как привязаны снимки к окну записи (см. описание модуля).
const BINDING: &str = "before: тик нажатия Record (до границы записи); at_stop: тик перед нажатием Stop; after: тик \
                       сохранения файла (хвост стопа учтён); boottime_ns: CLOCK_BOOTTIME в момент тика, счётчики из \
                       последнего статуса рендера (отстаёт до ~250 мс)";

impl StabilizerReport {
    /// Раздел отчёта по трём снимкам записи.
    pub fn of(window: &StabilizerWindow) -> Self {
        let any_active = window.before.active || window.at_stop.active || window.after.active;
        let (delta, restarted_to_after) = window.after.counters.since(&window.before.counters);
        let (delta_until_stop, restarted_to_stop) = window.at_stop.counters.since(&window.before.counters);
        Self {
            presence: if any_active {
                StabilizerPresence::Active
            } else {
                StabilizerPresence::NoStabilizer
            },
            before: window.before,
            at_stop: window.at_stop,
            after: window.after,
            delta,
            delta_until_stop,
            counters_restarted: restarted_to_after || restarted_to_stop,
            binding: BINDING,
        }
    }
}

#[cfg(test)]
#[path = "video_budget_stabilizer_tests.rs"]
mod tests;
