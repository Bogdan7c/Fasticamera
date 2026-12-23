//! Белая в движке: владелец ([`owner::WhiteOwner`]), его границы с рендером и памятью, и точки входа движка.
//!
//! Раскладка:
//! * `owner` — чистая машина состояний (кто держит белую, какая заявка источнику, сроки);
//! * `follow` — слежение за источником: режим, темп, мёртвая зона, заморозка блокировкой;
//! * `journal` — строки журнала о белой (редкие события, не на кадр);
//! * `limits` — прижим значения к пределам конфига;
//! * `state_journal` — запись `white_state` в журнал («чёрный ящик») и её повтор (FR36);
//! * этот файл — [`WhiteEngine`]: машина + ящик указаний рендеру + ящик ответов + память; он превращает
//!   уведомления машины в события и записи памяти и публикует указание, **когда оно изменилось**;
//! * `hooks` — методы `CameraEngine`: команды, возобновление, поток, ответы, сроки.
//!
//! Белая живёт **вне** `Desired`: `Close`, `ApplyControls`, `SwitchTo` её не трогают (WB25, WB27).

/// Номер версии алгоритма белой (кто держит белую, слежение за источником, мёртвая зона, сроки). Пишется в сцену;
/// сверка при несовпадении отказывает.
///
/// Когда растить: правка, после которой на тех же показаниях источника и командах рендеру уходят другие указания —
/// здесь или в применении белой на потоке рендера (`render-loop`, переходы и холодный старт).
pub const ALGORITHM_VERSION: u32 = 1;

mod follow;
mod hooks;
mod human_intent;
mod journal;
mod limits;
mod owner;
#[cfg(test)]
mod owner_tests;
mod state_journal;

use std::time::Instant;

use camera_contract::three_a::{AeAfLock, DirectiveGeneration, DirectiveSlot};
use camera_contract::white::{
    HeldWhite, WhiteAdjustment, WhiteAnswerChannel, WhiteDirective, WhiteOrigin, WhiteSourceId, WhiteTransition,
};

use crate::command::{CommandId, InvalidStateReason};
use crate::event::CameraEvent;
use crate::white::{
    RememberedOrigin, ResumeRuleChoice, WhiteConfig, WhiteFollowPause, WhiteFollowSpeed, WhiteMemory,
    WhiteMemoryRecord, WhiteMemoryStartup, WhiteResumeRule, WhiteStatus, WhiteWiring,
};
use follow::{FollowChange, FollowTick};
pub(super) use human_intent::{HeldWhiteIntent, WhiteHumanIntent};
use owner::{FrameEffect, ManualOutcome, WhiteNotice, WhiteOwner, WhiteRemembered};
use state_journal::{WhiteStateHint, WhiteStateJournal, WhiteStateView};

/// Владелец белого вместе с его границами.
pub(super) struct WhiteEngine {
    owner: WhiteOwner,
    directives: DirectiveSlot<WhiteDirective>,
    /// Что опубликовано последним: то же самое второй раз не публикуется.
    last_published: Option<WhiteDirective>,
    answers: WhiteAnswerChannel,
    /// Поколение последнего прочитанного ответа.
    seen_answer: Option<DirectiveGeneration>,
    memory: Box<dyn WhiteMemory>,
    saves_requested: u64,
    /// Память приняла записи, которые с прошлого `flush` не сбрасывались: уход в фон должен её подтолкнуть.
    unflushed_saves: bool,
    /// Белая, до которой довело слежение, ещё не переданная памяти. Переезды идут несколько раз в секунду, а помнить
    /// нужен только последний: он передаётся, когда слежение выключили или приложение ушло в фон. Убитый на переднем
    /// плане процесс ничего не теряет: запомненное слежение само спросит источник.
    unsaved_followed: Option<HeldWhite>,
    /// События, ещё не отданные движку (движок выкладывает их в нужный момент относительно итога команды).
    events: Vec<CameraEvent>,
    /// Поколение последней публикации указания рендеру (его несёт запись `white_state`). Помнится всегда: одно
    /// число, а связать запись с кадром рендера иначе нечем.
    last_generation: Option<DirectiveGeneration>,
    /// Запись состояния белого в журнал и память её повтора (E10: только наблюдает).
    journal: WhiteStateJournal,
}

