//! Проверка входов готовой сцены (sim-05, пункт 5 задания P7): достаточно ли в сцене того, что нужно порту на ПК.
//!
//! # Зачем
//! Порт получает ТОЛЬКО входы (человек, железо, окружение), а не решения алгоритмов телефона (E133). Эта проверка
//! читает закрытую сцену ровно так, как её прочтёт порт, — через [`scene_inputs::SceneInputs`], а не разбором строк
//! журнала руками, — и отвечает: журнал схемы 3 на месте, входы есть, дыр в номерах нет, действия плана записаны и
//! привязаны к кадрам сцены, состояние в силе в начале файла повторено, снимок настроек развёртывается без расхождений
//! и совпадает с тем, что записал владелец настроек, часть `versions` на месте, у стабилизатора на каждый принятый
//! кадр есть отметка доставки датчиков.
//!
//! # Чьё это
//! Модуль приложения, потому что только оно знает, как устроены его записи (`settings_state`, снимок настроек,
//! `config-versions.json`). Сценарий телефона (`scenario::camera::raw_scene_inputs`) переводит план прогона в
//! [`SceneInputsExpectations`] и печатает [`SceneInputsFindings`]; сам разбор живёт здесь, чтобы его могли
//! прогнать и тесты на настоящих сценах конвейера ПК-стенда.
//!
//! # Правила
//! * Нарушение называется словами и ключом (`n`, вид, путь настройки): «что именно не сошлось», а не «проверка не
//!   прошла». Свободный текст ограничен [`MAX_LISTED_PATHS`] именами.
//! * Отсутствие журнала, старая схема, нечитаемый журнал — нарушения, а не «пусто»: сцена без входов порту не нужна.
//! * Проверка ТОЛЬКО читает: ни сцена, ни журнал не меняются.

use std::collections::BTreeMap;

use app_config::{SettingsDrift, SettingsLeafChange, SnapshotOrigin, apply_settings_changes, unfold_settings_snapshot};
use frame_journal::JOURNAL_SCHEMA_VERSION;
use frame_journal::input_reader::{InputLine, JournalInput};
use frame_journal::record::{InputCause, InputKind, LockState, ManualValue, SensorConsumer, SettingsStateInput};
use scene_inputs::{
    AvailableInputs, ConfigPart, InputPlacement, JournalInputsState, PlacedInput, SceneInputs, SceneStream, SealCheck,
    cause_of, kind_label,
};
use serde::Serialize;
use settings_contract::AppSettings;

/// Сколько имён (путей настроек, видов записей) перечисляется в тексте одного нарушения; остальное — счётом.
pub const MAX_LISTED_PATHS: usize = 5;

/// Допуск расхождения «отметок доставки стабилизатора» и кадров сцены, кадров: два на краях (кадр, принятый до
/// старта сцены или после последнего записанного) плюс доля в тысячных.
const DELIVERY_EDGE_TOLERANCE_FRAMES: u64 = 2;
/// Допуск в тысячных долях числа кадров (20 = 2%): стабилизатор мог не принять кадр (потеря камеры, смена объектива).
const DELIVERY_TOLERANCE_PERMILLE: u64 = 20;

/// Одно действие, чей след в журнале ждёт проверка.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedAction {
    /// Как действие названо в плане (для текста нарушения).
    pub label: String,
    /// Какими видами записей оно отзывается в журнале (подходит любой из названных).
    pub kinds: &'static [InputKind],
    /// Чем повтор в начале файла доказывает действие, выполненное ДО записи (у действий во время сцены не читается).
    pub at_file_start: StandingEvidence,
}

/// Чем повтор состояния в начале файла (`journal_file_start`) доказывает, что действие ДО записи дошло до владельца.
///
/// Часть повторов движок пишет в каждом файле безусловно, в том числе со значениями по умолчанию: поправка EV (ноль),
/// ручная экспозиция («авто»), точка замера («весь кадр»). Наличие такой записи ничего не доказывает — сверяется
/// значение. Повторы объектива и белого пишутся, только если намерение было, поэтому у них хватает самой записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StandingEvidence {
    /// Повтор этого вида пишется, только если действие было: наличия записи достаточно.
    RecordPresent,
    /// Поправка экспозиции не ноль.
    NonZeroExposureBias,
    /// ISO или выдержка заданы руками.
    ManualExposureHeld,
    /// ISO и выдержка снова у автомата.
    AutomaticExposure,
    /// Точка замера поставлена (а не «весь кадр»), с замком или без.
    MeteringPointPlaced,
    /// Точка замера поставлена и заперта.
    MeteringPointLocked,
    /// Замка нет: точка стоит без замка или сброшена на весь кадр.
    MeteringUnlocked,
}

