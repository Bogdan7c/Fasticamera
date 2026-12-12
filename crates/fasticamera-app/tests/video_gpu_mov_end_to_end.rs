//! Сквозной тест «чёрного ящика» на записи видео (план flight-recorder, сессия 01, пакет P7): настоящая видеоцепочка на
//! GPU ПК (RADV, headless, подставная камера) → настоящий поток кадров с журналом (`attach_journal`) → подача в кодер
//! (`VulkanDisplayBackend::with_journal`) → подставная сессия кодера, выдающая по пакету настоящего HEVC на каждый показ
//! → настоящий `MovActiveEncoder` (`muxer_packet` пишет он) → файл `.mov` → `ffprobe`. Журнал — настоящий
//! `JournalService` во временном каталоге: запись началась до первого кадра и закрыта после закрытия файла.
//!
//! Что доказывается (результат работы инструмента агента на ПК `scripts/flight_recorder.py`, а не вызов функций):
//! 1. чистый прогон с паузой: `reconcile` сводит журнал и файл один к одному (код 0), `anomalies` не находит
//!    ничего лишнего, `at --file-time` называет именно тот кадр, что стоит в файле на этом времени, и вынимает его PNG;
//! 2. кадр, потерянный из-за занятого кодера: `anomalies` сам называет его (`seq`, `sensor_ns`), а `reconcile` по-прежнему
//!    сходится (потерянного кадра нет ни в файле, ни в пакетах журнала);
//! 3. медленный экран (GPU занят нагрузкой): `anomalies` сам находит пропуски тиков и пропущенные экраном кадры;
//! 4. выключенный журнал: файл видео тот же (метки, размеры, ключевые кадры пакетов), журнала нет.
//!
//! Нет GPU или внешних программ (`ffmpeg`, `ffprobe`, `python3`) — явная строка `SKIP` и выход. Число запросов
//! картинки у кодера не проверяется: тестовый headless WSI отвечает ложным `NOT_READY` на каждый 32-й acquire.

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
use std::path::Path;
use std::time::{Duration, Instant};

use render_loop::backend::DisplayBackend as _;
use serde_json::Value;
use video_mov_support::journal::JournalMode;
use video_mov_support::stand::{MovStand, PauseWindow, RecordingRun, ScreenLoad, StandSetup};
use video_mov_support::tool::{self, AnomalyReport};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, timing};
use vulkan_support::gpu_burner::GpuBurner;

/// Аномалии «цена шага видео выше порога»: зависят от машины и нагрузки на общий GPU, а не от логики записи.
const STEP_COST_KINDS: [&str; 3] = ["slow_cpu_ns", "slow_wait_ns", "slow_gpu_total_ns"];
/// Кадров в чистом прогоне (требование: не меньше 120).
const CLEAN_FRAMES: usize = 150;
/// Пауза посередине: кадры 50..70 приходят, но в файл не идут.
const PAUSE: PauseWindow = PauseWindow {
    first_paused: 50,
    first_after: 70,
};

/// Возвращает `true`, если нужных внешних программ нет: тест пропускается явной строкой.
fn skipped_for_missing_tools() -> bool {
    match tool::external_tools_missing() {
        Some(reason) => {
            eprintln!("SKIP: {reason}");
            true
        }
        None => false,
    }
}

/// Читает журнал построчно (каждая строка обязана быть JSON).
fn read_journal_lines(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path)
        .expect("журнал читается")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

fn int(record: &Value, field: &str) -> i64 {
    record[field]
        .as_i64()
        .unwrap_or_else(|| panic!("поле `{field}` не целое в {record}"))
}

/// Кадры, которые в чистом прогоне идут в файл: все, кроме окна паузы.
fn frames_in_file(frames: usize, pause: Option<PauseWindow>) -> Vec<usize> {
    (0..frames)
        .filter(|index| pause.is_none_or(|window| !(window.first_paused..window.first_after).contains(index)))
        .collect()
}

