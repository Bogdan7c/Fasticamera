//! Разовый перенос выбора белого из прежнего `white.json` (решение 347).
//!
//! `white.json` остаётся владельцем последней белой и режима Auto; сюда переезжают только
//! правило возврата и скорость слежения. Приложение читает их из `white.json` само и передаёт сюда.

use settings_contract::{AppSettings, SettingsWarning, WhiteFollowSpeed, WhiteOnReturn};

/// Откуда взять прежний выбор белого в ЭТОМ запуске. Явное намерение вместо «пустого» значения: пустой выбор
/// («человек ничего не выбирал») и «файла белой в этом запуске нет» — разные вещи. Второе нельзя превращать в
/// отметку «перенесено»: запуск без памяти белой (smoke, `white_memory = none`) сжёг бы перенос навсегда.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LegacyWhiteSource {
    /// Память белой в этом запуске недоступна (выключена или не прочиталась): ничего не переносим и отметку
    /// «перенесено» НЕ ставим — следующий нормальный запуск перенесёт выбор.
    UnavailableThisRun,
    /// Память белой прочитана; внутри то, что в ней найдено (может быть пусто — тогда переносить нечего,
    /// но отметка ставится: файл белой был, и выбора в нём нет).
    Available(LegacyWhiteChoices),
}

/// Выбор белого, найденный приложением в `white.json` (`None` — человек этого не выбирал).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LegacyWhiteChoices {
    /// Правило возврата.
    pub on_return: Option<WhiteOnReturn>,
    /// Скорость слежения, мс (отображается на ближайшую из [`WhiteFollowSpeed`]).
    pub follow_transition_ms: Option<u32>,
}

/// Накладывает прежний выбор на настройки. Возвращает предупреждение-сведение, если что-то перенесено.
pub(crate) fn import_legacy_white(settings: &mut AppSettings, legacy: LegacyWhiteChoices) -> Option<SettingsWarning> {
    let follow_speed = legacy.follow_transition_ms.map(WhiteFollowSpeed::nearest_to_ms);
    if let Some(rule) = legacy.on_return {
        settings.white.on_return = rule;
    }
    if let Some(speed) = follow_speed {
        settings.white.follow_speed = speed;
    }
    (legacy.on_return.is_some() || follow_speed.is_some()).then_some(SettingsWarning::LegacyWhiteImported {
        on_return: legacy.on_return,
        follow_speed,
    })
}