impl StandingEvidence {
    /// Показывает ли запись `input` состояние, которое оставило действие. Запись чужого вида — не показывает.
    pub fn shown_by(self, input: &JournalInput) -> bool {
        match (self, input) {
            (Self::RecordPresent, _) => true,
            (Self::NonZeroExposureBias, JournalInput::ExposureBias(bias)) => bias.body.ev != 0.0,
            (Self::ManualExposureHeld, JournalInput::ManualExposure(manual)) => {
                matches!(manual.body.iso, ManualValue::Manual(_))
                    || matches!(manual.body.shutter_ns, ManualValue::Manual(_))
            }
            (Self::AutomaticExposure, JournalInput::ManualExposure(manual)) => {
                matches!(manual.body.iso, ManualValue::Auto) && matches!(manual.body.shutter_ns, ManualValue::Auto)
            }
            (Self::MeteringPointPlaced, JournalInput::MeteringPoint(_)) => true,
            (Self::MeteringPointLocked, JournalInput::MeteringPoint(point)) => point.body.lock == LockState::Locked,
            (Self::MeteringUnlocked, JournalInput::MeteringPoint(point)) => point.body.lock == LockState::Unlocked,
            (Self::MeteringUnlocked, JournalInput::MeteringPointReset(_)) => true,
            _ => false,
        }
    }
}

/// Ждём ли от стабилизатора отметок доставки датчиков.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StabilizerDeliveryExpectation {
    /// Стабилизатор выключен: он ничего не читает, отметок нет и быть не должно.
    NotExpected,
    /// Стабилизатор включён: на каждый принятый кадр сцены есть отметка.
    OnEveryAcceptedFrame,
}

/// Что проверка ждёт от прогона.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SceneInputsExpectations {
    /// Действия, выполненные ВО ВРЕМЯ сцены: у каждого есть запись с причиной `command`, привязанная к кадру сцены.
    pub actions_during_scene: Vec<ExpectedAction>,
    /// Действия, выполненные ДО старта сцены (дальше предыстории журнала): у каждого есть повтор в начале файла.
    pub actions_before_scene: Vec<ExpectedAction>,
    /// Что ждать от стабилизатора.
    pub stabilizer: StabilizerDeliveryExpectation,
}

/// Что нашлось в сцене по входам. Пишется в отчёт сценария как есть, поэтому только числа и короткие слова.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SceneInputsFindings {
    /// Схема журнала (3); `None` — журнал не прочитан.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub journal_schema: Option<u32>,
    /// Сколько записей-входов в журнале.
    pub input_lines: u64,
    /// Сколько входов каждого вида (подпись вида журнала).
    pub inputs_by_kind: BTreeMap<String, u64>,
    /// Сколько номеров `n` пропущено (потерянные или несериализованные записи).
    pub missing_ordinals: u64,
    /// Записи, повторённые в начале файла (`cause: journal_file_start`): по видам.
    pub repeated_at_file_start: BTreeMap<String, u64>,
    /// Развёрнут ли снимок настроек сцены без расхождений.
    pub settings_snapshot: SnapshotVerdict,
    /// Есть ли в сцене часть `versions`.
    pub versions_present: bool,
    /// Отметки доставки датчиков стабилизатору: сколько их приходится на кадры основного потока сцены.
    pub stabilizer_deliveries_on_scene_frames: u64,
    /// Сколько кадров в основном потоке сцены.
    pub main_stream_frames: u64,
    /// Нарушения: пусто — всё сошлось.
    pub problems: Vec<String>,
}

/// Итог проверки снимка настроек сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SnapshotVerdict {
    /// Снимок развернулся без расхождений и совпал с состоянием, записанным владельцем в журнал.
    MatchesJournalState,
    /// Снимок развернулся без расхождений, но сравнить его не с чем (в журнале нет `settings_state` начала файла).
    NothingToCompare,
    /// Снимок не развернулся, развернулся с расхождениями или разошёлся с журналом: подробности в `problems`.
    Rejected,
    /// Снимка в сцене нет.
    Missing,
}

