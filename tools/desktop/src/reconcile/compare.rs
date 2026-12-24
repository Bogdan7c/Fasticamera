//! Сравнение разложенных по кадрам журналов. Чистые функции: ни файлов, ни приложения.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::aggregate::{FrameFacts, SceneNotes};
use super::fields::{ABSENT, FrameClock, FrameSink, Mismatch, compare_records};
use super::journal::{SUMS_KIND_PREFIX, SideLog};
use super::material::{Replay, SceneFrames};
use super::model_rule::{
    ALIGN_KIND, DECISION_DEPENDENT_FIELDS, ModelFrame, ModelRule, ModelRuleReport, PhoneModelSums, Threshold,
};
use super::report::{
    CleanFrames, ConsequenceReport, ExplainedReport, FieldReport, SceneTail, Side, SystemReport, SystemVerdict,
};
use super::stages::Failures;
use super::systems::{ANSWERS_TAKEN, Binding, KindSpec, SystemSelection, SystemSpec, TEMPO, all_systems, field_root};
use super::tail::{STEP_KINDS, Tail, TailInput, VIDEO_STEP};
use super::timeline::SideTimeline;
use super::tolerances::Tolerances;
use super::versions::{Numbers, VersionCheck, check};

/// Всё, что нужно сравнению.
pub(super) struct CompareInput<'data> {
    pub(super) scene: &'data SceneFrames,
    pub(super) replay: &'data Replay,
    pub(super) phone: &'data SideLog,
    pub(super) port: &'data SideLog,
    /// Номера версий алгоритмов, которые назвала сцена.
    pub(super) scene_versions: &'data Numbers,
    /// Номера этой сборки.
    pub(super) build_versions: &'data Numbers,
    /// Какие системы сверять.
    pub(super) selection: &'data SystemSelection,
}

/// Итог сравнения.
pub(super) struct Comparison {
    pub(super) paired_frames: usize,
    /// Кадры сцены после разгона и до дыры, которых прогон не подал: сверить их нечем.
    pub(super) unpaired: Vec<usize>,
    /// У кого нет ни одной записи об опоздании ответов видеокарты (сцена не пуста); `None` — есть у обеих сторон.
    pub(super) answers_unverified: Option<Side>,
    pub(super) warm_up_boundary: Option<usize>,
    pub(super) recorder_hole_from: Option<usize>,
    pub(super) systems: Vec<SystemReport>,
    pub(super) scene_tail: Option<SceneTail>,
    pub(super) phone_tail: Option<SceneTail>,
    /// Что увидело правило выбора модели шумодава.
    pub(super) model_rule: ModelRuleReport,
}

/// Кадры, которые сверяются: общие для всех систем.
struct Frames<'log> {
    /// Номера кадров сцены по местам.
    numbers: Vec<usize>,
    /// Сдвиги «сцена − прогон» тех же кадров.
    offsets: Vec<i64>,
    phone: SideTimeline<'log>,
    port: SideTimeline<'log>,
    /// Записи темпа, которых порту взять неоткуда.
    tail: Tail,
}

