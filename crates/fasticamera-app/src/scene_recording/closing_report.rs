//! Итог закрытия сцены для тех, кто стоит снаружи драйвера видео (сценарий замера цены, sim-04).
//!
//! Служба сцены живёт на потоке службы видео: событие конца уходит экрану и там забывается, а рекордер после
//! `finish` уничтожается вместе со всем, что насчитали его потоки. Чтобы сценарий мог положить цену записи в строку
//! результата, служба при закрытии складывает ПЛОСКИЙ итог в [`SceneClosingLog`] — общий ящик, который приложение
//! держит в [`super::SceneRecordingWiring`] и отдаёт через `CameraScreenService`.
//!
//! Итог привязан к имени сцены: сценарий берёт его по имени найденной папки, а не «последний закрытый». Поэтому
//! устаревший итог другой сцены не припишется чужой. Нет итога (сцена не началась, писатель потерян до закрытия,
//! приложение убито) — нет и записи; сценарий тогда называет цену «не измерена», а не рисует нули.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use camera_screen::RawSceneEndReason;
use raw_series::scene::{SceneCounters, SceneEnding};
use raw_series_recorder::{RecorderRunReport, SceneSnapshot};

/// Сколько закрытых сцен ящик помнит. Сценарий спрашивает итог сразу после закрытия, глубина нужна лишь на случай
/// нескольких сцен подряд; больше — лишняя память без пользы.
const REPORTS_KEPT: usize = 8;

/// Что рекордер отдал при закрытии.
#[derive(Debug, Clone, PartialEq)]
pub enum RecorderClosing {
    /// Рекордер остановлен штатно: последний снимок и итог работы его потоков.
    Stopped {
        snapshot: Box<SceneSnapshot>,
        run: Box<RecorderRunReport>,
    },
    /// Поток записи упал вне защиты: писатель потерян, снимка и цены нет.
    WriterLost,
}

/// Записан ли итог сцены на накопитель.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryOutcome {
    /// Итог записан; счётчики — из него.
    Written(SceneCounters),
    /// Итог записать не удалось (всё записанное до сбоя цело); текст ошибки.
    NotWritten(String),
}

/// Итог закрытия одной сцены.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneClosingReport {
    /// Номер сцены: он же имя её каталога.
    pub scene_id: String,
    /// Причина конца глазами экрана.
    pub end_reason: RawSceneEndReason,
    /// Причина конца словами формата; `None` — рекордер потерян, причину назвать нечем.
    pub ending: Option<SceneEnding>,
    pub recorder: RecorderClosing,
    pub summary: SummaryOutcome,
    /// Сколько занял `stop` рекордера: остановка потоков, последний круг датчиков.
    pub stop_duration: Duration,
    /// Сколько занял `finish`: печати файлов, сброс на носитель, итоговый манифест.
    pub finish_duration: Duration,
}

/// Общий ящик итогов закрытия: службу сцены пишет, сценарий читает. Клон — ещё одна ручка на тот же ящик.
#[derive(Debug, Clone, Default)]
pub struct SceneClosingLog {
    reports: Arc<Mutex<VecDeque<SceneClosingReport>>>,
}

impl SceneClosingLog {
    /// Кладёт итог закрытия. Итог сцены с тем же номером заменяется (закрыть одну сцену дважды нельзя, но ящик
    /// не должен хранить две правды о ней).
    pub fn record(&self, report: SceneClosingReport) {
        let mut reports = self.reports.lock().unwrap_or_else(PoisonError::into_inner);
        reports.retain(|kept| kept.scene_id != report.scene_id);
        reports.push_back(report);
        while reports.len() > REPORTS_KEPT {
            reports.pop_front();
        }
    }

    /// Итог закрытия сцены с этим номером; `None` — такой сцены ящик не закрывал.
    pub fn report_for(&self, scene_id: &str) -> Option<SceneClosingReport> {
        self.reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .find(|report| report.scene_id == scene_id)
            .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(scene_id: &str, reason: RawSceneEndReason) -> SceneClosingReport {
        SceneClosingReport {
            scene_id: scene_id.to_owned(),
            end_reason: reason,
            ending: Some(SceneEnding::Stopped),
            recorder: RecorderClosing::WriterLost,
            summary: SummaryOutcome::NotWritten("тест".to_owned()),
            stop_duration: Duration::ZERO,
            finish_duration: Duration::ZERO,
        }
    }

    #[test]
    fn a_report_is_found_by_its_scene_and_another_scene_gets_nothing() {
        let log = SceneClosingLog::default();
        log.record(report("20260101T000000Z", RawSceneEndReason::Stopped));

        assert_eq!(
            log.report_for("20260101T000000Z").map(|found| found.end_reason),
            Some(RawSceneEndReason::Stopped)
        );
        assert_eq!(
            log.report_for("20260101T000001Z"),
            None,
            "чужой номер итога не получает"
        );
    }

    #[test]
    fn a_clone_of_the_log_sees_what_the_other_handle_recorded() {
        let service_side = SceneClosingLog::default();
        let scenario_side = service_side.clone();

        service_side.record(report("scene-a", RawSceneEndReason::SizeLimit));

        assert!(scenario_side.report_for("scene-a").is_some());
    }

    #[test]
    fn recording_the_same_scene_again_replaces_it_and_the_oldest_leave_when_the_log_is_full() {
        let log = SceneClosingLog::default();
        log.record(report("scene-0", RawSceneEndReason::Stopped));
        log.record(report("scene-0", RawSceneEndReason::OutOfSpace));
        assert_eq!(
            log.report_for("scene-0").map(|found| found.end_reason),
            Some(RawSceneEndReason::OutOfSpace)
        );

        for number in 1..=REPORTS_KEPT {
            log.record(report(&format!("scene-{number}"), RawSceneEndReason::Stopped));
        }

        assert_eq!(log.report_for("scene-0"), None, "самый старый вытеснен");
        assert!(log.report_for(&format!("scene-{REPORTS_KEPT}")).is_some());
    }
}