/// Метка кадра `index` у кодера: время сенсора, а после паузы — со сдвигом на её окно.
fn expected_encoder_pts(index: usize, pause: Option<PauseWindow>) -> i64 {
    match pause {
        Some(window) if index >= window.first_after => {
            frame_timestamp(index) - (frame_timestamp(window.first_after) - frame_timestamp(window.first_paused))
        }
        _ => frame_timestamp(index),
    }
}

/// Сценарий «пауза посередине»: кадр на каждое пробуждение, поток успевает.
fn drive_with_pause(stand: &mut MovStand, pause: PauseWindow) {
    for index in 0..stand.total_frames {
        if index == pause.first_paused {
            stand.pause_at_frame(index);
        }
        if index == pause.first_after {
            stand.resume_at_frame(index, pause.first_paused);
        }
        stand.camera_delivers(index);
        stand.wake_and_catch_up();
    }
}

fn paused_run(label: &'static str, journal: JournalMode) -> Option<RecordingRun> {
    let mut stand = MovStand::start(StandSetup {
        label,
        journal,
        frames: CLEAN_FRAMES,
        screen: ScreenLoad::Idle,
    })?;
    drive_with_pause(&mut stand, PAUSE);
    Some(stand.finish_steady())
}

/// Номер кадра камеры (`seq`) по метке сенсора: из записей `camera_frame` журнала.
fn seq_by_sensor(lines: &[Value]) -> BTreeMap<i64, i64> {
    lines
        .iter()
        .filter(|line| line["k"] == "camera_frame")
        .map(|line| (int(line, "sensor_ns"), int(line, "seq")))
        .collect()
}

