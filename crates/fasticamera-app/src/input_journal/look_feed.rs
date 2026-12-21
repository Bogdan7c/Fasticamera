//! Запись-вход вида картинки: `look_recipe` (E133, E136, FR108).
//!
//! Вид картинки задаёт человек (пресет, ручки, основа), а владелец живого рецепта — исполнитель вида
//! ([`crate::look_effects::LookEffects`]) поверх библиотеки пресетов. Запись несёт рецепт целиком (JSON) и его отпечаток
//! ([`LookRecipe::fingerprint`]): по отпечатку видно, что рецепт не менялся, а целиком — чтобы порту не нужна была
//! библиотека пресетов телефона.
//!
//! # Когда пишем
//! * на каждое принятое намерение, которое изменило рецепт (одинаковый отпечаток подряд не пишется);
//! * на первом кадре после открытия каждого файла журнала — повтор действующего рецепта с причиной
//!   `journal_file_start` (E136), чтобы файл знал вид, выставленный задолго до его начала.
//!
//! Режим показа «чистый вид» (зажатая кнопка) и заявка сценария замера на вид — это показ в видоискателе, а не решение
//! человека о виде кадра; в журнал они не идут.
//!
//! Журнал выключен — рецепт не собирается и не сериализуется.

use frame_journal::JournalSink;
use frame_journal::record::{BaseRecord, InputCause, LookRecipeRecord, RawJsonPayload};
use look_contract::LookRecipe;

use super::file_start::FileStartLedger;

const LOG_TARGET: &str = "fasticamera::input_journal";

/// Лента записей `look_recipe` одного исполнителя вида.
pub struct LookInputFeed {
    sink: JournalSink,
    ledger: FileStartLedger,
    /// Отпечаток рецепта, записанного последним: одинаковые подряд не пишем.
    last_fingerprint: Option<u64>,
}

impl Default for LookInputFeed {
    /// Лента без журнала: приёмник-пустышка, ничего не пишет.
    fn default() -> Self {
        Self::new(JournalSink::disabled())
    }
}

impl LookInputFeed {
    /// Лента в приёмник `sink`.
    pub fn new(sink: JournalSink) -> Self {
        Self {
            sink,
            ledger: FileStartLedger::default(),
            last_fingerprint: None,
        }
    }

    /// Повтор действующего рецепта, если начался новый файл журнала. Дёшево на каждом кадре: одна атомарная проверка,
    /// рецепт строится (`recipe`) только когда повтор действительно нужен.
    pub fn repeat_if_owed(&mut self, recipe: impl FnOnce() -> LookRecipe) {
        let Some(due) = self.ledger.check(&self.sink) else {
            return;
        };
        let recipe = recipe();
        self.emit(&recipe, InputCause::JournalFileStart);
        self.ledger.note_repeated(due);
    }

    /// Рецепт изменился (намерение принято): запись, если отпечаток отличается от записанного последним.
    ///
    /// Порядок у вызывающего: [`Self::repeat_if_owed`] с рецептом ДО намерения, потом применение, потом этот вызов.
    /// Сам он повтор не делает: рецепта «до» у него уже нет, а повтор новым рецептом выдал бы правку за состояние,
    /// выставленное задолго до начала файла (момент правки потерялся бы).
    pub fn note_changed(&mut self, recipe: impl FnOnce() -> LookRecipe) {
        if !self.sink.is_base_active() {
            return;
        }
        let recipe = recipe();
        if self.last_fingerprint != Some(recipe.fingerprint()) {
            self.emit(&recipe, InputCause::Command);
        }
    }

    fn emit(&mut self, recipe: &LookRecipe, cause: InputCause) {
        let fingerprint = recipe.fingerprint();
        let payload = match RawJsonPayload::from_serializable(recipe) {
            Ok(payload) => payload,
            Err(error) => {
                tracing::warn!(target: LOG_TARGET, %error, "рецепт вида не превратился в JSON: запись look_recipe пропущена");
                return;
            }
        };
        let record = LookRecipeRecord {
            recipe: payload,
            fingerprint: Some(fingerprint),
            cause,
        };
        self.sink.emit_base(|| BaseRecord::LookRecipe(Box::new(record)));
        self.last_fingerprint = Some(fingerprint);
    }
}