impl WhiteEngine {
    /// Владелец со стартовой белой; указание публикуется сразу, чтобы рендер видел белую с первого кадра.
    /// Заявка источнику при создании не заводится: «возобновление» (WB22) — это возврат из фона, а приложение
    /// стартует в фоне и получает `EnterForeground` на первом `Resumed`.
    pub(super) fn new(config: WhiteConfig, wiring: WhiteWiring) -> Self {
        // Номера заявок не переиспользуются и между запусками движка над одним ящиком ответов:
        // ответ, оставшийся от прежнего движка, не должен совпасть с первой заявкой нового.
        let first_request = wiring
            .answers
            .newer_than(None)
            .map_or(1, |(_, answer)| answer.request.0.saturating_add(1));
        let mut engine = Self {
            owner: WhiteOwner::new(
                config,
                wiring.opening_source,
                WhiteRemembered {
                    white: wiring.remembered,
                    resume_rule: wiring.remembered_resume_rule,
                    follow: wiring.remembered_follow,
                },
                first_request,
            )
            .starting_as(wiring.start),
            directives: wiring.directives,
            last_published: None,
            answers: wiring.answers,
            seen_answer: None,
            memory: wiring.memory,
            saves_requested: 0,
            unflushed_saves: false,
            unsaved_followed: None,
            events: Vec::new(),
            last_generation: None,
            journal: WhiteStateJournal::default(),
        };
        if let WhiteMemoryStartup::Unreadable { reason } = engine.owner.memory_startup() {
            tracing::warn!(target: journal::LOG_TARGET, %reason, "память белой не читается, взят запасной свет");
        }
        journal::white_started(&engine.owner.held());
        engine.settle();
        engine
    }

    /// Подключить приёмник журнала. Белая уже опубликована при создании: первую запись положит повтор (FR36).
    pub(super) fn attach_journal(&mut self, sink: frame_journal::JournalSink) {
        self.journal.attach(sink);
    }

    /// Действующая белая (без копии статуса).
    pub(super) fn held(&self) -> HeldWhite {
        self.owner.held()
    }

    /// На результате кадра: повторить состояние, если положено (FR36), и заметить смену режима слежения, которая
    /// пришла без уведомления владельца (блокировка AE/AF).
    pub(super) fn repeat_state_if_owed(&mut self) {
        self.note_state_for_journal(None);
    }

    /// Рука.
    pub(super) fn set_manual(
        &mut self,
        setting: camera_contract::control::WhiteBalanceSetting,
        transition: WhiteTransition,
    ) -> ManualOutcome {
        let outcome = self.owner.set_manual(setting, transition);
        self.settle();
        outcome
    }

    /// Рука, одна ось (вторая — у владельца).
    pub(super) fn adjust_manual(&mut self, adjustment: WhiteAdjustment, transition: WhiteTransition) -> ManualOutcome {
        let outcome = self.owner.adjust_manual(adjustment, transition);
        self.settle();
        outcome
    }

    pub(super) fn take_from_source(
        &mut self,
        command: CommandId,
        source: WhiteSourceId,
        transition: WhiteTransition,
        now: Instant,
    ) {
        self.owner.take_from_source(command, source, transition, now);
        self.settle();
    }

    /// Команда «взять белую» отклонена до заявки.
    pub(super) fn note_take_not_asked(&mut self, command: CommandId, reason: InvalidStateReason) {
        self.owner.note_take_not_asked(command, reason);
    }

    /// Выбор правила возобновления человеком (команда `SetWhiteResumeRule`).
    pub(super) fn choose_resume_rule(&mut self, rule: WhiteResumeRule) -> ResumeRuleChoice {
        let outcome = self.owner.choose_resume_rule(rule);
        self.settle();
        outcome
    }

    /// Следить за источником (команда `FollowWhite`).
    pub(super) fn follow_source(&mut self, source: WhiteSourceId) -> FollowChange {
        let change = self.owner.follow_source(source);
        self.settle();
        change
    }

