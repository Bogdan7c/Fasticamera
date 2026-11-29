//! Право на плашку оператора: кто сейчас владеет подсказкой на экране.
//!
//! Плашка одна на приложение. Сценарии (например, `3a` просит закрыть объектив) показывают на ней свои подсказки и
//! в конце ЛЮБОГО сценария очищают её. Плашка статуса записи не должна топтать чужую подсказку, но обязана
//! вернуться, когда сценарий очистил экран. Правило:
//! * чужой `show` → плашка записи молчит (`Foreign`);
//! * чужой `clear` → экран пуст, плашка записи показывается заново (даже тем же текстом);
//! * свой показ тем же текстом, что уже на экране, не повторяется (платформе не шлём лишних команд).
//!
//! Чужие вызовы приходят через [`PlateAwarePrompts`] — обёртку над сервисом подсказок оболочки, которую
//! composition root отдаёт сценариям. Свои показы идут мимо обёртки, через [`PlateOwnership::present`].

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use shell_contract::commands::CommandOutcome;
use shell_contract::operator_prompt::{OperatorPrompt, OperatorPromptService};

/// Кто на экране.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Holder {
    /// Чужой подсказки нет. `ours` — то, что МЫ показали и что ещё висит (`None` — экран пуст).
    Free { ours: Option<OperatorPrompt> },
    /// Висит чужая подсказка сценария.
    Foreign,
}

/// Итог попытки показать плашку записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presentation {
    /// Показано (платформа приняла команду).
    Shown,
    /// Тот же текст уже на экране: ничего не отправлено.
    Unchanged,
    /// На экране чужая подсказка: плашка записи уступила.
    YieldedToForeign,
    /// Платформа команду не приняла (нет Activity или очередь полна): повторим на следующем тике.
    NotAccepted(CommandOutcome),
    /// Наша плашка убрана с экрана.
    Withdrawn,
    /// Нашей плашки на экране и так нет: ничего не отправлено.
    AlreadyHidden,
}

/// Владелец права на плашку.
pub struct PlateOwnership {
    holder: Mutex<Holder>,
}

impl Default for PlateOwnership {
    fn default() -> Self {
        Self {
            holder: Mutex::new(Holder::Free { ours: None }),
        }
    }
}

impl PlateOwnership {
    fn lock(&self) -> MutexGuard<'_, Holder> {
        // Под замком только присваивания: после паники в другом потоке значение целое.
        self.holder.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Показывает плашку записи через `service`, если право есть и текст изменился.
    /// Проверка и показ идут под одним замком: чужой `show` не вклинится между ними.
    pub fn present(&self, prompt: &OperatorPrompt, service: &dyn OperatorPromptService) -> Presentation {
        let mut holder = self.lock();
        match &*holder {
            Holder::Foreign => Presentation::YieldedToForeign,
            Holder::Free { ours: Some(shown) } if shown == prompt => Presentation::Unchanged,
            Holder::Free { .. } => match service.show(prompt) {
                CommandOutcome::Queued => {
                    *holder = Holder::Free {
                        ours: Some(prompt.clone()),
                    };
                    Presentation::Shown
                }
                refused => Presentation::NotAccepted(refused),
            },
        }
    }

    /// Убирает НАШУ плашку с экрана. Чужую подсказку сценария не трогает: её снимет сам сценарий.
    pub fn withdraw(&self, service: &dyn OperatorPromptService) -> Presentation {
        let mut holder = self.lock();
        match &*holder {
            Holder::Foreign => Presentation::YieldedToForeign,
            Holder::Free { ours: None } => Presentation::AlreadyHidden,
            Holder::Free { ours: Some(_) } => match service.clear() {
                CommandOutcome::Queued => {
                    *holder = Holder::Free { ours: None };
                    Presentation::Withdrawn
                }
                refused => Presentation::NotAccepted(refused),
            },
        }
    }

    /// Чужой сценарий показал подсказку.
    fn foreign_shown(&self) {
        *self.lock() = Holder::Foreign;
    }

    /// Чужой сценарий очищает экран через `service`. Очистка платформы и смена права идут под ОДНИМ замком
    /// (как у `present`/`withdraw`): плашка записи не покажется между ними и не будет тут же стёрта, оставив
    /// владельца с уверенностью «плашка висит» (`Unchanged`). Возвращает ответ платформы.
    fn foreign_clear(&self, service: &dyn OperatorPromptService) -> CommandOutcome {
        let mut holder = self.lock();
        *holder = Holder::Free { ours: None };
        service.clear()
    }

    /// Чья подсказка сейчас: `true` — чужая (для тестов и диагностики).
    pub fn is_yielded_to_foreign(&self) -> bool {
        matches!(*self.lock(), Holder::Foreign)
    }
}

/// Сервис подсказок для сценариев: пропускает вызовы платформе и сообщает владельцу права, что экран сменился.
pub struct PlateAwarePrompts {
    inner: Arc<dyn OperatorPromptService>,
    ownership: Arc<PlateOwnership>,
}

impl PlateAwarePrompts {
    pub fn new(inner: Arc<dyn OperatorPromptService>, ownership: Arc<PlateOwnership>) -> Self {
        Self { inner, ownership }
    }
}

impl OperatorPromptService for PlateAwarePrompts {
    fn show(&self, prompt: &OperatorPrompt) -> CommandOutcome {
        // Право меняем ДО отправки: плашка записи не успеет перебить подсказку между двумя шагами.
        self.ownership.foreign_shown();
        self.inner.show(prompt)
    }

    fn clear(&self) -> CommandOutcome {
        self.ownership.foreign_clear(&*self.inner)
    }
}

#[cfg(test)]
mod tests {
    use shell_contract::operator_prompt::OperatorPromptKind;

