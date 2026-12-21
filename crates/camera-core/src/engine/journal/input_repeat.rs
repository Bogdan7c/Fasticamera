//! Повтор входов человека в начале каждого файла журнала (sim-05, E136).
//!
//! # Зачем
//! Вход человека пишется, когда случился. Файл журнала начинается с двухсекундной предыстории: зум, намерение
//! объектива, точка замера, EV, ручные значения, белое руками и фонарик, выставленные раньше, в файле отсутствуют, и
//! читатель входов не узнал бы, с каким состоянием началась запись. Решение владельца входа (E136): состояние в силе
//! повторяет САМ владелец, а журнал лишь сообщает «начался новый файл» ([`JournalSink::file_epoch`]), как для записей
//! слоёв (FR36).
//!
//! # Чем отличается от [`super::repeat::RepeatLedger`]
//! Книга слоя привязана к включённому слою и гасится его выключением. Входы пишутся при любых слоях (FR108), поэтому у
//! них своя книга: она зависит только от включённого журнала и номера файла. Книга слоёв не тронута.
//!
//! # Правила
//! * на момент подключения приёмника движок ещё ничего не слышал от человека: действует умолчание, повторять нечего.
//!   Поэтому книга стартует с номером файла, действующим при подключении; повтор нужен только на СМЕНЕ номера;
//! * номер файла читается один раз за проверку, им же помечается запись: файл, открывшийся между чтением и записью,
//!   вызовет повтор на следующем входе, а не потеряется;
//! * повтор идёт ДО того, как движок решит следующую команду или примет следующее намерение: прежнее состояние в файле
//!   стоит раньше изменения, которое его меняет (читатель восстанавливает порядок по `n`);
//! * повторяется намерение человека, а не решение алгоритма: белая в слежении — это «следить за источником», а не
//!   то значение, до которого её довёл источник; точка, снятая сменой сцены, — уже сброшена, как и у телефона.

use camera_contract::flash::VideoTorchMode;
use camera_contract::three_a::PointOfInterest;
use frame_journal::record::{ActionRecord, FollowPause, StaticLabel, TorchModeRecord, TransitionKind};
use frame_journal::{JournalFileEpoch, JournalSink};

use super::actions::{manual_focus, manual_iso, manual_shutter};
use super::{EngineJournal, translate};
use crate::engine::CameraEngine;
use crate::engine::white::{HeldWhiteIntent, WhiteHumanIntent};
use crate::white::WhiteFollowPause;

/// Для какого файла журнала входы человека уже повторены.
#[derive(Debug)]
pub(in crate::engine) struct InputRepeatLedger {
    written_for_epoch: JournalFileEpoch,
}

/// Повтор нужен для файла `observed_epoch` (им помечается запись после повтора).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine) struct InputRepeatDue {
    observed_epoch: JournalFileEpoch,
}

impl InputRepeatLedger {
    /// Книга, которая считает входы повторёнными для файла `epoch` (файла, действующего при подключении приёмника).
    pub(in crate::engine) const fn starting_at(epoch: JournalFileEpoch) -> Self {
        Self {
            written_for_epoch: epoch,
        }
    }

    /// Проверка на очередном входе. `None` — журнал выключен или файл тот же, что был: делать нечего.
    pub(in crate::engine) fn check(&self, sink: &JournalSink) -> Option<InputRepeatDue> {
        if !sink.is_base_active() {
            return None;
        }
        let observed_epoch = sink.file_epoch();
        (observed_epoch != self.written_for_epoch).then_some(InputRepeatDue { observed_epoch })
    }

    /// Состояние отдано приёмнику: для файла `due.observed_epoch` повтор не нужен.
    pub(in crate::engine) fn note_written(&mut self, due: InputRepeatDue) {
        self.written_for_epoch = due.observed_epoch;
    }
}

impl EngineJournal {
    /// Нужен ли повтор входов человека на этом входе движка (`None` — нет).
    fn input_repeat_due(&self) -> Option<InputRepeatDue> {
        self.input_repeat.check(&self.sink)
    }
}

