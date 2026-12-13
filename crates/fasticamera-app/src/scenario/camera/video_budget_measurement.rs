//! Что шаг записи сценария `video-budget` измерил за ОДНУ запись: срез рендера «до» и «после», сводки окна замера на
//! момент стопа, что делали во время записи.
//!
//! Шаг (`video_budget_record`) кладёт итог в [`MeasurementSlot`] один раз, когда файл сохранён; сценарий забирает его
//! из слота при сборке отчёта. Слот нужен потому, что очередь шагов хранит шаги как `Box<dyn SmokeStep>` и достать из
//! них данные после прогона нельзя.
//!
//! Разность счётчиков потерь [`RecordingLosses::between`] — единственное место, где решено, ЧТО считается потерей
//! кадра, а что просто фактом записи (см. описание типа).

use std::sync::{Arc, Mutex, PoisonError};

use render_loop::config::LateLatchMode;
use render_loop::path_timing::VideoPathTiming;
use render_loop::viewfinder::GpuWorkSuppression;
use serde::Serialize;

use super::video_budget_denoiser::DenoiserWindow;
use super::video_budget_stabilizer::StabilizerWindow;
use super::video_budget_three_a::ThreeAWindow;
use super::video_render_integrity::RenderRecordingIntegrity;
use crate::video_budget_config::BudgetAction;

/// Что сделано во время записи (одна запись плана `actions`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ActionRecord {
    pub action: BudgetAction,
    /// Момент начала действия от начала записи по часам телефона, мс.
    pub started_at_ms: u64,
    /// Сколько действие заняло, мс.
    pub took_ms: u64,
    /// Что наблюдали (коротко: файл фото, коэффициент зума, длительность паузы).
    pub detail: String,
}

/// Потери записи ЗА ЭТУ ЗАПИСЬ: разность накопительных счётчиков рендера между нажатием `Record` и сохранением файла.
///
/// Что здесь потеря кадра ([`Self::frames_lost`]): кадр, который должен был попасть в файл и не попал — камера не
/// донесла, кодер был занят, ошибка кодера, кадр не стал выходом цепочки, не было картинки-источника, спрятанный
/// кадр без заполнителя, не записанный из-за конца файла дубль фронталки, шаг не принят очередью. Остальное — факты записи, а не
/// потери: `frames_composed` (сколько записано), `before_start_frames` (так и задумано), `queue_overflow_outside_recording_frames` (вне записи), `steps_waited_for_encoder_image`
/// (кадр ждал и НЕ потерян), `hidden_frame_fillers` (заполнитель записан), `lookahead_frames_discarded` (штатно при
/// перевороте). Сбои без числа кадров — [`Self::faults`]; потеря кодера (`encoders_lost`) — всегда жёсткая ошибка.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RecordingLosses {
    #[serde(skip_serializing_if = "is_zero")]
    pub frames_composed: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub camera_lost_frames: u64,
    /// Кадры записи, вытесненные из очереди видоискателя (поток рендера не успевал; кодер был готов).
    #[serde(skip_serializing_if = "is_zero")]
    pub queue_overflow_frames: u64,
    /// Кадры, вытесненные из очереди вне записи: служебный счёт, потерей файла не считается.
    #[serde(skip_serializing_if = "is_zero")]
    pub queue_overflow_outside_recording_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub encoder_busy_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub encoder_busy_duplicate_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub encoder_error_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub render_not_live_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub source_unavailable_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub hidden_frames_unfilled: u64,
    /// Число живёт в группе повторов ([`RepeatedFrames`]), у счётчиков потерь его нет.
    #[serde(skip)]
    pub front_duplicate_collided: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub front_duplicate_unwritten: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub step_submit_failures: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub stop_tail_timeouts: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub video_clock_failures: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub step_rings_leaked: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub encoders_lost: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub before_start_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub steps_waited_for_encoder_image: u64,
    /// Заполнители скрытых кадров: повтор, в отчёте живёт в группе [`RepeatedFrames`] (не дублируется здесь).
    #[serde(skip)]
    pub hidden_frame_fillers: u64,
    /// Кадры фронталки, записанные вторично: повтор, в отчёте живёт в группе [`RepeatedFrames`].
    #[serde(skip)]
    pub front_doubled_frames: u64,
    /// Размытые удержанные кадры холодного переоткрытия: повтор, в отчёте живёт в группе [`RepeatedFrames`].
    #[serde(skip)]
    pub held_transition_frames: u64,
    #[serde(skip_serializing_if = "is_zero")]
    pub lookahead_frames_discarded: u64,
}