    use super::*;
    use crate::operator_prompt_fake::{FakePrompts, PromptEvent};

    fn prompt(text: &str) -> OperatorPrompt {
        OperatorPrompt::new(OperatorPromptKind::Info, text, "")
    }

    fn rig() -> (Arc<FakePrompts>, Arc<PlateOwnership>, PlateAwarePrompts) {
        let platform = Arc::new(FakePrompts::default());
        let ownership = Arc::new(PlateOwnership::default());
        let scenario_side = PlateAwarePrompts::new(
            Arc::clone(&platform) as Arc<dyn OperatorPromptService>,
            Arc::clone(&ownership),
        );
        (platform, ownership, scenario_side)
    }

    #[test]
    fn same_text_is_not_sent_twice() {
        let (platform, ownership, _) = rig();
        assert_eq!(ownership.present(&prompt("a"), &*platform), Presentation::Shown);
        assert_eq!(ownership.present(&prompt("a"), &*platform), Presentation::Unchanged);
        assert_eq!(ownership.present(&prompt("b"), &*platform), Presentation::Shown);
        assert_eq!(platform.shown(), vec![prompt("a"), prompt("b")]);
    }

    #[test]
    fn foreign_prompt_silences_the_plate_until_the_scenario_clears_the_screen() {
        let (platform, ownership, scenario_side) = rig();
        assert_eq!(ownership.present(&prompt("rec"), &*platform), Presentation::Shown);
        scenario_side.show(&prompt("закрой объектив"));
        assert_eq!(
            ownership.present(&prompt("rec 2"), &*platform),
            Presentation::YieldedToForeign
        );
        assert_eq!(
            platform.shown(),
            vec![prompt("rec"), prompt("закрой объектив")],
            "чужую подсказку не перебили"
        );
        // Сценарий кончился и очистил плашку: плашка записи возвращается, даже с тем же текстом.
        scenario_side.clear();
        assert_eq!(ownership.present(&prompt("rec 2"), &*platform), Presentation::Shown);
        assert_eq!(
            platform.events().last(),
            Some(&PromptEvent::Shown(prompt("rec 2"))),
            "после очистки плашка записи показана снова"
        );
    }

    #[test]
    fn repeating_the_text_after_a_foreign_clear_shows_it_again() {
        let (platform, ownership, scenario_side) = rig();
        ownership.present(&prompt("rec"), &*platform);
        scenario_side.show(&prompt("чужое"));
        scenario_side.clear();
        assert_eq!(ownership.present(&prompt("rec"), &*platform), Presentation::Shown);
        assert_eq!(
            platform.shown().iter().filter(|shown| **shown == prompt("rec")).count(),
            2
        );
    }

    /// Платформа, у которой `clear` длится: за это время плашка записи (другой поток) пытается показаться.
    struct SlowClearPlatform {
        recorded: Arc<FakePrompts>,
        ownership: Arc<PlateOwnership>,
        /// Поток плашки: его дожидается тест ПОСЛЕ очистки (внутри `clear` держится замок владельца).
        presenter: Mutex<Option<std::thread::JoinHandle<Presentation>>>,
    }

    impl OperatorPromptService for SlowClearPlatform {
        fn show(&self, prompt: &OperatorPrompt) -> CommandOutcome {
            self.recorded.show(prompt)
        }

        fn clear(&self) -> CommandOutcome {
            let ownership = Arc::clone(&self.ownership);
            let recorded = Arc::clone(&self.recorded);
            let presenter = std::thread::spawn(move || ownership.present(&prompt("rec"), &*recorded));
            // Даём плашке шанс вклиниться в середину очистки.
            std::thread::sleep(std::time::Duration::from_millis(150));
            let outcome = self.recorded.clear();
            *self.presenter.lock().expect("замок") = Some(presenter);
            outcome
        }
    }

    #[test]
    fn plate_shown_during_a_foreign_clear_lands_after_it_and_the_owner_stays_truthful() {
        let recorded = Arc::new(FakePrompts::default());
        let ownership = Arc::new(PlateOwnership::default());
        let platform = Arc::new(SlowClearPlatform {
            recorded: Arc::clone(&recorded),
            ownership: Arc::clone(&ownership),
            presenter: Mutex::new(None),
        });
        let scenario_side = PlateAwarePrompts::new(Arc::clone(&platform) as _, Arc::clone(&ownership));
        scenario_side.show(&prompt("чужое"));
        scenario_side.clear();
        let presenter = platform
            .presenter
            .lock()
            .expect("замок")
            .take()
            .expect("плашка пыталась показаться");
        assert_eq!(presenter.join().expect("поток плашки"), Presentation::Shown);
        // Плашка записи не может оказаться МЕЖДУ отметкой «экран чист» и очисткой платформы.
        assert_eq!(
            recorded.events(),
            vec![
                PromptEvent::Shown(prompt("чужое")),
                PromptEvent::Cleared,
                PromptEvent::Shown(prompt("rec")),
            ],
            "плашка записи показана после очистки, а не стёрта ею"
        );
        assert_eq!(
            ownership.present(&prompt("rec"), &*recorded),
            Presentation::Unchanged,
            "владелец знает, что плашка действительно на экране"
        );
    }

    #[test]
    fn platform_refusal_is_retried_not_remembered_as_shown() {
        let (platform, ownership, _) = rig();
        platform.set_outcome(Some(CommandOutcome::NotAttached));
        assert_eq!(
            ownership.present(&prompt("a"), &*platform),
            Presentation::NotAccepted(CommandOutcome::NotAttached)
        );
        platform.set_outcome(None);
        assert_eq!(ownership.present(&prompt("a"), &*platform), Presentation::Shown);
    }
}