/// Читает сцену и проверяет её входы по ожиданиям прогона.
pub fn check_scene_inputs(scene: &SceneInputs, expectations: &SceneInputsExpectations) -> SceneInputsFindings {
    let mut problems = Vec::new();
    let mut findings = SceneInputsFindings {
        journal_schema: None,
        input_lines: 0,
        inputs_by_kind: BTreeMap::new(),
        missing_ordinals: 0,
        repeated_at_file_start: BTreeMap::new(),
        settings_snapshot: SnapshotVerdict::Missing,
        versions_present: false,
        stabilizer_deliveries_on_scene_frames: 0,
        main_stream_frames: scene.frame_count(SceneStream::Main).unwrap_or(0),
        problems: Vec::new(),
    };
    check_versions(scene, &mut findings, &mut problems);
    match scene.journal() {
        JournalInputsState::Available(inputs) => {
            check_journal(scene, inputs, expectations, &mut findings, &mut problems);
        }
        JournalInputsState::PredatesInputs { schema, .. } => problems.push(format!(
            "журнал сцены старой схемы {schema}: записей-входов в нём нет (нужна схема {JOURNAL_SCHEMA_VERSION})"
        )),
        JournalInputsState::Absent(absence) => problems.push(format!("журнала при сцене нет: {absence:?}")),
        JournalInputsState::Unreadable(problem) => problems.push(format!("журнал сцены не читается: {problem}")),
    }
    findings.problems = problems;
    findings
}

/// Часть `versions` на месте и читается как JSON.
fn check_versions(scene: &SceneInputs, findings: &mut SceneInputsFindings, problems: &mut Vec<String>) {
    match scene.config_text(&ConfigPart::Versions) {
        Ok(Some(text)) if serde_json::from_slice::<serde_json::Value>(&text.bytes).is_ok() => {
            findings.versions_present = true;
        }
        Ok(Some(_)) => {
            problems.push("часть versions (config-versions.json) есть, но не разбирается как JSON".to_owned())
        }
        Ok(None) => {
            problems.push("в сцене нет части versions (config-versions.json): порт не узнает версии".to_owned())
        }
        Err(error) => problems.push(format!("часть versions не читается: {error}")),
    }
}

/// Проверки по журналу схемы 3.
fn check_journal(
    scene: &SceneInputs,
    inputs: &AvailableInputs,
    expectations: &SceneInputsExpectations,
    findings: &mut SceneInputsFindings,
    problems: &mut Vec<String>,
) {
    findings.journal_schema = Some(inputs.schema);
    findings.input_lines = u64::try_from(inputs.lines.len()).unwrap_or(u64::MAX);
    findings.inputs_by_kind = inputs
        .counts_by_kind()
        .into_iter()
        .map(|(kind, count)| (kind.to_owned(), count))
        .collect();
    findings.missing_ordinals = inputs.ordinal_gaps.iter().map(|gap| gap.missing_count()).sum();
    for line in inputs
        .lines
        .iter()
        .filter(|line| cause_of(&line.input) == InputCause::JournalFileStart)
    {
        *findings
            .repeated_at_file_start
            .entry(kind_label(line.input.kind()).to_owned())
            .or_default() += 1;
    }
    check_journal_integrity(inputs, problems);
    if let SealCheck::NotSealedSceneUnclosed = inputs.file_check {
        problems.push("сцена не закрыта: сумма журнала не сверена с печатью".to_owned());
    }
    // Размещение среди кадров нужно действиям, привязке к кадрам и подсчёту доставок.
    let placed = match scene.placed_inputs() {
        Ok(placed) => placed,
        Err(error) => {
            problems.push(format!("входы не удалось разместить среди кадров сцены: {error}"));
            return;
        }
    };
    check_actions_during_scene(&placed, &expectations.actions_during_scene, problems);
    check_actions_before_scene(&inputs.lines, &expectations.actions_before_scene, problems);
    check_state_in_force_at_start(&inputs.lines, problems);
    findings.settings_snapshot = check_settings_snapshot(scene, &inputs.lines, problems);
    findings.stabilizer_deliveries_on_scene_frames = stabilizer_deliveries_on_scene_frames(&placed);
    check_stabilizer_deliveries(
        expectations.stabilizer,
        findings.stabilizer_deliveries_on_scene_frames,
        findings.main_stream_frames,
        problems,
    );
}