    /// Выбор скорости слежения (команда `SetWhiteFollowSpeed`).
    pub(super) fn choose_follow_speed(&mut self, speed: WhiteFollowSpeed) -> FollowChange {
        let change = self.owner.choose_follow_speed(speed);
        self.settle();
        change
    }

    /// Пауза слежения от экрана (команда `SetWhiteFollowPause`).
    pub(super) fn set_follow_pause(&mut self, pause: WhiteFollowPause) -> FollowChange {
        let (change, effect) = self.owner.set_follow_pause(pause);
        if effect == FrameEffect::RequestChanged {
            self.settle();
        }
        // Пауза меняет режим слежения без уведомления владельца.
        self.note_state_for_journal(None);
        change
    }

    /// Действующая блокировка AE/AF. Зовётся на каждом кадре, поэтому указание трогает только смена.
    pub(super) fn note_lock(&mut self, lock: AeAfLock) {
        if self.owner.note_lock(lock) == FrameEffect::RequestChanged {
            self.settle();
        }
    }

    pub(super) fn on_foreground(&mut self) {
        self.owner.on_foreground();
        self.settle();
    }

    /// Уход в фон: заявка снимается, а то, что память приняла, но могла отложить (правка шкалы под пальцем),
    /// ложится на диск сразу: фоновый процесс могут убить без предупреждения. `flush` диск на потоке движка не
    /// ждёт. Звать его без новых записей незачем, поэтому движок помнит, было ли несброшенное.
    pub(super) fn on_background(&mut self) {
        self.owner.on_background();
        self.settle();
        self.remember_followed();
        if std::mem::take(&mut self.unflushed_saves) {
            self.memory.flush();
        }
    }

    /// Кадр потока. Кадров много, а меняются от них только срок (на первом) и вопрос слежения (по темпу): указание
    /// и события трогаем, только если заявка действительно сменилась.
    pub(super) fn on_stream_frame(&mut self, now: Instant, tick: FollowTick) {
        if self.owner.on_stream_frame(now, tick) == FrameEffect::RequestChanged {
            self.settle();
        }
    }

    pub(super) fn on_stream_ended(&mut self) {
        self.owner.on_stream_ended();
        self.settle();
    }

    /// Прочитать ответ источника, если он новее прочитанного.
    pub(super) fn poll_answer(&mut self) {
        if let Some((generation, answer)) = self.answers.newer_than(self.seen_answer) {
            self.seen_answer = Some(generation);
            self.owner.on_answer(&answer);
            self.settle();
        }
    }

    pub(super) fn on_deadline(&mut self, now: Instant) {
        self.owner.on_deadline(now);
        self.settle();
    }

    pub(super) fn next_deadline(&self) -> Option<Instant> {
        self.owner.next_deadline()
    }

    /// Белая и заявка сейчас (для статуса и тестов).
    pub(super) fn status(&self) -> WhiteStatus {
        self.owner.status(self.saves_requested)
    }

    /// События, накопленные с прошлого вызова.
    pub(super) fn take_events(&mut self) -> Vec<CameraEvent> {
        std::mem::take(&mut self.events)
    }

