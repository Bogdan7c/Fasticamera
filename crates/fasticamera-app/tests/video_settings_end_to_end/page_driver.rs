//! Руки на странице `Settings → Video ›`: строки берутся из ТОЙ ЖЕ модели страницы, что рисует экран, и исполняются
//! так же, как их исполняет виджет (`Open` → подстраница, `Choose` → изменение настройки, `Toggle` → переключатель).
//!
//! Тест не придумывает `SettingChange` сам: если вариант не предлагается страницей (скрыт или заблокирован),
//! выбрать его нельзя — ровно как пользователю.

use camera_screen::settings_page::{
    PageContent, PageInputs, RowContent, RowIntent, SliderTarget, ToggleTarget, build_page,
};
use camera_screen::video::VideoFacts;
use camera_screen::{ScreenAction, ScreenConfig, SettingsPage};
use settings_contract::SettingChange;
use shell_contract::text_input::{TextInputOutcome, TextInputResult};
use ui_kit::list::{RowAccessory, SwitchState};

use super::stand::Stand;

impl Stand {
    /// Модель страницы по текущему снимку настроек (как её строит экран).
    pub fn page_content(&self, page: SettingsPage) -> PageContent {
        let snapshot = self.store.snapshot();
        let config = ScreenConfig::default();
        let facts = VideoFacts::default();
        let inputs = PageInputs {
            settings: &snapshot.settings,
            persistence: &snapshot.persistence,
            warnings: &snapshot.warnings,
            presets: &[],
            video_facts: &facts,
            saf_notice: None,
            numeric_notice: None,
            config: &config.settings_page,
        };
        build_page(page, None, &inputs)
    }

    /// Все строки страницы подряд (для поиска по намерению).
    fn rows_of(&self, page: SettingsPage) -> Vec<RowContent> {
        self.page_content(page)
            .groups
            .into_iter()
            .flat_map(|group| group.rows)
            .collect()
    }

    /// Открывает настройки видео через меню камеры: меню → Settings → `Video ›`.
    pub fn open_video_settings(&mut self) {
        self.send(ScreenAction::ControlsMenuOpenRequested);
        self.send(ScreenAction::ControlsItemSelected(
            camera_screen::tools::ToolId::Settings,
        ));
        self.open_row_to(SettingsPage::Video);
    }

    /// Нажимает строку текущей страницы, ведущую на подстраницу `target` (ищет её в модели страницы `from`).
    pub fn open_subpage(&mut self, from: SettingsPage, target: SettingsPage) {
        let offered = self
            .rows_of(from)
            .iter()
            .any(|row| matches!(row.intent, RowIntent::Open(page) if page == target));
        assert!(offered, "страница {from:?} не ведёт на {target:?}");
        self.send(ScreenAction::SettingsPagePushed(target));
    }

    /// Первая страница после меню: главная страница ведёт на `target`.
    fn open_row_to(&mut self, target: SettingsPage) {
        self.open_subpage(SettingsPage::Main, target);
    }

    /// Предлагает ли страница вариант `wanted` как нажимаемый (не заблокирован и не спрятан).
    pub fn page_offers(&self, page: SettingsPage, wanted: &SettingChange) -> bool {
        self.rows_of(page)
            .iter()
            .any(|row| matches!(&row.intent, RowIntent::Choose(change) if change == wanted))
    }

    /// Выбирает вариант на странице `page`: строка с намерением `Choose(wanted)` должна существовать.
    pub fn choose(&mut self, page: SettingsPage, wanted: SettingChange) {
        assert!(
            self.page_offers(page, &wanted),
            "страница {page:?} не предлагает {wanted:?}: {:#?}",
            self.rows_of(page)
        );
        self.send(ScreenAction::SettingChangeRequested(wanted));
    }

    /// Ставит переключатель `target` в положение `to` (строка найдена на странице `page`; уже в этом положении — нет-оп).
    pub fn set_toggle(&mut self, page: SettingsPage, target: ToggleTarget, to: SwitchState) {
        let row = self
            .rows_of(page)
            .into_iter()
            .find(|row| matches!(row.intent, RowIntent::Toggle(found) if found == target))
            .unwrap_or_else(|| panic!("на странице {page:?} нет переключателя {target:?}"));
        let RowAccessory::Switch(current) = row.accessory else {
            panic!("строка переключателя {target:?} без переключателя: {:?}", row.accessory);
        };
        if current != to {
            self.send(ScreenAction::SettingChangeRequested(target.change_for(to)));
        }
    }

    /// Ведёт ли страница `from` на подстраницу `target` (у заблокированной строки перехода нет).
    pub fn page_opens(&self, from: SettingsPage, target: SettingsPage) -> bool {
        self.rows_of(from)
            .iter()
            .any(|row| matches!(row.intent, RowIntent::Open(page) if page == target))
    }

    /// Шаг «назад» по страницам настроек.
    pub fn back(&mut self) {
        self.send(ScreenAction::SettingsBackRequested);
    }

    /// Ввод числа в ползунок с клавиатуры: тап по значению → системная клавиатура → введённый текст.
    pub fn enter_number(&mut self, target: SliderTarget, text: &str) {
        self.send(ScreenAction::SettingsSliderKeyboardRequested(target));
        let request = self
            .text_shell
            .requests
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("страница попросила системную клавиатуру");
        self.text_broker.deliver_platform_result(TextInputResult {
            id: request.id,
            outcome: TextInputOutcome::Entered(text.to_owned()),
        });
        self.ui_frames(3);
    }

    /// Есть ли на странице ползунок `target`.
    pub fn page_has_slider(&self, page: SettingsPage, target: SliderTarget) -> bool {
        self.rows_of(page)
            .iter()
            .any(|row| matches!(row.intent, RowIntent::Slider { target: found, .. } if found == target))
    }
}