/// Схема, номера, нечитаемые строки и оборванный хвост.
fn check_journal_integrity(inputs: &AvailableInputs, problems: &mut Vec<String>) {
    if inputs.schema != JOURNAL_SCHEMA_VERSION {
        problems.push(format!(
            "схема журнала {}: ждали {JOURNAL_SCHEMA_VERSION}",
            inputs.schema
        ));
    }
    if inputs.lines.is_empty() {
        problems.push("в журнале сцены нет ни одной записи-входа".to_owned());
    }
    if !inputs.ordinal_gaps.is_empty() {
        let listed: Vec<String> = inputs
            .ordinal_gaps
            .iter()
            .take(MAX_LISTED_PATHS)
            .map(|gap| format!("{}..{}", gap.first_missing, gap.last_missing))
            .collect();
        problems.push(format!(
            "в сквозных номерах журнала есть дыры (записи потеряны): n = {}",
            listed.join(", ")
        ));
    }
    if inputs.unreadable_lines > 0 {
        problems.push(format!("в журнале нечитаемых строк: {}", inputs.unreadable_lines));
    }
    if inputs.truncated_tail {
        problems.push("последняя строка журнала оборвана: процесс убит до закрытия журнала".to_owned());
    }
}

/// Привязка к кадру у записей, которые владелец называет по кадру (`after`): метка вне сцены — нарушение. Метка между
/// кадрами сцены (кадр уходящей камеры на смене объектива) нарушением не считается: место на шкале названо.
fn frame_is_missing(placed: &PlacedInput) -> bool {
    matches!(placed.placement, InputPlacement::FrameNotInScene { .. })
}

/// Действия плана во время сцены: у каждого запись с причиной `command`, и её кадр есть в сцене.
fn check_actions_during_scene(placed: &[PlacedInput], expected: &[ExpectedAction], problems: &mut Vec<String>) {
    // Действия, отзывающиеся одним набором видов, считаются вместе: два действия дадут не меньше двух записей.
    let mut required: BTreeMap<&'static [InputKind], Vec<&ExpectedAction>> = BTreeMap::new();
    for action in expected {
        required.entry(action.kinds).or_default().push(action);
    }
    for (kinds, actions) in required {
        let commands: Vec<&PlacedInput> = placed
            .iter()
            .filter(|input| kinds.contains(&input.line.input.kind()))
            .filter(|input| cause_of(&input.line.input) == InputCause::Command)
            .collect();
        let labels: Vec<&str> = actions.iter().map(|action| action.label.as_str()).collect();
        if commands.len() < actions.len() {
            problems.push(format!(
                "действия плана {labels:?} оставили записей {} (виды {}): нужно не меньше {}",
                commands.len(),
                kinds_text(kinds),
                actions.len()
            ));
            continue;
        }
        if let Some(lost) = commands.iter().find(|input| frame_is_missing(input)) {
            problems.push(format!(
                "запись n={} ({}) действия {labels:?} названа по кадру, которого нет в сцене: {:?}",
                lost.line.n,
                kind_label(lost.line.input.kind()),
                lost.placement
            ));
        }
    }
}

/// Действия до записи: у каждого есть повтор состояния в начале файла (`journal_file_start`), и повтор показывает
/// то состояние, которое действие оставило (не значение по умолчанию: см. [`StandingEvidence`]).
fn check_actions_before_scene(lines: &[InputLine], expected: &[ExpectedAction], problems: &mut Vec<String>) {
    for action in expected {
        let repeats: Vec<&InputLine> = lines
            .iter()
            .filter(|line| {
                action.kinds.contains(&line.input.kind()) && cause_of(&line.input) == InputCause::JournalFileStart
            })
            .collect();
        if repeats.is_empty() {
            problems.push(format!(
                "действие плана «{}» выполнено до записи, но состояния в начале файла нет: ни одной записи вида {} \
                 с причиной journal_file_start (порт не узнал бы, с чем началась сцена)",
                action.label,
                kinds_text(action.kinds)
            ));
            continue;
        }
        if !repeats.iter().any(|line| action.at_file_start.shown_by(&line.input)) {
            problems.push(format!(
                "действие плана «{}» выполнено до записи, но повтор в начале файла его не показывает (ждали {:?}, \
                 записи n={:?}): действие не дошло до владельца или повтор пишет не то состояние",
                action.label,
                action.at_file_start,
                repeats.iter().map(|line| line.n).collect::<Vec<_>>()
            ));
        }
    }
}

/// Состояние в силе в начале файла: настройки и вид картинки повторены владельцами (E136).
fn check_state_in_force_at_start(lines: &[InputLine], problems: &mut Vec<String>) {
    for (kind, name) in [
        (InputKind::SettingsState, "settings_state"),
        (InputKind::LookRecipe, "look_recipe"),
    ] {
        let repeated = lines
            .iter()
            .any(|line| line.input.kind() == kind && cause_of(&line.input) == InputCause::JournalFileStart);
        if !repeated {
            problems.push(format!(
                "в начале файла журнала нет записи {name} с причиной journal_file_start: порт не узнает состояние в силе"
            ));
        }
    }
}

