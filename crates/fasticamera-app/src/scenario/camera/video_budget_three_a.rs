//! Счётчики автоматики 3A (экспозиция, белое, фокус) за окно записи сценария `video-budget` (план `flight-recorder`,
//! сессия 05, критерий выхода 1: «счётчики из журнала сходятся с прежними счётчиками диагностики»). Устроен так же,
//! как разделы `stabilizer` (сессия 03) и `denoiser` (сессия 04): три снимка за запись и разности между ними.
//!
//! Слои журнала `exposure`, `white`, `focus` пишут записи по каждому замеру, кадру и запросу, а прежняя диагностика
//! считает то же накопительными счётчиками. Модуль снимает эти счётчики на нажатии `Record`, перед `Stop` и на
//! сохранении файла, чтобы ПК-скрипт сверил число записей журнала с прежними числами. Имена полей совпадают с именами
//! у источника и с вердиктами журнала (`accepted`, `rejected_stale`, …): сверка идёт по имени.
//!
//! # Пять источников — пять сроков жизни
//! Счётчики 3A живут в разных местах, и у каждого места свой срок жизни и своя давность, поэтому признак перезапуска и
//! давность считаются ПО ИСТОЧНИКУ, а не одним числом на раздел:
//! * `auto_exposure`, `statistics` — исполнитель нашего AE и расписание статистики на потоке рендера
//!   (`ViewfinderDiagnostics`), «за сессию показа камеры»: обнуляются при пересоздании сессии (смена камеры);
//! * `white_render` — диагностика белого на потоке рендера (та же сессия показа);
//! * `engine`, `white_engine` — движок камеры (`CameraStatus.three_a`): живёт, пока живёт движок;
//! * `android` — счётчики бэкенда камеры (`BackendDiagnostics`): живут весь процесс, читаются прямо из атомиков.
//!
//! # Счётчик, которого нет
//! `auto_exposure` и `statistics` — `Option`: пока наш AE не включён (вендорский AE в композиции), диагностики AE на
//! потоке рендера нет. Тогда значения НЕТ (в JSON `null`), а не 0. Отсутствующее значение не участвует ни в разности
//! (разность с ним тоже `null`), ни в признаке перезапуска, как `zoom_plan_switches` у шумодава.
//!
//! # Состояние, а не счётчики
//! `state` (частота замера `metering_every_n_frames`, действующее белое и слежение) лежит в снимке для читателя, но в
//! разности не участвует: частота замера теперь меняется на ходу (FR39), и её значение на каждом снимке — факт.
//!
//! # Где лежит раздел
//! Раздел НЕ входит в строку результата `video-budget`: полный он занимает ~9 КБ, а отчёт ограничен 32 КиБ
//! (`MAX_PARTED_JSON_BYTES`) и уже стоит у предела. Он уходит отдельной стадией `detail_three_a` перед результатом
//! ([`ThreeAReport::detail_items`], печать скрипта — строки `FASTICAMERA_DETAIL`, см. `scenario/camera/detail.rs`).
//!
//! # Давность
//! Рендер-счётчики берутся из ПОСЛЕДНЕГО статуса рендера (отстаёт до периода опроса диагностики), счётчики бэкенда
//! читаются в момент тика, а давность снимка статуса движка не измеряется (`null`): движок публикует его по мере
//! своих событий. Поэтому разность `delta` может на несколько кадров отличаться от подсчёта журнала по границам
//! `record_start`/`record_stop`; сверять надо с запасом на это окно.

use std::time::Duration;

use camera_android::DiagnosticsSnapshot;
use camera_contract::white::HeldWhite;
use camera_core::three_a_status::{ThreeACounters, ThreeAStatus};
use camera_core::white::WhiteFollowState;
use render_loop::viewfinder::{AutoExposureCounters, StatisticsDiagnostics, WhiteBalanceDiagnostics};
use serde::Serialize;

use crate::clock_offset::SystemClocks;

