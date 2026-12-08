//! Управление режимом `Dual-Cam` PiP поверх `ProductVideoRecorder` (сессия 09).
//!
//! Обеспечивает синхронное включение/выключение вторичной (фронтальной) камеры на движке и
//! живое обновление геометрии, масштаба, формы и свапа камер в композиторе `render-loop`
//! без перезапуска видеокодера — в один файл PiP.

use camera_contract::dual_cam::DualCamCommandRequest;
use camera_contract::geometry::PixelSize;
use render_loop::viewfinder::{DualCamRenderConfig, ViewfinderCommand};
use video_contract::PipGeometry;

use super::service::ProductVideoRecorder;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment};

/// Безопасный размер и частота фронтальной камеры на OnePlus 11 (`CPH2447`, сессия 00):
/// RAW10 `2304×1728 @ 30 fps` (`33` у.е. ресурсного бюджета).
pub(crate) const DUAL_CAM_FRONT_SIZE: PixelSize = PixelSize::new(2304, 1728);
pub(crate) const DUAL_CAM_FRONT_MAX_FPS: u32 = 30;

/// Собирает стандартный запрос включения вторичной камеры `Dual-Cam`.
pub(crate) const fn default_dual_cam_active_request() -> DualCamCommandRequest {
    DualCamCommandRequest::Active {
        preferred_front_size: Some(DUAL_CAM_FRONT_SIZE),
        max_fps: DUAL_CAM_FRONT_MAX_FPS,
    }
}

impl ProductVideoRecorder {
    /// Включает одновременный поток `Dual-Cam`: открывает фронтальную камеру на движке и
    /// активирует композитор PiP в `render-loop`.
    pub fn enable_dual_cam(&self, pip: PipGeometry, mirror_front_in_output: bool) -> Result<(), String> {
        if let Some(camera) = &self.camera {
            camera
                .set_dual_cam(default_dual_cam_active_request())
                .map_err(|err| format!("не удалось запросить Dual-Cam на движке: {err:?}"))?;
        }
        self.send_dual_cam_render_config(DualCamRenderConfig {
            enabled: true,
            pip,
            mirror_front_in_output,
        })
    }

    /// Обновляет положение, размер (`18%..45%`), форму (`Card3x4`/`MatchFrame`), зеркалирование и
    /// активный источник (`FrontInPip ↔ RearInPip`) в композиторе прямо во время предпросмотра или записи.
    pub fn update_dual_cam_pip(&self, pip: PipGeometry, mirror_front_in_output: bool) -> Result<(), String> {
        self.send_dual_cam_render_config(DualCamRenderConfig {
            enabled: true,
            pip,
            mirror_front_in_output,
        })
    }

    /// Выключает режим `Dual-Cam`: отключает композитор PiP в рендере и закрывает фронтальную камеру.
    pub fn disable_dual_cam(&self) -> Result<(), String> {
        let render_result = self.send_dual_cam_render_config(DualCamRenderConfig {
            enabled: false,
            pip: PipGeometry::default(),
            mirror_front_in_output: false,
        });
        if let Some(camera) = &self.camera {
            camera
                .set_dual_cam(DualCamCommandRequest::Off)
                .map_err(|err| format!("не удалось выключить Dual-Cam на движке: {err:?}"))?;
        }
        render_result
    }

    fn send_dual_cam_render_config(&self, config: DualCamRenderConfig) -> Result<(), String> {
        match self
            .render
            .adjust(RenderAdjustment::Viewfinder(ViewfinderCommand::SetDualCam(config)))
        {
            ControlDelivery::Delivered => Ok(()),
            other => Err(format!("команда SetDualCam не доставлена рендеру: {other:?}")),
        }
    }
}
