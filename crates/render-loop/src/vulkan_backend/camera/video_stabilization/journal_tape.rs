//! Лента журнала стабилизатора: все записи слоя «Stabilization & Gyro» одного экземпляра `StabilizerCore`.
//!
//! # Кто чем владеет
//! * Состояние стабилизатора рождается в `StabilizerCore`, поэтому записи отдаёт он сам (правило плана 7), а эта
//!   лента — его журнальная половина: номер экземпляра, курсор сырых отсчётов гироскопа, таблица «кадр → ключ
//!   журнала», кэш «слой включён» на кадр. Логики стабилизации здесь нет.
//! * Записи собирают подмодули: `input` (`stab_input`), `output` (`stab_frame`, `stab_grid`), `labels` (словари).
//!
//! # Инварианты
//! 1. Журнал только наблюдает (E10): ни один метод ленты не возвращает значения, от которого зависит решение
//!    стабилизатора. Исключение одно и явное: [`StabilizerJournalTape::recall_frame`] отдаёт ключ кадра только
//!    ради записей журнала.
//! 2. Слой выключен — ноль работы (E13): активность спрашивается ОДИН раз на кадр ([`Self::begin_frame`]), записи
//!    собираются внутри замыканий приёмника, а долгая память, поправка, сетка и копии отсчётов не считаются.
//! 3. Каждый сырой отсчёт гироскопа пишется РОВНО один раз: по курсору времени «последний записанный». Курсор
//!    переживает смену кольца: оба кольца — один датчик на одной шкале времени.
//! 4. `gyro_hwm_ns` («высокая вода») = время последнего отсчёта, поданного стабилизатору. Курсор записи и высокая
//!    вода — одно число, потому что пишутся именно те отсчёты, что ушли в стабилизатор (одно чтение кольца на кадр).
//!    Отдельная отметка «доставлено» (`SharedGyroCursor::note_delivered`) двигается и при выключенном слое: по ней
//!    запись-вход `sensor_delivery` (E143) называет, до какой метки прочитан гироскоп.
//! 5. Во время RAW-сцены хозяин сырых отсчётов — файлы сцены (E80): курсор и высокая вода идут как обычно, а сами
//!    отсчёты в журнал не пишутся ([`GyroSamplesJournaling::KeptInSceneFiles`]).

mod input;
mod labels;
mod output;
mod sensor_delivery;

use std::collections::VecDeque;

use frame_journal::record::{
    EventRecord, FrameDiscardCause, FrameDiscardPlace, FrameLostReason, GYRO_SAMPLES_PER_RECORD,
    GyroSample as JournalGyroSample, GyroSamplesRecord, StabConfigReason, StabConfigRecord, StabControlOp,
    StabControlRecord, StabMode, StabSpecJson, StabilizationCause, StabilizationRecord,
};
use frame_journal::{JournalLayer, JournalSink};
use shell_contract::motion::GyroSample;
use video_stabilization::{ALGORITHM_VERSION, StabilizerConfig, VideoOrientationHint};

pub(super) use self::input::{InputFacts, TimingSource};
use self::labels::orientation_label;
pub(super) use self::labels::{degraded_cause_of, mode_label};
pub(super) use self::output::{OutputFacts, OutputOutcome};
use super::StabilizerFrameMeta;
use crate::vulkan_backend::camera::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
use crate::vulkan_backend::camera::look_ahead::QueuedFrameKey;

/// Длительность в нс для записи (насыщение вместо паники).
pub(super) fn duration_ns(duration: std::time::Duration) -> i64 {
    i64::try_from(duration.as_nanos()).unwrap_or(i64::MAX)
}

/// Ключ кадра в журнале: он же связывает записи стабилизатора с `video_step`, `camera_frame` и сводками шейдеров.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameKey {
    pub(super) seq: u64,
    pub(super) sensor_ns: i64,
}

impl FrameKey {
    /// Ключ кадра по его паспорту.
    pub(super) fn of(meta: &StabilizerFrameMeta) -> Self {
        Self {
            seq: meta.sequence.0,
            sensor_ns: meta.sensor_timestamp.as_nanos(),
        }
    }
}