/// Объявляет группу накопительных счётчиков: структуру из `u64`-полей и разность `since` с признаком перезапуска.
///
/// Вариант `from <Источник>` дополнительно даёт `from_source`, который разбирает источник ИСЧЕРПЫВАЮЩЕЙ
/// деструктуризацией (без `..`): новое поле в источнике не соберётся, пока его не добавят сюда, и сверка по журналу не
/// потеряет новый счётчик молча.
macro_rules! counter_group {
    // Внутренняя ветка: структура из `u64`-полей и разность `since`.
    (@group $(#[$group_doc:meta])* $name:ident { $($field:ident),+ }) => {
        $(#[$group_doc])*
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
        pub struct $name {
            $(
                #[doc = concat!("Счётчик `", stringify!($field), "` (смысл — как у источника).")]
                pub $field: u64,
            )+
        }

        impl $name {
            /// Все счётчики группы равны `value` (худший случай размера отчёта в тестах).
            #[cfg(test)]
            pub fn filled(value: u64) -> Self {
                Self { $($field: value),+ }
            }

            /// Разность `self - earlier` и признак «хоть один счётчик стал меньше»: так видно перезапуск источника
            /// внутри окна. Разность насыщающая: отчёт не паникует и не пишет отрицательных кадров.
            pub fn since(&self, earlier: &Self) -> (Self, bool) {
                let restarted = false $(|| self.$field < earlier.$field)+;
                let delta = Self { $($field: self.$field.saturating_sub(earlier.$field)),+ };
                (delta, restarted)
            }
        }
    };
    // Группа, у которой есть исходная структура: плюс исчерпывающий разбор источника.
    (
        $(#[$group_doc:meta])*
        $name:ident from $source:path { $($field:ident),+ $(,)? }
    ) => {
        counter_group!(@group $(#[$group_doc])* $name { $($field),+ });

        impl $name {
            /// Счётчики источника. Деструктуризация без `..`: новое поле источника сюда не пройдёт молча.
            pub fn from_source(source: &$source) -> Self {
                let $source { $($field),+ } = *source;
                Self { $($field),+ }
            }
        }
    };
    // Группа, которую собирают вручную (источник — не только счётчики).
    (
        $(#[$group_doc:meta])*
        $name:ident { $($field:ident),+ $(,)? }
    ) => {
        counter_group!(@group $(#[$group_doc])* $name { $($field),+ });
    };
}

counter_group! {
    /// Решения нашего AE на потоке рендера (`AutoExposureCounters`): имена и смысл полей — у источника, имена
    /// вердиктов `ae_metering` в журнале — те же.
    AutoExposureTotals from AutoExposureCounters {
        accepted,
        failed,
        rejected_foreign_area,
        rejected_stale,
        ignored_manual,
        ignored_holding,
        skipped_no_paired_exposure,
        skipped_no_exposure_stamp,
        skipped_meter_busy,
        skipped_area_unavailable,
        statistics_stale,
        proposals_published,
        cold_start_statistics_frames,
        frames_with_residual_gain,
        frames_ready_by_carried_exposure,
        preflash_samples_published,
        preflash_not_computable,
        measurements_withheld_for_led_light,
        scene_references_taken,
        scene_changes_confirmed,
        point_obsolete_published,
    }
}

counter_group! {
    /// Расписание статистики кадра (`StatisticsDiagnostics`): сколько кадров включили стадию и сколько пропустили по
    /// периоду. Сам период (`every_n_frames`) — состояние, а не счётчик, он лежит в `state`.
    StatisticsTotals {
        requested,
        skipped_by_period,
    }
}

counter_group! {
    /// Диагностика белого на потоке рендера (`WhiteBalanceDiagnostics`).
    WhiteRenderTotals {
        answers_published,
        answers_signal_not_bound,
        source_replies_dropped,
        unconvertible_targets,
        hidden_frames_cold_start,
        cold_start_forced,
        frames_without_directive,
    }
}

counter_group! {
    /// Счётчики автоматики в движке камеры (`ThreeACounters`).
    EngineTotals from ThreeACounters {
        focus_triggers_sent,
        focus_trigger_failures,
        focus_timeouts,
        brackets_submitted,
        brackets_completed,
        bracket_failures,
        results_with_unknown_origin,
        results_observed,
        results_with_hal_ae_active,
        ae_foreign_camera_proposals_rejected,
        points_released,
        point_obsolete_ignored,
    }
}

counter_group! {
    /// Счётчики белого в движке: чужие ответы (`WhiteStatus.stale_answers`) и вопросы слежения (`WhiteFollowStatus`).
    WhiteEngineTotals {
        stale_answers,
        follow_asked,
        follow_moved,
    }
}

counter_group! {
    /// Счётчики бэкенда камеры про результаты кадров и метки запросов (`DiagnosticsSnapshot`): по ним видно, дошла ли
    /// до результата метка экспозиции (`ae_request` и `exposure_frame` журнала).
    AndroidTotals {
        results_without_request_context,
        results_with_unregistered_request,
        evicted_request_origins,
        lost_exposure_stamps,
        evicted_repeating_stamps,
        results_of_replaced_repeating,
    }
}

impl StatisticsTotals {
    /// Счётчики расписания статистики без периода (период уходит в состояние).
    fn of(diagnostics: &StatisticsDiagnostics) -> Self {
        Self {
            requested: diagnostics.requested,
            skipped_by_period: diagnostics.skipped_by_period,
        }
    }
}

impl WhiteRenderTotals {
    /// Счётчики диагностики белого на рендере. Поля, которые не счётчики (применённая белая, цель, заявка), в раздел
    /// не идут: они пишутся в журнал слоя `white`.
    fn of(diagnostics: &WhiteBalanceDiagnostics) -> Self {
        Self {
            answers_published: diagnostics.answers_published,
            answers_signal_not_bound: diagnostics.answers_signal_not_bound,
            source_replies_dropped: diagnostics.source_replies_dropped,
            unconvertible_targets: diagnostics.unconvertible_targets,
            hidden_frames_cold_start: diagnostics.hidden_frames_cold_start,
            cold_start_forced: diagnostics.cold_start_forced,
            frames_without_directive: diagnostics.frames_without_directive,
        }
    }
}

impl AndroidTotals {
    /// Счётчики метки экспозиции из снимка диагностики бэкенда.
    fn of(snapshot: &DiagnosticsSnapshot) -> Self {
        Self {
            results_without_request_context: snapshot.results_without_request_context,
            results_with_unregistered_request: snapshot.results_with_unregistered_request,
            evicted_request_origins: snapshot.evicted_request_origins,
            lost_exposure_stamps: snapshot.lost_exposure_stamps,
            evicted_repeating_stamps: snapshot.evicted_repeating_stamps,
            results_of_replaced_repeating: snapshot.results_of_replaced_repeating,
        }
    }
}

/// Все группы счётчиков 3A на одном тике: общий вид снимка, показания и разности.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ThreeATotals {
    /// Решения нашего AE; `None` — диагностики AE на потоке рендера нет (вендорский AE в композиции).
    pub auto_exposure: Option<AutoExposureTotals>,
    /// Расписание статистики; `None` — потребителей статистики нет, диагностики тоже.
    pub statistics: Option<StatisticsTotals>,
    /// Диагностика белого на рендере.
    pub white_render: WhiteRenderTotals,
    /// Счётчики автоматики в движке.
    pub engine: EngineTotals,
    /// Счётчики белого в движке.
    pub white_engine: WhiteEngineTotals,
    /// Счётчики бэкенда камеры.
    pub android: AndroidTotals,
}

/// Какие источники перезапускались внутри окна: у каждого свой срок жизни, поэтому признак по источнику.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct ThreeARestarts {
    /// Сессия показа пересоздана: счётчики нашего AE стали меньше.
    pub render_auto_exposure: bool,
    /// Счётчики расписания статистики стали меньше.
    pub render_statistics: bool,
    /// Счётчики белого на рендере стали меньше.
    pub render_white: bool,
    /// Счётчики движка (автоматика и белое) стали меньше: движок перезапущен.
    pub engine: bool,
    /// Счётчики бэкенда камеры стали меньше (в одном процессе в норме не бывает).
    pub android: bool,
}

impl ThreeARestarts {
    /// Объединение двух признаков: перезапуск зафиксирован, если он был на любой из двух разностей отчёта.
    fn merged_with(self, other: Self) -> Self {
        Self {
            render_auto_exposure: self.render_auto_exposure || other.render_auto_exposure,
            render_statistics: self.render_statistics || other.render_statistics,
            render_white: self.render_white || other.render_white,
            engine: self.engine || other.engine,
            android: self.android || other.android,
        }
    }
}

/// Разность `now - earlier` по `Option`-группе: нет значения в любом из снимков — нет и разности, и перезапуска.
fn optional_since<T>(now: Option<T>, earlier: Option<T>, since: impl FnOnce(&T, &T) -> (T, bool)) -> (Option<T>, bool) {
    match (now, earlier) {
        (Some(now), Some(earlier)) => {
            let (delta, restarted) = since(&now, &earlier);
            (Some(delta), restarted)
        }
        _ => (None, false),
    }
}

impl ThreeATotals {
    /// Разность `self - earlier` и признаки перезапуска по источникам.
    pub fn since(&self, earlier: &Self) -> (Self, ThreeARestarts) {
        let (auto_exposure, ae_restarted) =
            optional_since(self.auto_exposure, earlier.auto_exposure, AutoExposureTotals::since);
        let (statistics, statistics_restarted) =
            optional_since(self.statistics, earlier.statistics, StatisticsTotals::since);
        let (white_render, white_restarted) = self.white_render.since(&earlier.white_render);
        let (engine, engine_restarted) = self.engine.since(&earlier.engine);
        let (white_engine, white_engine_restarted) = self.white_engine.since(&earlier.white_engine);
        let (android, android_restarted) = self.android.since(&earlier.android);
        let delta = Self {
            auto_exposure,
            statistics,
            white_render,
            engine,
            white_engine,
            android,
        };
        let restarts = ThreeARestarts {
            render_auto_exposure: ae_restarted,
            render_statistics: statistics_restarted,
            render_white: white_restarted,
            engine: engine_restarted || white_engine_restarted,
            android: android_restarted,
        };
        (delta, restarts)
    }
}

/// Состояние автоматики на тике: не счётчики, в разности не участвует (см. описание модуля).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ThreeAState {
    /// Действующая частота замера автоматики, кадров (`StatisticsDiagnostics::every_n_frames`; меняется на ходу, FR39).
    /// `None` — расписания статистики нет.
    pub metering_every_n_frames: Option<u32>,
    /// Действующая белая и кто её поставил (телефон, рука, запасная).
    pub white_held: HeldWhite,
    /// Что делает слежение за белым («Auto»).
    pub white_follow: WhiteFollowState,
}

impl Default for ThreeAState {
    /// «Движок ещё ничего не сообщил»: состояние начального снимка движка.
    fn default() -> Self {
        Self::of_engine(&ThreeAStatus::initial(), None)
    }
}

impl ThreeAState {
    /// Состояние по статусу движка и расписанию статистики рендера.
    fn of_engine(status: &ThreeAStatus, statistics: Option<&StatisticsDiagnostics>) -> Self {
        Self {
            metering_every_n_frames: statistics.map(|schedule| schedule.every_n_frames),
            white_held: status.white.held,
            white_follow: status.white.follow.state,
        }
    }
}

/// Что рендер, движок и бэкенд сообщили о 3A на одном тике (кладётся в `MeasureObs`).
///
/// Собирается в два приёма: [`Self::of_render`] — из статуса рендера (как остальные показания `MeasureObs`),
/// [`Self::with_backend`] — добавка движка и бэкенда камеры, которых в статусе рендера нет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThreeAReading {
    /// Счётчики всех источников.
    pub totals: ThreeATotals,
    /// Состояние автоматики.
    pub state: ThreeAState,
    /// Насколько рендер-счётчики могут быть старше «сейчас», мс: период опроса диагностики рендера.
    pub render_max_age_ms: u64,
}

impl Default for ThreeAReading {
    /// «Ничего не сообщали»: нулевые счётчики, начальное состояние.
    fn default() -> Self {
        Self {
            totals: ThreeATotals::default(),
            state: ThreeAState::default(),
            render_max_age_ms: 0,
        }
    }
}

impl ThreeAReading {
    /// Рендерная часть показания: диагностика нашего AE (если включён), расписание статистики и диагностика белого.
    /// `diagnostics_poll_interval` — период опроса диагностики рендера: так давно, самое большее, обновлялись счётчики.
    pub fn of_render(
        auto_exposure: Option<&AutoExposureCounters>,
        statistics: Option<&StatisticsDiagnostics>,
        white: &WhiteBalanceDiagnostics,
        diagnostics_poll_interval: Duration,
    ) -> Self {
        let defaults = Self::default();
        Self {
            totals: ThreeATotals {
                auto_exposure: auto_exposure.map(AutoExposureTotals::from_source),
                statistics: statistics.map(StatisticsTotals::of),
                white_render: WhiteRenderTotals::of(white),
                ..defaults.totals
            },
            state: ThreeAState {
                metering_every_n_frames: statistics.map(|schedule| schedule.every_n_frames),
                ..defaults.state
            },
            render_max_age_ms: u64::try_from(diagnostics_poll_interval.as_millis()).unwrap_or(u64::MAX),
        }
    }

    /// Добавка движка и бэкенда камеры к рендерной части. Рендерные счётчики и частота замера не трогаются.
    pub fn with_backend(self, engine: &ThreeAStatus, backend: &DiagnosticsSnapshot) -> Self {
        Self {
            totals: ThreeATotals {
                engine: EngineTotals::from_source(&engine.counters),
                white_engine: WhiteEngineTotals {
                    stale_answers: engine.white.stale_answers,
                    follow_asked: engine.white.follow.asked,
                    follow_moved: engine.white.follow.moved,
                },
                android: AndroidTotals::of(backend),
                ..self.totals
            },
            state: ThreeAState {
                white_held: engine.white.held,
                white_follow: engine.white.follow.state,
                ..self.state
            },
            ..self
        }
    }
}

/// Один снимок: показание и время тика по `CLOCK_BOOTTIME`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct ThreeASnapshot {
    /// Момент тика сценария, `CLOCK_BOOTTIME`, нс (те же часы, что у журнала). `None` — часы не прочитались.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boottime_ns: Option<i64>,
    /// Счётчики всех источников на этом тике.
    #[serde(flatten)]
    pub totals: ThreeATotals,
    /// Состояние автоматики на этом тике.
    pub state: ThreeAState,
    /// Давность рендер-счётчиков тика, самое большее, мс (в отчёт уходит отдельным полем раздела).
    #[serde(skip)]
    pub render_max_age_ms: u64,
}

impl ThreeASnapshot {
    /// Снимок «сейчас»: показание и текущее `CLOCK_BOOTTIME`.
    pub fn take(reading: ThreeAReading) -> Self {
        Self::at(reading, SystemClocks::now_boottime().ok().map(|time| time.as_nanos()))
    }

    /// Снимок с заданным временем (для проверок и для `take`).
    pub fn at(reading: ThreeAReading, boottime_ns: Option<i64>) -> Self {
        Self {
            boottime_ns,
            totals: reading.totals,
            state: reading.state,
            render_max_age_ms: reading.render_max_age_ms,
        }
    }
}

/// Три снимка одной записи (кладутся в `RecordingMeasurement`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ThreeAWindow {
    /// Тик нажатия `Record`.
    pub before: ThreeASnapshot,
    /// Тик перед нажатием `Stop`.
    pub at_stop: ThreeASnapshot,
    /// Тик сохранения файла.
    pub after: ThreeASnapshot,
}

/// Копилка снимков шага записи: нажатие и остановка снимаются по ходу, итог собирается при сохранении файла.
#[derive(Debug, Default)]
pub struct ThreeAWindowRecorder {
    before: Option<ThreeASnapshot>,
    at_stop: Option<ThreeASnapshot>,
}

impl ThreeAWindowRecorder {
    /// Снимок на тике нажатия `Record`.
    pub fn note_record_pressed(&mut self, snapshot: ThreeASnapshot) {
        self.before = Some(snapshot);
    }

    /// Снимок на тике перед нажатием `Stop`.
    pub fn note_stop_due(&mut self, snapshot: ThreeASnapshot) {
        self.at_stop = Some(snapshot);
    }

    /// Итог при сохранении файла. `None` — нажатие или остановка не снимались (внутренняя ошибка шага: он по этой
    /// причине не принимает запись, а не пишет отчёт без окна).
    pub fn finish(&mut self, after: ThreeASnapshot) -> Option<ThreeAWindow> {
        Some(ThreeAWindow {
            before: self.before.take()?,
            at_stop: self.at_stop.take()?,
            after,
        })
    }
}

/// Был ли в этом прогоне наш AE (диагностика AE на рендере).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreeAPresence {
    /// Диагностика нашего AE была на каком-то из снимков: его счётчики осмысленны.
    OwnAutoExposure,
    /// Нашего AE не было ни на одном снимке (вендорский AE): `auto_exposure` и `statistics` — `null`, сверять нечем;
    /// счётчики движка, белого и бэкенда от него не зависят и остаются осмысленными.
    NoOwnAutoExposure,
}

/// Давность счётчиков по источникам, мс; `None` — не измеряется.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ThreeAMaxAge {
    /// Рендер (`auto_exposure`, `statistics`, `white_render`): период опроса диагностики рендера.
    pub render: u64,
    /// Движок (`engine`, `white_engine`): снимок статуса публикуется по событиям движка, давность не измеряется.
    pub engine: Option<u64>,
    /// Бэкенд камеры (`android`): атомики читаются в момент тика.
    pub android: u64,
}

