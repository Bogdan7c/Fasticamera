//! Раздача RAW-сцен на компьютер по домашней сети: тумблер «Share Scenes» и состояние службы глазами экрана
//! (план `flight-recorder`, `sim-04b`).
//!
//! Это состояние ЭКРАНА, а не настройка: тумблер живёт до закрытия приложения, в снимок настроек, `SettingChange`
//! и `settings.json` он не попадает. О сети экран ничего не знает: он хранит выбор человека и последний факт
//! приложения, а запуск и остановку сервера делает приложение по `Effect::SetSceneSharing`.
//!
//! # Правило двух источников
//! * **Положение тумблера** — намерение человека. Его меняет только нажатие ([`SceneSharing::tap`]), сразу, не
//!   дожидаясь приложения. Факт приложения положение не трогает НИКОГДА: поздний ответ о прежнем состоянии не может
//!   «отщёлкнуть» тумблер.
//! * **Статус** ([`SceneSharingStatus`]) — факт приложения: что со службой на самом деле. Нажатие забывает прошлый
//!   факт (он относился к прежнему положению).
//! * Пока тумблер выключен, любой факт игнорируется: `Off` от приложения — норма (оно подтверждает остановку), а
//!   запоздавший `Ready` или `Starting` о прошлом включении показывать нельзя (адреса на выключенном тумблере нет).
//! * Тумблер включён, а факта нет или он `Off`, — приложение ещё не ответило на просьбу: это «запускается»
//!   ([`SceneSharingView::Starting`]), а не «выключено».
//!
//! # Остаток, который экран закрыть не может
//! Быстрое «вкл → выкл → вкл»: запоздавший `Ready` первого включения неотличим от `Ready` второго (в контракте
//! нет номера поколения). Приложение шлёт факты по порядку и вторым ответом поправит; экран лишний раз показать
//! прежний адрес может на один кадр.

/// Положение тумблера «Share Scenes»: выбор человека.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SceneSharingSwitch {
    /// Раздача не нужна (по умолчанию при каждом запуске приложения).
    #[default]
    Off,
    /// Человек хочет раздавать сцены.
    On,
}

impl SceneSharingSwitch {
    /// Включён ли тумблер.
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }

    /// Противоположное положение.
    pub const fn toggled(self) -> Self {
        match self {
            Self::Off => Self::On,
            Self::On => Self::Off,
        }
    }
}

/// Что со службой раздачи на самом деле: факт, который присылает приложение.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SceneSharingStatus {
    /// Служба не работает (порт закрыт).
    #[default]
    Off,
    /// Запускается: сервер ещё не слушает.
    Starting,
    /// Слушает: компьютер может подключаться по `address`.
    Ready {
        /// Адрес для компьютера вида `192.168.50.10:47110`; текст строит приложение.
        address: String,
    },
    /// Включено, но Wi-Fi нет: раздавать некому.
    NoNetwork,
    /// Не запустилась (порт занят, сбой сокета).
    Failed,
}

/// Что показывает страница: производное от положения тумблера и факта (см. правило в шапке модуля).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneSharingView<'a> {
    /// Тумблер выключен: что бы ни пришло от приложения.
    Off,
    /// Тумблер включён, приложение ещё не подтвердило запуск.
    Starting,
    /// Служба слушает; адрес показывается отдельной строкой.
    Ready { address: &'a str },
    /// Включено, но нет Wi-Fi.
    NoNetwork,
    /// Не запустилась.
    Failed,
}

/// Итог приёма факта приложения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StatusVerdict {
    /// Факт запомнен, вид страницы мог измениться.
    Applied,
    /// Факт такой же, как уже известный: ничего не изменилось.
    Unchanged,
    /// Тумблер выключен: факт отброшен как устаревший.
    IgnoredWhileSwitchOff,
}

/// Состояние раздачи на экране: выбор человека и последний факт приложения.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SceneSharing {
    switch: SceneSharingSwitch,
    status: SceneSharingStatus,
}

impl SceneSharing {
    /// Положение тумблера (выбор человека).
    pub fn switch(&self) -> SceneSharingSwitch {
        self.switch
    }

    /// Последний принятый факт приложения (при выключенном тумблере всегда `Off`).
    pub fn status(&self) -> &SceneSharingStatus {
        &self.status
    }

