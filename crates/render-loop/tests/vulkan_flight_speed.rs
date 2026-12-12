//! Слой «Скорость и кодер» журнала «чёрного ящика» на настоящем `VulkanDisplayBackend` (RADV, headless): процессор
//! шага по стадиям (`video_step_cpu`), показ кадра кодеру (`encoder_present`) и подсказка системе
//! (`performance_hint`) — план flight-recorder, сессия 02, пакет B.
//!
//! Журнал настоящий (`JournalService` пишет файл, тест разбирает его построчно). Что доказывается (наблюдаемый итог):
//! * слой выключен: ни одной записи слоя, а основа и счётчики те же, что у прогона со включённым слоем (E10, E20);
//! * слой включён: у каждого `video_step` ровно один `video_step_cpu` с тем же ключом, сумма стадий не больше
//!   `cpu_ns` основы, стадии записи, подготовки и сабмита ненулевые;
//! * у каждой `encoder_submit{queued}` ровно один `encoder_present` с тем же `pts_ns`, показ не раньше подачи; у
//!   `dropped` показа нет;
//! * окно «кодер занят»: очередь видна (кадры копятся и разбираются), потери названы событиями основы, записи слоя
//!   на месте;
//! * подсказка: работа шага, собранная настоящим бэкендом, несёт ключ СВОЕГО шага (по ней находится именно его
//!   `video_step` и его время GPU), а отчёт, отданный бэкенду, становится записью `performance_hint` с этим ключом;
//!   слой выключен — записей нет. Путь «поток рендера → отчёт → бэкенд» проверяет `video_step_performance_hint_worker`
//!   на подставном бэкенде (подсказка и платформа живут на потоке рендера, а не на стенде).

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod flight_journal_rig;
mod recording_stand_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::BTreeMap;
use std::time::Duration;

use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalLayer, LayerSet};
use recording_stand_rig::{RecordingStand, Run, busy_encoder_run, steady_run, unsigned};
use render_loop::backend::{
    DisplayBackend as _, VideoStepHintDelivery, VideoStepHintReport, VideoStepHintReporting, VideoStepTargetUpdate,
    VideoStepWork,
};
use serde_json::Value;

/// Журнал со слоем «Скорость и кодер» (сетка сводок не важна).
fn speed_probe(label: &str) -> JournalProbe {
    JournalProbe::recording_with_layers(label, LayerSet::empty().with(JournalLayer::SpeedEncoder), 4)
}

/// Время отдачи записи (`t`, BOOTTIME).
fn stamp(record: &Value) -> u64 {
    unsigned(record, "t")
}

/// Ключ шага записи: (`seq`, `sensor_ns`).
fn step_key(record: &Value) -> (u64, i64) {
    (unsigned(record, "seq"), JournalFile::int(record, "sensor_ns"))
}

/// Сколько записей каждого вида в файле (заголовок и итог не считаем: у них нет `k` основы шага).
fn counts_by_kind(file: &JournalFile) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for line in &file.lines {
        if let Some(kind) = line["k"].as_str() {
            *counts.entry(kind.to_owned()).or_insert(0) += 1;
        }
    }
    counts
}

/// Виды записей слоя «Скорость и кодер», которые выключенный слой не пишет.
const SPEED_KINDS: [&str; 3] = ["video_step_cpu", "encoder_present", "performance_hint"];

#[test]
fn with_the_layer_off_not_one_speed_record_is_written_and_the_base_and_counters_equal_the_run_with_the_layer() {
    const FRAMES: usize = 40;
    let off = JournalProbe::recording("speed-off");
    let Some(run_off) = steady_run(off.sink(), FRAMES) else {
        return;
    };
    let file_off = off.finish();
    let on = speed_probe("speed-on");
    let Some(run_on) = steady_run(on.sink(), FRAMES) else {
        return;
    };
    let file_on = on.finish();

    let counts_off = counts_by_kind(&file_off);
    for kind in SPEED_KINDS {
        assert!(
            !counts_off.contains_key(kind),
            "слой выключен — записей `{kind}` нет: {counts_off:?}"
        );
    }
    let counts_on = counts_by_kind(&file_on);
    assert_eq!(
        counts_on["video_step_cpu"], FRAMES,
        "включённый слой пишет по шагу: {counts_on:?}"
    );
    assert_eq!(counts_on["encoder_present"], FRAMES);
    // Основа не зависит от слоя (E20): те же виды и числа записей, что определяются сценарием, а не таймингом.
    for kind in ["video_step", "encoder_submit"] {
        assert_eq!(counts_off[kind], counts_on[kind], "основа `{kind}` одна и та же");
    }
    assert_eq!(counts_off["video_step"], FRAMES);
    assert_eq!(
        run_off.presented_pts(),
        run_on.presented_pts(),
        "кодер видит те же кадры"
    );
    assert_eq!(
        run_off.deterministic_counters(),
        run_on.deterministic_counters(),
        "счётчики диагностики те же (E10)"
    );
}

