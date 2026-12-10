//! `Dual-Cam` PiP поверх `ProductVideoRecorder` для сценариев (сессия 09).
//!
//! D1/F1: включает и выключает `Dual-Cam` в продукте ТОЛЬКО взвод превью ([`super::VideoArming`] по `ArmPreview` с
//! включённым `Dual-Cam`): вторую камеру открывает он, а композицию в рендере включает поле
//! `VideoArmSpec::dual_cam`. Здесь остались тонкие ручки для сценариев приёмки (`video_dual_cam*.rs`):
//! * `enable_dual_cam` / `disable_dual_cam` — открыть/закрыть ВТОРУЮ КАМЕРУ заранее (чтобы прогреть её между
//!   файлами) и запомнить геометрию карточки для следующего взвода записи; композицию они не включают;
//! * `update_dual_cam_pip` — живой канал геометрии карточки (перенос, масштаб, свап, зеркало) без перезапуска кодера.

use video_contract::{PipGeometry, VideoFps};

use super::arming_plan::DualCamCamera;
use super::service::ProductVideoRecorder;

/// Частота, на которой сценарий заранее открывает фронтальную камеру: потолок `Dual-Cam` (24 и 30 к/с профиля;
/// взвод записи при другой частоте файла переоткроет вторую камеру на нужной).
const SCENARIO_PREWARM_FRONT_FPS: VideoFps = VideoFps::Fps30;

/// Геометрия карточки, которую сценарий хочет видеть в начале следующего файла.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ScenarioDualCamGeometry {
    pub(super) pip: PipGeometry,
    pub(super) mirror_front_in_output: bool,
}

impl ProductVideoRecorder {
    /// Сценарии: открывает фронтальную камеру заранее и запоминает начальную геометрию PiP для взвода записи.
    ///
    /// Композицию PiP в рендере это НЕ включает: её включит спецификация взвода при `start*` (профиль с
    /// `Dual-Cam`), с запомненной здесь геометрией.
    pub fn enable_dual_cam(&mut self, pip: PipGeometry, mirror_front_in_output: bool) -> Result<(), String> {
        self.enable_dual_cam_at(pip, mirror_front_in_output, SCENARIO_PREWARM_FRONT_FPS)
    }

    /// То же, что [`Self::enable_dual_cam`], но фронтальная камера открывается на частоте `front_fps` — частоте
    /// файла следующей записи: обе камеры работают на точном `[fps, fps]`, а смена частоты между клипами — одно
    /// осознанное переоткрытие второй камеры здесь, а не два (взвод + возврат базы) внутри клипа.
    pub fn enable_dual_cam_at(
        &mut self,
        pip: PipGeometry,
        mirror_front_in_output: bool,
        front_fps: VideoFps,
    ) -> Result<(), String> {
        self.arming
            .set_dual_cam_camera(DualCamCamera::RearPlusFront { fps: front_fps })
            .map_err(|failure| format!("не удалось запросить Dual-Cam на движке: {failure}"))?;
        self.scenario_dual_cam = Some(ScenarioDualCamGeometry {
            pip,
            mirror_front_in_output,
        });
        Ok(())
    }

    /// Обновляет положение, размер (`18%..45%`), форму (`Card3x4`/`MatchFrame`), зеркалирование и
    /// активный источник (`FrontInPip ↔ RearInPip`) в композиторе ВО ВРЕМЯ записи (живой канал геометрии).
    /// Начальную геометрию следующего файла задаёт [`Self::enable_dual_cam`].
    pub fn update_dual_cam_pip(&self, pip: PipGeometry, mirror_front_in_output: bool) -> Result<(), String> {
        self.arming.send_live_dual_cam_geometry(pip, mirror_front_in_output)
    }

    /// Сценарии: закрывает фронтальную камеру (композицию в рендере снимает снятие взвода записи).
    pub fn disable_dual_cam(&mut self) -> Result<(), String> {
        self.scenario_dual_cam = None;
        self.arming
            .set_dual_cam_camera(DualCamCamera::Off)
            .map_err(|failure| format!("не удалось выключить Dual-Cam на движке: {failure}"))
    }
}