/// Раздел `three_a` отчёта `video-budget`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ThreeAReport {
    /// Был ли наш AE.
    pub presence: ThreeAPresence,
    /// Снимок на нажатии `Record`.
    pub before: ThreeASnapshot,
    /// Снимок перед нажатием `Stop`.
    pub at_stop: ThreeASnapshot,
    /// Снимок на сохранении файла.
    pub after: ThreeASnapshot,
    /// Разность `after - before`: сколько событий каждого вида набралось за окно записи.
    pub delta: ThreeATotals,
    /// Разность `at_stop - before`: то же до нажатия остановки (без хвоста стопа).
    pub delta_until_stop: ThreeATotals,
    /// Какие источники перезапускались внутри окна (их разности занижены).
    pub counters_restarted: ThreeARestarts,
    /// Давность счётчиков по источникам: по ней ПК-инструмент ограничивает окно сверки.
    pub counters_max_age_ms: ThreeAMaxAge,
    /// К чему привязаны снимки (для читателя отчёта).
    pub binding: &'static str,
}

/// Как привязаны снимки к окну записи (см. описание модуля).
const BINDING: &str = "before: тик нажатия Record (до границы записи); at_stop: тик перед нажатием Stop; after: тик \
                       сохранения файла (хвост стопа учтён); boottime_ns: CLOCK_BOOTTIME в момент тика;                        auto_exposure/statistics/white_render — из последнего статуса рендера (отстают не более \
                       counters_max_age_ms.render), null — нашего AE на рендере нет (значения нет, не 0); \
                       engine/white_engine — из снимка статуса движка; android — атомики бэкенда на момент тика; \
                       state — состояние, а не счётчики, в delta не входит";