#[test]
fn a_clean_recording_with_a_pause_reconciles_with_its_file_and_a_file_time_names_the_right_frame() {
    if skipped_for_missing_tools() {
        return;
    }
    let Some(run) = paused_run("clean", JournalMode::Enabled) else {
        return;
    };
    let journal = run.journal.as_ref().expect("журнал включён: файл есть");
    assert_eq!(journal.records_lost, 0, "очередь журнала не переполнилась");
    assert_eq!(
        journal.path.file_name().and_then(|name| name.to_str()),
        Some("clip.journal.jsonl"),
        "журнал назван по видеофайлу"
    );

    // Что получил кодер: кадры вне паузы, метки после паузы сдвинуты на её окно.
    let in_file = frames_in_file(CLEAN_FRAMES, Some(PAUSE));
    assert_eq!(
        run.presented.iter().map(|&(_, pts)| pts).collect::<Vec<_>>(),
        in_file
            .iter()
            .map(|&index| expected_encoder_pts(index, Some(PAUSE)))
            .collect::<Vec<_>>(),
        "кодер принял ровно кадры вне паузы, метки как у сенсора до паузы и со сдвигом после"
    );

    // Файл: столько же пакетов, метки идут без дыры на месте паузы, муксер не сдвигал метки.
    assert_eq!(run.mux_stats.encoded_video_frames, in_file.len() as u64);
    assert_eq!(run.mux_stats.video_pts_forced_steps, 0, "метки видео росли сами");
    assert!(run.mux_stats.container_finalized, "контейнер закрыт");
    let packets = tool::probe_video_packets(&run.video_path);
    assert_eq!(
        packets.len(),
        in_file.len(),
        "пакетов в файле столько, сколько показов у кодера"
    );
    let origin_us = run.presented[0].1 / 1_000;
    for (packet, &(_, pts_ns)) in packets.iter().zip(&run.presented) {
        assert_eq!(
            packet.pts_us,
            pts_ns / 1_000 - origin_us,
            "время пакета = метка кодера от начала файла"
        );
    }

    // Журнал сам считает пакеты файла: одна запись `muxer_packet{video,written}` на пакет, ключевые кадры те же.
    let lines = read_journal_lines(&journal.path);
    let seqs = seq_by_sensor(&lines);
    let written: Vec<&Value> = lines
        .iter()
        .filter(|line| line["k"] == "muxer_packet" && line["track"] == "video" && line["outcome"] == "written")
        .collect();
    assert_eq!(
        written.len(),
        packets.len(),
        "записей о пакетах столько же, сколько пакетов в файле"
    );
    for (index, (record, packet)) in written.iter().zip(&packets).enumerate() {
        assert_eq!(
            int(record, "file_pts_us"),
            packet.pts_us,
            "время в журнале = время в файле: {record}"
        );
        assert_eq!(
            record["key_frame"], packet.key_frame,
            "ключевой кадр отмечен так же: {record}"
        );
        // Размер в журнале — размер сэмпла В ФАЙЛЕ: муксер переводит стартовые коды Annex B в длины, и у кадров стенда
        // (коды по 3 байта) сэмпл длиннее поданного кадра. По этому размеру `reconcile` сверяет пакеты один к одному.
        assert_eq!(
            int(record, "size_bytes") as u64,
            packet.size_bytes,
            "размер пакета в журнале = размер сэмпла в файле: {record}"
        );
        assert!(
            int(record, "size_bytes") as usize >= run.clip.frame_for_packet(index).annex_b.len(),
            "сэмпл в файле не короче поданного кадра (длины по 4 байта вместо кодов по 3–4): {record}"
        );
        assert!(record.get("forced_step_us").is_none(), "метки не сдвигались: {record}");
        assert_eq!(record["backend"], "rust_mov");
    }
    assert!(
        packets.iter().any(|packet| packet.key_frame) && packets.iter().any(|packet| !packet.key_frame),
        "в файле и ключевые, и обычные кадры (проверка не пустая)"
    );

    // 1. Инструмент на ПК сводит журнал с файлом: код 0.
    let reconcile_text = tool::reconcile(&journal.path, &run.video_path, false);
    reconcile_text.print("reconcile");
    assert_eq!(reconcile_text.exit_code, 0, "{}", reconcile_text.stdout);
    let reconcile = tool::reconcile(&journal.path, &run.video_path, true);
    let reconcile_json = reconcile.json();
    assert_eq!(reconcile.exit_code, 0, "{reconcile_json}");
    assert_eq!(reconcile_json["ok"], true);
    assert_eq!(reconcile_json["journal_packets"], packets.len());
    assert_eq!(reconcile_json["file_packets"], packets.len());
    assert_eq!(reconcile_json["matched"], packets.len());
    assert_eq!(reconcile_json["mismatches"].as_array().map(Vec::len), Some(0));
    assert_eq!(reconcile_json["link_problems"].as_array().map(Vec::len), Some(0));

    // Аномалии чистого прогона. Ожидаемая одна: холодный первый шаг (компиляция пайплайнов, десятки мс на CPU);
    // инструмент обязан назвать именно первый кадр. Остальные виды (события, разрывы кадров, подачи/пакеты без пары,
    // экран, потери журнала) запрещены. Пороги времени шага зависят от машины, поэтому «медленный шаг» допускается
    // и на других кадрах под нагрузкой общего GPU, но не как событие другого рода.
    let anomalies_text = tool::anomalies(&journal.path, false);
    anomalies_text.print("anomalies");
    let anomalies = AnomalyReport::from_run(&tool::anomalies(&journal.path, true));
    tool::summary(&journal.path).print("summary");
    for anomaly in &anomalies.items {
        assert!(
            STEP_COST_KINDS.contains(&anomaly["kind"].as_str().unwrap_or("?")),
            "в чистом прогоне допустима только цена шага, а нашлось: {anomaly}"
        );
    }
    let cold_start = anomalies.of_kind("slow_cpu_ns");
    assert!(
        cold_start
            .iter()
            .any(|anomaly| anomaly["sensor_ns"] == frame_timestamp(0)
                && anomaly["seq"] == seqs[&frame_timestamp(0)]
                && anomaly["file_time_us"] == 0),
        "холодный первый шаг назван: кадр 0, время в файле 0: {}",
        anomalies.kinds_summary()
    );

    // 2. Время в середине файла: инструмент называет кадр, который по стенду стоит в файле на этом месте.
    let middle = packets.len() / 2;
    assert!(
        in_file[middle] >= PAUSE.first_after,
        "середина файла — после паузы, сдвиг меток проверяется"
    );
    let expected_sensor_ns = frame_timestamp(in_file[middle]);
    let expected_seq = seqs[&expected_sensor_ns];
    let png = run.video_path.with_file_name("middle.png");
    let at = tool::at_file_time(
        &journal.path,
        &format!("{:.6}", packets[middle].pts_us as f64 / 1e6),
        &run.video_path,
        &png,
    );
    at.print("at");
    assert_eq!(at.exit_code, 0, "{}", at.stdout);
    let located = at.json();
    assert_eq!(
        located["frame"]["sensor_ns"], expected_sensor_ns,
        "кадр в середине файла: {located}"
    );
    assert_eq!(located["frame"]["seq"], expected_seq, "его номер: {located}");
    assert_eq!(located["frame"]["submit_kind"], "live");
    assert_eq!(located["packet"]["file_pts_us"], packets[middle].pts_us);
    assert_eq!(
        located["records"]["camera_frame"]["seq"], expected_seq,
        "запись кадра камеры найдена"
    );
    assert_eq!(
        located["records"]["video_step"].as_array().map(Vec::len),
        Some(1),
        "шаг видео найден"
    );
    assert_eq!(
        located["records"]["muxer_packet"].as_array().map(Vec::len),
        Some(1),
        "пакет найден"
    );
    let screen = located["records"]["screen"].as_array().expect("записи экрана");
    assert!(!screen.is_empty(), "кадр показан на экране: {located}");
    for shown in screen {
        assert_eq!(
            shown["tick"]["shown_seq"], expected_seq,
            "тик экрана показал именно этот кадр: {shown}"
        );
        assert_eq!(shown["tick"]["shown_sensor_ns"], expected_sensor_ns, "{shown}");
    }
    assert_eq!(located["problems"].as_array().map(Vec::len), Some(0), "{located}");
    let png_bytes = std::fs::read(&png).expect("PNG кадра существует");
    assert!(png_bytes.starts_with(&[0x89, b'P', b'N', b'G']), "это PNG");
    assert!(png_bytes.len() > 100, "PNG не пустой: {} байт", png_bytes.len());
}