    /// После каждого входа: уведомления машины → события и память, указание → рендеру (если изменилось).
    fn settle(&mut self) {
        // Повод записи `white_state` от уведомлений владельца: «белая сменилась» сильнее «слежение сдвинуло».
        let mut journal_hint: Option<WhiteStateHint> = None;
        for notice in self.owner.drain_notices() {
            match notice {
                WhiteNotice::Changed(held) => {
                    journal_hint = Some(WhiteStateHint::Changed);
                    journal::white_changed(&held);
                    // Новая белая заменяет ту, до которой довело слежение: старую помнить уже незачем.
                    self.unsaved_followed = None;
                    self.remember(held);
                    self.events.push(CameraEvent::WhiteChanged { held });
                }
                WhiteNotice::Followed(held) => {
                    journal_hint = journal_hint.or(Some(WhiteStateHint::Followed));
                    journal::white_changed(&held);
                    self.unsaved_followed = Some(held);
                    self.events.push(CameraEvent::WhiteChanged { held });
                }
                WhiteNotice::Adjusted(adjustments) => {
                    self.events.push(CameraEvent::ControlsAdjusted { adjustments });
                }
                WhiteNotice::Finished(result) => {
                    journal::request_finished(&result);
                    self.events.push(CameraEvent::WhiteRequestFinished { result });
                }
                WhiteNotice::ResumeRuleChosen(rule) => {
                    journal::resume_rule_chosen(rule);
                    // Выбор правила — такая же запись памяти, как белая: считается, сбрасывается при уходе в фон.
                    self.saves_requested += 1;
                    self.unflushed_saves = true;
                    self.memory.save_resume_rule(rule);
                    self.events.push(CameraEvent::WhiteResumeRuleChanged { rule });
                }
                WhiteNotice::FollowChanged(follow) => {
                    journal_hint = journal_hint.or(Some(WhiteStateHint::FollowChanged));
                    journal::follow_changed(&follow);
                    self.saves_requested += 1;
                    self.unflushed_saves = true;
                    self.memory.save_follow(follow);
                    self.events.push(CameraEvent::WhiteFollowChanged { follow });
                }
            }
        }
        if !self.owner.is_following() {
            self.remember_followed();
        }
        let directive = self.owner.directive();
        if self.last_published != Some(directive) {
            self.last_generation = Some(self.directives.publish(directive));
            self.last_published = Some(directive);
        }
        // Запись состояния — после публикации: она несёт поколение той публикации, которую вызвало уведомление.
        self.note_state_for_journal(journal_hint);
    }

    /// Сообщить журналу текущее состояние белого. Слой выключен — вид даже не собирается (E13).
    fn note_state_for_journal(&mut self, hint: Option<WhiteStateHint>) {
        if !self.journal.is_active() {
            self.journal.forget();
            return;
        }
        let view = self.state_view();
        self.journal.observe(hint, self.last_generation, view);
    }

    /// Вид состояния для журнала: без копий статуса и без кучи.
    fn state_view(&self) -> WhiteStateView {
        let follow = self.owner.follow_status();
        WhiteStateView {
            held: self.owner.held(),
            follow: follow.state,
            follow_speed_ms: follow.speed.millis(),
            resume_rule: self.owner.resume_rule(),
            request: match self.owner.request_state() {
                crate::white::WhiteRequestState::Waiting { request, .. } => Some(request.0),
                crate::white::WhiteRequestState::Idle { .. } => None,
            },
            transition: self.owner.directive().transition,
        }
    }

    /// Передать памяти белую, до которой довело слежение (если она ещё не передана).
    fn remember_followed(&mut self) {
        if let Some(held) = self.unsaved_followed.take() {
            self.remember(held);
        }
    }

    /// Передать памяти белую, которую стоит помнить; запасной свет не сохраняется.
    fn remember(&mut self, held: HeldWhite) {
        let origin = match held.origin {
            WhiteOrigin::Source(_) => RememberedOrigin::Source,
            WhiteOrigin::Manual => RememberedOrigin::Manual,
            WhiteOrigin::Fallback => return,
        };
        self.saves_requested += 1;
        self.unflushed_saves = true;
        self.memory.save(WhiteMemoryRecord {
            setting: held.setting,
            origin,
        });
    }
}

/// Снимок белого, каким его видит экран ДО первой публикации движка: запомненная белая (а не запасной свет) и
/// пределы из конфига. Строится тем же владельцем, что потом поведёт движок, поэтому значения совпадают.
pub(crate) fn initial_white_status(config: &WhiteConfig, wiring: &WhiteWiring) -> WhiteStatus {
    // Номер первой заявки в снимок не попадает, а движок выберет свой по ящику ответов.
    WhiteOwner::new(
        *config,
        wiring.opening_source,
        WhiteRemembered {
            white: wiring.remembered.clone(),
            resume_rule: wiring.remembered_resume_rule,
            follow: wiring.remembered_follow,
        },
        1,
    )
    .status(0)
}
