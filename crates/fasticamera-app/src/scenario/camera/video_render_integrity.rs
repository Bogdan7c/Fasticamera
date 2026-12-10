//! Учёт целостности записи на стороне рендера для отчётов сценариев видео.
//!
//! Рендер ведёт счётчики того, что с кадрами записи произошло «не по плану, но учтено» (кадры без картинки-
//! источника, сбросы look-ahead, отказы часов и очереди шагов видео, утёкшие кольца) и итог старта записи
//! (запрошенная и действующая граница, первый записанный кадр). Сценарии кладут их в отчёт одним блоком, чтобы
//! smoke-проверки и владелец видели потери и сдвиг старта, а не «ролик записался».

use render_loop::viewfinder::{EncoderLoss, RecordingStartReport, VideoProbeSinkDiagnostics};
use serde::Serialize;

/// Итог старта записи по версии рендера (копия [`RecordingStartReport`] для отчёта).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RecordingStartView {
    /// Граница, которую просило приложение (`CLOCK_BOOTTIME`, нс).
    pub requested_ns: i64,
    /// Действующая граница: не раньше первого выхода, который кодер мог получить после подключения.
    pub effective_ns: i64,
    /// Сколько выходов цепочки с меткой `>= requested_ns` ушло до подключения кодера.
    pub gap_frames: u64,
    /// Метка сенсора первого записанного кадра; от неё отсчитывается и начало звука. `None` — кадров в файле нет.
    pub first_frame_sensor_ts_ns: Option<i64>,
    /// Насколько действующая граница позже запрошенной, нс (`0`, если рендер не сдвигал старт): на столько звук
    /// и картинка начинаются позже нажатия.
    pub start_shift_ns: i64,
}

impl From<RecordingStartReport> for RecordingStartView {
    fn from(report: RecordingStartReport) -> Self {
        Self {
            requested_ns: report.requested_ns,
            effective_ns: report.effective_ns,
            gap_frames: report.gap_frames,
            first_frame_sensor_ts_ns: report.first_frame_sensor_ts_ns,
            start_shift_ns: report.effective_ns.saturating_sub(report.requested_ns).max(0),
        }
    }
}

