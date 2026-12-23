//! Остановленная сцена: кадры, датчики и звук закрыты, событие конца записано; остался итог.
//!
//! Второй шаг закрытия (E85): приложение закрывает журнал и называет, где он лежит, а итог сцены (манифест с
//! печатями файлов и ссылкой на журнал) пишется здесь одним вызовом [`StoppedScene::finish`].

use std::path::Path;
use std::sync::Arc;

use raw_series::scene::{JournalAtClosing, SceneClosing, SceneEnding, SceneId, SceneSummary, SceneWriteError};

use crate::environment::collect_facts;
use crate::parts::ScenePorts;
use crate::ports::StreamLossTotals;
use crate::reference_lane::ReferenceTally;
use crate::run_report::RecorderRunReport;
use crate::scene::{JoinedScene, abandoned_journal};
use crate::shared::SceneShared;
use crate::status::SceneSnapshot;
use crate::writer_stage::FramesWriter;

/// Остановленная сцена. Если её уничтожили без `finish`, итог пишется сам, без ссылки на журнал.
pub struct StoppedScene {
    writer: Option<FramesWriter>,
    run_report: RecorderRunReport,
    reference_tally: Option<ReferenceTally>,
    ending: SceneEnding,
    scene_id: SceneId,
    directory: std::path::PathBuf,
    shared: Arc<SceneShared>,
    ports: ScenePorts,
    losses_at_start: StreamLossTotals,
}

impl StoppedScene {
    pub(crate) fn new(
        joined: JoinedScene,
        ending: SceneEnding,
        scene_id: SceneId,
        directory: std::path::PathBuf,
        shared: Arc<SceneShared>,
        ports: ScenePorts,
        losses_at_start: StreamLossTotals,
    ) -> Self {
        Self {
            writer: Some(joined.writer),
            run_report: joined.run_report,
            reference_tally: joined.reference_tally,
            ending,
            scene_id,
            directory,
            shared,
            ports,
            losses_at_start,
        }
    }

    pub fn scene_id(&self) -> &SceneId {
        &self.scene_id
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Чем кончилась сцена.
    pub fn ending(&self) -> &SceneEnding {
        &self.ending
    }

    /// Итоговый снимок: сколько записано, где кончился разгон.
    pub fn snapshot(&self) -> SceneSnapshot {
        self.shared.status.snapshot()
    }

    /// Цена стадий по времени и счёт датчиков за сцену. Датчик, чьё чтение не начиналось, — «не читали», а не нули;
    /// фаза без замеров — `None`. Закрытие сцены (`finish`) сюда не входит: его время меряет вызывающий.
    pub fn run_report(&self) -> &RecorderRunReport {
        &self.run_report
    }

    /// Сколько эталонов записано и пропущено; `None` — дорожки эталонов в сцене не было.
    pub fn reference_tally(&self) -> Option<ReferenceTally> {
        self.reference_tally
    }

    /// Пишет итог сцены. `journal` — где лежит закрытый журнал (или почему его нет).
    pub fn finish(mut self, journal: JournalAtClosing) -> Result<SceneSummary, SceneWriteError> {
        self.close(journal)
    }

    fn close(&mut self, journal: JournalAtClosing) -> Result<SceneSummary, SceneWriteError> {
        let writer = self.writer.take().ok_or(SceneWriteError::Poisoned)?;
        let losses = self.ports.stream_loss.loss_totals().since(self.losses_at_start);
        let closing = SceneClosing {
            ending: self.ending.clone(),
            end_facts: collect_facts(
                self.ports.thermal.as_ref(),
                self.ports.free_space.as_ref(),
                &self.directory,
            ),
            journal,
            reader_pool_exhaustions: losses.reader_pool_exhaustions,
        };
        writer.finish(closing)
    }
}

impl Drop for StoppedScene {
    fn drop(&mut self) {
        if self.writer.is_none() {
            return;
        }
        tracing::warn!(scene = %self.scene_id.as_str(), "рекордер сцены: сцену уничтожили без finish, итог пишется без журнала");
        if let Err(error) = self.close(abandoned_journal()) {
            tracing::error!(%error, "рекордер сцены: итог брошенной сцены не записан");
        }
    }
}