/// Кто хранит сырые отсчёты гироскопа: журнал (обычно) или файлы RAW-сцены (E80, E47: у каждого входа один хозяин).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(in crate::vulkan_backend::camera) enum GyroSamplesJournaling {
    /// Отсчёты пишет слой «Stabilization & Gyro» (правило E27: каждый отсчёт ровно один раз).
    #[default]
    Written,
    /// Идёт RAW-сцена: отсчёты лежат в файлах сцены, журнал их не пишет. Отметка «до какого отсчёта прочитал»
    /// (`gyro_hwm`) двигается как обычно: это вход алгоритма, а не отсчёт.
    KeptInSceneFiles,
}

/// Что журнал хочет от стабилизатора на текущем кадре. Снимается один раз на кадр.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JournalActivity {
    /// Журнал выключен: ни работы, ни записей.
    Off,
    /// Идёт журнал, слой выключен: только события основы (E31) и таблица ключей кадров.
    BaseOnly,
    /// Слой «Stabilization & Gyro» включён.
    WithLayer,
}

/// Журнальная половина экземпляра стабилизатора. Без приёмника (`Default`) — пустышка.
#[derive(Debug)]
pub(super) struct StabilizerJournalTape {
    sink: JournalSink,
    instance: StabilizerInstance,
    mode: StabMode,
    activity: JournalActivity,
    /// Время последнего отсчёта гироскопа, поданного стабилизатору (он же курсор записи сырых отсчётов).
    gyro_cursor: SharedGyroCursor,
    /// Ключи кадров, ждущих выхода из look-ahead: `frame_id → (seq, sensor_ns)`. Нужна, потому что выходной кадр —
    /// не тот, что подан последним, а его паспорт к моменту выхода уже не в руках стабилизатора.
    frame_keys: VecDeque<(u64, FrameKey)>,
    frame_keys_capacity: usize,
    /// Кто сейчас хранит сырые отсчёты гироскопа.
    gyro_samples: GyroSamplesJournaling,
}

impl Default for StabilizerJournalTape {
    fn default() -> Self {
        Self::attached(
            JournalSink::disabled(),
            StabilizerInstance::default(),
            SharedGyroCursor::default(),
            StabMode::Off,
            0,
        )
    }
}

impl StabilizerJournalTape {
    /// Лента экземпляра `instance` с приёмником `sink`. `frame_keys_capacity` — сколько кадров помнить (глубина
    /// look-ahead и запас на кадры в полёте, как у таблицы окон кадров).
    pub(super) fn attached(
        sink: JournalSink,
        instance: StabilizerInstance,
        gyro_cursor: SharedGyroCursor,
        mode: StabMode,
        frame_keys_capacity: usize,
    ) -> Self {
        Self {
            sink,
            instance,
            mode,
            activity: JournalActivity::Off,
            gyro_cursor,
            frame_keys: VecDeque::with_capacity(frame_keys_capacity),
            frame_keys_capacity,
            gyro_samples: GyroSamplesJournaling::default(),
        }
    }

    /// Кто хранит сырые отсчёты гироскопа с этого момента. Идемпотентно: сессия ставит значение на каждом кадре, поэтому
    /// пересозданный стабилизатор не теряет состояние сцены.
    pub(super) fn set_gyro_samples_journaling(&mut self, journaling: GyroSamplesJournaling) {
        self.gyro_samples = journaling;
    }

    /// Начало подачи кадра: ЕДИНСТВЕННЫЙ вопрос к приёмнику на кадр. Дальше весь кадр работает по этому снимку.
    pub(super) fn begin_frame(&mut self) {
        self.activity = if self.sink.is_layer_active(JournalLayer::Stabilization) {
            JournalActivity::WithLayer
        } else if self.sink.is_base_active() {
            JournalActivity::BaseOnly
        } else {
            JournalActivity::Off
        };
    }

    /// Слой включён на этом кадре (снимок [`Self::begin_frame`]).
    pub(super) fn is_layer_active(&self) -> bool {
        self.activity == JournalActivity::WithLayer
    }