/// Счётчики целостности записи рендера и итог её старта.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RenderRecordingIntegrity {
    /// Итог старта текущей (или последней) записи; `None` — кодер ни разу не подключался.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_start: Option<RecordingStartView>,
    /// Сколько кадров рендер поставил в кодер за всё время (живые, дубли, заполнители): база, с которой
    /// сверяются потери ниже и длина файла.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub frames_composed: u64,
    /// Кадры, которые камера не донесла до потока рендера (дыра в метках сенсора перед кадром записи). ТОЛЬКО потери
    /// камеры: вытеснение кадра из очереди видоискателя сюда не входит (`queue_overflow_frames`).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub camera_lost_frames: u64,
    /// Кадры записи, вытесненные из очереди видоискателя, потому что поток рендера не успевал её разбирать (кодер при
    /// этом был готов). Камера кадр доставила целым: потеря после неё.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub queue_overflow_frames: u64,
    /// Кадры, вытесненные из очереди ВНЕ записи (до старта, после стопа, окно паузы): потерей файла не считаются.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub queue_overflow_outside_recording_frames: u64,
    /// Кадры записи, потерянные потому, что у кодера не было картинки дольше глубины очереди видоискателя: очередь
    /// переполнилась, пока шаг ждал картинку. GPU на такой кадр не тратился.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub encoder_busy_frames: u64,
    /// Дубли фронтальной камеры, пропущенные по той же причине (кодер занят).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub encoder_busy_duplicate_frames: u64,
    /// Кадры, потерянные из-за ошибки кодера (запись при этом обрывается).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub encoder_error_frames: u64,
    /// Кадры камеры, не ставшие выходом цепочки (параметры, импорт, ISP). Вытеснение из очереди — отдельно.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub render_not_live_frames: u64,
    /// Хвосты стопа, закрытые по сроку, а не по кадру границы.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub stop_tail_timeouts: u64,
    /// Шаги, отложенные из-за занятого кодера: кадр ждал в очереди и НЕ потерян (потеря при переполнении очереди
    /// входит в `encoder_busy_frames`). Одно ожидание считается на каждое пробуждение, а не на кадр.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub steps_waited_for_encoder_image: u64,
    /// Выходы цепочки, не попавшие в кодер: у рендера не было картинки-источника.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub source_unavailable_frames: u64,
    /// Выходы до границы старта (так и задумано: файл начинается с первого кадра `>=` границы).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub before_start_frames: u64,
    /// Кадры look-ahead стабилизатора, сброшенные без выхода (переворот, снятие взвода).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub lookahead_frames_discarded: u64,
    /// Сколько раз часы рендера не прочитались там, где от них зависят шаги видео или срок хвоста стопа.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub video_clock_failures: u64,
    /// Сабмиты шагов видео, не принятые очередью.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub step_submit_failures: u64,
    /// Кольца шагов видео, оставленные в утечке (GPU не освободился за срок ожидания).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub step_rings_leaked: u64,
    /// Дубли кадров фронталки, не записанные: живой кадр пришёл раньше слота дубля.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub front_duplicate_collided: u64,
    /// Дубли кадров фронталки, не записанные: следующего живого кадра в файле не было.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub front_duplicate_unwritten: u64,
    /// Спрятанные экраном кадры, вместо которых в файл записан размытый заполнитель.
    #[serde(skip_serializing_if = "is_zero_count")]
    pub hidden_frame_fillers: u64,
    /// Спрятанные экраном кадры, которым нечем быть заполненными (в файл не пошли).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub hidden_frames_unfilled: u64,
    /// Сколько раз рендер потерял кодер не по команде стопа (файл при этом оборван).
    #[serde(skip_serializing_if = "is_zero_count")]
    pub encoders_lost: u64,
    /// Последняя потеря кодера: причина и метка последнего записанного кадра.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_encoder_loss: Option<EncoderLossView>,
    /// Кадры фронталки, записанные вторично (шаг ровно в период файла при половинной частоте камеры). Повтор, а не
    /// кадр сенсора; в отчёт `video-ui` не пишется (его место — группа «повторённые кадры» отчёта `video-budget`).
    #[serde(skip)]
    pub front_doubled_frames: u64,
    /// Размытые удержанные кадры холодного переоткрытия `back <-> front`: повтор, а не кадр сенсора (не пишется).
    #[serde(skip)]
    pub held_transition_frames: u64,
    /// Метка ФАЙЛА (`pts`) последнего кадра, отданного кодеру: время сенсора минус накопленные паузы записи (последняя
    /// запись окна отправленных меток). Паузы в ней уже вычтены, поэтому разность с меткой сенсора первого кадра файла
    /// (`recording_start.first_frame_sensor_ts_ns`, до паузы сдвиг нулевой) — окно записи без пауз
    /// (`video_budget_sensor_rate`). Не пишется в отчёт.
    #[serde(skip)]
    pub last_submitted_pts_ns: Option<i64>,
}

/// Потеря кодера рендером для отчёта (копия [`EncoderLoss`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EncoderLossView {
    /// Причина потери (имя варианта `EncoderLossCause`).
    pub cause: String,
    /// Метка сенсора последнего записанного кадра; `None` — файл не получил ни одного.
    pub last_written_sensor_ts_ns: Option<i64>,
}

impl From<EncoderLoss> for EncoderLossView {
    fn from(loss: EncoderLoss) -> Self {
        Self {
            cause: format!("{:?}", loss.cause),
            last_written_sensor_ts_ns: loss.last_written_sensor_ts_ns,
        }
    }
}

