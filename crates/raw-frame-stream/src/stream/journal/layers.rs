//! Записи слоёв `exposure`, `white`, `focus` со стороны потока кадров (сессия 05): что камера сообщила в результате
//! опубликованного кадра. Пишутся рядом с `camera_frame`, по одной записи на слой.
//!
//! # Что и когда пишется
//! * `exposure_frame` — происхождение результата, номер повторяющегося запроса (FR40), эхо метки экспозиции,
//!   состояние AE и показание детектора мерцания HAL;
//! * `white_hint` — оценка баланса белого от HAL (усиления каналов, нейтральная точка). Наш баланс белого свой,
//!   подсказка нужна только для сверки;
//! * `focus_frame` — состояние AF, состояние линзы, дистанция фокуса и номер тапа, чей триггер породил кадр.
//!
//! Кадр без результата ([`FrameCaptureMeta::Missing`]) записей слоёв не даёт: причину его пустоты уже пишет
//! `camera_frame.missing_reason`, а выдумывать за камеру нечего.
//!
//! # Инварианты
//! 1. Записи слоя собираются только для включённых слоёв ([`LayerSet`], решается один раз на вызов хаба), поэтому
//!    выключенный слой не стоит ни вычислений, ни памяти (E13).
//! 2. Запись — готовое `Copy`-значение, собранное под замком хаба из паспорта кадра; приёмнику оно отдаётся после
//!    замка (см. `DeferredJournal`). Слой НЕ меняет `camera_frame` и счётчики потока (E10, E20).
//! 3. Ключи (`seq`, `sensor_ns`) те же, что у `camera_frame` того же кадра: связь явная, не арифметикой (E2).
//! 4. Мы пишем то, что вернула камера, без домысливания: пустое поле результата остаётся пустым.

use camera_contract::capabilities::Rational;
use camera_contract::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use camera_contract::frame_passport::{CaptureColorHints, FrameCaptureDetails};
use camera_contract::three_a::{AeState, AfState, LensState, RequestOrigin, SceneFlicker, ThreeAResultState};
use frame_journal::record::{
    AeStampEcho, AeStateReading, AfStateReading, ExposureFrameRecord, ExposureRecord, FocusFrameRecord, FocusRecord,
    LensStateReading, ResultOrigin, SceneFlickerReading, WhiteHintRecord, WhiteRecord,
};
use frame_journal::{JournalLayer, JournalSink, LayerSet};

/// Ключ кадра в записях слоёв и в `camera_frame`: номер потока и время сенсора.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FrameKey {
    pub(super) seq: u64,
    pub(super) sensor_ns: i64,
}

/// Готовые записи слоёв одного опубликованного кадра; у выключенного слоя записи нет.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct FrameLayerRecords {
    exposure: Option<ExposureFrameRecord>,
    white: Option<WhiteHintRecord>,
    focus: Option<FocusFrameRecord>,
}

impl FrameLayerRecords {
    /// Собирает записи включённых слоёв по результату кадра. `None` — ни один слой не включён: копилке нечего
    /// запоминать. Зовётся под замком хаба: только копирование полей, без кучи и без ожидания.
    pub(super) fn collect(enabled: LayerSet, key: FrameKey, details: &FrameCaptureDetails) -> Option<Self> {
        let records = Self {
            exposure: enabled
                .contains(JournalLayer::Exposure)
                .then(|| exposure_frame_record(key, &details.result.three_a)),
            white: enabled
                .contains(JournalLayer::White)
                .then(|| white_hint_record(key, &details.color)),
            focus: enabled
                .contains(JournalLayer::Focus)
                .then(|| focus_frame_record(key, &details.result.three_a)),
        };
        let nothing_enabled = records.exposure.is_none() && records.white.is_none() && records.focus.is_none();
        (!nothing_enabled).then_some(records)
    }

    /// Отдаёт записи приёмнику. Слой, выключенный уже после сборки, приёмник отсеет сам (`emit_*` проверяют слой).
    /// Зовётся строго без замка хаба.
    pub(super) fn emit_to(&self, sink: &JournalSink) {
        if let Some(record) = self.exposure {
            sink.emit_exposure(|| {
                #[cfg(test)]
                super::tests_probe::run();
                Ok(ExposureRecord::ExposureFrame(record))
            });
        }
        if let Some(record) = self.white {
            sink.emit_white(|| {
                #[cfg(test)]
                super::tests_probe::run();
                Ok(WhiteRecord::WhiteHint(record))
            });
        }
        if let Some(record) = self.focus {
            sink.emit_focus(|| {
                #[cfg(test)]
                super::tests_probe::run();
                Ok(FocusRecord::FocusFrame(record))
            });
        }
    }
}

/// Какие слои потока сейчас включены у приёмника (по одной атомарной загрузке на слой).
pub(super) fn enabled_layers(sink: &JournalSink) -> LayerSet {
    [JournalLayer::Exposure, JournalLayer::White, JournalLayer::Focus]
        .into_iter()
        .filter(|layer| sink.is_layer_active(*layer))
        .fold(LayerSet::empty(), LayerSet::with)
}