/// Снимок настроек сцены: развёртывается без расхождений и равен состоянию в журнале плюс изменения до старта.
fn check_settings_snapshot(scene: &SceneInputs, lines: &[InputLine], problems: &mut Vec<String>) -> SnapshotVerdict {
    let text = match scene.config_text(&ConfigPart::AppSettings) {
        Ok(Some(text)) => text,
        Ok(None) => {
            problems.push("в сцене нет снимка настроек (config-app-settings.json)".to_owned());
            return SnapshotVerdict::Missing;
        }
        Err(error) => {
            problems.push(format!("снимок настроек не читается: {error}"));
            return SnapshotVerdict::Rejected;
        }
    };
    let unfolded = match std::str::from_utf8(&text.bytes)
        .map_err(|error| error.to_string())
        .and_then(|text| unfold_settings_snapshot(text).map_err(|error| error.to_string()))
    {
        Ok(unfolded) => unfolded,
        Err(error) => {
            problems.push(format!("снимок настроек не развернулся: {error}"));
            return SnapshotVerdict::Rejected;
        }
    };
    let mut verdict = SnapshotVerdict::NothingToCompare;
    if unfolded.origin != SnapshotOrigin::Envelope {
        problems.push(
            "снимок настроек — копия файла, а не действующие настройки с закрепами запуска (E137): конверта нет"
                .to_owned(),
        );
        verdict = SnapshotVerdict::Rejected;
    }
    if !unfolded.drift.is_empty() {
        problems.push(format!(
            "снимок настроек развернулся с расхождениями ({}): {}",
            unfolded.drift.len(),
            drift_text(&unfolded.drift)
        ));
        verdict = SnapshotVerdict::Rejected;
    }
    let Some((state_n, state)) = first_state_at_file_start(lines) else {
        return verdict;
    };
    match compare_with_journal_state(&unfolded.settings, &unfolded.pinned, lines, state_n, state) {
        Ok(()) if verdict != SnapshotVerdict::Rejected => SnapshotVerdict::MatchesJournalState,
        Ok(()) => SnapshotVerdict::Rejected,
        Err(reason) => {
            problems.push(reason);
            SnapshotVerdict::Rejected
        }
    }
}

/// Первое `settings_state` начала файла: номер записи и её содержимое.
fn first_state_at_file_start(lines: &[InputLine]) -> Option<(u64, &SettingsStateInput)> {
    lines.iter().find_map(|line| match &line.input {
        JournalInput::SettingsState(state) if state.cause == InputCause::JournalFileStart => Some((line.n, state)),
        _ => None,
    })
}

/// Сравнивает снимок сцены с состоянием из журнала. Состояние журнала на начало файла плюс изменения, пришедшие ДО
/// первой записи начала записи (или до первого кадра) и после него, должны дать снимок: снимок берётся на старте сцены.
fn compare_with_journal_state(
    snapshot: &AppSettings,
    snapshot_pinned: &[String],
    lines: &[InputLine],
    state_n: u64,
    state: &SettingsStateInput,
) -> Result<(), String> {
    let mut journal_settings: AppSettings = serde_json::from_value(state.settings.clone())
        .map_err(|error| format!("settings_state n={state_n} не разбирается как настройки: {error}"))?;
    // Изменения между состоянием файла и стартом записи: их несёт снимок сцены, поэтому применяем их к состоянию.
    let start_n = scene_start_ordinal(lines);
    let changes: Vec<SettingsLeafChange> = lines
        .iter()
        .filter(|line| line.n > state_n && line.n < start_n)
        .filter_map(|line| match &line.input {
            JournalInput::SettingsChange(change) => Some(change),
            _ => None,
        })
        .flat_map(|change| {
            change.changes.iter().map(|leaf| SettingsLeafChange {
                path: leaf.path.clone(),
                value: leaf.value.clone(),
            })
        })
        .collect();
    if !changes.is_empty() {
        let applied = apply_settings_changes(&journal_settings, &changes)
            .map_err(|error| format!("изменения настроек до старта не применились: {error}"))?;
        if !applied.drift.is_empty() {
            return Err(format!(
                "изменения настроек до старта применились с расхождениями: {}",
                drift_text(&applied.drift)
            ));
        }
        journal_settings = applied.settings;
    }
    let differing = differing_paths(snapshot, &journal_settings)?;
    if !differing.is_empty() {
        return Err(format!(
            "снимок настроек сцены расходится с состоянием из журнала (settings_state n={state_n}) в {} местах: {}",
            differing.len(),
            listed(&differing)
        ));
    }
    let mut state_pinned = state.pinned.clone();
    let mut snapshot_pinned = snapshot_pinned.to_vec();
    state_pinned.sort();
    snapshot_pinned.sort();
    if state_pinned != snapshot_pinned {
        return Err(format!(
            "закрепы запуска в снимке сцены {snapshot_pinned:?} и в журнале {state_pinned:?} разные"
        ));
    }
    Ok(())
}