/// Кадры файла, которых нет среди кадров сенсора записи: тот же кадр записан ещё раз или кадра вместо потерянного
/// нет, а файл просит метку. Одна группа в отчёте (критерий приёмки называет счётчик «кадр повторён»); числа не
/// дублируются у своих владельцев.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct RepeatedFrames {
    /// Размытый заполнитель на метке кадра, спрятанного экраном.
    pub hidden_frame_fillers: u64,
    /// Кадр фронталки (камера 30 к/с) записан вторично в файле 60 к/с.
    pub front_doubled_frames: u64,
    /// Размытый удержанный кадр на время холодного переоткрытия `back <-> front`.
    pub held_transition_frames: u64,
    /// Дубль фронталки не записан сознательно: следующий живой кадр уже лежал в очереди раньше слота дубля, и слот
    /// отдан ему. Это не кадр сенсора и не потеря: файл теряет повтор, а не кадр.
    pub front_duplicates_given_to_live_frames: u64,
    /// Сумма четырёх причин.
    pub total: u64,
}

impl RepeatedFrames {
    /// Группа по счётчикам записи.
    pub fn of(losses: &RecordingLosses) -> Self {
        Self {
            hidden_frame_fillers: losses.hidden_frame_fillers,
            front_doubled_frames: losses.front_doubled_frames,
            held_transition_frames: losses.held_transition_frames,
            front_duplicates_given_to_live_frames: losses.front_duplicate_collided,
            total: losses.hidden_frame_fillers
                + losses.front_doubled_frames
                + losses.held_transition_frames
                + losses.front_duplicate_collided,
        }
    }

    /// Повторов не было (группа в отчёт не пишется).
    pub fn is_empty(&self) -> bool {
        self.total == 0
    }
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

impl RecordingLosses {
    /// Разность счётчиков `after - before` (насыщающая: счётчик не бывает меньше, но отчёт не паникует).
    pub fn between(before: &RenderRecordingIntegrity, after: &RenderRecordingIntegrity) -> Self {
        Self {
            frames_composed: after.frames_composed.saturating_sub(before.frames_composed),
            camera_lost_frames: after.camera_lost_frames.saturating_sub(before.camera_lost_frames),
            queue_overflow_frames: after.queue_overflow_frames.saturating_sub(before.queue_overflow_frames),
            queue_overflow_outside_recording_frames: after
                .queue_overflow_outside_recording_frames
                .saturating_sub(before.queue_overflow_outside_recording_frames),
            encoder_busy_frames: after.encoder_busy_frames.saturating_sub(before.encoder_busy_frames),
            encoder_busy_duplicate_frames: after
                .encoder_busy_duplicate_frames
                .saturating_sub(before.encoder_busy_duplicate_frames),
            encoder_error_frames: after.encoder_error_frames.saturating_sub(before.encoder_error_frames),
            render_not_live_frames: after
                .render_not_live_frames
                .saturating_sub(before.render_not_live_frames),
            source_unavailable_frames: after
                .source_unavailable_frames
                .saturating_sub(before.source_unavailable_frames),
            hidden_frames_unfilled: after
                .hidden_frames_unfilled
                .saturating_sub(before.hidden_frames_unfilled),
            front_duplicate_collided: after
                .front_duplicate_collided
                .saturating_sub(before.front_duplicate_collided),
            front_duplicate_unwritten: after
                .front_duplicate_unwritten
                .saturating_sub(before.front_duplicate_unwritten),
            step_submit_failures: after.step_submit_failures.saturating_sub(before.step_submit_failures),
            stop_tail_timeouts: after.stop_tail_timeouts.saturating_sub(before.stop_tail_timeouts),
            video_clock_failures: after.video_clock_failures.saturating_sub(before.video_clock_failures),
            step_rings_leaked: after.step_rings_leaked.saturating_sub(before.step_rings_leaked),
            encoders_lost: after.encoders_lost.saturating_sub(before.encoders_lost),
            before_start_frames: after.before_start_frames.saturating_sub(before.before_start_frames),
            steps_waited_for_encoder_image: after
                .steps_waited_for_encoder_image
                .saturating_sub(before.steps_waited_for_encoder_image),
            hidden_frame_fillers: after.hidden_frame_fillers.saturating_sub(before.hidden_frame_fillers),
            front_doubled_frames: after.front_doubled_frames.saturating_sub(before.front_doubled_frames),
            held_transition_frames: after
                .held_transition_frames
                .saturating_sub(before.held_transition_frames),
            lookahead_frames_discarded: after
                .lookahead_frames_discarded
                .saturating_sub(before.lookahead_frames_discarded),
        }
    }

