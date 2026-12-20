//! Что сценарий `video` видит на экране камеры помимо [`crate::camera_screen_source::ScreenStateSnapshot`]:
//! верхняя плашка формата (включая честный откат частоты), карточка `Dual-Cam` PiP, живые настройки видео и
//! строки открытой страницы `Settings → Video ›`.
//!
//! Наблюдение снимает `CameraScreenSource::publish_report` в поле `ScreenReport::video_ui`; сценарий читает его через
//! `video_ui_smoke_obs::video_ui_of`.
//!
//! Модуль ТОЛЬКО читает [`ScreenState`] через его публичные методы и ничего не решает: вердикты шагов принимают
//! шаги сценария (`video_ui_smoke_steps*.rs`) по этим наблюдениям.
//!
//! Строки страницы настроек. Сценарий «нажимает» строку, которую страница РЕАЛЬНО предлагает сейчас
//! ([`RowOffer`]): действие берётся из намерения строки ровно так, как это делает виджет списка
//! (`widget::settings_page::emit_row_event`): `Open → SettingsPagePushed`, `Choose → SettingChangeRequested`,
//! `Toggle → SettingChangeRequested(новое положение)`. Если страница не предлагает нужной строки — шаг падает:
//! подсунуть изменение мимо страницы нельзя.

#![allow(
    dead_code,
    reason = "`VideoUiView::observe` подключается хуком ScreenReport::video_ui в camera_screen_source.rs"
)]

use camera_screen::settings_page::{RowIntent, SettingsPageConfig, current_page};
use camera_screen::{ScreenAction, ScreenState, SettingsPage};
use settings_contract::VideoSettings;
use ui_core::geometry::Point;
use ui_kit::list::{RowAccessory, SwitchState};
use video_contract::{PipGeometry, VideoFps, VideoResolution};

/// Верхняя плашка формата видео глазами пользователя (`4K · 60`, `LOG`, откат частоты).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PillView {
    /// Подпись формата, как на плашке (`"4K · 60"`).
    pub format_label: String,
    /// Эффективное разрешение, которое запишется в файл.
    pub effective_resolution: VideoResolution,
    /// Эффективная частота кадров (фронталка / Dual-Cam честно снижают её).
    pub effective_fps: VideoFps,
    /// Исходно выбранная частота, если плашка показывает откат (`None` — отката нет).
    pub fps_clamped_from: Option<VideoFps>,
    /// Цветовая метка (`HDR` / `LOG`) или её отсутствие (`SDR`).
    pub color_tag: Option<&'static str>,
    /// `View Assist` включён и виден на плашке.
    pub view_assist_active: bool,
}

/// Карточка `Dual-Cam` PiP на экране.
#[derive(Debug, Clone, PartialEq)]
pub struct PipView {
    /// Включён ли `Dual-Cam`.
    pub enabled: bool,
    /// Текущая геометрия карточки (центр, масштаб, пропорции, какая камера в окошке).
    pub geometry: PipGeometry,
    /// Центр карточки как доля поверхности `(x, y)`, `0..=1`; `None` — карточки нет на экране.
    ///
    /// Доли, а не пиксели: касание кладётся в пиксели умножением на размер surface — так же, как в сценарии `zoom`.
    pub center_surface_fraction: Option<(f64, f64)>,
}

/// Строка открытой страницы настроек: что она делает по нажатию.
#[derive(Debug, Clone, PartialEq)]
pub struct RowOffer {
    /// Намерение строки (открыть страницу, выбрать вариант, переключить, ползунок…).
    pub intent: RowIntent,
    /// Положение переключателя строки (`Some(true)` — включён); `None` — у строки нет переключателя.
    pub switch_on: Option<bool>,
}

impl RowOffer {
    /// Действие, которое выдаёт нажатие этой строки (то же, что виджет списка). `None` — строка нажатием
    /// ничего не делает (уведомление) или требует жеста (ползунок).
    pub fn tap_action(&self) -> Option<ScreenAction> {
        match &self.intent {
            RowIntent::Open(page) => Some(ScreenAction::SettingsPagePushed(*page)),
            RowIntent::Choose(change) => Some(ScreenAction::SettingChangeRequested(change.clone())),
            RowIntent::Toggle(target) => {
                // Переключатель берёт «новое положение» у строки в момент нажатия: переворачиваем текущее.
                let now_on = self.switch_on?;
                let next = if now_on { SwitchState::Off } else { SwitchState::On };
                Some(ScreenAction::SettingChangeRequested(target.change_for(next)))
            }
            RowIntent::RequestSafPicker(target) => Some(ScreenAction::SafPickerRequested(*target)),
            RowIntent::ClearJournals => Some(ScreenAction::ClearJournalsTapped),
            RowIntent::ClearScenes => Some(ScreenAction::ClearScenesTapped),
            RowIntent::SceneSharing => Some(ScreenAction::SceneSharingTapped),
            RowIntent::Inert | RowIntent::Slider { .. } => None,
        }
    }
}

/// Открытая страница настроек и её строки.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsPageView {
    pub page: SettingsPage,
    pub rows: Vec<RowOffer>,
}

impl SettingsPageView {
    /// Первая строка страницы, подходящая под `wanted`.
    pub fn find_row(&self, wanted: impl Fn(&RowIntent) -> bool) -> Option<&RowOffer> {
        self.rows.iter().find(|row| wanted(&row.intent))
    }
}

