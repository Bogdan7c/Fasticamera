//! Сцена работы стенда: имя сцены из каталога ([`BenchScene`]) → содержимое синтетического кадра RAW10
//! ([`SceneContent`], его владелец — `isp_vulkan::saturation`). Сессия 04a, находка аудита S1-02.
//!
//! Правило: исполнитель НЕ подменяет сцену молча. Если вид работы не умеет сцену, которую назвал каталог (у приборов
//! свой вход, у показа — экран, у паритета — свои сцены линейки), это ошибка сборки работы, а не тихая «натура».
//! [`BenchScene::KindDefault`] не трогает конфиг вовсе: отпечатки прежних работ остаются бит в бит.

use isp_vulkan::saturation::SceneContent;

use super::super::catalog::{BenchScene, WorkloadKind};

/// Что сделать со сценой в конфиге работы.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SceneOverride {
    /// Оставить сцену, которую конфиг работы ставит сам (как до 04a).
    KeepKindDefault,
    /// Поставить в конфиг это содержимое кадра.
    Content(SceneContent),
}

impl SceneOverride {
    /// Применяет выбор к полю сцены конфига работы.
    pub(super) fn apply_to(self, content: &mut SceneContent) {
        if let Self::Content(chosen) = self {
            *content = chosen;
        }
    }
}

/// Вид работы не умеет названную сцену.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("работа вида {kind} не умеет сцену {scene:?}: у неё свой вход, сцену каталога она бы молча проигнорировала")]
pub(super) struct UnsupportedScene {
    /// Вид работы (имя варианта `WorkloadKind`).
    pub kind: &'static str,
    pub scene: BenchScene,
}

impl From<UnsupportedScene> for super::BuildError {
    fn from(error: UnsupportedScene) -> Self {
        Self(super::WorkloadFailure::new(
            super::FailureKind::BuildFailed,
            error.to_string(),
        ))
    }
}

/// Выбор сцены для работы вида `kind`. Перебор видов исчерпывающий (без `_`): новый вид работы обязан явно сказать,
/// умеет ли он пробник.
pub(super) fn scene_override(kind: WorkloadKind, scene: BenchScene) -> Result<SceneOverride, UnsupportedScene> {
    let probe_capable = match kind {
        // Видоискатель, вид картинки, V4 и снимок строят кадр сами из `SceneContent` своего конфига.
        WorkloadKind::Viewfinder { .. }
        | WorkloadKind::ViewfinderLook { .. }
        | WorkloadKind::HeadroomV4
        | WorkloadKind::HeadroomV4Tuned(_)
        | WorkloadKind::Still
        | WorkloadKind::StillTuned { .. } => Ok(()),
        // Видоискатель через плоскость и V4 со стадией: один кадр — из `SceneContent`, серия — своей сценой
        // (`SequenceScene`, перевод — у исполнителя, `staged_work::sequence_scene`).
        WorkloadKind::PlaneViewfinder { .. }
        | WorkloadKind::ProductSplitViewfinder
        | WorkloadKind::FusedRawViewfinder { .. }
        | WorkloadKind::ScreenPreviewViewfinder { .. }
        | WorkloadKind::DenoiseProfile { .. }
        | WorkloadKind::VideoChain16b { .. }
        | WorkloadKind::VideoChainSummary { .. }
        | WorkloadKind::VideoStab07 { .. }
        | WorkloadKind::HeadroomV4WithStage { .. } => Ok(()),
        // Члены налога разреза без виньетирования — те же два пути, сцена из `SceneContent` конфига.
        WorkloadKind::PlaneCutUnshaded { .. } => Ok(()),
        // Приборы: вход задаёт `ScopeInputKind` каталога (две сцены у одной работы — путаница, не выбор).
        WorkloadKind::Scopes { .. } => Err("scopes"),
        WorkloadKind::ScopesAblated { .. } => Err("scopes_ablated"),
        // Показ: фон — картинка ISP экрана, а не синтетическая сцена каталога.
        WorkloadKind::Compositor => Err("compositor"),
        WorkloadKind::Display { .. } => Err("display"),
        // Паритет: числа считает линейка на своих сценах, сцена прохода ничего бы не значила.
        WorkloadKind::LookParity { .. } => Err("look_parity"),
        // GPU-совмещение работает на собственной синтетике мозаики/пирамиды.
        WorkloadKind::MotionAlign { .. } => Err("motion_align"),
    };
    match (scene, probe_capable) {
        (BenchScene::KindDefault, _) => Ok(SceneOverride::KeepKindDefault),
        (BenchScene::Probe, Ok(())) => Ok(SceneOverride::Content(SceneContent::Probe)),
        (BenchScene::Probe, Err(kind)) => Err(UnsupportedScene { kind, scene }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::saturation_bench::catalog::{
        BackdropRhythm, DisplayScreen, ScopeInputKind, ScopeShape, ViewfinderVariant, entries,
    };
    use crate::saturation_bench::draw_filter::DrawFilter;

    #[test]
    fn default_scene_never_touches_the_config_of_any_kind() {
        for entry in entries() {
            assert_eq!(
                scene_override(entry.kind, BenchScene::KindDefault),
                Ok(SceneOverride::KeepKindDefault),
                "{}",
                entry.name
            );
        }
        let mut content = SceneContent::Natural { seed: 7 };
        SceneOverride::KeepKindDefault.apply_to(&mut content);
        assert_eq!(
            content,
            SceneContent::Natural { seed: 7 },
            "умолчание не меняет сцену конфига"
        );
    }

    /// Каждая строка каталога называет сцену, которую её вид умеет: иначе работа провалилась бы сборкой на телефоне.
    #[test]
    fn every_catalog_entry_names_a_scene_its_kind_can_build() {
        for entry in entries() {
            assert!(
                scene_override(entry.kind, entry.scene).is_ok(),
                "{}: сцена {:?} не по виду работы",
                entry.name,
                entry.scene
            );
        }
    }

    #[test]
    fn probe_reaches_the_config_of_kinds_that_build_their_own_raw_frame() {
        let viewfinder = WorkloadKind::Viewfinder {
            variant: ViewfinderVariant::Product,
        };
        let chosen = scene_override(viewfinder, BenchScene::Probe).expect("видоискатель умеет пробник");
        let mut content = SceneContent::default();
        chosen.apply_to(&mut content);
        assert_eq!(content, SceneContent::Probe);
        for kind in [WorkloadKind::HeadroomV4, WorkloadKind::Still] {
            assert_eq!(
                scene_override(kind, BenchScene::Probe),
                Ok(SceneOverride::Content(SceneContent::Probe)),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn probe_on_a_kind_with_its_own_input_is_a_build_error_not_a_silent_natural_scene() {
        let refused = [
            WorkloadKind::Scopes {
                shape: ScopeShape::Waveform,
                input: ScopeInputKind::Natural,
            },
            WorkloadKind::Compositor,
            WorkloadKind::Display {
                screen: DisplayScreen::Photo,
                rhythm: BackdropRhythm::NewFrameEveryFrame,
                filter: DrawFilter::All,
            },
        ];
        for kind in refused {
            let error = scene_override(kind, BenchScene::Probe).expect_err("пробник у такого вида — отказ");
            assert_eq!(error.scene, BenchScene::Probe);
            assert!(error.to_string().contains("не умеет сцену"), "{error}");
        }
    }
}