/// `exposure_frame`: происхождение результата, номер запроса, эхо метки, состояние AE и мерцание.
fn exposure_frame_record(key: FrameKey, three_a: &ThreeAResultState) -> ExposureFrameRecord {
    ExposureFrameRecord {
        seq: key.seq,
        sensor_ns: key.sensor_ns,
        origin: result_origin(three_a.origin),
        ticket: three_a.request_ticket.map(|ticket| ticket.get()),
        stamp: stamp_echo(three_a.exposure_stamp),
        ae_state: three_a.ae_state.map(ae_state_reading),
        scene_flicker: three_a.scene_flicker.map(scene_flicker_reading),
    }
}

/// `white_hint`: оценка HAL «как есть». Нейтральная точка с нулевым знаменателем (битые метаданные) считается
/// не сообщённой целиком: часть тройки не публикуем.
fn white_hint_record(key: FrameKey, color: &CaptureColorHints) -> WhiteHintRecord {
    WhiteHintRecord {
        seq: key.seq,
        sensor_ns: key.sensor_ns,
        color_gains: color.color_gains.map(|gains| gains.0),
        neutral_point: color.neutral_color_point.and_then(neutral_point_values),
    }
}

/// `focus_frame`: состояние AF и линзы, дистанция фокуса и номер тапа триггера.
fn focus_frame_record(key: FrameKey, three_a: &ThreeAResultState) -> FocusFrameRecord {
    FocusFrameRecord {
        seq: key.seq,
        sensor_ns: key.sensor_ns,
        af_state: three_a.af_state.map(af_state_reading),
        lens_state: three_a.lens_state.map(lens_state_reading),
        focus_distance_diopters: three_a.focus_distance_diopters,
        trigger_request: match three_a.origin {
            RequestOrigin::FocusTrigger { request } => Some(request.0),
            RequestOrigin::Repeating
            | RequestOrigin::Burst { .. }
            | RequestOrigin::FlashStill { .. }
            | RequestOrigin::Unknown => None,
        },
    }
}

/// Происхождение результата для журнала (номера серии и вспышки в запись кадра не входят; номер тапа триггера —
/// в `focus_frame.trigger_request`).
pub(super) fn result_origin(origin: RequestOrigin) -> ResultOrigin {
    match origin {
        RequestOrigin::Repeating => ResultOrigin::Repeating,
        RequestOrigin::FocusTrigger { .. } => ResultOrigin::FocusTrigger,
        RequestOrigin::Burst { .. } => ResultOrigin::Burst,
        RequestOrigin::FlashStill { .. } => ResultOrigin::FlashStill,
        RequestOrigin::Unknown => ResultOrigin::Unknown,
    }
}

/// Эхо метки экспозиции: вернулась (от цели с компенсацией или явная) либо потеряна.
fn stamp_echo(stamp: FrameExposureStamp) -> AeStampEcho {
    match stamp {
        FrameExposureStamp::Echoed {
            stamp: ExposureStamp::FromTarget { compensation },
        } => AeStampEcho::EchoedFromTarget {
            compensation_ev: compensation.ev(),
        },
        FrameExposureStamp::Echoed {
            stamp: ExposureStamp::Explicit,
        } => AeStampEcho::EchoedExplicit,
        FrameExposureStamp::Lost => AeStampEcho::Lost,
    }
}

/// Нейтральная точка `[R, G, B]` числами; любой нулевой знаменатель — точка не сообщена.
fn neutral_point_values(point: [Rational; 3]) -> Option<[f32; 3]> {
    let [red, green, blue] = point;
    // f64 → f32: журнал хранит значения HAL с точностью f32 (так их отдаёт и сам HAL).
    let narrow = |value: Rational| value.to_f64().map(|exact| exact as f32);
    Some([narrow(red)?, narrow(green)?, narrow(blue)?])
}

fn ae_state_reading(state: AeState) -> AeStateReading {
    match state {
        AeState::Inactive => AeStateReading::Inactive,
        AeState::Searching => AeStateReading::Searching,
        AeState::Converged => AeStateReading::Converged,
        AeState::Locked => AeStateReading::Locked,
        AeState::FlashRequired => AeStateReading::FlashRequired,
        AeState::Precapture => AeStateReading::Precapture,
    }
}

fn af_state_reading(state: AfState) -> AfStateReading {
    match state {
        AfState::Inactive => AfStateReading::Inactive,
        AfState::PassiveScan => AfStateReading::PassiveScan,
        AfState::PassiveFocused => AfStateReading::PassiveFocused,
        AfState::PassiveUnfocused => AfStateReading::PassiveUnfocused,
        AfState::ActiveScan => AfStateReading::ActiveScan,
        AfState::FocusedLocked => AfStateReading::FocusedLocked,
        AfState::NotFocusedLocked => AfStateReading::NotFocusedLocked,
    }
}

fn lens_state_reading(state: LensState) -> LensStateReading {
    match state {
        LensState::Stationary => LensStateReading::Stationary,
        LensState::Moving => LensStateReading::Moving,
    }
}

fn scene_flicker_reading(flicker: SceneFlicker) -> SceneFlickerReading {
    match flicker {
        SceneFlicker::None => SceneFlickerReading::None,
        SceneFlicker::Mains50Hz => SceneFlickerReading::Mains50Hz,
        SceneFlicker::Mains60Hz => SceneFlickerReading::Mains60Hz,
    }
}