/// Номер записи, до которой настройки считаются «до старта»: первое начало записи или, если его нет, первый кадр.
/// Если нет ни того ни другого (в журнале нет ни одного кадра сцены), границы нет: изменений «до старта» не бывает,
/// снимок обязан совпасть с состоянием начала файла. Иначе любое изменение посреди сцены без кадров ошибочно
/// считалось бы сделанным до старта.
fn scene_start_ordinal(lines: &[InputLine]) -> u64 {
    lines
        .iter()
        .find(|line| line.input.kind() == InputKind::RecordStart)
        .or_else(|| lines.iter().find(|line| line.input.kind() == InputKind::CameraFrame))
        .map_or(0, |line| line.n)
}

/// Пути, по которым две настройки различаются.
fn differing_paths(left: &AppSettings, right: &AppSettings) -> Result<Vec<String>, String> {
    app_config::diff_settings(left, right)
        .map(|changes| changes.into_iter().map(|change| change.path).collect())
        .map_err(|error| format!("настройки не сравнились: {error}"))
}

/// Отметки доставки датчиков стабилизатору, чей кадр лежит в основном потоке сцены.
fn stabilizer_deliveries_on_scene_frames(placed: &[PlacedInput]) -> u64 {
    let count = placed
        .iter()
        .filter(|input| match &input.line.input {
            JournalInput::SensorDelivery(delivery) => delivery.consumer == SensorConsumer::Stabilizer,
            _ => false,
        })
        .filter(|input| match input.placement {
            InputPlacement::OnFrame { frame, .. } => frame.stream == SceneStream::Main,
            InputPlacement::BeforeFirstFrame
            | InputPlacement::BetweenFrames { .. }
            | InputPlacement::FrameNotInScene { .. } => false,
        })
        .count();
    u64::try_from(count).unwrap_or(u64::MAX)
}

/// Отметок доставки стабилизатора примерно столько, сколько кадров он принял.
fn check_stabilizer_deliveries(
    expectation: StabilizerDeliveryExpectation,
    deliveries: u64,
    frames: u64,
    problems: &mut Vec<String>,
) {
    match expectation {
        StabilizerDeliveryExpectation::NotExpected => {
            if deliveries > 0 {
                problems.push(format!(
                    "стабилизатор выключен по плану, а отметок доставки датчиков {deliveries}: выключенный ничего не читает"
                ));
            }
        }
        StabilizerDeliveryExpectation::OnEveryAcceptedFrame => {
            let tolerance = DELIVERY_EDGE_TOLERANCE_FRAMES + frames * DELIVERY_TOLERANCE_PERMILLE / 1000;
            if deliveries.abs_diff(frames) > tolerance {
                problems.push(format!(
                    "отметок доставки датчиков стабилизатору {deliveries} при {frames} кадрах основного потока сцены \
                     (допуск ±{tolerance}): порт получит окна гироскопа не на каждом кадре"
                ));
            }
        }
    }
}

fn kinds_text(kinds: &[InputKind]) -> String {
    kinds
        .iter()
        .map(|kind| kind_label(*kind))
        .collect::<Vec<_>>()
        .join(" / ")
}

fn drift_text(drift: &[SettingsDrift]) -> String {
    let texts: Vec<String> = drift
        .iter()
        .take(MAX_LISTED_PATHS)
        .map(|item| format!("{item:?}"))
        .collect();
    texts.join("; ")
}

fn listed(paths: &[String]) -> String {
    let shown: Vec<&str> = paths.iter().take(MAX_LISTED_PATHS).map(String::as_str).collect();
    if paths.len() > MAX_LISTED_PATHS {
        format!("{} и ещё {}", shown.join(", "), paths.len() - MAX_LISTED_PATHS)
    } else {
        shown.join(", ")
    }
}
