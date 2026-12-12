//! Сквозной тест «медленная запись пакета -> кодер занят -> потеря кадра» (flight-recorder 02, пакет F; тест 1 плана
//! `user/flight-recorder/02-speed-encoder.md`, критерий выхода 2): настоящая видеоцепочка на GPU ПК -> подставной
//! кодер -> НАСТОЯЩИЙ `MovActiveEncoder` с писателем, на котором одна запись сэмпла зависает -> настоящий журнал со слоем
//! «Speed & Encoder» -> инструмент на ПК (`lost`, `time`, `reconcile`).
//!
//! Что доказывается (то, что легло в журнал и что напечатал инструмент, а не вызовы функций):
//! 1. длительность медленной записи в журнале (`muxer_write.write_ns`) меряет продуктовый код и не меньше подложенной
//!    задержки; это ровно тот пакет, которому задержали запись (размер записи совпадает с `size_bytes` пакета основы);
//! 2. кодер занят НЕ по приказу теста: он перестаёт принимать кадры, потому что пакеты копятся перед зависшей записью
//!    (обратное давление записи); следом в журнале события `frame_lost{encoder_busy}`, и моменты потерь по часам лежат
//!    внутри окна медленной записи (ни одной до её начала);
//! 3. `lost` САМ называет потерянные кадры (`sensor_ns`, `seq`) и для потерь во время медленной записи называет
//!    главного подозреваемого: запись в файл (`muxer_write`) кадра того самого пакета (`seq`, `sensor_ns`), идущую в
//!    момент потери;
//!    в окне вокруг потери видны видеокарта, процессор и кодер;
//! 4. файл цел: `reconcile` сходится; `time` показывает максимум записи не меньше задержки;
//! 5. обратный контроль: тот же стенд без замедления даёт ноль потерь и пустой `lost`.
//!
//! Нет GPU или внешних программ (`ffmpeg`, `ffprobe`, `python3`) — явная строка `SKIP` и выход.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

#[path = "../../render-loop/tests/support/mod.rs"]
mod support;
#[path = "../../render-loop/tests/video_path_rig/mod.rs"]
mod video_path_rig;
#[path = "../../render-loop/tests/viewfinder_rig/mod.rs"]
mod viewfinder_rig;
#[path = "../../render-loop/tests/vulkan_support/mod.rs"]
mod vulkan_support;

mod video_mov_support;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use frame_journal::{JournalLayer, LayerSet, SummaryGridSide};
use serde_json::Value;
use video_mov_support::hevc::ClipSize;
use video_mov_support::journal::JournalMode;
use video_mov_support::slow_writer::SampleStall;
use video_mov_support::stand::{
    EncoderBackpressure, MovStand, ScreenLoad, StandSetup, StandVariant, StorageBehaviour, WriterSetup,
};
use video_mov_support::tool;
use video_path_rig::writer_backpressure::{PacketsTakenByWriter, UnmergedPacketLimit};
use viewfinder_rig::{FRAME_STEP_NANOS, frame_timestamp};

/// Кадров в записи: до зависания, само зависание (~20 кадров камеры) и спокойный хвост для медианы журнала.
const FRAMES: usize = 90;
/// Номер видеосэмпла (с нуля), запись которого зависает: после прогрева, до середины записи.
const STALLED_SAMPLE_INDEX: usize = 12;
/// На сколько зависает запись: 24 периода кадра при 60 к/с (требование брифа: не меньше 8-10).
const STALL_DURATION: Duration = Duration::from_millis(400);
/// Сколько неслитых пакетов кодер терпит: как у кодека, у которого кончились выходные буферы.
const MAX_UNMERGED_PACKETS: usize = 3;
/// Темп камеры стенда: пауза между кадрами (настоящее время идёт, поэтому моменты потерь по часам осмысленны).
const CAMERA_PACE: Duration = Duration::from_millis(16);
/// Сколько ждать, пока поток записи дойдёт до зависшего сэмпла: защита от зависания теста, а не проверяемый срок.
const STALL_START_TIMEOUT: Duration = Duration::from_secs(10);
/// Допуск момента потери ПОСЛЕ конца медленной записи: поток рендера доразбирает события на ближайших пробуждениях.
const LOSS_AFTER_STALL_TOLERANCE_PERIODS: i64 = 3;

fn skipped_for_missing_tools() -> bool {
    match tool::external_tools_missing() {
        Some(reason) => {
            eprintln!("SKIP: {reason}");
            true
        }
        None => false,
    }
}