    /// Сколько кадров потеряно за запись: сумма РАЗДЕЛЬНЫХ причин, каждая считает свои кадры и ни одна не входит в
    /// другую (потеря камеры, вытеснение из очереди, «кодер занят» и прочее). Инвариант: эта сумма равна числу
    /// кадров сенсора записи минус число кадров файла (проверяет `vulkan_video_loss_accounting` в render-loop).
    /// Вытеснение вне записи (`queue_overflow_outside_recording_frames`) сюда не входит: до старта и после стопа кадров
    /// в файле быть не должно.
    pub fn frames_lost(&self) -> u64 {
        self.camera_lost_frames
            + self.queue_overflow_frames
            + self.encoder_busy_frames
            + self.encoder_busy_duplicate_frames
            + self.encoder_error_frames
            + self.render_not_live_frames
            + self.source_unavailable_frames
            + self.hidden_frames_unfilled
            + self.front_duplicate_unwritten
            + self.step_submit_failures
    }

    /// Сколько из `frames_lost` — кадры СЕНСОРА: потерянные дубли (кодер занят у дубля, дубль фронталки не записан)
    /// кадрами сенсора не были, их в окне сенсора нет.
    pub fn sensor_frames_lost(&self) -> u64 {
        self.frames_lost()
            .saturating_sub(self.encoder_busy_duplicate_frames)
            .saturating_sub(self.front_duplicate_unwritten)
    }

    /// Кадры сенсора записи: кадры файла без повторов плюс потерянные кадры сенсора.
    pub fn sensor_frames_of_recording(&self) -> u64 {
        self.frames_composed
            .saturating_sub(self.front_doubled_frames)
            .saturating_sub(self.held_transition_frames)
            + self.sensor_frames_lost()
    }

    /// Сбои записи, у которых нет числа потерянных кадров (хвост стопа по сроку, часы, утёкшие кольца).
    pub fn faults(&self) -> u64 {
        self.stop_tail_timeouts + self.video_clock_failures + self.step_rings_leaked
    }
}

/// Всё, что шаг записи измерил (кладётся в слот при `Poll::Done`).
#[derive(Debug, Clone, PartialEq)]
pub struct RecordingMeasurement {
    /// Счётчики рендера в тик нажатия `Record`.
    pub integrity_before: RenderRecordingIntegrity,
    /// Счётчики рендера в тик, когда файл сохранён (хвост стопа уже учтён).
    pub integrity_after: RenderRecordingIntegrity,
    /// Счётчики стабилизатора на нажатии `Record`, перед `Stop` и на сохранении файла (`video_budget_stabilizer`).
    pub stabilizer: StabilizerWindow,
    /// Счётчики шумодава, плана зума и параметров кадра на нажатии `Record`, перед `Stop` и на сохранении файла
    /// (`video_budget_denoiser`).
    pub denoiser: DenoiserWindow,
    /// Счётчики автоматики 3A на нажатии `Record`, перед `Stop` и на сохранении файла (`video_budget_three_a`).
    pub three_a: ThreeAWindow,
    /// Сводки окна замера в тик перед нажатием стопа (могут отставать от «сейчас» до 250 мс: рендер пересчитывает
    /// сводки при опросе диагностики).
    pub timing_at_stop: VideoPathTiming,
    /// Какие работы подавлены по статусу рендера в тот же момент.
    pub gpu_work_suppression_at_stop: GpuWorkSuppression,
    /// Подтвердил ли статус рендера требуемую маску подавления (`true` и когда подавление не просили).
    pub suppression_confirmed: bool,
    /// Применённый поздний захват в тот же момент.
    pub late_latch: LateLatchMode,
    /// Сколько шла запись по часам телефона (от подтверждённого старта до нажатия стопа), мс.
    pub recorded_ms: u64,
    /// Сколько шло окно замера (от подтверждения окна до нажатия стопа), мс.
    pub window_ms: u64,
    /// Частота потока камеры по меткам сенсора ЗА ВСЮ СЕССИЮ потока (`measured_frames_per_second` движка), к/с. Это
    /// не частота записи: та считается по окну записи (`video_budget_sensor_rate`).
    pub session_fps: Option<f64>,
    /// Частота потока сессии камеры (по конфигурации), к/с.
    pub stream_fps: Option<u32>,
    /// Что делали во время записи.
    pub actions: Vec<ActionRecord>,
    /// Предупреждения шага (не нарушения): например, маска не подтвердилась в режиме «только измерить».
    pub warnings: Vec<String>,
}

/// Общий слот между шагом записи и сценарием.
#[derive(Debug, Clone, Default)]
pub struct MeasurementSlot {
    cell: Arc<Mutex<Option<RecordingMeasurement>>>,
}

impl MeasurementSlot {
    /// Кладёт итог записи (повторная запись затирает прежний: шаг пишет один раз).
    pub fn store(&self, measurement: RecordingMeasurement) {
        *self.cell.lock().unwrap_or_else(PoisonError::into_inner) = Some(measurement);
    }

    /// Забирает итог (после этого слот пуст).
    pub fn take(&self) -> Option<RecordingMeasurement> {
        self.cell.lock().unwrap_or_else(PoisonError::into_inner).take()
    }
}

#[cfg(test)]
#[path = "video_budget_measurement_tests.rs"]
mod tests;