/// Всё, что `video`-сценарий наблюдает на экране сверх снимка состояния.
#[derive(Debug, Clone, PartialEq)]
pub struct VideoUiView {
    /// Плашка формата (по задней или фронтальной камере — как на экране).
    pub pill: PillView,
    pub pip: PipView,
    /// Живые настройки видео (быстрые выборы экрана поверх умолчаний `Settings`).
    pub live: VideoSettings,
    /// Открытая страница `Settings`; `None` — страница закрыта.
    pub page: Option<SettingsPageView>,
    /// Центр видимого кадра на поверхности экрана, pt (куда падает тап «по кадру»); `None` — раскладки ещё нет.
    /// Нужен действиям управления кадром сценария `video-budget` (тап и долгий тап по точке замера).
    pub frame_center_pt: Option<Point>,
}

impl VideoUiView {
    /// Снимает наблюдение с состояния экрана. Содержимое страницы берётся с настройками страницы по
    /// умолчанию: намерения строк от текстов не зависят.
    pub fn observe(state: &ScreenState) -> Self {
        let summary = state.effective_video_summary();
        let pill = PillView {
            format_label: summary.format_label,
            effective_resolution: summary.effective_resolution,
            effective_fps: summary.effective_fps,
            fps_clamped_from: summary.fps_clamped_from,
            color_tag: summary.color_tag,
            view_assist_active: summary.view_assist_active,
        };
        let pip = PipView {
            enabled: state.pip().enabled(),
            geometry: state.pip().geometry(),
            center_surface_fraction: pip_center_fraction(state),
        };
        let page = current_page(state, &SettingsPageConfig::default()).map(|content| SettingsPageView {
            page: content.page,
            rows: content
                .groups
                .into_iter()
                .flat_map(|group| group.rows)
                .map(|row| RowOffer {
                    intent: row.intent,
                    switch_on: match row.accessory {
                        RowAccessory::Switch(SwitchState::On) => Some(true),
                        RowAccessory::Switch(SwitchState::Off) => Some(false),
                        _ => None,
                    },
                })
                .collect(),
        });
        Self {
            pill,
            pip,
            live: state.settings_view().video(),
            page,
            frame_center_pt: state.frame_rect_in_surface().map(|frame| frame.center()),
        }
    }
}

/// Центр карточки PiP как доля поверхности: pt-прямоугольник карточки делится на размер экрана в pt.
fn pip_center_fraction(state: &ScreenState) -> Option<(f64, f64)> {
    let rect = state.pip_rect_in_surface()?;
    let screen = state.layout()?.screen_size();
    if screen.width <= 0.0 || screen.height <= 0.0 {
        return None;
    }
    let center_x_pt = rect.origin.x + rect.size.width / 2.0;
    let center_y_pt = rect.origin.y + rect.size.height / 2.0;
    Some((center_x_pt / screen.width, center_y_pt / screen.height))
}

#[cfg(test)]
mod tests {
    use super::*;
    use camera_screen::settings_page::ToggleTarget;
    use settings_contract::{SettingChange, VideoQuickChoice};
    use video_contract::ViewAssistMode;

    #[test]
    fn open_row_taps_into_the_same_push_the_list_widget_emits() {
        let row = RowOffer {
            intent: RowIntent::Open(SettingsPage::VideoHdrStandard),
            switch_on: None,
        };
        assert_eq!(
            row.tap_action(),
            Some(ScreenAction::SettingsPagePushed(SettingsPage::VideoHdrStandard))
        );
    }

    #[test]
    fn toggle_row_taps_into_the_flipped_position_and_inert_rows_do_nothing() {
        let off = RowOffer {
            intent: RowIntent::Toggle(ToggleTarget::VideoViewAssist),
            switch_on: Some(false),
        };
        assert_eq!(
            off.tap_action(),
            Some(ScreenAction::SettingChangeRequested(SettingChange::VideoDefault(
                VideoQuickChoice::ViewAssist(ViewAssistMode::Rec709Preview)
            )))
        );
        let on = RowOffer {
            switch_on: Some(true),
            ..off.clone()
        };
        assert_eq!(
            on.tap_action(),
            Some(ScreenAction::SettingChangeRequested(SettingChange::VideoDefault(
                VideoQuickChoice::ViewAssist(ViewAssistMode::FlatLog)
            )))
        );
        let without_switch = RowOffer { switch_on: None, ..off };
        assert_eq!(
            without_switch.tap_action(),
            None,
            "переключатель без положения не нажимается вслепую"
        );
        let inert = RowOffer {
            intent: RowIntent::Inert,
            switch_on: None,
        };
        assert_eq!(inert.tap_action(), None);
    }

    #[test]
    fn find_row_returns_only_rows_the_page_really_offers() {
        let page = SettingsPageView {
            page: SettingsPage::Video,
            rows: vec![RowOffer {
                intent: RowIntent::Open(SettingsPage::VideoStorageDestination),
                switch_on: None,
            }],
        };
        assert!(
            page.find_row(|intent| matches!(intent, RowIntent::Open(SettingsPage::VideoStorageDestination)))
                .is_some()
        );
        assert!(
            page.find_row(|intent| matches!(intent, RowIntent::Open(SettingsPage::VideoHdrStandard)))
                .is_none()
        );
    }
}