fn int(record: &Value, field: &str) -> i64 {
    record[field]
        .as_i64()
        .unwrap_or_else(|| panic!("поле `{field}` не целое в {record}"))
}

fn of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["k"] == kind).collect()
}

/// Всё, что тест берёт из одного прогона.
struct Recording {
    lines: Vec<Value>,
    journal_path: PathBuf,
    video_path: PathBuf,
    /// `pts_ns` кадров, принятых подставным кодером, по порядку показов (кадры файла).
    presented_pts_ns: Vec<i64>,
    /// Размер зависшей записи, если запись зависала.
    stalled_write_bytes: Option<usize>,
    /// Кадров камеры, потерянных «кодер занят» по счётчику видеопробы.
    drops_encoder_busy: u64,
    _run_scratch: video_mov_support::stand::RecordingRun,
}

/// Один шаг камеры в темпе: кадр приходит, поток рендера просыпается. Пока запись зависла, кодер занят и очередь не
/// опустеет (ждать её опустошения нельзя: камера не ждёт), поэтому поток только просыпается; иначе разбирает очередь.
fn camera_step(stand: &mut MovStand, index: usize) {
    stand.camera_delivers(index);
    let stalling = stand.stall_probe().is_some_and(|probe| probe.is_stalling());
    if stalling {
        stand.wake();
    } else {
        stand.wake_and_catch_up();
    }
    std::thread::sleep(CAMERA_PACE);
}