    /// Что показывает страница сейчас.
    pub fn view(&self) -> SceneSharingView<'_> {
        if !self.switch.is_on() {
            return SceneSharingView::Off;
        }
        match &self.status {
            SceneSharingStatus::Off | SceneSharingStatus::Starting => SceneSharingView::Starting,
            SceneSharingStatus::Ready { address } => SceneSharingView::Ready { address },
            SceneSharingStatus::NoNetwork => SceneSharingView::NoNetwork,
            SceneSharingStatus::Failed => SceneSharingView::Failed,
        }
    }

    /// Нажатие на тумблер: положение меняется сразу, прошлый факт забывается. Возвращает новое положение — то, о
    /// чём надо попросить приложение.
    pub(crate) fn tap(&mut self) -> SceneSharingSwitch {
        self.switch = self.switch.toggled();
        self.status = SceneSharingStatus::Off;
        self.switch
    }

    /// Положение, которое сообщило приложение (закреп запуска, экран поставлен заново при живой раздаче): ставится как
    /// есть, прошлый факт забывается — он относился к прежнему положению. `false` — положение уже было таким.
    pub(crate) fn restore_switch(&mut self, switch: SceneSharingSwitch) -> bool {
        if self.switch == switch {
            return false;
        }
        self.switch = switch;
        self.status = SceneSharingStatus::Off;
        true
    }

    /// Факт приложения. Положение тумблера он не меняет; при выключенном тумблере отбрасывается.
    pub(crate) fn accept_status(&mut self, status: SceneSharingStatus) -> StatusVerdict {
        if !self.switch.is_on() {
            return StatusVerdict::IgnoredWhileSwitchOff;
        }
        if self.status == status {
            return StatusVerdict::Unchanged;
        }
        self.status = status;
        StatusVerdict::Applied
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> SceneSharingStatus {
        SceneSharingStatus::Ready {
            address: "192.168.50.10:47110".to_owned(),
        }
    }

    fn switched_on() -> SceneSharing {
        let mut sharing = SceneSharing::default();
        sharing.tap();
        sharing
    }

    #[test]
    fn a_fresh_state_is_off_and_shows_off() {
        let sharing = SceneSharing::default();
        assert_eq!(sharing.switch(), SceneSharingSwitch::Off);
        assert_eq!(sharing.view(), SceneSharingView::Off);
    }

    #[test]
    fn a_tap_flips_the_switch_at_once_and_says_which_way() {
        let mut sharing = SceneSharing::default();
        assert_eq!(sharing.tap(), SceneSharingSwitch::On);
        assert_eq!(sharing.switch(), SceneSharingSwitch::On);
        assert_eq!(
            sharing.view(),
            SceneSharingView::Starting,
            "приложение ещё не ответило: запускается, не «выключено»"
        );
        assert_eq!(sharing.tap(), SceneSharingSwitch::Off);
        assert_eq!(sharing.view(), SceneSharingView::Off);
    }

    #[test]
    fn the_view_follows_the_switch_and_the_fact_table() {
        let cases = [
            (false, SceneSharingStatus::Off, SceneSharingView::Off),
            (false, SceneSharingStatus::Starting, SceneSharingView::Off),
            (false, ready(), SceneSharingView::Off),
            (false, SceneSharingStatus::NoNetwork, SceneSharingView::Off),
            (false, SceneSharingStatus::Failed, SceneSharingView::Off),
            (true, SceneSharingStatus::Off, SceneSharingView::Starting),
            (true, SceneSharingStatus::Starting, SceneSharingView::Starting),
            (
                true,
                ready(),
                SceneSharingView::Ready {
                    address: "192.168.50.10:47110",
                },
            ),
            (true, SceneSharingStatus::NoNetwork, SceneSharingView::NoNetwork),
            (true, SceneSharingStatus::Failed, SceneSharingView::Failed),
        ];
        for (on, status, expected) in cases {
            let mut sharing = if on { switched_on() } else { SceneSharing::default() };
            sharing.accept_status(status.clone());
            assert_eq!(sharing.view(), expected, "тумблер {on}, факт {status:?}");
        }
    }

    #[test]
    fn a_late_fact_after_switching_off_neither_shows_nor_flips_the_switch() {
        let mut sharing = switched_on();
        assert_eq!(sharing.accept_status(ready()), StatusVerdict::Applied);
        sharing.tap();

        assert_eq!(sharing.accept_status(ready()), StatusVerdict::IgnoredWhileSwitchOff);

        assert_eq!(sharing.switch(), SceneSharingSwitch::Off, "тумблер не отщёлкнулся");
        assert_eq!(sharing.view(), SceneSharingView::Off, "адреса на выключенном нет");
        assert_eq!(sharing.status(), &SceneSharingStatus::Off, "факт не запомнен");
    }

    #[test]
    fn off_from_the_app_while_the_switch_is_off_is_the_normal_confirmation() {
        let mut sharing = SceneSharing::default();
        assert_eq!(
            sharing.accept_status(SceneSharingStatus::Off),
            StatusVerdict::IgnoredWhileSwitchOff
        );
        assert_eq!(sharing, SceneSharing::default());
    }

    #[test]
    fn switching_on_again_forgets_the_old_address() {
        let mut sharing = switched_on();
        sharing.accept_status(ready());
        sharing.tap();
        sharing.tap();

        assert_eq!(sharing.view(), SceneSharingView::Starting);
    }

    #[test]
    fn a_repeated_fact_is_reported_unchanged() {
        let mut sharing = switched_on();
        assert_eq!(
            sharing.accept_status(SceneSharingStatus::NoNetwork),
            StatusVerdict::Applied
        );
        assert_eq!(
            sharing.accept_status(SceneSharingStatus::NoNetwork),
            StatusVerdict::Unchanged
        );
    }

    #[test]
    fn facts_never_move_the_switch_while_it_is_on() {
        let mut sharing = switched_on();
        for status in [
            SceneSharingStatus::Off,
            SceneSharingStatus::Failed,
            SceneSharingStatus::NoNetwork,
        ] {
            sharing.accept_status(status);
            assert_eq!(sharing.switch(), SceneSharingSwitch::On);
        }
    }
}