    /// Запоминает ключ поданного кадра до его выхода из look-ahead. Журнал выключен — ничего не делает.
    pub(super) fn remember_frame(&mut self, frame_id: u64, key: FrameKey) {
        if self.activity == JournalActivity::Off {
            return;
        }
        if self.frame_keys.len() >= self.frame_keys_capacity {
            let _ = self.frame_keys.pop_front();
        }
        self.frame_keys.push_back((frame_id, key));
    }

    /// Достаёт ключ выходного кадра и забывает его и все более старые (выходы идут строго по порядку).
    /// `None` — журнал был выключен, когда кадр подавали, или ключ вытеснен.
    pub(super) fn recall_frame(&mut self, frame_id: u64) -> Option<FrameKey> {
        let position = self.frame_keys.iter().position(|(id, _)| *id == frame_id)?;
        self.frame_keys.drain(..=position).next_back().map(|(_, key)| key)
    }

    /// Забывает все ключи (сброс стабилизатора: ждавшие кадры выхода уже не получат).
    pub(super) fn forget_frames(&mut self) {
        self.frame_keys.clear();
    }

    /// Пачка отсчётов гироскопа, ПОДАННАЯ стабилизатору: пишет в журнал те, которых там ещё нет (во время RAW-сцены —
    /// не пишет, только двигает курсор: [`GyroSamplesJournaling::KeptInSceneFiles`]).
    ///
    /// Окна соседних кадров перекрываются (запас назад 120 мс), поэтому один и тот же отсчёт приходит многократно;
    /// в журнал он попадает один раз — по курсору времени. Слой выключен — курсор не двигается и копий нет.
    pub(super) fn note_gyro_delivered(&mut self, samples: &[GyroSample]) {
        // Метка доставки (для `sensor_delivery`) двигается при любом включённом журнале, независимо от слоя (FR108);
        // отсчёты кольца идут по возрастанию времени, поэтому последний — самый свежий из поданных.
        if self.activity != JournalActivity::Off
            && let Some(last) = samples.last()
        {
            self.gyro_cursor.note_delivered(last.time.as_nanos());
        }
        if !self.is_layer_active() {
            return;
        }
        let mut pending = [BLANK_JOURNAL_SAMPLE; GYRO_SAMPLES_PER_RECORD];
        let mut pending_len = 0;
        for sample in samples {
            let time_ns = sample.time.as_nanos();
            if self
                .gyro_cursor
                .last_written_ns()
                .is_some_and(|cursor| time_ns <= cursor)
            {
                continue;
            }
            self.gyro_cursor.note_written(time_ns);
            if self.gyro_samples == GyroSamplesJournaling::KeptInSceneFiles {
                continue;
            }
            pending[pending_len] = JournalGyroSample {
                t_ns: time_ns,
                x: sample.velocity.x_rad_per_s,
                y: sample.velocity.y_rad_per_s,
                z: sample.velocity.z_rad_per_s,
            };
            pending_len += 1;
            if pending_len == GYRO_SAMPLES_PER_RECORD {
                self.emit_gyro_batch(&pending[..pending_len]);
                pending_len = 0;
            }
        }
        if pending_len > 0 {
            self.emit_gyro_batch(&pending[..pending_len]);
        }
    }

    fn emit_gyro_batch(&self, batch: &[JournalGyroSample]) {
        self.sink.emit_stabilization(|| {
            Ok(StabilizationRecord::GyroSamples(GyroSamplesRecord::from_samples(
                batch,
            )?))
        });
    }

    /// «Высокая вода»: время последнего отсчёта, поданного стабилизатору (только пока слой включён).
    pub(super) fn gyro_high_water_ns(&self) -> Option<i64> {
        self.gyro_cursor.last_written_ns()
    }

    /// Запись `stab_config`: настройки стабилизатора его собственной формой (E32). Редкая — аллокация допустима.
    pub(super) fn note_config(&self, reason: StabConfigReason, config: &StabilizerConfig) {
        let config = *config;
        self.sink.emit_stabilization_config(|| {
            let window = config.look_ahead_window();
            Ok(StabConfigRecord {
                instance: self.instance.number(),
                reason,
                algorithm_version: ALGORITHM_VERSION,
                mode: mode_label(config.settings().mode),
                look_ahead_frames: u32::try_from(window.max_frames).unwrap_or(u32::MAX),
                latency_budget_ns: i64::try_from(window.time_budget.as_nanos()).unwrap_or(i64::MAX),
                spec: StabSpecJson::from_serializable(&config.spec())?,
            })
        });
    }

