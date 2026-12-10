//! Пересылка ориентации контекста экрана взведённому превью (D1, пакет G3-D): мост «драйвер службы → рекордер».
//!
//! Вся логика «что уже знает рендер» живёт у рекордера ([`ProductVideoRecorder::set_live_orientation`]); здесь только
//! выбор значения (ориентация КОНТЕКСТА службы, тот же угол, что уходит в контейнер) и честный журнал исхода. Вызывать
//! безопасно на каждое изменение контекста и после каждого взвода: что рендеру уже известно, команд не рождает.

use video_stabilization::VideoOrientationHint;

use crate::camera_screen_video::VideoPortContext;
use crate::video_recording::{LiveOrientationOutcome, ProductVideoRecorder, SendPhase};

const LOG_TARGET: &str = "fasticamera::video_control";

/// Пересылает ориентацию `context` рекордеру и записывает исход в журнал. `context` — ПОСЛЕДНИЙ контекст службы
/// (не контекст взвода и не контекст команды: они могут нести устаревший поворот).
pub(super) fn forward_context_orientation(
    recorder: &mut ProductVideoRecorder,
    context: &VideoPortContext,
) -> LiveOrientationOutcome {
    let requested = VideoOrientationHint::from_degrees_cw(context.orientation_degrees);
    let outcome = recorder.set_live_orientation(requested);
    match &outcome {
        LiveOrientationOutcome::Sent(SendPhase::PreviewOnly) => {
            tracing::info!(target: LOG_TARGET, ?requested, "ориентация телефона отправлена рендеру");
        }
        LiveOrientationOutcome::Sent(SendPhase::DuringRecording) => {
            tracing::info!(
                target: LOG_TARGET,
                ?requested,
                "ориентация телефона отправлена рендеру во время записи: он применит её после стопа"
            );
        }
        LiveOrientationOutcome::NotDelivered { delivery } => {
            tracing::warn!(target: LOG_TARGET, ?requested, ?delivery, "ориентация телефона рендеру не доставлена");
        }
        // Пропуски штатны и частые (каждое изменение контекста): они только в счётчиках рекордера.
        LiveOrientationOutcome::NotArmed
        | LiveOrientationOutcome::NoStabilization
        | LiveOrientationOutcome::Unchanged => {}
    }
    outcome
}
