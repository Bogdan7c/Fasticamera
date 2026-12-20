//! Связь владельца раздачи с одним экраном: просьбы экрана идут владельцу, факты владельца — экрану.
//!
//! Образец — значок «Debug» (`SettingsRuntime::drive_debug_badge`): каждый экран помнит, что ему уже сказали, а
//! НОВЫЙ экран получает текущее значение на первом кадре (экран переставляется при живой раздаче).
//!
//! # Порядок фактов
//! Владелец держит ровно один последний факт, поэтому экран никогда не видит устаревший `Ready` после более нового
//! факта: промежуточные значения пропускаются, последним приходит актуальное. Нажатие на тумблер забывает у экрана
//! прежний факт, поэтому связь после просьбы шлёт текущий факт заново, даже если он совпал с прежним.

use camera_screen::{SceneSharingSwitch, ScreenAction};

use super::handle::SceneSharingHandle;
use super::journal::SharingJournalFeed;

/// Связь одного экрана с владельцем.
pub struct ScreenSharingLink {
    handle: SceneSharingHandle,
    /// Запись состояния раздачи в журнал «чёрный ящик» (на смену и на каждый новый файл журнала).
    journal: SharingJournalFeed,
    /// Положение тумблера этому экрану уже сообщалось (один раз за экран).
    switch_synced: bool,
    /// Номер факта, который экран уже получил; `None` — ничего не получал или забыл после нажатия.
    delivered_version: Option<u64>,
}

impl ScreenSharingLink {
    /// Связь нового экрана.
    pub fn new(handle: SceneSharingHandle) -> Self {
        Self {
            journal: SharingJournalFeed::new(handle.journal_sink().clone()),
            handle,
            switch_synced: false,
            delivered_version: None,
        }
    }

    /// Нажатие на тумблер: просьба владельцу. Прежний факт экран забыл при нажатии, поэтому следующий опрос
    /// пришлёт текущий.
    pub fn request(&mut self, switch: SceneSharingSwitch) {
        self.handle.request(switch);
        // Нажатие значит, что экран уже знает положение: восстанавливать его не нужно.
        self.switch_synced = true;
        self.delivered_version = None;
    }

    /// Включена ли раздача: намерение человека.
    pub fn is_on(&self) -> bool {
        self.handle.intent().is_on()
    }

    /// Каждый кадр: что нового экрану. Без перемен — пусто и почти бесплатно (одно чтение атомарного числа).
    pub fn poll(&mut self) -> Vec<ScreenAction> {
        let mut actions = Vec::new();
        // Журнал: один атомарный вызов, пока журнал выключен; запись только на смену или новый файл.
        self.journal.poll(&self.handle);
        if !self.switch_synced {
            self.switch_synced = true;
            if self.handle.intent().is_on() {
                // Экран новый и не знает, что раздача включена (закреп запуска, переустановка экрана): сначала
                // положение, потом факт, иначе выключенный тумблер отбросил бы факт.
                actions.push(ScreenAction::SceneSharingSwitchRestored(SceneSharingSwitch::On));
                self.delivered_version = None;
            } else {
                // Выключено: экран по умолчанию уже «выключен», факт `Off` ему не нужен.
                self.delivered_version = Some(self.handle.status_version());
            }
        }
        if self.delivered_version != Some(self.handle.status_version()) {
            let (version, status) = self.handle.status_snapshot();
            self.delivered_version = Some(version);
            actions.push(ScreenAction::SceneSharingStatusChanged(status));
        }
        actions
    }
}