#[test]
fn every_step_has_exactly_one_cpu_record_with_its_own_keys_and_stages_inside_the_step_time() {
    const FRAMES: usize = 40;
    let probe = speed_probe("speed-cpu");
    let Some(_run) = steady_run(probe.sink(), FRAMES) else {
        return;
    };
    let file = probe.finish();

    let steps = file.of_kind("video_step");
    let cpu_records = file.of_kind("video_step_cpu");
    assert_eq!(steps.len(), FRAMES);
    assert_eq!(
        cpu_records.len(),
        steps.len(),
        "по записи процессора на шаг: {:?}",
        file.lines
    );
    for step in &steps {
        let key = step_key(step);
        let matching: Vec<&&Value> = cpu_records.iter().filter(|record| step_key(record) == key).collect();
        assert_eq!(matching.len(), 1, "у шага {key:?} ровно одна запись процессора");
        let cpu = matching[0];
        assert_eq!(cpu["slot"], step["slot"], "слот кольца шагов тот же");
        assert!(
            stamp(cpu) >= stamp(step),
            "запись слоя идёт вслед за записью основы: {cpu} против {step}"
        );

        let stage = |name: &str| unsigned(cpu, name);
        let stages = [
            "collect_ns",
            "prepare_ns",
            "record_ns",
            "encoder_ns",
            "submit_ns",
            "finish_ns",
        ];
        let sum: u64 = stages.iter().map(|name| stage(name)).sum();
        assert!(
            sum <= unsigned(step, "cpu_ns"),
            "сумма стадий {sum} не больше длительности шага {}: {cpu}",
            unsigned(step, "cpu_ns")
        );
        for name in ["prepare_ns", "record_ns", "submit_ns"] {
            assert!(stage(name) > 0, "стадия `{name}` у настоящего шага ненулевая: {cpu}");
        }
        // Очередь: в тихой записи кадры не копятся (на входе в пробуждение — не больше одного), а показ кодеру
        // поставлен (картинка ждёт готовности GPU или уже показана — не раньше постановки).
        assert!(unsigned(cpu, "queued_frames") <= 1, "{cpu}");
        assert!(
            unsigned(cpu, "encoder_images_in_flight") >= 1,
            "показ шага поставлен: {cpu}"
        );
    }
}

/// Подачи и показы журнала по ключу `pts_ns`: проверка «ровно один показ на принятую подачу, ни одного у отвергнутой».
fn assert_presents_follow_submits(file: &JournalFile, run: &Run) {
    let queued = file.submits("queued");
    let presents = file.of_kind("encoder_present");
    assert_eq!(
        presents.len(),
        queued.len(),
        "ровно один показ на принятую подачу: {:?}",
        file.lines
    );
    for submit in &queued {
        let pts = JournalFile::int(submit, "pts_ns");
        let matching: Vec<&&Value> = presents
            .iter()
            .filter(|present| JournalFile::int(present, "pts_ns") == pts)
            .collect();
        assert_eq!(matching.len(), 1, "у подачи pts={pts} ровно один показ");
        let present = matching[0];
        assert_eq!(present["present_id"], submit["encoder_present_id"]);
        assert_eq!(present["kind"], submit["kind"]);
        assert_eq!(present["outcome"], "presented");
        assert!(
            stamp(present) >= stamp(submit),
            "показ не раньше подачи: {present} против {submit}"
        );
    }
    for dropped in file.submits("dropped") {
        let pts = JournalFile::int(dropped, "pts_ns");
        assert!(
            presents
                .iter()
                .all(|present| JournalFile::int(present, "pts_ns") != pts),
            "у отвергнутой подачи pts={pts} показа нет"
        );
    }
    // Показы журнала — это то, что реально принял `queue_present` кодера, один к одному и по номерам.
    let journal_ids: Vec<u64> = presents.iter().map(|present| unsigned(present, "present_id")).collect();
    let encoder_ids: Vec<u64> = run.presented.iter().map(|&(id, _)| u64::from(id)).collect();
    assert_eq!(
        journal_ids, encoder_ids,
        "номера показов журнала = номера, принятые кодером"
    );
    assert!(
        presents.iter().any(|present| unsigned(present, "present_call_ns") > 0),
        "длительность вызова показа измерена"
    );
}