    /// Запись `stab_control`: вызов, меняющий память стабилизатора. `before_frame_id` — перед подачей какого кадра.
    pub(super) fn note_control(
        &self,
        op: StabControlOp,
        orientation: Option<VideoOrientationHint>,
        before_frame_id: u64,
    ) {
        self.sink.emit_stabilization(|| {
            Ok(StabilizationRecord::StabControl(StabControlRecord {
                instance: self.instance.number(),
                op,
                orientation: orientation.map(orientation_label),
                before_frame_id,
            }))
        });
    }

    /// Событие основы «стабилизация деградировала» (E31): отдаётся в том же месте, где растёт счётчик
    /// `degraded_frames`, поэтому число событий равно росту счётчика. Ключа нет — событие без ключа.
    pub(super) fn note_degraded_frame(&self, cause: StabilizationCause, key: Option<FrameKey>) {
        super::super::journal::loss::emit_event(
            &self.sink,
            frame_journal::record::EventRecord::StabilizationDegradedAt {
                seq: key.map(|key| key.seq),
                sensor_ns: key.map(|key| key.sensor_ns),
                cause,
            },
        );
    }

    /// Кадр окна «взгляда вперёд» выброшен без шага видео (событие основы `frame_discarded`, место
    /// `stabilizer_look_ahead`). Пишется при любом включённом журнале, слой стабилизации не нужен.
    pub(super) fn note_frame_discarded(&self, frame: QueuedFrameKey, cause: FrameDiscardCause) {
        super::super::journal::loss::emit_event(
            &self.sink,
            EventRecord::frame_discarded(
                frame.seq,
                frame.sensor_ns,
                FrameDiscardPlace::StabilizerLookAhead,
                cause,
            ),
        );
    }

    /// Кадр вытеснен из окна «взгляда вперёд» переполнением: потеря `queue_overflow` с ключом кадра и местом. Место
    /// отличает её от переполнения очереди камеры: этот кадр стабилизатор уже видел, и входом порта потеря не служит.
    pub(super) fn note_frame_lost_by_overflow(&self, frame: QueuedFrameKey) {
        super::super::journal::loss::emit_event(
            &self.sink,
            EventRecord::FrameLost {
                reason: FrameLostReason::QueueOverflow,
                seq: Some(frame.seq),
                sensor_ns: Some(frame.sensor_ns),
                pts_ns: None,
                lost_frames: None,
                frame_number: None,
                place: Some(FrameDiscardPlace::StabilizerLookAhead),
            },
        );
    }

    /// Запись `stab_input`: вызывается ПОСЛЕ возврата `push_frame` (или раннего выхода). Слой выключен — `make`
    /// не вызывается (ни долгой памяти, ни сборки записи).
    pub(super) fn note_input<'a>(&self, make: impl FnOnce() -> InputFacts<'a>) {
        if !self.is_layer_active() {
            return;
        }
        self.sink
            .emit_stabilization(|| input::build_input_record(self.instance, self.gyro_high_water_ns(), &make()));
    }

    /// Записи выходного кадра: `stab_frame` и, если запрошена полная сетка, `stab_grid`. Слой выключен — ничего.
    pub(super) fn note_output<'a>(&self, make: impl FnOnce() -> OutputFacts<'a>) {
        if !self.is_layer_active() {
            return;
        }
        let facts = make();
        self.sink
            .emit_stabilization(|| Ok(output::build_frame_record(self.instance, self.mode, &facts)));
        if let Some(shader_grid) = facts.shader_grid.filter(|_| self.sink.wants_full_warp_grid()) {
            self.sink
                .emit_stabilization(|| output::build_grid_record(self.instance, &facts, shader_grid));
        }
    }
}

/// Пустой отсчёт для заготовки пачки (значения затираются до записи).
const BLANK_JOURNAL_SAMPLE: JournalGyroSample = JournalGyroSample {
    t_ns: 0,
    x: 0.0,
    y: 0.0,
    z: 0.0,
};