impl RenderRecordingIntegrity {
    /// Срез из диагностики приёмника видеопробы рендера.
    pub fn of(diagnostics: &VideoProbeSinkDiagnostics) -> Self {
        Self {
            recording_start: diagnostics.recording_start.map(RecordingStartView::from),
            frames_composed: diagnostics.frames_composed,
            camera_lost_frames: diagnostics.drops_camera_lost,
            queue_overflow_frames: diagnostics.drops_queue_overflow,
            queue_overflow_outside_recording_frames: diagnostics.queue_overflow_outside_recording,
            encoder_busy_frames: diagnostics.drops_encoder_busy,
            encoder_busy_duplicate_frames: diagnostics.encoder_busy_duplicate,
            encoder_error_frames: diagnostics.drops_encoder_error,
            render_not_live_frames: diagnostics.drops_render_not_live,
            stop_tail_timeouts: diagnostics.stop_tail_timeouts,
            steps_waited_for_encoder_image: diagnostics.steps_waited_for_encoder_image,
            source_unavailable_frames: diagnostics.source_unavailable_frames,
            before_start_frames: diagnostics.before_start_frames,
            lookahead_frames_discarded: diagnostics.lookahead_frames_discarded,
            video_clock_failures: diagnostics.video_clock_failures,
            step_submit_failures: diagnostics.step_submit_failures,
            step_rings_leaked: diagnostics.step_rings_leaked,
            front_duplicate_collided: diagnostics.front_duplicate_collided,
            front_duplicate_unwritten: diagnostics.front_duplicate_unwritten,
            hidden_frame_fillers: diagnostics.hidden_frame_fillers,
            hidden_frames_unfilled: diagnostics.hidden_frames_unfilled,
            encoders_lost: diagnostics.encoders_lost,
            last_encoder_loss: diagnostics.last_encoder_loss.map(EncoderLossView::from),
            front_doubled_frames: diagnostics.front_doubled_frames,
            held_transition_frames: diagnostics.held_transition_frames,
            // Поле `sensor_timestamp_ns` отметки на деле несёт `pts` кадра файла (`sensor_ts - paused_offset`).
            last_submitted_pts_ns: diagnostics
                .submitted_stamps
                .last()
                .map(|stamp| stamp.sensor_timestamp_ns),
        }
    }
}