/// Сравнивает все системы.
pub(super) fn compare(input: &CompareInput<'_>, tolerances: &Tolerances) -> Comparison {
    let hole = recorder_hole(input.scene, input.phone);
    let boundary = input.scene.first_useful_frame;
    // Сверяются поданные прогоном кадры до дыры.
    let paired: Vec<(usize, i64, i64)> = input
        .scene
        .sensor_ns
        .iter()
        .enumerate()
        .filter_map(|(number, scene_ns)| {
            let pc_ns = input.replay.material.get(scene_ns)?;
            Some((number, *scene_ns, *pc_ns))
        })
        .collect();
    let comparable = paired
        .iter()
        .filter(|(number, ..)| hole.is_none_or(|hole| *number < hole));
    let mut frames = Frames {
        numbers: comparable.clone().map(|(number, ..)| *number).collect(),
        offsets: comparable
            .clone()
            .map(|(_, scene_ns, pc_ns)| scene_ns - pc_ns)
            .collect(),
        phone: SideTimeline::new(
            input.phone,
            comparable.clone().map(|(_, scene_ns, _)| *scene_ns).collect(),
        ),
        port: SideTimeline::new(input.port, comparable.map(|(.., pc_ns)| *pc_ns).collect()),
        tail: Tail::default(),
    };
    let port_stepped = frames
        .numbers
        .iter()
        .zip(&frames.port.processed)
        .filter_map(|(number, processed)| processed.then_some(*number))
        .collect();
    frames.tail = Tail::of(&TailInput {
        scene_ns: &input.scene.sensor_ns,
        phone: input.phone,
        port: input.port,
        port_stepped: &port_stepped,
    });
    let unpaired = input
        .scene
        .sensor_ns
        .iter()
        .enumerate()
        .skip(boundary.unwrap_or(usize::MAX))
        .take_while(|(number, _)| hole.is_none_or(|hole| *number < hole))
        .filter(|(_, scene_ns)| !input.replay.material.contains_key(scene_ns))
        .map(|(number, _)| number)
        .collect();
    let model_rule = model_rule(input, &frames, boundary.unwrap_or(usize::MAX), tolerances);
    let specs = all_systems(input.phone, input.port, &tolerances.required_systems, input.selection);
    let systems = specs
        .iter()
        .map(|system| compare_system(system, input, &frames, &model_rule, boundary, hole, tolerances))
        .collect();
    Comparison {
        paired_frames: paired.len(),
        unpaired,
        answers_unverified: answers_unverified(input),
        warm_up_boundary: boundary,
        recorder_hole_from: hole,
        systems,
        scene_tail: scene_tail(&frames),
        phone_tail: phone_tail(&frames, &specs),
        model_rule: model_rule.report,
    }
}

/// Правило модели по всем сверяемым кадрам.
fn model_rule(input: &CompareInput<'_>, frames: &Frames<'_>, boundary: usize, tolerances: &Tolerances) -> ModelRule {
    let records = |side: &SideTimeline<'_>, kind: &str| {
        side.per_frame(&KindSpec {
            kind: kind.to_owned(),
            binding: Binding::Frame,
        })
    };
    let (phone, port) = (records(&frames.phone, ALIGN_KIND), records(&frames.port, ALIGN_KIND));
    let sides = [&frames.phone, &frames.port];
    let [phone_steps, port_steps] = sides.map(|side| records(side, "denoise_frame"));
    let [phone_resets, port_resets] = sides.map(|side| records(side, "denoise_gpu_reset"));
    let restarted = |steps: &[Value]| steps.iter().any(|step| step["outcome"] == "restarted");
    // Решение о сбросе: сняла ли видеокарта опору, чем кончился шаг шумодава и какой проход он планировал.
    let decided = |steps: &[Value]| {
        steps
            .first()
            .map(|step| (step["outcome"].clone(), step["planned_gpu_mode"].clone()))
    };
    let steps = frames.numbers.iter().enumerate().map(|(place, &number)| {
        // Кадр, обработанный только одной стороной, называет темп; решений о нём не сравнить.
        let paired = frames.phone.processed[place] == frames.port.processed[place];
        ModelFrame {
            number,
            phone_align: phone[place].first().filter(|_| paired),
            port_align: port[place].first().filter(|_| paired),
            reset_decisions_differ: paired
                && (phone_resets[place].is_empty() != port_resets[place].is_empty()
                    || decided(&phone_steps[place]) != decided(&port_steps[place])),
            common_restart: restarted(&phone_steps[place]) && restarted(&port_steps[place]),
        }
    });
    ModelRule::of(
        steps,
        Threshold::of(input.phone.model_f_threshold),
        Threshold::of(input.port.model_f_threshold),
        PhoneModelSums::of(input.phone.app_revision.as_deref(), &tolerances.model_rule),
        boundary,
        &tolerances.model_rule,
    )
}

/// Начало расхождения на неверном сравнении моделей телефоном — объяснённый предел: у шумодава поля, зависящие от решения о
/// кадре, у сводок памяти — весь кадр.
fn explain_broken_phone_fits(
    system: &str,
    found: &mut BTreeMap<usize, Vec<Mismatch>>,
    rule: &ModelRuleReport,
    tolerances: &Tolerances,
) {
    if system != DENOISE && !keeps_memory(system) {
        return;
    }
    let explained_by = &tolerances.model_rule.broken_phone_fit.explained_by;
    let dependent = |field: &str| {
        system != DENOISE || field == ALIGN_KIND || DECISION_DEPENDENT_FIELDS.iter().any(|name| field.starts_with(name))
    };
    for (number, mismatches) in found {
        if !rule.broken_phone_fits.contains(number) {
            continue;
        }
        for mismatch in mismatches.iter_mut().filter(|one| dependent(&one.field)) {
            mismatch.explained_by = Some(explained_by.clone());
        }
    }
}

