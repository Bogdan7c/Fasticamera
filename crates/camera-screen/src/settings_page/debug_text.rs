//! Тексты раздела `Debug` (план `flight-recorder`, FR16–FR19): английские, как весь интерфейс, и данные конфига.
//! Все символы обязаны входить в запечённый атлас (`video_tests` проверяет весь конфиг страницы разом).

use serde::{Deserialize, Serialize};

/// Тексты страницы `Debug`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DebugSettingsText {
    /// Строка входа на главной странице и заголовок страницы.
    pub page_title: String,
    /// Подпись группы с тумблером журнала.
    pub flight_recorder_group: String,
    /// Название тумблера журнала.
    pub flight_recorder: String,
    /// Пояснение под тумблером: что пишет, когда, где лежит и с какого момента действует смена.
    /// Настройка применяется сразу (`ApplyMoment::Immediately`), поэтому про «со следующей записи» говорит
    /// этот текст, а не общая сноска момента вступления в силу.
    pub flight_recorder_footnote: String,
    /// Подпись группы с очисткой.
    pub journals_group: String,
    /// Строка очистки в покое.
    pub clear_journals: String,
    /// Строка очистки после первого касания: ждёт второго.
    pub clear_journals_confirm: String,
    /// Пояснение под строкой очистки.
    pub clear_journals_footnote: String,
}

impl Default for DebugSettingsText {
    fn default() -> Self {
        Self {
            page_title: "Debug".to_owned(),
            flight_recorder_group: "Recording".to_owned(),
            flight_recorder: "Flight Recorder".to_owned(),
            flight_recorder_footnote: "Records per-frame camera state while a video is recording. Journals are saved \
                                       in the app folder. Applies from the next recording."
                .to_owned(),
            journals_group: "Journals".to_owned(),
            clear_journals: "Clear Journals".to_owned(),
            clear_journals_confirm: "Tap Again to Clear".to_owned(),
            clear_journals_footnote: "Deletes saved journals. A journal that is recording right now is kept."
                .to_owned(),
        }
    }
}