/// Нулевой счётчик не пишется в отчёт smoke: строка результата ограничена одной записью logcat
/// (`result_line`), а в норме почти все счётчики целостности равны нулю. Отсутствие поля в JSON
/// читается как «0» — ненулевые (то есть интересные) значения видны всегда.
fn is_zero_count(count: &u64) -> bool {
    *count == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagnostics_with_every_counter_distinct() -> VideoProbeSinkDiagnostics {
        VideoProbeSinkDiagnostics {
            recording_start: Some(RecordingStartReport {
                requested_ns: 1_000,
                effective_ns: 1_450,
                gap_frames: 3,
                first_frame_sensor_ts_ns: Some(1_460),
            }),
            frames_composed: 41,
            drops_camera_lost: 43,
            drops_queue_overflow: 73,
            queue_overflow_outside_recording: 79,
            drops_encoder_busy: 47,
            encoder_busy_duplicate: 53,
            drops_encoder_error: 59,
            drops_render_not_live: 61,
            stop_tail_timeouts: 67,
            steps_waited_for_encoder_image: 71,
            source_unavailable_frames: 5,
            before_start_frames: 7,
            lookahead_frames_discarded: 11,
            video_clock_failures: 13,
            step_submit_failures: 17,
            step_rings_leaked: 19,
            front_duplicate_collided: 23,
            front_duplicate_unwritten: 29,
            hidden_frame_fillers: 31,
            hidden_frames_unfilled: 37,
            encoders_lost: 2,
            last_encoder_loss: Some(render_loop::viewfinder::EncoderLoss {
                cause: render_loop::viewfinder::EncoderLossCause::PainterRebuilt,
                last_written_sensor_ts_ns: Some(1_470),
            }),
            ..VideoProbeSinkDiagnostics::default()
        }
    }

    #[test]
    fn every_render_counter_and_the_start_report_reach_the_report_block() {
        let integrity = RenderRecordingIntegrity::of(&diagnostics_with_every_counter_distinct());
        let start = integrity.recording_start.expect("итог старта записи");
        assert_eq!(
            (
                start.requested_ns,
                start.effective_ns,
                start.gap_frames,
                start.first_frame_sensor_ts_ns
            ),
            (1_000, 1_450, 3, Some(1_460))
        );
        assert_eq!(start.start_shift_ns, 450);
        assert_eq!(
            (
                integrity.source_unavailable_frames,
                integrity.before_start_frames,
                integrity.lookahead_frames_discarded,
                integrity.video_clock_failures,
                integrity.step_submit_failures,
                integrity.step_rings_leaked,
            ),
            (5, 7, 11, 13, 17, 19)
        );
        assert_eq!(
            (
                integrity.front_duplicate_collided,
                integrity.front_duplicate_unwritten,
                integrity.hidden_frame_fillers,
                integrity.hidden_frames_unfilled,
                integrity.encoders_lost,
            ),
            (23, 29, 31, 37, 2)
        );
        assert_eq!(
            (
                integrity.frames_composed,
                integrity.camera_lost_frames,
                integrity.encoder_busy_frames,
                integrity.encoder_busy_duplicate_frames,
                integrity.encoder_error_frames,
                integrity.render_not_live_frames,
                integrity.stop_tail_timeouts,
                integrity.steps_waited_for_encoder_image,
            ),
            (41, 43, 47, 53, 59, 61, 67, 71)
        );
        // Переполнение очереди — отдельные счётчики, а не часть потерь камеры: каждое значение дошло до своего поля.
        assert_eq!(
            (
                integrity.queue_overflow_frames,
                integrity.queue_overflow_outside_recording_frames,
                integrity.camera_lost_frames,
            ),
            (73, 79, 43)
        );
        let loss = integrity.last_encoder_loss.expect("последняя потеря кодера");
        assert_eq!(
            (loss.cause.as_str(), loss.last_written_sensor_ts_ns),
            ("PainterRebuilt", Some(1_470))
        );
    }

    #[test]
    fn a_render_that_never_attached_an_encoder_has_no_start_and_zero_counters() {
        let integrity = RenderRecordingIntegrity::of(&VideoProbeSinkDiagnostics::default());
        assert_eq!(integrity, RenderRecordingIntegrity::default());
        assert!(integrity.recording_start.is_none());
    }

    #[test]
    fn the_report_json_carries_the_counters_and_omits_the_start_when_there_was_none() {
        let with_start = serde_json::to_value(RenderRecordingIntegrity::of(&diagnostics_with_every_counter_distinct()))
            .expect("json");
        assert_eq!(with_start["step_rings_leaked"], 19);
        assert_eq!(with_start["recording_start"]["effective_ns"], 1_450);
        let without_start = serde_json::to_value(RenderRecordingIntegrity::default()).expect("json");
        assert!(without_start.get("recording_start").is_none());
        // Нулевой счётчик в отчёт не пишется (см. `is_zero_count`): отсутствие поля и есть «0».
        assert!(without_start.get("video_clock_failures").is_none());
    }

    #[test]
    fn start_shift_is_never_negative() {
        let early = RecordingStartView::from(RecordingStartReport {
            requested_ns: 2_000,
            effective_ns: 1_000,
            gap_frames: 0,
            first_frame_sensor_ts_ns: None,
        });
        assert_eq!(early.start_shift_ns, 0);
    }

    /// В норме все счётчики нулевые: в JSON отчёта их нет совсем (строка результата помещается в logcat),
    /// а ненулевой счётчик виден всегда — молча он не пропадёт.
    #[test]
    fn zero_counters_are_left_out_of_the_report_and_non_zero_ones_stay() {
        let quiet = RenderRecordingIntegrity::of(&VideoProbeSinkDiagnostics::default());
        let quiet_json = serde_json::to_value(&quiet).expect("отчёт сериализуется");
        assert_eq!(quiet_json, serde_json::json!({}));

        let lossy = VideoProbeSinkDiagnostics {
            hidden_frames_unfilled: 4,
            ..VideoProbeSinkDiagnostics::default()
        };
        let lossy_json = serde_json::to_value(RenderRecordingIntegrity::of(&lossy)).expect("отчёт сериализуется");
        assert_eq!(lossy_json, serde_json::json!({"hidden_frames_unfilled": 4}));
    }
}