/// Система записей самого шумодава.
const DENOISE: &str = "denoise";

/// Копит ли эта система память шумодава: её числа несут след разной модели до сброса памяти.
fn keeps_memory(system: &str) -> bool {
    matches!(
        system,
        "sums:denoise_readout" | "sums:denoise_temporal" | "sums:denoise_spatial" | "sums:video_tail"
    )
}

/// Уходит ли кадр этой системы в «следствие»: в следе расхождения, но не его начало.
fn follows_the_model(system: &str, number: usize, rule: &ModelRuleReport) -> bool {
    (system == DENOISE || keeps_memory(system))
        && rule.consequences.contains(&number)
        && !rule.broken_phone_fits.contains(&number)
        && !rule.unexplained_starts.contains(&number)
}

/// Кадры, на которых отсутствие записи темпа у порта объяснено концом сцены.
fn scene_tail(frames: &Frames<'_>) -> Option<SceneTail> {
    let tail: BTreeSet<usize> = [VIDEO_STEP, ANSWERS_TAKEN]
        .into_iter()
        .chain(STEP_KINDS)
        .flat_map(|kind| {
            let spec = KindSpec {
                kind: kind.to_owned(),
                binding: Binding::Frame,
            };
            let (phone, port) = (frames.phone.per_frame(&spec), frames.port.per_frame(&spec));
            frames
                .numbers
                .iter()
                .enumerate()
                .filter(move |&(place, &number)| {
                    !phone[place].is_empty() && port[place].is_empty() && frames.tail.excuses(kind, number)
                })
                .map(|(_, &number)| number)
        })
        .chain(excused_verdicts(frames))
        .collect();
    tail_of(&tail)
}

/// Кадры, где вердикт замера разошёлся и прощён концом прогона.
fn excused_verdicts(frames: &Frames<'_>) -> Vec<usize> {
    let spec = KindSpec {
        kind: AE_METERING.to_owned(),
        binding: Binding::Frame,
    };
    let (phone, port) = (frames.phone.per_frame(&spec), frames.port.per_frame(&spec));
    let verdict = |records: &[Value]| records.first().map(|record| record["verdict"].clone());
    frames
        .numbers
        .iter()
        .enumerate()
        .filter(|&(place, &number)| {
            frames.tail.answered_beyond(number) && verdict(&phone[place]) != verdict(&port[place])
        })
        .map(|(_, &number)| number)
        .collect()
}

/// Опоздание ответов не сверить, когда хотя бы одна сторона его не писала.
fn answers_unverified(input: &CompareInput<'_>) -> Option<Side> {
    let written = |log: &SideLog| log.records.iter().any(|record| record.kind == ANSWERS_TAKEN);
    match (written(input.phone), written(input.port)) {
        _ if input.scene.sensor_ns.is_empty() => None,
        (true, true) => None,
        (false, true) => Some(Side::Phone),
        (true, false) => Some(Side::Port),
        (false, false) => Some(Side::Both),
    }
}

/// Кадры, на которых отсутствие записи у телефона объяснено концом его журнала.
fn phone_tail(frames: &Frames<'_>, systems: &[SystemSpec]) -> Option<SceneTail> {
    let mut tail = BTreeSet::new();
    let kinds = systems.iter().flat_map(|system| &system.kinds);
    for spec in kinds.clone().filter(|spec| spec.binding == Binding::FrameState) {
        if let Some(end) = effective_until(spec, frames) {
            let port = frames.port.per_frame(spec);
            let after = frames.numbers.iter().zip(&port).skip(end + 1);
            tail.extend(after.filter(|(_, port)| !port.is_empty()).map(|(&number, _)| number));
        }
    }
    for spec in kinds.filter(|spec| spec.binding == Binding::Frame) {
        let (phone, port) = (frames.phone.per_frame(spec), frames.port.per_frame(spec));
        for (place, &number) in frames.numbers.iter().enumerate() {
            if phone[place].is_empty() && !port[place].is_empty() && frames.tail.excuses_port(&spec.kind, number) {
                tail.insert(number);
            }
        }
    }
    tail_of(&tail)
}

