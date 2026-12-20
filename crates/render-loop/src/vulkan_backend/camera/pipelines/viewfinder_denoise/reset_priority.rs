//! Какая причина сброса памяти шумодава попадает в журнал, когда сошлись запрошенная и обнаруженная (sim-04d, п. 6).
//!
//! У кадра может быть сразу несколько причин: запрос от жизненного цикла (начало RAW-сцены, возврат из фона, потеря
//! поверхности, слой включили заново) и то, что проход заметил сам по кадру (сменилась камера, поток, режим). Журнал
//! называет ОДНУ. Раньше смена камеры затирала любой запрос, и граница сцены, совпавшая с переворотом, писалась как
//! `lens_changed`, хотя перезапуск вызвала сцена.
//!
//! Порядок: запрос жизненного цикла сильнее смены камеры, смена камеры сильнее смены потока и режима. Остальные запросы
//! (`Seek`, `Explicit`, `ProcessingFailed`) отдельного места в порядке не имеют и ведут себя как раньше: смена камеры
//! их перекрывает.

use denoise_model::MemoryResetCause;

/// Запрос, который сильнее смены камеры: его вызвало событие жизненного цикла, а не то, что проход заметил по кадру.
fn outranks_lens_change(requested: MemoryResetCause) -> bool {
    matches!(
        requested,
        MemoryResetCause::SceneStart
            | MemoryResetCause::ReturnedFromBackground
            | MemoryResetCause::SurfaceLost
            | MemoryResetCause::Reenabled
    )
}

/// Что именно проход заметил по кадру в сравнении с прошлым.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DetectedChange {
    /// Камера кадра не та, что у прошлого.
    LensChanged,
    /// Поколение потока сменилось (камера та же).
    StreamRestarted,
    /// Окно или размер превью сменились (камера и поток те же).
    ModeChanged,
    /// Ничего не изменилось.
    Nothing,
}

/// Итоговая причина сброса кадра: запрошенная и обнаруженная сведены по порядку. `None` — сброса нет.
pub(super) fn resolve_reset_cause(
    requested: Option<MemoryResetCause>,
    detected: DetectedChange,
) -> Option<MemoryResetCause> {
    match (requested, detected) {
        (Some(request), _) if outranks_lens_change(request) => Some(request),
        (_, DetectedChange::LensChanged) => Some(MemoryResetCause::LensChanged),
        (Some(request), _) => Some(request),
        (None, DetectedChange::StreamRestarted) => Some(MemoryResetCause::StreamRestarted),
        (None, DetectedChange::ModeChanged) => Some(MemoryResetCause::ModeChanged),
        (None, DetectedChange::Nothing) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lifecycle_request_outranks_a_lens_change_seen_on_the_same_frame() {
        for request in [
            MemoryResetCause::SceneStart,
            MemoryResetCause::ReturnedFromBackground,
            MemoryResetCause::SurfaceLost,
            MemoryResetCause::Reenabled,
        ] {
            assert_eq!(
                resolve_reset_cause(Some(request), DetectedChange::LensChanged),
                Some(request),
                "{request:?} сильнее смены камеры"
            );
        }
    }

    #[test]
    fn a_lens_change_outranks_the_weak_requests_and_the_other_detections() {
        for request in [
            MemoryResetCause::StreamRestarted,
            MemoryResetCause::ModeChanged,
            MemoryResetCause::Seek,
            MemoryResetCause::Explicit,
            MemoryResetCause::ProcessingFailed,
        ] {
            assert_eq!(
                resolve_reset_cause(Some(request), DetectedChange::LensChanged),
                Some(MemoryResetCause::LensChanged),
                "смена камеры сильнее запроса {request:?}"
            );
        }
        assert_eq!(
            resolve_reset_cause(None, DetectedChange::LensChanged),
            Some(MemoryResetCause::LensChanged)
        );
    }

    #[test]
    fn without_a_lens_change_the_request_stays_and_the_detected_change_fills_the_gap_only() {
        assert_eq!(
            resolve_reset_cause(Some(MemoryResetCause::Seek), DetectedChange::StreamRestarted),
            Some(MemoryResetCause::Seek)
        );
        assert_eq!(
            resolve_reset_cause(None, DetectedChange::StreamRestarted),
            Some(MemoryResetCause::StreamRestarted)
        );
        assert_eq!(
            resolve_reset_cause(None, DetectedChange::ModeChanged),
            Some(MemoryResetCause::ModeChanged)
        );
        assert_eq!(resolve_reset_cause(None, DetectedChange::Nothing), None);
        assert_eq!(
            resolve_reset_cause(Some(MemoryResetCause::SceneStart), DetectedChange::Nothing),
            Some(MemoryResetCause::SceneStart)
        );
    }
}