impl ThreeAReport {
    /// Раздел отчёта по трём снимкам записи.
    pub fn of(window: &ThreeAWindow) -> Self {
        let own_ae = [window.before, window.at_stop, window.after]
            .iter()
            .any(|snapshot| snapshot.totals.auto_exposure.is_some());
        let (delta, restarted_to_after) = window.after.totals.since(&window.before.totals);
        let (delta_until_stop, restarted_to_stop) = window.at_stop.totals.since(&window.before.totals);
        Self {
            presence: if own_ae {
                ThreeAPresence::OwnAutoExposure
            } else {
                ThreeAPresence::NoOwnAutoExposure
            },
            before: window.before,
            at_stop: window.at_stop,
            after: window.after,
            delta,
            delta_until_stop,
            counters_restarted: restarted_to_after.merged_with(restarted_to_stop),
            counters_max_age_ms: ThreeAMaxAge {
                render: window
                    .before
                    .render_max_age_ms
                    .max(window.at_stop.render_max_age_ms)
                    .max(window.after.render_max_age_ms),
                engine: None,
                android: 0,
            },
            binding: BINDING,
        }
    }
}

/// Стадия подробностей, в которую уходит раздел (`FASTICAMERA_DETAIL`, `scenario/camera/detail.rs`).
pub const DETAIL_STAGE: &str = "detail_three_a";