/// Сценарий «кодер занят»: кадры `first_busy..first_busy + busy_frames` приходят, пока кодер не отдаёт картинку
/// (дольше глубины очереди), поэтому самые старые вытесняются. Ворота закрывает и открывает тест по событиям сценария.
fn drive_with_busy_encoder(stand: &mut MovStand, first_busy: usize, busy_frames: usize) {
    let busy_end = first_busy + busy_frames;
    for index in 0..stand.total_frames {
        if index == first_busy {
            stand.busy_gate.hold_encoder_busy();
        }
        if index == busy_end {
            stand.busy_gate.release_encoder();
            stand.wake_and_catch_up();
        }
        stand.camera_delivers(index);
        if (first_busy..busy_end).contains(&index) {
            // Кодер занят: поток просыпается, но разобрать очередь не может — кадры копятся.
            stand.wake();
        } else {
            stand.wake_and_catch_up();
        }
    }
}

#[test]
fn frames_lost_to_a_busy_encoder_are_named_by_the_tool_and_the_file_still_reconciles() {
    const FRAMES: usize = 120;
    if skipped_for_missing_tools() {
        return;
    }
    let Some(mut stand) = MovStand::start(StandSetup {
        label: "busy",
        journal: JournalMode::Enabled,
        frames: FRAMES,
        screen: ScreenLoad::Idle,
    }) else {
        return;
    };
    drive_with_busy_encoder(&mut stand, 40, 14);
    let run = stand.finish_steady();
    let journal = run.journal.as_ref().expect("журнал включён");
    assert_eq!(journal.records_lost, 0);

    // Правда стенда: какие кадры дошли до кодера, какие нет.
    let in_file: BTreeSet<i64> = run.presented.iter().map(|&(_, pts)| pts).collect();
    let lost_by_stand: BTreeSet<i64> = (0..FRAMES)
        .map(frame_timestamp)
        .filter(|stamp| !in_file.contains(stamp))
        .collect();
    assert!(!lost_by_stand.is_empty(), "кодер занят дольше очереди: кадры потеряны");
    assert_eq!(
        u64::try_from(lost_by_stand.len()).expect("число"),
        run.probe.drops_encoder_busy,
        "потери стенда = счётчик видеопробы"
    );
    let lines = read_journal_lines(&journal.path);
    let seqs = seq_by_sensor(&lines);
    assert_eq!(seqs.len(), FRAMES, "кадры камеры все записаны");

    // Инструмент сам называет потерянные кадры: событие `frame_lost` с меткой сенсора и номером кадра.
    let anomalies_text = tool::anomalies(&journal.path, false);
    anomalies_text.print("anomalies (кодер занят)");
    let anomalies = AnomalyReport::from_run(&tool::anomalies(&journal.path, true));
    let named: Vec<&Value> = anomalies.of_kind("event:frame_lost");
    let named_stamps: BTreeSet<i64> = named.iter().map(|anomaly| int(anomaly, "sensor_ns")).collect();
    assert_eq!(named.len(), named_stamps.len(), "каждая потеря названа отдельно");
    assert_eq!(
        named_stamps, lost_by_stand,
        "инструмент назвал ровно те кадры, что потеряны на стенде"
    );
    for anomaly in &named {
        let sensor_ns = int(anomaly, "sensor_ns");
        assert_eq!(
            int(anomaly, "seq"),
            seqs[&sensor_ns],
            "номер потерянного кадра назван верно: {anomaly}"
        );
        assert!(
            anomaly["text"]
                .as_str()
                .is_some_and(|text| text.contains("encoder_busy")),
            "причина названа: {anomaly}"
        );
        assert!(
            anomaly["file_time_us"].is_null(),
            "в файле потерянного кадра нет: {anomaly}"
        );
    }
    // Кроме потерь допустимо только следствие занятого кодера на экране и цена шага. Картинка экрана собирается той же
    // видеоцепочкой: пока кодер занят и шаги не идут, стекло держит последний кадр до потерь (39), а потом перескакивает.
    let last_before_loss = seqs[&frame_timestamp(40 - 1)];
    let first_lost = seqs[&frame_timestamp(40)];
    for anomaly in &anomalies.items {
        let kind = anomaly["kind"].as_str().unwrap_or("?");
        match kind {
            "event:frame_lost" => {}
            "frame_shown_repeatedly" => assert_eq!(
                int(anomaly, "seq"),
                last_before_loss,
                "на стекле застрял кадр до потерь: {anomaly}"
            ),
            "frame_skipped_by_screen" => assert_eq!(
                int(anomaly, "seq"),
                first_lost,
                "экран пропустил с первого потерянного: {anomaly}"
            ),
            // Под параллельной нагрузкой на общую видеокарту стенд повторяет проход, пока GPU не отпустил прошлый
            // показ экрана (`repeat_pass_while_previous_screen_frame_is_pending`), и журнал честно пишет эти тики как
            // пропущенные. Два и больше подряд инструмент называет `screen_skip_run`. Это верное наблюдение о стенде,
            // а не дефект записи (сессия 02: 28 из 40 падений при 10 параллельных процессах — все этого вида).
            // Допустим только этот повод пропуска; любой другой остаётся ошибкой.
            "screen_skip_run" => assert!(
                anomaly["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("skipped_previous_present_pending")),
                "пропуск тиков экрана только из-за незаконченного показа прошлого кадра: {anomaly}"
            ),
            other => assert!(
                STEP_COST_KINDS.contains(&other),
                "других аномалий, кроме потерь, их следствий на экране и цены шага, нет: {anomaly}"
            ),
        }
    }

    // Потерянного кадра нет ни в файле, ни в записанных пакетах журнала; reconcile сходится.
    let packets = tool::probe_video_packets(&run.video_path);
    assert_eq!(packets.len(), in_file.len());
    let packet_stamps_us: BTreeSet<i64> = lines
        .iter()
        .filter(|line| line["k"] == "muxer_packet")
        .map(|line| int(line, "raw_pts_us"))
        .collect();
    for stamp in &lost_by_stand {
        assert!(
            !packet_stamps_us.contains(&(stamp / 1_000)),
            "потерянный кадр {stamp} лёг в пакет журнала"
        );
    }
    let reconcile = tool::reconcile(&journal.path, &run.video_path, false);
    reconcile.print("reconcile (кодер занят)");
    assert_eq!(reconcile.exit_code, 0, "{}", reconcile.stdout);
}

/// Один проход «потока» без повторов: шаги видео и кадр экрана (медленный экран нельзя повторять).
fn one_pass(bench: &mut ViewfinderBench, tick: u64) {
    let now = render_loop::thread::MonotonicTimer::now(&render_loop::thread::SystemMonotonicTimer).expect("часы");
    bench.backend.run_video_steps(now);
    let _ = bench.backend.render_and_present(timing(tick));
}

/// Запись при занятом GPU: экран пропускает такты, кодер ждёт. `None` — GPU пропущен или попытка не убедительна
/// (нагрузка кончилась раньше, чем поток вернулся): тогда тест повторяет попытку с вдвое длинной нагрузкой.
fn slow_screen_attempt(burn: Duration) -> Option<Option<RecordingRun>> {
    const WARMUP_FRAMES: usize = 6;
    const BUSY_FRAMES: usize = 9;
    let mut stand = MovStand::start(StandSetup {
        label: "slow-screen",
        journal: JournalMode::Enabled,
        frames: WARMUP_FRAMES + BUSY_FRAMES,
        screen: ScreenLoad::SlowScreen,
    })?;
    let presented_count = |stand: &MovStand| stand.log.lock().expect("журнал кодера").presented.len();
    let mut ticks = 0_u64;
    let mut next_frame = 0_usize;
    // Прогрев: первый шаг компилирует пайплайны; ждём, пока кадры дойдут до кодера.
    for _ in 0..WARMUP_FRAMES {
        stand.camera_delivers(next_frame);
        next_frame += 1;
        one_pass(&mut stand.bench, ticks);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(4));
    }
    let started = Instant::now();
    while presented_count(&stand) < WARMUP_FRAMES && started.elapsed() < Duration::from_secs(10) {
        one_pass(&mut stand.bench, ticks);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(4));
    }
    assert_eq!(presented_count(&stand), WARMUP_FRAMES, "прогрев дошёл до кодера");

    let mut burner = GpuBurner::new(stand.bench.backend.context());
    burner.hold_gpu_for(burn);
    let mut convincing = true;
    for _ in 0..BUSY_FRAMES {
        stand.camera_delivers(next_frame);
        next_frame += 1;
        one_pass(&mut stand.bench, ticks);
        ticks += 1;
        // Проход вернулся, а нагрузка ещё идёт: поток не стоял ни на acquire, ни на показе, ни на шаге.
        if !burner.is_still_running() {
            convincing = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(16));
    }
    burner.finish();
    // Хвост: после конца нагрузки всё доходит до кодера.
    let started = Instant::now();
    while convincing
        && presented_count(&stand) < WARMUP_FRAMES + BUSY_FRAMES
        && started.elapsed() < Duration::from_secs(30)
    {
        one_pass(&mut stand.bench, ticks);
        ticks += 1;
        std::thread::sleep(Duration::from_millis(4));
    }
    let run = stand.close();
    Some(convincing.then_some(run))
}

