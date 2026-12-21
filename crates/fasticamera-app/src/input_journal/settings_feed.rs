//! Записи-входы настроек: `settings_state` (состояние в силе) и `settings_change` (изменение) — E135, E136, FR108.
//!
//! # Кто владелец
//! Значения владеет `app-config::SettingsStore`, а исполнитель настроек экрана ([`crate::app_settings::SettingsRuntime`])
//! — единственное место, где приложение узнаёт о каждом новом снимке. Он и ведёт эту ленту: [`SettingsInputFeed::observe`]
//! зовётся на каждом кадре и вокруг принятого изменения.
//!
//! # Что пишем
//! * `settings_state` — действующие настройки целиком (выбор человека с закрепами запуска) и имена закрепов, причина
//!   `journal_file_start`: на первой возможности после открытия каждого файла журнала;
//! * `settings_change` — разница ДЕЙСТВУЮЩИХ настроек «до» и «после» по листьям. Разница считается от действующих, а не
//!   от выбранных: смена закреплённого пункта на действующее значение не влияет, и порту записи о ней не нужно.
//!
//! У записей настроек нет ключа кадра (`after`, E135): у владельца настроек нет кадров, место среди кадров читатель
//! восстанавливает по сквозному номеру `n`.
//!
//! # Порядок
//! Повтор состояния идёт ДО записи изменения: прежнее состояние в файле стоит раньше изменения, которое его меняет.
//! Для этого [`SettingsInputFeed::observe`] зовут и перед принятием изменения (старый снимок), и после (новый).

use std::sync::Arc;

use app_config::{LaunchPins, SettingsLeafChange, diff_settings};
use frame_journal::JournalSink;
use frame_journal::record::{
    BaseRecord, InputCause, RawJsonPayload, SettingChangeEntry, SettingsChangeRecord, SettingsStateRecord,
};
use settings_contract::SettingsSnapshot;

use super::effective_settings::EffectiveSettings;
use super::file_start::FileStartLedger;

const LOG_TARGET: &str = "fasticamera::input_journal";

/// Лента записей-входов настроек одного экрана.
pub struct SettingsInputFeed {
    sink: JournalSink,
    ledger: FileStartLedger,
    /// Снимок, который лента видела последним: от него считается разница. `None` — ещё ничего не видела.
    last_seen: Option<Arc<SettingsSnapshot>>,
}

impl SettingsInputFeed {
    /// Лента в приёмник `sink`; приёмник-пустышка делает её бездействующей.
    pub fn new(sink: JournalSink) -> Self {
        Self {
            sink,
            ledger: FileStartLedger::default(),
            last_seen: None,
        }
    }

    /// Журнал принимает записи сейчас (по нему вызывающий решает, нужно ли вообще готовить данные).
    pub fn is_recording_inputs(&self) -> bool {
        self.sink.is_base_active()
    }

    /// Смотрит на актуальный снимок: повторяет состояние, если начался новый файл, и пишет изменение, если снимок
    /// сменился с прошлого раза. Журнал выключен — только запоминает снимок (работы ноль).
    pub fn observe(&mut self, snapshot: &Arc<SettingsSnapshot>, pins: &LaunchPins) {
        let previous = self.last_seen.replace(Arc::clone(snapshot));
        let Some(due) = self.ledger.check(&self.sink) else {
            self.note_change(previous.as_ref(), snapshot, pins);
            return;
        };
        // Состояние «до» повторяется раньше изменения: в файле оно стоит перед ним. Если снимок уже сменился, то «до»
        // — это прежний снимок, а не новый.
        let standing = previous.as_ref().unwrap_or(snapshot);
        self.emit_state(&EffectiveSettings::of(&standing.settings, pins));
        self.ledger.note_repeated(due);
        self.note_change(previous.as_ref(), snapshot, pins);
    }

    /// Изменение между прошлым и нынешним снимком: запись, если действующие настройки разошлись.
    fn note_change(
        &self,
        previous: Option<&Arc<SettingsSnapshot>>,
        current: &Arc<SettingsSnapshot>,
        pins: &LaunchPins,
    ) {
        let Some(previous) = previous else {
            return;
        };
        if Arc::ptr_eq(previous, current) || !self.sink.is_base_active() {
            return;
        }
        let before = EffectiveSettings::of(&previous.settings, pins);
        let after = EffectiveSettings::of(&current.settings, pins);
        let changes = match diff_settings(&before.settings, &after.settings) {
            Ok(changes) => changes,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "разница настроек не посчитана: запись settings_change пропущена");
                return;
            }
        };
        if changes.is_empty() {
            return;
        }
        let Some(record) = change_record_of(&changes) else {
            return;
        };
        self.sink.emit_base(|| BaseRecord::SettingsChange(Box::new(record)));
    }

    /// Записывает действующие настройки целиком с причиной «начало файла».
    fn emit_state(&self, effective: &EffectiveSettings) {
        let settings = match RawJsonPayload::from_serializable(&effective.settings) {
            Ok(settings) => settings,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "настройки не превратились в JSON: запись settings_state пропущена");
                return;
            }
        };
        let record = SettingsStateRecord {
            settings,
            pinned: effective.pinned.clone(),
            cause: InputCause::JournalFileStart,
        };
        self.sink.emit_base(|| BaseRecord::SettingsState(Box::new(record)));
    }
}

/// Запись `settings_change` из списка изменившихся листьев. `None` — значение листа не превратилось в JSON (лог).
fn change_record_of(changes: &[SettingsLeafChange]) -> Option<SettingsChangeRecord> {
    let mut entries = Vec::with_capacity(changes.len());
    for change in changes {
        match RawJsonPayload::from_serializable(&change.value) {
            Ok(value) => entries.push(SettingChangeEntry {
                path: change.path.clone(),
                value,
            }),
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, path = %change.path, %error, "значение настройки не превратилось в JSON: запись settings_change пропущена");
                return None;
            }
        }
    }
    Some(SettingsChangeRecord { changes: entries })
}