fn tail_of(frames: &BTreeSet<usize>) -> Option<SceneTail> {
    Some(SceneTail {
        first_frame: *frames.first()?,
        frames: frames.len(),
    })
}

/// Дыра рекордера: телефон обработал кадр внутри сцены, а сцена его не содержит. Кадр, потерянный камерой, телефон
/// не обрабатывал — он дырой не считается.
fn recorder_hole(scene: &SceneFrames, phone: &SideLog) -> Option<usize> {
    let (first, last) = (*scene.sensor_ns.first()?, *scene.sensor_ns.last()?);
    let known: std::collections::HashSet<i64> = scene.sensor_ns.iter().copied().collect();
    let missing = phone
        .records
        .iter()
        .filter(|record| record.kind == "video_step" && record.body["outcome"] == "submitted")
        .filter_map(|record| record.sensor_ns)
        .filter(|ns| (first..=last).contains(ns) && !known.contains(ns))
        .min()?;
    scene.sensor_ns.iter().position(|ns| *ns > missing)
}

/// Почему систему не сравнить ещё до первого кадра.
fn refusal(system: &SystemSpec, input: &CompareInput<'_>, frames: &Frames<'_>) -> Option<SystemVerdict> {
    let nothing = |lacking: Side, reason: String| Some(SystemVerdict::NothingToCompare { lacking, reason });
    let written = |side: &SideTimeline<'_>| system.kinds.iter().any(|spec| side.writes(&spec.kind));
    let sums = system.name.starts_with(SUMS_KIND_PREFIX);
    if let Some(layer) = system.layer {
        let (phone, port) = (input.phone.layers.contains(layer), input.port.layers.contains(layer));
        return match (phone, port) {
            (true, true) if sums => Failures::of(&system.name, input.phone, input.port)
                .verdict_without_comparison(written(&frames.phone), written(&frames.port)),
            (true, true) => None,
            (false, true) => nothing(Side::Phone, format!("слой {layer} на телефоне выключен")),
            (true, false) => nothing(Side::Port, format!("слой {layer} в прогоне порта выключен")),
            (false, false) => nothing(
                Side::Both,
                format!("слой {layer} выключен и на телефоне, и в прогоне порта"),
            ),
        };
    }
    // Стадия с неизвестным слоем: отличить «не работала» от «не писали» нечем.
    if sums && !written(&frames.phone) {
        let lacking = if written(&frames.port) { Side::Phone } else { Side::Both };
        return nothing(lacking, "телефон этих сводок не писал".to_owned());
    }
    None
}