#[test]
fn every_accepted_submit_is_actually_presented_to_the_encoder_exactly_once() {
    const FRAMES: usize = 40;
    let probe = speed_probe("speed-present");
    let Some(run) = steady_run(probe.sink(), FRAMES) else {
        return;
    };
    let file = probe.finish();
    assert_eq!(run.presented.len(), FRAMES);
    assert_presents_follow_submits(&file, &run);
}

#[test]
fn while_the_encoder_is_busy_frames_pile_up_visibly_losses_are_named_and_every_accepted_submit_is_still_presented() {
    const FRAMES: usize = 40;
    let steady = speed_probe("speed-busy-reference");
    let Some(_steady_run) = steady_run(steady.sink(), FRAMES) else {
        return;
    };
    let steady_file = steady.finish();
    let probe = speed_probe("speed-busy");
    let Some(run) = busy_encoder_run(probe.sink(), FRAMES, 1, 14) else {
        return;
    };
    let file = probe.finish();

    assert_presents_follow_submits(&file, &run);
    // Потери названы событиями основы, как и без слоя (E20).
    assert!(
        !file.events("frame_lost").is_empty(),
        "кодер занят дольше очереди — потери видны: {:?}",
        file.lines
    );
    // Основа и слой не расходятся: у каждого шага своя запись процессора.
    let steps = file.of_kind("video_step");
    let cpu_records = file.of_kind("video_step_cpu");
    assert_eq!(cpu_records.len(), steps.len());
    for step in &steps {
        assert!(
            cpu_records.iter().any(|record| step_key(record) == step_key(step)),
            "у шага {:?} нет записи процессора",
            step_key(step)
        );
    }
    // Очередь после окна «занят» разбирается пачкой: глубина на входе в пробуждение заметно больше, чем в тихой записи.
    let deepest = |file: &JournalFile| {
        file.of_kind("video_step_cpu")
            .iter()
            .map(|record| unsigned(record, "queued_frames"))
            .max()
            .expect("записи процессора есть")
    };
    let (steady_depth, busy_depth) = (deepest(&steady_file), deepest(&file));
    assert!(
        busy_depth > steady_depth,
        "в окне «кодер занят» очередь копилась: {busy_depth} против {steady_depth} в тихой записи"
    );
    // Удержанные и отданные картинки правдоподобны: не больше полос кодера, у принятой подачи показ поставлен.
    for record in &cpu_records {
        assert!(unsigned(record, "encoder_images_held") <= 8, "{record}");
        assert!(unsigned(record, "encoder_images_in_flight") <= 64, "{record}");
    }
}

/// Работа шага, собранная бэкендом, и отчёт подсказки, который собрал бы поток рендера (те же числа: CPU + GPU).
fn hint_report_of(work: &VideoStepWork, target_update: VideoStepTargetUpdate) -> VideoStepHintReport {
    VideoStepHintReport {
        frame: work.frame,
        target: Duration::from_micros(10_500),
        actual: work.cpu + work.gpu,
        cpu: work.cpu,
        gpu: work.gpu,
        delivery: VideoStepHintDelivery::Sent,
        target_update,
    }
}