/// Тик ушёл в показ: кадр на стекле (`deferred` — показ отложен до конца работы GPU, кадр тот же).
fn shows_a_frame(outcome: &str) -> bool {
    outcome == "presented" || outcome == "deferred"
}

/// Тики экрана журнала по порядку: `(исход, показанный кадр)`.
fn tick_outcomes(lines: &[Value]) -> Vec<(String, Option<i64>)> {
    lines
        .iter()
        .filter(|line| line["k"] == "screen_tick")
        .map(|line| {
            (
                line["outcome"].as_str().expect("исход тика").to_owned(),
                line["shown_seq"].as_i64(),
            )
        })
        .collect()
}

#[test]
fn a_slow_screen_is_found_by_the_tool_which_names_the_frames_the_screen_held_and_skipped() {
    if skipped_for_missing_tools() {
        return;
    }
    let mut burn = Duration::from_millis(300);
    let mut found = None;
    for attempt in 1..=4 {
        match slow_screen_attempt(burn) {
            None => return,
            Some(Some(run)) => {
                found = Some(run);
                break;
            }
            Some(None) if attempt == 4 => panic!("ни одна попытка не убедительна даже с нагрузкой {burn:?}"),
            Some(None) => {
                eprintln!("попытка {attempt}: нагрузка кончилась раньше прохода; повтор с вдвое длинной");
                burn *= 2;
            }
        }
    }
    let run = found.expect("убедительная попытка найдена");
    let journal = run.journal.as_ref().expect("журнал включён");
    assert_eq!(journal.records_lost, 0);
    let lines = read_journal_lines(&journal.path);
    let ticks = tick_outcomes(&lines);

    // Правда стенда: серии пропущенных тиков (экран занят GPU) и кадры, которые на стекле так и не появились.
    let skipping = |outcome: &str| ["skipped_screen_busy", "skipped_previous_present_pending"].contains(&outcome);
    let mut runs_of_skips: Vec<(usize, usize)> = Vec::new(); // (индекс первого тика серии, длина)
    for (index, (outcome, _)) in ticks.iter().enumerate() {
        if !skipping(outcome) {
            continue;
        }
        match runs_of_skips.last_mut() {
            Some((first, length)) if *first + *length == index => *length += 1,
            _ => runs_of_skips.push((index, 1)),
        }
    }
    let long_runs: Vec<(usize, usize)> = runs_of_skips.into_iter().filter(|&(_, length)| length >= 2).collect();
    assert!(
        !long_runs.is_empty(),
        "стенд держал GPU занятым: экран пропустил несколько тиков подряд: {ticks:?}"
    );
    let frame_held_before_run = |first_skipped_tick: usize| {
        ticks[..first_skipped_tick]
            .iter()
            .rev()
            .find(|(outcome, shown)| shows_a_frame(outcome) && shown.is_some())
            .and_then(|(_, shown)| *shown)
    };
    let expected_held: BTreeSet<Option<i64>> = long_runs
        .iter()
        .map(|&(first, _)| frame_held_before_run(first))
        .collect();

    let anomalies_text = tool::anomalies(&journal.path, false);
    anomalies_text.print("anomalies (медленный экран)");
    let anomalies = AnomalyReport::from_run(&tool::anomalies(&journal.path, true));

    // Инструмент нашёл серии пропущенных тиков и назвал кадр, который держался на стекле.
    let skip_runs = anomalies.of_kind("screen_skip_run");
    assert_eq!(
        skip_runs.len(),
        long_runs.len(),
        "по аномалии на серию: {}",
        anomalies.kinds_summary()
    );
    let named_held: BTreeSet<Option<i64>> = skip_runs.iter().map(|anomaly| anomaly["seq"].as_i64()).collect();
    assert_eq!(named_held, expected_held, "кадр, державшийся на стекле, назван верно");
    for anomaly in &skip_runs {
        assert!(anomaly["sensor_ns"].is_i64(), "кадр назван и меткой сенсора: {anomaly}");
    }

    // Кадры, которые экран пропустил: названные инструментом реально не показаны ни на одном показанном тике.
    let shown: BTreeSet<i64> = ticks
        .iter()
        .filter(|(outcome, _)| shows_a_frame(outcome))
        .filter_map(|(_, shown)| *shown)
        .collect();
    let skipped_by_screen = anomalies.of_kind("frame_skipped_by_screen");
    for anomaly in &skipped_by_screen {
        let seq = anomaly["seq"].as_i64().expect("пропущенный кадр назван номером");
        assert!(
            !shown.contains(&seq),
            "названный пропущенным кадр {seq} показан на экране: {anomaly}"
        );
        assert!(anomaly["sensor_ns"].is_i64(), "{anomaly}");
    }
    let repeated = anomalies.of_kind("frame_shown_repeatedly");
    eprintln!(
        "медленный экран: серий пропуска {}, пропущенных кадров {}, повторов кадра {}; все виды: {}",
        skip_runs.len(),
        skipped_by_screen.len(),
        repeated.len(),
        anomalies.kinds_summary()
    );
    // Файл при этом цел: экран медленный, а запись не пострадала.
    let reconcile = tool::reconcile(&journal.path, &run.video_path, false);
    reconcile.print("reconcile (медленный экран)");
    assert_eq!(reconcile.exit_code, 0, "{}", reconcile.stdout);
}