fn compare_system(
    system: &SystemSpec,
    input: &CompareInput<'_>,
    frames: &Frames<'_>,
    model_rule: &ModelRule,
    boundary: Option<usize>,
    hole: Option<usize>,
    tolerances: &Tolerances,
) -> SystemReport {
    let mut notes = Vec::new();
    if let Some(verdict) = refusal(system, input, frames) {
        return empty_report(system, verdict, notes);
    }
    if let Some(key) = tolerances.version_keys.get(&system.name) {
        match check(input.scene_versions, input.build_versions, key) {
            VersionCheck::Comparable => {}
            VersionCheck::Unknown => notes.push("версия алгоритма в сцене неизвестна".to_owned()),
            VersionCheck::Mismatch { scene, build } => {
                let reason = format!(
                    "сцена снята алгоритмом версии {scene}, а в этой сборке версия {build}: переснимите сцену \
                     или соберите нужную ревизию"
                );
                return empty_report(
                    system,
                    SystemVerdict::Incomparable {
                        from_frame: None,
                        reason,
                    },
                    notes,
                );
            }
        }
    }
    let mut sorted = mismatches(system, input, frames, &model_rule.report, tolerances, &mut notes);
    explain_broken_phone_fits(&system.name, &mut sorted.own.found, &model_rule.report, tolerances);
    if system.kinds.iter().any(|spec| spec.kind == ALIGN_KIND) {
        // Нарушение правила — своё расхождение шумодава, даже если кадр иначе ушёл бы в следствие.
        for (number, mismatch) in &model_rule.violations {
            sorted.own.found.entry(*number).or_default().push(mismatch.clone());
        }
        if !model_rule.report.unverified.is_empty() {
            notes.push("model_f_ratio не записан: разную модель оправдать нечем".to_owned());
        }
    }
    let consequence = (!sorted.consequences.found.is_empty()).then(|| {
        let found = &sorted.consequences.found;
        let all = summarize(system, found, boundary, None, tolerances.listed_fields, Vec::new());
        ConsequenceReport {
            frames: found.len(),
            diverged_frames: all.diverged_frames + all.warm_up_diverged_frames,
            fields: all.fields,
        }
    });
    let mut report = summarize(
        system,
        &sorted.own.found,
        boundary,
        hole,
        tolerances.listed_fields,
        notes,
    );
    report.model_consequence = consequence;
    report.reference = sorted.own.notes.lines();
    let align = system.kinds.iter().any(|spec| spec.kind == ALIGN_KIND);
    if (align || keeps_memory(&system.name)) && model_rule.report.frames_after_warm_up > 0 {
        let clean = CleanFrames {
            clean: model_rule.report.clean_frames,
            total: model_rule.report.frames_after_warm_up,
        };
        report.clean_frames = Some(clean);
        // Меньше половины чистых — «сошлась» не заслужено, даже если остальное совпало.
        if clean.clean * 2 < clean.total && !matches!(report.verdict, SystemVerdict::Diverged | SystemVerdict::NotRun) {
            report.verdict = SystemVerdict::Partial {
                reason: format!(
                    "чистых кадров {} из {} после разгона: остальные несут след разной модели",
                    clean.clean, clean.total
                ),
            };
        }
    }
    // Отказавшая по ходу стадия не «сошлась», даже если всё записанное совпало. Расхождение важнее.
    if system.name.starts_with(SUMS_KIND_PREFIX)
        && report.verdict != SystemVerdict::Diverged
        && let Some(reason) = Failures::of(&system.name, input.phone, input.port).words()
    {
        report.verdict = SystemVerdict::Incomparable {
            from_frame: None,
            reason,
        };
    }
    report
}

const AE_METERING: &str = "ae_metering";
const METERING_VERDICT: &str = "ae_metering.verdict";

/// Расхождения и отложенные значения одной совокупности кадров.
#[derive(Default)]
struct Bucket {
    /// Номер кадра сцены → что не сошлось (пусто — сравнили и сошлось).
    found: BTreeMap<usize, Vec<Mismatch>>,
    notes: SceneNotes,
}

/// Свои кадры системы и отдельно — следствие разной модели.
#[derive(Default)]
struct Sorted {
    own: Bucket,
    consequences: Bucket,
}

/// Место последнего кадра, на котором действующее значение ещё сверяется: дальше телефон кадров не обрабатывал, и
/// его «действующее» — просто последняя запись. `None` — вид не состояние или телефон не обработал ни одного кадра.
fn effective_until(spec: &KindSpec, frames: &Frames<'_>) -> Option<usize> {
    (spec.binding == Binding::FrameState)
        .then(|| frames.phone.processed.iter().rposition(|processed| *processed))
        .flatten()
}

