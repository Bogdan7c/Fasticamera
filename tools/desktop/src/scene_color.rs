//! Цвет экрана сцены для приложения на ПК (sim-11): телефон считал картинку в цвете своего экрана (`screen_color` в
//! журнале сцены), и повтор обязан считать в том же, чем бы ни была поверхность ПК. Что из этого применить, решает
//! запуск настольной сборки: без окна — заданное, в окне — цвет окна и пометка (`desktop_platform::app::launch`).

use std::path::Path;

use camera_source::{Notice, NoticeKey, NoticeKind};
use desktop_platform::app::launch::DesktopLaunchOptions;
use gpu_vulkan::swapchain::{DisplayColorReport, DisplayColorSpace};
use scene_inputs::{SceneInputs, SceneScreenColor, ScreenColorSpace};

/// Задаёт запуску цвет экрана по сцене `scene_dir`; всё, что выполнить не удалось, кладётся пометкой на доску
/// источника.
pub fn declare_scene_color(options: &mut DesktopLaunchOptions, scene_dir: &Path) {
    let (report, problem) = match SceneInputs::open(scene_dir) {
        Ok(scene) => color_of(&scene.screen_color()),
        Err(error) => (
            DisplayColorReport::AsSurface,
            Some(format!("цвет экрана сцены не прочитан: {error}")),
        ),
    };
    options.color_report = report;
    if let (Some(text), Some(source)) = (problem, options.source.as_ref()) {
        source.notices().raise(Notice {
            key: NoticeKey::new("scene_screen_color"),
            kind: NoticeKind::Mismatch,
            text,
        });
    }
}

/// Чем называть цвет экрана и что в сцене выполнить нельзя.
fn color_of(recorded: &SceneScreenColor) -> (DisplayColorReport, Option<String>) {
    match recorded {
        SceneScreenColor::Recorded { initial, changes_later } => {
            let declared = match initial {
                ScreenColorSpace::Srgb => DisplayColorSpace::Srgb,
                ScreenColorSpace::DisplayP3 => DisplayColorSpace::DisplayP3,
            };
            let problem = changes_later.then(|| {
                "цвет экрана менялся посреди сцены: весь прогон считается в начальном, после смены с телефоном не \
                 сравнивать"
                    .to_owned()
            });
            (DisplayColorReport::Declared(declared), problem)
        }
        // Старая сборка цвет не писала: считаем, как поверхность, — так эти сцены игрались и раньше.
        SceneScreenColor::NotWritten => (DisplayColorReport::AsSurface, None),
        SceneScreenColor::Unknown(name) => (
            DisplayColorReport::AsSurface,
            Some(format!(
                "цвет экрана сцены «{name}» этой сборке незнаком: считается цвет поверхности"
            )),
        ),
    }
}

/// Имя заданного цвета для отпечатка прогона; `None` — как у поверхности.
pub fn declared_color_name(report: DisplayColorReport) -> Option<&'static str> {
    match report {
        DisplayColorReport::AsSurface => None,
        DisplayColorReport::Declared(DisplayColorSpace::Srgb) => Some(ScreenColorSpace::Srgb.wire_name()),
        DisplayColorReport::Declared(DisplayColorSpace::DisplayP3) => Some(ScreenColorSpace::DisplayP3.wire_name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recorded_color_is_declared_and_what_cannot_be_followed_is_named() {
        let recorded = |initial, changes_later| SceneScreenColor::Recorded { initial, changes_later };
        let p3 = DisplayColorReport::Declared(DisplayColorSpace::DisplayP3);
        assert_eq!(color_of(&recorded(ScreenColorSpace::DisplayP3, false)), (p3, None));
        let (report, problem) = color_of(&recorded(ScreenColorSpace::DisplayP3, true));
        assert_eq!(report, p3, "смена посреди сцены: действует начальный");
        assert!(problem.is_some_and(|text| text.contains("менялся")));
        assert_eq!(
            color_of(&SceneScreenColor::NotWritten),
            (DisplayColorReport::AsSurface, None)
        );
        let (report, problem) = color_of(&SceneScreenColor::Unknown("rec2020".to_owned()));
        assert_eq!(report, DisplayColorReport::AsSurface);
        assert!(problem.is_some_and(|text| text.contains("rec2020")));
    }
}