/// Прогон записи, в котором тест вычерпывает работы шагов (как поток рендера) и отдаёт бэкенду отчёты о них.
/// `None` — GPU пропущен осознанно. Возвращает работы и файл журнала.
fn run_with_hint_reports(
    probe: JournalProbe,
    frames: usize,
) -> Option<(Vec<VideoStepWork>, JournalFile, VideoStepHintReporting)> {
    let mut stand = RecordingStand::start(probe.sink(), frames)?;
    // Что бэкенд ответил потоку рендера: нужны ли отчёты (E13). Фиксируется на старте записи вместе со слоями.
    let reporting = stand.bench.backend.wants_video_step_hint_reports();
    let mut works = Vec::new();
    for index in 0..frames {
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
        let drained = stand.bench.backend.drain_video_step_works();
        let reports: Vec<VideoStepHintReport> = drained
            .iter()
            .map(|work| hint_report_of(work, VideoStepTargetUpdate::Unchanged))
            .collect();
        stand.bench.backend.note_video_step_hints(&reports);
        works.extend(drained);
    }
    let _run = stand.finish();
    Some((works, probe.finish(), reporting))
}

#[test]
fn a_collected_step_work_carries_the_key_of_its_own_step_and_its_hint_record_lands_on_that_step() {
    const FRAMES: usize = 40;
    let Some((works, file, reporting)) = run_with_hint_reports(speed_probe("speed-hint"), FRAMES) else {
        return;
    };
    assert_eq!(
        reporting,
        VideoStepHintReporting::Wanted,
        "слой включён — бэкенд просит отчёты"
    );
    assert!(
        works.len() >= FRAMES / 2,
        "время GPU собрано для шагов: {}",
        works.len()
    );

    let steps = file.of_kind("video_step");
    let gpu_records = file.of_kind("video_step_gpu");
    let hints = file.of_kind("performance_hint");
    assert_eq!(hints.len(), works.len(), "по записи на каждый отправленный отчёт");
    for (work, hint) in works.iter().zip(&hints) {
        let key = (work.frame.sequence, work.frame.sensor_timestamp_ns);
        assert_eq!(step_key(hint), key, "запись подсказки названа ключом своего шага");
        // Своё время GPU: у шага с этим ключом запись `video_step_gpu` несёт то же число, что в работе шага. Если бы
        // ключ уехал к соседу, числа разошлись бы (время GPU приходит на 1–3 кадра позже самого шага).
        let gpu = gpu_records
            .iter()
            .find(|record| step_key(record) == key)
            .unwrap_or_else(|| panic!("у шага {key:?} нет времени GPU"));
        assert_eq!(
            u128::from(unsigned(gpu, "gpu_total_ns")),
            work.gpu.as_nanos(),
            "время GPU работы = время GPU шага с её ключом"
        );
        // И свой CPU: основа `video_step` того же ключа несёт то же время процессора.
        let step = steps
            .iter()
            .find(|record| step_key(record) == key)
            .unwrap_or_else(|| panic!("у работы {key:?} нет шага"));
        assert_eq!(u128::from(unsigned(step, "cpu_ns")), work.cpu.as_nanos());
        assert_eq!(
            unsigned(hint, "actual_ns"),
            unsigned(step, "cpu_ns") + unsigned(gpu, "gpu_total_ns"),
            "отправлено системе = CPU шага + GPU шага"
        );
        assert_eq!(hint["report"], "sent");
        assert_eq!(hint["target_update"], "unchanged");
    }
    let keys: Vec<(u64, i64)> = hints.iter().map(|hint| step_key(hint)).collect();
    let mut unique = keys.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), keys.len(), "на шаг одна запись подсказки: {keys:?}");
}

#[test]
fn with_the_layer_off_hint_reports_leave_no_record_and_the_backend_behaves_the_same() {
    const FRAMES: usize = 20;
    let Some((works_off, file_off, reporting_off)) =
        run_with_hint_reports(JournalProbe::recording("speed-hint-off"), FRAMES)
    else {
        return;
    };
    assert_eq!(
        reporting_off,
        VideoStepHintReporting::NotWanted,
        "слой выключен — бэкенд отчётов не просит, поток их не собирает"
    );
    assert!(
        !works_off.is_empty(),
        "работы шагов вычерпываются и без слоя: отправка в систему идёт как раньше"
    );
    assert!(
        file_off.of_kind("performance_hint").is_empty() && file_off.of_kind("video_step_cpu").is_empty(),
        "слой выключен — ни одной записи слоя: {:?}",
        file_off.lines
    );
    assert_eq!(file_off.of_kind("video_step").len(), FRAMES, "основа на месте");
}
