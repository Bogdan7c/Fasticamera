//! Замер AE на стенде смены плана зума (сессия `11a`, пакет `P1d`).
//!
//! Статистика кадра считается по полю плана видеоцепочки (оно шире окна зума и разное у широкого и чёткого планов), а
//! в файле видно окно. Сцена «тёмное окно, яркое окружение» это различие выдаёт: пока замер идёт по окну, яркое
//! окружение в него не попадает у обоих планов; если замер возьмёт всё поле плана, широкий план (кайма шире) увидит
//! больше яркого окружения, чем чёткий, и замеренная яркость сцены скачет на смене плана.

use camera_contract::auto_exposure::{ExposureAuthority, ExposureDirective, ExposureProposalChannel};
use camera_contract::three_a::{DirectiveSlot, ThreeAProfile};
use render_loop::backend::DisplayBackend;
use render_loop::config::AutoExposureConfig;
use render_loop::viewfinder::AutoExposureLinks;

use super::{BLACK_LEVEL, SENSOR, SwitchBench, WHITE_LEVEL};

/// Прямоугольник сенсора в пикселях (границы: `left`/`top` входят, `right`/`bottom` нет).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorBox {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

/// Яркость тёмной области (доля диапазона) и яркого окружения сцены «тёмное окно».
const DARK_LEVEL: f64 = 0.10;
const BRIGHT_LEVEL: f64 = 0.60;

/// Кадр сенсора сцены «тёмное окно»: внутри `dark` ровный тёмный тон, вне — яркий. Без шума.
pub(super) fn dark_window_frame(dark: SensorBox) -> Vec<u16> {
    let span = f64::from(WHITE_LEVEL - BLACK_LEVEL);
    let mut texels = vec![0_u16; (SENSOR.width * SENSOR.height) as usize];
    for y in 0..SENSOR.height {
        for x in 0..SENSOR.width {
            let inside = (dark.left..dark.right).contains(&x) && (dark.top..dark.bottom).contains(&y);
            let level = if inside { DARK_LEVEL } else { BRIGHT_LEVEL };
            texels[(y * SENSOR.width + x) as usize] = (level * span + f64::from(BLACK_LEVEL)).round() as u16;
        }
    }
    texels
}

/// Статистика каждого кадра: плану зума замер не мешает, а сравнивать замер до и после смены плана можно кадр в кадр.
pub fn metering_config_every_frame() -> AutoExposureConfig {
    AutoExposureConfig {
        statistics_every_n_frames: 1,
        ..AutoExposureConfig::default()
    }
}

/// Ящики AE стенда: указание «автоматическая экспозиция, замер по всему кадру» уже опубликовано.
pub fn automatic_exposure_links() -> AutoExposureLinks {
    let directives = DirectiveSlot::new();
    directives.publish(ExposureDirective {
        profile: ThreeAProfile::Photo,
        authority: ExposureAuthority::Automatic,
        ..ExposureDirective::DEFAULT
    });
    AutoExposureLinks {
        directives,
        proposals: ExposureProposalChannel::new(),
    }
}

impl SwitchBench {
    /// Последний сырой замер сцены AE (log2 «выдержка × ISO», то, что движок получает от рендера), `None` — замера ещё
    /// нет. Читается из диагностики видоискателя: то же значение, на котором строится решение AE.
    pub fn observed_scene_log2(&mut self) -> Option<f64> {
        self.bench
            .backend
            .diagnostics()
            .viewfinder
            .expect("диагностика видоискателя")
            .auto_exposure?
            .observed_scene_log2_seconds_iso
    }
}