#[test]
fn a_switched_off_journal_leaves_the_same_video_file_and_no_journal() {
    if skipped_for_missing_tools() {
        return;
    }
    let Some(with_journal) = paused_run("journal-on", JournalMode::Enabled) else {
        return;
    };
    let Some(without_journal) = paused_run("journal-off", JournalMode::SwitchedOff) else {
        return;
    };
    assert!(with_journal.journal.is_some(), "включённый журнал записал файл");
    assert!(without_journal.journal.is_none(), "выключенный журнал записи не вёл");
    let leftovers: Vec<_> = std::fs::read_dir(&without_journal.journal_directory)
        .map(|entries| entries.filter_map(Result::ok).map(|entry| entry.path()).collect())
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "выключенный журнал не создал ни одного файла: {leftovers:?}"
    );

    assert_eq!(
        without_journal.presented, with_journal.presented,
        "кодер получил те же кадры под теми же номерами показов"
    );
    assert_eq!(
        without_journal.deterministic_counters(),
        with_journal.deterministic_counters(),
        "счётчики кадров и потерь те же"
    );
    assert_eq!(
        without_journal.mux_stats.encoded_video_frames, with_journal.mux_stats.encoded_video_frames,
        "в файл легло столько же кадров"
    );
    let packets_off = tool::probe_video_packets(&without_journal.video_path);
    let packets_on = tool::probe_video_packets(&with_journal.video_path);
    assert_eq!(
        packets_off.len(),
        frames_in_file(CLEAN_FRAMES, Some(PAUSE)).len(),
        "пакеты файла без журнала на месте"
    );
    assert_eq!(
        packets_off, packets_on,
        "метки, размеры и ключевые кадры пакетов те же с журналом и без него"
    );
    assert_eq!(
        std::fs::metadata(&without_journal.video_path).expect("файл").len(),
        std::fs::metadata(&with_journal.video_path).expect("файл").len(),
        "файлы одного размера"
    );
}