impl ThreeAReport {
    /// Раздел элементами для стадии подробностей: первый элемент несёт мелкие поля (`presence`, `counters_restarted`,
    /// `counters_max_age_ms`, `binding`), каждое из пяти крупных (`before`, `at_stop`, `after`, `delta`,
    /// `delta_until_stop`) идёт отдельным элементом. Объединение всех элементов по ключам верхнего уровня даёт ровно
    /// JSON раздела; элемент заведомо меньше бюджета строки (проверено тестом на худшем случае).
    pub fn detail_items(&self) -> Vec<serde_json::Value> {
        const BIG_KEYS: [&str; 5] = ["before", "at_stop", "after", "delta", "delta_until_stop"];
        let serde_json::Value::Object(mut whole) = super::detail::to_value(self) else {
            return vec![super::detail::to_value(self)];
        };
        let mut items = Vec::with_capacity(BIG_KEYS.len() + 1);
        let mut big_items = Vec::with_capacity(BIG_KEYS.len());
        for key in BIG_KEYS {
            if let Some(value) = whole.remove(key) {
                let mut single = serde_json::Map::new();
                single.insert(key.to_owned(), value);
                big_items.push(serde_json::Value::Object(single));
            }
        }
        items.push(serde_json::Value::Object(whole));
        items.extend(big_items);
        items
    }
}

#[cfg(test)]
#[path = "video_budget_three_a_tests.rs"]
mod tests;
