//! Статус рендера с видоискателем для проверок, читающих диагностику видеопробы (`poll_tick`, отчёты).
//!
//! Фейк рендера по умолчанию живёт без видоискателя (`backend.viewfinder: None`). Тесты, которым нужны счётчики
//! видеопробы рендера (дубли фронталки, потеря кодера), подставляют свой снимок диагностики через эту сборку.

use std::sync::Arc;

use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{
    ContinuityDiagnostics, EffectivePlacement, GpuWorkSuppression, HeadroomBenchDiagnostics, StatisticsDiagnostics,
    VideoProbeSinkDiagnostics, ViewfinderColorSpace, ViewfinderCounters, ViewfinderDiagnostics, ViewfinderExtent,
    ViewfinderGpuTimes, ViewfinderPainter, ViewfinderStorage, WhiteBalanceDiagnostics,
};

use super::fakes::FakeRender;

/// Диагностика видоискателя с заданной диагностикой видеопробы (остальное — спокойные значения).
pub fn viewfinder_with_probe(video_probe: VideoProbeSinkDiagnostics) -> ViewfinderDiagnostics {
    ViewfinderDiagnostics {
        painter: ViewfinderPainter::Isp,
        mosaic_path: Default::default(),
        preview_scale: Default::default(),
        denoise: Default::default(),
        placement: EffectivePlacement::Configured(render_loop::config::ViewfinderPlacement::default()),
        stages: Default::default(),
        look: Arc::new(look_contract::LookSettings::NEUTRAL),
        tone_base: look_contract::ToneBaseModel::Agx,
        scopes: Default::default(),
        gpu_work_suppression: GpuWorkSuppression::NONE,
        pipeline_variants: Default::default(),
        display_color_space: Some(ViewfinderColorSpace::DisplayP3),
        storage: Some(ViewfinderStorage::TenBitUnorm),
        output_extent: Some(ViewfinderExtent {
            width: 1920,
            height: 1080,
        }),
        gpu_time: ViewfinderGpuTimes::default(),
        counters: ViewfinderCounters::default(),
        headroom: HeadroomBenchDiagnostics::default(),
        white_balance: WhiteBalanceDiagnostics::idle(),
        auto_exposure: None,
        statistics: Some(StatisticsDiagnostics {
            every_n_frames: 1,
            requested: 0,
            skipped_by_period: 0,
        }),
        ui_overlay: Default::default(),
        continuity: ContinuityDiagnostics::default(),
        video_probe,
    }
}

/// Снимок статуса фейкового рендера с этой диагностикой видеопробы (как будто рендер её опубликовал).
pub fn render_status_with_probe(render: &FakeRender, video_probe: VideoProbeSinkDiagnostics) -> RenderStatus {
    let mut status = render.status.lock().unwrap().clone();
    status.backend.viewfinder = Some(viewfinder_with_probe(video_probe));
    status
}

impl FakeRender {
    /// Включает диагностику видоискателя в статусе фейка: с этого момента у видеопути есть наблюдаемая фаза
    /// (`Armed`/`Recording`/`Disarmed`, см. `render_path_phase`), и приложение может дождаться снятия взвода.
    pub fn publish_viewfinder_diagnostics(&self) {
        let mut status = self.status.lock().unwrap();
        status.backend.viewfinder = Some(viewfinder_with_probe(VideoProbeSinkDiagnostics::default()));
    }
}