/// Расхождения по сверяемым кадрам.
fn mismatches(
    system: &SystemSpec,
    input: &CompareInput<'_>,
    frames: &Frames<'_>,
    rule: &ModelRuleReport,
    tolerances: &Tolerances,
    notes: &mut Vec<String>,
) -> Sorted {
    let mut sorted = Sorted::default();
    let held = frames.phone.per_frame(&KindSpec {
        kind: "denoise_frame".to_owned(),
        binding: Binding::Frame,
    });
    // Разгон в справочные меры не входит.
    let boundary = input.scene.first_useful_frame.unwrap_or(usize::MAX);
    let mut warm_up_notes = SceneNotes::default();
    for spec in &system.kinds {
        if spec.kind == ANSWERS_TAKEN && !frames.phone.writes(&spec.kind) {
            notes.push("опоздание ответов: записей answers_taken у телефона нет".to_owned());
            continue;
        }
        if spec.binding == Binding::OrderState && (frames.phone.writes(&spec.kind) || frames.port.writes(&spec.kind)) {
            notes.push(format!(
                "{}: ключа кадра в записи нет, привязка по порядку относительно camera_frame (возможен сдвиг на кадр)",
                spec.kind
            ));
        }
        let phone = frames.phone.per_frame(spec);
        let port = frames.port.per_frame(spec);
        let state_end = effective_until(spec, frames);
        for (place, &number) in frames.numbers.iter().enumerate() {
            // Кадр, обработанный только одной стороной, называет темп; остальные системы его не повторяют.
            if system.name != TEMPO && frames.phone.processed[place] != frames.port.processed[place] {
                continue;
            }
            if state_end.is_some_and(|end| place > end) {
                continue;
            }
            let (phone, port) = (&phone[place], &port[place]);
            // Хвост сцены: порту взять эту запись неоткуда; она названа отдельной строкой отчёта.
            if (phone.is_empty() || frames.tail.excuses(&spec.kind, number)) && port.is_empty() {
                continue;
            }
            // Зеркально: журнал телефона закрылся раньше, чем он дошёл до кадра.
            if phone.is_empty() && spec.binding == Binding::Frame && frames.tail.excuses_port(&spec.kind, number) {
                continue;
            }
            let bucket = if follows_the_model(&system.name, number, rule) {
                &mut sorted.consequences
            } else {
                &mut sorted.own
            };
            let frame = bucket.found.entry(number).or_default();
            let already = frame.len();
            let root = field_root(&spec.kind);
            if phone.len() != port.len() {
                frame.push(count_mismatch(root, phone.len(), port.len()));
            }
            let clock = FrameClock {
                replay: input.replay,
                offset: frames.offsets[place],
            };
            for (phone, port) in phone.iter().zip(port) {
                let mut sink = FrameSink {
                    found: &mut *frame,
                    notes: if number < boundary {
                        &mut warm_up_notes
                    } else {
                        &mut bucket.notes
                    },
                    facts: FrameFacts {
                        cells: input.phone.denoise_cells,
                        frames_held: held[place]
                            .first()
                            .and_then(|step| step["history"]["frames_held"].as_u64()),
                    },
                };
                compare_records(root, phone, port, tolerances, clock, &mut sink);
            }
            // Ответ этого кадра телефон забрал на кадре, до которого порт не дошёл: судьба замера зависит от порядка
            // сбора за концом прогона.
            if spec.kind == AE_METERING && frames.tail.answered_beyond(number) {
                let mut place_in_frame = 0;
                frame.retain(|mismatch| {
                    place_in_frame += 1;
                    place_in_frame <= already || mismatch.field != METERING_VERDICT
                });
            }
        }
    }
    sorted
}

/// У сторон разное число записей вида на кадре (в том числе у одной их нет).
fn count_mismatch(kind: &str, phone: usize, port: usize) -> Mismatch {
    let words = |count: usize| match count {
        0 => Value::from(ABSENT),
        count => Value::from(format!("записей: {count}")),
    };
    Mismatch {
        field: kind.to_owned(),
        phone: words(phone),
        port: words(port),
        allowed: "запись у обеих сторон".to_owned(),
        excess: f64::INFINITY,
        explained_by: None,
    }
}

fn empty_report(system: &SystemSpec, verdict: SystemVerdict, notes: Vec<String>) -> SystemReport {
    SystemReport {
        system: system.name.clone(),
        verdict,
        frames_compared: 0,
        converged_from: None,
        first_diverged: None,
        diverged_frames: 0,
        warm_up_diverged_frames: 0,
        fields: Vec::new(),
        explained: Vec::new(),
        notes,
        model_consequence: None,
        clean_frames: None,
        reference: Vec::new(),
    }
}

/// Накопленное по одному полю.
struct FieldTotals {
    report: FieldReport,
    excess: f64,
    /// Последний учтённый кадр: несколько элементов списка на одном кадре — один кадр.
    last_frame: usize,
}

