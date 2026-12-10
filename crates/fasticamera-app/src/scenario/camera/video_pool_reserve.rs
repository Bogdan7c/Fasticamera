//! Размер пула кадров для стендовых сценариев видео: заказ потребности ДО старта видоискателя и возврат после.
//!
//! Пул `RawFrameStream` фиксируется на начале потока камеры, а сценарии запускают видоискатель `4:3@60` раньше
//! взвода превью: без заказа «под самый глубокий режим» запись голодала бы по пулу. Отказ потока принять потребность
//! не глотается молча: он идёт в журнал, а сценарий с неверно размеренным пулом сам покажет голодание в счётчиках.

use video_contract::VideoFps;

use crate::scenario::observing::ScenarioContext;
use crate::video_recording::stabilization_pool_reserve_demand;

const LOG_TARGET: &str = "fasticamera::scenario::video_pool_reserve";

/// Заказывает пул под самый глубокий режим стабилизации при `fps` и бюджетах запуска (до старта видоискателя).
pub(super) fn reserve_scenario_pool(context: &ScenarioContext<'_>, fps: VideoFps) {
    let demand = stabilization_pool_reserve_demand(fps, context.camera.stabilization_latency_budgets());
    if let Err(error) = context.camera.raw_stream().set_video_pool_demand(demand) {
        tracing::warn!(target: LOG_TARGET, ?demand, %error, "поток кадров не принял потребность пула сценария");
    }
}

/// Возвращает пул к базе потока `PHOTO` после сценария (не к нулю: шаги в полёте под QuickTake остаются в пуле).
pub(super) fn release_scenario_pool_demand(context: &ScenarioContext<'_>) {
    let demand = context.camera.video_pool_plan().photo_baseline();
    if let Err(error) = context.camera.raw_stream().set_video_pool_demand(demand) {
        tracing::warn!(target: LOG_TARGET, %error, "поток кадров не принял возврат пула к базе");
    }
}