impl CameraEngine {
    /// Если начался новый файл журнала — записать действующее намерение человека (E136). Дёшево: одна атомарная проверка.
    ///
    /// Зовут точки входа движка, на которых появляются новые входы или кадры: команда, намерение объектива, результат
    /// кадра. Первая из них после смены файла делает повтор; остальные видят, что он уже сделан.
    pub(in crate::engine) fn journal_repeat_inputs_if_owed(&mut self) {
        let Some(due) = self.journal.input_repeat_due() else {
            return;
        };
        let after = self.input_frame_anchor();
        for action in self.standing_human_inputs() {
            self.journal.emit_repeated_input_action(action, after);
        }
        self.journal.input_repeat.note_written(due);
    }

    /// Намерения человека, действующие сейчас, теми же действиями, что пишутся при самом входе.
    ///
    /// Ось, у которой есть явное «ничего»/«авто» (точка замера, EV, ручные значения, фонарик, пауза автоэкспозиции),
    /// пишется всегда: читателю не угадывать отсутствие записи. Ось без такого слова (белая, слежение) — только когда
    /// человек что-то сказал.
    fn standing_human_inputs(&self) -> Vec<ActionRecord> {
        let mut actions = Vec::new();
        if let Some(intent) = self.lens.last_received_intent() {
            actions.push(translate::lens_intent(intent));
        }
        actions.push(self.standing_metering_point());
        let controls = &self.desired.three_a.controls;
        actions.push(ActionRecord::ExposureBias {
            ev: controls.exposure_bias.ev(),
        });
        actions.push(ActionRecord::ManualExposure {
            iso: manual_iso(controls.iso),
            shutter_ns: manual_shutter(controls.shutter),
            focus: Some(manual_focus(controls.focus)),
        });
        actions.extend(white_actions(self.white.human_intent()));
        actions.push(ActionRecord::Torch {
            mode: match self.video_torch.status().mode {
                VideoTorchMode::Off => TorchModeRecord::Off,
                VideoTorchMode::On => TorchModeRecord::On,
                VideoTorchMode::Auto => TorchModeRecord::Auto,
            },
        });
        actions.push(ActionRecord::ExposureTrackingPause {
            pause: translate::exposure_pause(self.exposure_pause),
        });
        actions
    }

    /// Точка замера и фокуса в силе: сама точка с блокировкой или «весь кадр».
    fn standing_metering_point(&self) -> ActionRecord {
        let intent = &self.desired.three_a;
        match intent.point {
            PointOfInterest::Point { .. } => self
                .metering_point_record(intent.lock)
                .unwrap_or(ActionRecord::MeteringPointReset),
            PointOfInterest::WholeFrame => ActionRecord::MeteringPointReset,
        }
    }
}

/// Белое человека действиями: сначала удерживаемая белая, потом слежение (слежение сильнее, как и в порядке команд).
fn white_actions(intent: WhiteHumanIntent) -> Vec<ActionRecord> {
    let mut actions = Vec::new();
    match intent.held {
        HeldWhiteIntent::Unnamed => {}
        HeldWhiteIntent::SetByHand(setting) => actions.push(ActionRecord::WhiteManual {
            kelvin: setting.temperature.kelvin(),
            duv: setting.tint.duv(),
            transition: TransitionKind::Immediate,
        }),
        // Значение состояния, а не просьба `white_take` (порт переиграл бы её на другом кадре). Авторитетный источник
        // удерживаемого белого на старте сцены — `config-white.json` (FR86); эта запись — то же значение для обычной
        // видеозаписи и для сверки.
        HeldWhiteIntent::TakenFrom { source, setting } => actions.push(ActionRecord::WhiteHeld {
            source: StaticLabel::new(source.name()),
            kelvin: setting.temperature.kelvin(),
            duv: setting.tint.duv(),
        }),
    }
    if let Some(follow) = intent.follow {
        actions.push(ActionRecord::WhiteFollow {
            source: StaticLabel::new(follow.source.name()),
        });
        // Пауза слежения повторяется только при включённом слежении: без него она ничего не значит.
        actions.push(ActionRecord::WhiteFollowPause {
            pause: match follow.pause {
                WhiteFollowPause::Running => FollowPause::Running,
                WhiteFollowPause::Paused => FollowPause::Paused,
            },
        });
    }
    actions
}