fn summarize(
    system: &SystemSpec,
    found: &BTreeMap<usize, Vec<Mismatch>>,
    boundary: Option<usize>,
    hole: Option<usize>,
    listed_fields: usize,
    notes: Vec<String>,
) -> SystemReport {
    // Вся сцена один разгон: все её кадры — «внутри разгона».
    let boundary_frame = boundary.unwrap_or(usize::MAX);
    let mut fields: BTreeMap<String, FieldTotals> = BTreeMap::new();
    let mut explained: BTreeMap<(String, String), usize> = BTreeMap::new();
    let (mut diverged, mut warm_up, mut first_diverged) = (0, 0, None);
    let mut converged_from = found.keys().next().copied();
    let mut awaiting_match = false;
    for (&frame, mismatches) in found {
        if awaiting_match {
            converged_from = Some(frame);
        }
        let unexplained: Vec<&Mismatch> = mismatches.iter().filter(|one| one.explained_by.is_none()).collect();
        awaiting_match = !unexplained.is_empty();
        if frame >= boundary_frame {
            // Объяснённое считается по разу на поле и кадр.
            let named: BTreeSet<(String, String)> = mismatches
                .iter()
                .filter_map(|one| Some((one.field.clone(), one.explained_by.clone()?)))
                .collect();
            for key in named {
                *explained.entry(key).or_default() += 1;
            }
        }
        if unexplained.is_empty() {
            continue;
        }
        if frame < boundary_frame {
            warm_up += 1;
            continue;
        }
        diverged += 1;
        first_diverged.get_or_insert(frame);
        for mismatch in unexplained {
            take_field(&mut fields, frame, mismatch);
        }
    }
    // Последний сравненный кадр разошёлся: не сошлась и к концу.
    if awaiting_match {
        converged_from = None;
    }
    let mut fields: Vec<FieldTotals> = fields.into_values().collect();
    fields.sort_by(|one, other| {
        other
            .excess
            .total_cmp(&one.excess)
            .then(other.report.frames.cmp(&one.report.frames))
    });
    let explained: Vec<ExplainedReport> = explained
        .into_iter()
        .map(|((field, explained_by), frames)| ExplainedReport {
            field,
            explained_by,
            frames,
        })
        .collect();
    let verdict = if diverged > 0 {
        SystemVerdict::Diverged
    } else if found.is_empty() {
        SystemVerdict::NothingToCompare {
            lacking: Side::Both,
            reason: "записей на сверяемых кадрах нет ни у одной стороны".to_owned(),
        }
    } else if let Some(from) = hole {
        SystemVerdict::Incomparable {
            from_frame: Some(from),
            reason: "дыра рекордера: телефон обработал кадр, которого нет в сцене".to_owned(),
        }
    } else if found.keys().next_back().is_none_or(|last| *last < boundary_frame) {
        SystemVerdict::Incomparable {
            from_frame: None,
            reason: "сравнены только кадры разгона".to_owned(),
        }
    } else if explained.is_empty() {
        SystemVerdict::Matched
    } else {
        SystemVerdict::Explained
    };
    SystemReport {
        system: system.name.clone(),
        verdict,
        frames_compared: found.len(),
        converged_from,
        first_diverged,
        diverged_frames: diverged,
        warm_up_diverged_frames: warm_up,
        fields: fields
            .into_iter()
            .take(listed_fields)
            .map(|totals| totals.report)
            .collect(),
        explained,
        notes,
        model_consequence: None,
        clean_frames: None,
        reference: Vec::new(),
    }
}

/// Учитывает расхождение поля. Элементы списков складываются в одно поле; числа показываются с худшего кадра.
fn take_field(fields: &mut BTreeMap<String, FieldTotals>, frame: usize, mismatch: &Mismatch) {
    let group: String = mismatch.field.split('[').next().unwrap_or_default().to_owned()
        + mismatch.field.rsplit_once(']').map_or("", |(_, tail)| tail);
    let report = FieldReport {
        field: mismatch.field.clone(),
        frames: 1,
        first_frame: frame,
        phone: mismatch.phone.clone(),
        port: mismatch.port.clone(),
        allowed: mismatch.allowed.clone(),
    };
    match fields.entry(group) {
        std::collections::btree_map::Entry::Vacant(entry) => {
            entry.insert(FieldTotals {
                report,
                excess: mismatch.excess,
                last_frame: frame,
            });
        }
        std::collections::btree_map::Entry::Occupied(mut entry) => {
            let totals = entry.get_mut();
            let seen_frames = totals.report.frames;
            // Кадр уже посчитан, если поле (другой элемент списка) разошлось на нём раньше.
            let new_frame = totals.last_frame != frame;
            if mismatch.excess > totals.excess {
                totals.excess = mismatch.excess;
                totals.report = FieldReport {
                    first_frame: totals.report.first_frame,
                    ..report
                };
            }
            totals.report.frames = seen_frames + usize::from(new_frame);
            totals.last_frame = frame;
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