/// Пробуждения потока рендера, пока поток записи не дойдёт до зависшего сэмпла: показ кадра кодеру идёт на
/// пробуждении после готовности GPU, и без них пакет зависшего сэмпла не был бы выдан.
fn wake_until_the_write_stalls(stand: &mut MovStand) {
    let started = Instant::now();
    while !stand.stall_probe().expect("сценарий с медленной записью").has_begun() {
        assert!(
            started.elapsed() < STALL_START_TIMEOUT,
            "запись сэмпла {STALLED_SAMPLE_INDEX} не зависла за {STALL_START_TIMEOUT:?}"
        );
        stand.wake();
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Прогон записи `.mov` с включённым слоем «Speed & Encoder»; `None` — нет GPU или программ (уже напечатан `SKIP`).
fn record(label: &'static str, writer: WriterSetup) -> Option<Recording> {
    if skipped_for_missing_tools() {
        return None;
    }
    let variant = StandVariant {
        clip: ClipSize {
            width: 256,
            height: 144,
        },
        layers: LayerSet::empty().with(JournalLayer::SpeedEncoder),
        grid_side: SummaryGridSide::DEFAULT,
    };
    let mut stand = MovStand::start_with_writer(
        StandSetup {
            label,
            journal: JournalMode::Enabled,
            frames: FRAMES,
            screen: ScreenLoad::Idle,
        },
        variant,
        writer,
    )?;
    let expects_stall = matches!(writer.storage, StorageBehaviour::SlowSample(_));
    for index in 0..FRAMES {
        // Кадр, следующий за зависшим, приходит только когда запись уже зависла: пакет зависшего сэмпла показан и взят
        // потоком записи РАНЬШЕ показа следующего, и порядок «запись началась -> кодер занят» от нагрузки не зависит.
        if index == STALLED_SAMPLE_INDEX + 1 && expects_stall {
            wake_until_the_write_stalls(&mut stand);
        }
        camera_step(&mut stand, index);
    }
    let stall_probe = stand.stall_probe().cloned();
    let run = stand.finish_steady();
    let journal = run.journal.as_ref().expect("журнал включён: файл есть");
    assert_eq!(journal.records_lost, 0, "очередь журнала не переполнилась");
    let lines: Vec<Value> = std::fs::read_to_string(&journal.path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect();
    Some(Recording {
        lines,
        journal_path: journal.path.clone(),
        video_path: run.video_path.clone(),
        presented_pts_ns: run.presented.iter().map(|&(_, pts_ns)| pts_ns).collect(),
        stalled_write_bytes: stall_probe.and_then(|probe| probe.stalled_write_bytes()),
        drops_encoder_busy: run.probe.drops_encoder_busy,
        _run_scratch: run,
    })
}

/// Сценарий «запись зависла»: зависает запись сэмпла [`STALLED_SAMPLE_INDEX`], кодер занят от неслитых пакетов.
fn slow_write_setup() -> WriterSetup {
    WriterSetup {
        storage: StorageBehaviour::SlowSample(SampleStall {
            sample_index: STALLED_SAMPLE_INDEX,
            duration: STALL_DURATION,
        }),
        backpressure: EncoderBackpressure::WhenWriterFallsBehind {
            max_unmerged_packets: MAX_UNMERGED_PACKETS,
        },
    }
}

/// Записи `muxer_write` видеодорожки в порядке записи в файл.
fn video_writes(lines: &[Value]) -> Vec<&Value> {
    let mut writes: Vec<&Value> = of_kind(lines, "muxer_write")
        .into_iter()
        .filter(|write| write["track"] == "video")
        .collect();
    writes.sort_by_key(|write| int(write, "write_start_ns"));
    writes
}

fn period_ns() -> i64 {
    FRAME_STEP_NANOS
}

#[test]
fn a_stalled_packet_write_makes_the_encoder_busy_and_the_tool_blames_that_write_for_each_lost_frame() {
    let Some(recording) = record("slow-write", slow_write_setup()) else {
        return;
    };
    let writes = video_writes(&recording.lines);
    let packets = of_kind(&recording.lines, "muxer_packet");
    assert_eq!(
        writes.len(),
        packets.len(),
        "по записи muxer_write на каждый пакет файла"
    );

    // 1. Запись, которую задержали, видна в журнале и измерена продуктовым кодом.
    let delay_ns = i64::try_from(STALL_DURATION.as_nanos()).expect("задержка");
    let slow: Vec<(usize, &&Value)> = writes
        .iter()
        .enumerate()
        .filter(|(_, write)| int(write, "write_ns") >= delay_ns)
        .collect();
    assert_eq!(
        slow.len(),
        1,
        "ровно одна запись не короче подложенной задержки: {slow:?}"
    );
    let (slow_position, slow_write) = slow[0];
    assert_eq!(slow_position, STALLED_SAMPLE_INDEX, "зависла запись нужного сэмпла");
    assert_eq!(
        recording.stalled_write_bytes,
        Some(int(packets[STALLED_SAMPLE_INDEX], "size_bytes") as usize),
        "задержана запись сэмпла ровно этого размера: счёт сэмплов писателя верен"
    );
    let slow_raw_pts_us = int(slow_write, "raw_pts_us");
    let stalled_sensor_ns = recording.presented_pts_ns[STALLED_SAMPLE_INDEX];
    assert_eq!(
        slow_raw_pts_us,
        recording.presented_pts_ns[STALLED_SAMPLE_INDEX] / 1_000,
        "метка зависшего пакета = метка кадра, показанного кодеру {STALLED_SAMPLE_INDEX}-м"
    );
    assert_eq!(slow_raw_pts_us, int(packets[STALLED_SAMPLE_INDEX], "raw_pts_us"));
    let others_max_ns = writes
        .iter()
        .enumerate()
        .filter(|(position, _)| *position != STALLED_SAMPLE_INDEX)
        .map(|(_, write)| int(write, "write_ns"))
        .max()
        .expect("другие записи есть");
    assert!(
        others_max_ns < delay_ns / 4,
        "остальные записи быстрые ({others_max_ns} нс): задержка одна"
    );
    let slow_start_ns = int(slow_write, "write_start_ns");
    let slow_end_ns = slow_start_ns + int(slow_write, "write_ns");

    // 2. Потери «кодер занят» следуют за зависанием и лежат в его окне по часам.
    let truth_lost: BTreeSet<i64> = (0..FRAMES)
        .map(frame_timestamp)
        .filter(|stamp| !recording.presented_pts_ns.contains(stamp))
        .collect();
    assert!(
        truth_lost.len() >= 3,
        "зависшая запись оставила кодер без места на несколько кадров: {} потерь",
        truth_lost.len()
    );
    assert_eq!(
        u64::try_from(truth_lost.len()).expect("число"),
        recording.drops_encoder_busy,
        "потери стенда = счётчик видеопробы"
    );
    let loss_events: Vec<&Value> = of_kind(&recording.lines, "event")
        .into_iter()
        .filter(|event| event["event"] == "frame_lost")
        .collect();
    assert_eq!(
        loss_events.len(),
        truth_lost.len(),
        "по событию на каждый потерянный кадр"
    );
    for event in &loss_events {
        assert_eq!(event["reason"], "encoder_busy", "причина потери — кодер занят: {event}");
        let at_ns = int(event, "t");
        assert!(
            slow_start_ns <= at_ns && at_ns <= slow_end_ns + LOSS_AFTER_STALL_TOLERANCE_PERIODS * period_ns(),
            "потеря {event} вне окна медленной записи [{slow_start_ns}; {slow_end_ns}]"
        );
    }
    let lost_in_journal: BTreeSet<i64> = loss_events.iter().map(|event| int(event, "sensor_ns")).collect();
    assert_eq!(
        lost_in_journal, truth_lost,
        "журнал назвал ровно те кадры, что не дошли до кодера"
    );

    // 3. Инструмент сам называет потерянные кадры и виновника.
    let text = tool::lost(&recording.journal_path, false);
    text.print("lost (медленная запись)");
    assert_eq!(text.exit_code, 0, "{}", text.stderr);
    let report = tool::lost(&recording.journal_path, true).json();
    let seq_of_sensor: BTreeMap<i64, i64> = of_kind(&recording.lines, "camera_frame")
        .iter()
        .map(|frame| (int(frame, "sensor_ns"), int(frame, "seq")))
        .collect();
    let stalled_seq = seq_of_sensor[&stalled_sensor_ns];
    let items = report["items"].as_array().expect("список потерь");
    assert_eq!(report["layer_enabled"], true);
    assert_eq!(
        items.len(),
        truth_lost.len(),
        "инструмент назвал каждую потерю отдельно"
    );
    let named: BTreeSet<i64> = items.iter().map(|item| int(&item["lost"], "sensor_ns")).collect();
    assert_eq!(named, truth_lost, "инструмент назвал ровно потерянные кадры");
    let mut with_gpu_cpu_and_encoder_in_window = 0;
    let mut lost_during_the_write = 0;
    for item in items {
        let lost = &item["lost"];
        let sensor_ns = int(lost, "sensor_ns");
        assert!(
            lost["reasons"]
                .as_array()
                .expect("причины")
                .iter()
                .any(|reason| reason == "frame_lost:encoder_busy"),
            "причина названа: {lost}"
        );
        assert_eq!(item["in_file"], false, "потерянного кадра в файле нет: {lost}");
        // Номер кадра: строка окна с отметкой «потерян» несёт тот же seq, что журнал кадров камеры.
        let own_row = item["rows"]
            .as_array()
            .expect("строки окна")
            .iter()
            .find(|row| int(row, "sensor_ns") == sensor_ns)
            .unwrap_or_else(|| panic!("строка потерянного кадра есть в окне: {lost}"));
        assert_eq!(own_row["is_lost"], true);
        assert_eq!(
            int(own_row, "seq"),
            seq_of_sensor[&sensor_ns],
            "seq потерянного кадра назван верно"
        );

        let suspect = &item["suspect"];
        assert!(!suspect.is_null(), "подозреваемый назван: {item}");
        assert_eq!(
            suspect["metric"], "muxer_write",
            "виновна запись пакета в файл: {suspect}"
        );
        assert_eq!(
            int(suspect, "sensor_ns"),
            stalled_sensor_ns,
            "виновен кадр зависшего пакета: {suspect}"
        );
        assert_eq!(
            int(suspect, "seq"),
            stalled_seq,
            "виновен ровно задержанный пакет: {suspect}"
        );
        let loss_at_ns = int(lost, "t");
        if (slow_start_ns..=slow_end_ns).contains(&loss_at_ns) {
            assert_eq!(
                suspect["running_at_loss"], true,
                "запись шла в момент потери: {suspect}"
            );
            assert!(
                int(suspect, "start_from_loss_ns") <= 0 && int(suspect, "end_from_loss_ns") >= 0,
                "момент потери внутри записи: {suspect}"
            );
            lost_during_the_write += 1;
        } else {
            assert_eq!(
                suspect["running_at_loss"], false,
                "потеря сразу за окном записи: {suspect}"
            );
            let ended_before_loss_ns = -int(suspect, "end_from_loss_ns");
            assert!(
                (0..=LOSS_AFTER_STALL_TOLERANCE_PERIODS * period_ns()).contains(&ended_before_loss_ns),
                "запись кончилась незадолго до этой потери: {suspect}"
            );
        }
        assert!(
            int(suspect, "value_ns") >= delay_ns,
            "запись не короче задержки: {suspect}"
        );
        assert!(
            suspect["excess_ns"].as_f64().expect("превышение") >= 0.9 * delay_ns as f64,
            "превышение над обычной записью — почти вся задержка: {suspect}"
        );

        let by_metric = &item["clock"]["by_metric"];
        assert!(
            by_metric["muxer_write"]["count"].as_u64() >= Some(1),
            "запись видна в окне по часам: {item}"
        );
        if ["gpu_total", "cpu_total", "encoder_present_call"]
            .iter()
            .all(|metric| by_metric[*metric]["count"].as_u64() >= Some(1))
        {
            with_gpu_cpu_and_encoder_in_window += 1;
        }
    }
    assert!(
        lost_during_the_write >= 3,
        "большая часть потерь случилась ВО ВРЕМЯ медленной записи: {lost_during_the_write} из {}",
        items.len()
    );
    // Таблица окна первой потери: до неё кадры ещё шли, и видны процессор, видеокарта и кодер (показ и задержка пакета).
    let first_rows = items[0]["rows"].as_array().expect("строки окна");
    assert!(
        first_rows.iter().any(
            |row| ["cpu_total", "gpu_total", "encoder_present_delay", "encoder_latency"]
                .iter()
                .all(|metric| row["metrics"][*metric].is_u64())
        ),
        "в таблице окна первой потери есть процессор, видеокарта и кодер: {}",
        items[0]
    );
    assert!(
        with_gpu_cpu_and_encoder_in_window >= 1,
        "хотя бы у одной потери в окне по часам видны видеокарта, процессор и кодер: {report}"
    );

    // 4. Файл цел, а `time` показывает ту же запись самым долгим интервалом.
    let reconcile = tool::reconcile(&recording.journal_path, &recording.video_path, false);
    reconcile.print("reconcile (медленная запись)");
    assert_eq!(reconcile.exit_code, 0, "{}", reconcile.stdout);
    let time = tool::time(&recording.journal_path, true);
    assert_eq!(time.exit_code, 0, "{} / {}", time.stdout, time.stderr);
    let time_report = time.json();
    let write_max_ns = time_report["stats"]["muxer_write"]["max_ns"]
        .as_f64()
        .unwrap_or_else(|| panic!("в time нет максимума записи: {time_report}"));
    assert!(
        write_max_ns >= delay_ns as f64,
        "time: максимум записи {write_max_ns} нс не меньше задержки {delay_ns} нс"
    );
}

#[test]
fn without_the_stalled_write_nothing_is_lost_and_the_tool_has_nothing_to_blame() {
    // Тот же стенд, тот же писатель с мелким буфером и то же обратное давление, но запись не зависает: кодер не занят ни разу.
    let setup = WriterSetup {
        storage: StorageBehaviour::SampleWriterWithoutStall,
        backpressure: EncoderBackpressure::WhenWriterFallsBehind {
            max_unmerged_packets: MAX_UNMERGED_PACKETS,
        },
    };
    let Some(recording) = record("no-stall", setup) else {
        return;
    };
    assert_eq!(recording.stalled_write_bytes, None, "зависания не было");
    assert_eq!(recording.drops_encoder_busy, 0, "кодер ни разу не был занят");
    assert_eq!(recording.presented_pts_ns.len(), FRAMES, "все кадры дошли до кодера");
    assert!(
        of_kind(&recording.lines, "event")
            .iter()
            .all(|event| event["event"] != "frame_lost"),
        "потерь в журнале нет"
    );
    let report = tool::lost(&recording.journal_path, true).json();
    assert_eq!(report["lost_total"], 0);
    assert!(
        report["items"].as_array().expect("список").is_empty(),
        "lost пуст: {report}"
    );
    let writes = video_writes(&recording.lines);
    assert_eq!(writes.len(), FRAMES, "записи слоя на каждый пакет");
    let slowest_ns = writes
        .iter()
        .map(|write| int(write, "write_ns"))
        .max()
        .expect("записи есть");
    assert!(
        slowest_ns < 100_000_000,
        "без зависания ни одна запись не длится 100 мс: {slowest_ns} нс"
    );
    let reconcile = tool::reconcile(&recording.journal_path, &recording.video_path, false);
    assert_eq!(reconcile.exit_code, 0, "{}", reconcile.stdout);
}

#[test]
fn the_encoder_is_busy_exactly_while_more_packets_wait_for_the_writer_than_the_limit_allows() {
    let taken = PacketsTakenByWriter::default();
    let limit = UnmergedPacketLimit::new(2, taken.clone());
    assert!(!limit.encoder_is_busy(0), "пакетов нет: кодер свободен");
    assert!(!limit.encoder_is_busy(2), "неслитых ровно предел: ещё свободен");
    assert!(limit.encoder_is_busy(3), "неслитых больше предела: занят");
    taken.note_packet_taken();
    assert!(!limit.encoder_is_busy(3), "поток записи забрал пакет: свободен снова");
    assert!(limit.encoder_is_busy(4), "ещё один показ без забранного пакета: занят");
    // Счётчик забранных не может обогнать показы (гонка чтения двух счётчиков): это не «занят».
    let ahead = UnmergedPacketLimit::new(0, taken);
    assert!(!ahead.encoder_is_busy(0), "забрано больше, чем показано: не занят");
}
