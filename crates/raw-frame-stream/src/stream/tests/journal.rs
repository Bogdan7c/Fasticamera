//! Журнал («чёрный ящик») потока кадров: настоящий `JournalService` во временном каталоге, файл разбирается
//! `serde_json`. Проверяется то, что оказалось в файле, а не то, что кто-то что-то вызвал.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::capabilities::FrameDuration;
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::frame_passport::FrameCaptureDetails;
use frame_journal::{
    AppInfo, BeginOutcome, DeviceInfo, EndOutcome, JournalConfig, JournalDesired, JournalDirectory, JournalService,
    JournalSink, LayerSet, RecordingJournalEnd, RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo,
};
use serde_json::Value;

use super::support::{Rig, frame_number_for, latest_wins_config, result_for};
use crate::stream::JournalAttachment;
use crate::stream::journal::tests_probe;

/// Шаг 30 к/с, нс (как в тестах потерь камеры).
pub(super) const STEP: i64 = 33_333_333;
/// Метка первого кадра.
pub(super) const FIRST: i64 = 1_000_000_000;

static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(0);

/// Временный каталог журналов, удаляемый при выходе из теста (`tempfile` в зависимости crate-а не входит).
pub(super) struct TempDirectory(PathBuf);

impl TempDirectory {
    pub(super) fn new() -> Self {
        let id = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("raw-frame-stream-journal-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).expect("создать временный каталог");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Настоящая служба журнала с быстрыми тактами (тест не ждёт четверть секунды на сброс).
fn journal_service(directory: &TempDirectory) -> JournalService {
    let config = JournalConfig {
        drain_interval_ms: 5,
        flush_interval_ms: 20,
        ..JournalConfig::default()
    };
    JournalService::new(config, JournalDirectory::new(directory.path())).expect("конфиг журнала верен")
}

fn recording_start() -> RecordingJournalStart {
    RecordingJournalStart {
        app: AppInfo {
            version: "test".to_owned(),
            build_type: "debug".to_owned(),
        },
        device: DeviceInfo {
            model: "test-phone".to_owned(),
        },
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: "VID_1.mp4".to_owned(),
            container: "mp4".to_owned(),
            muxer_backend: "rust_mp4".to_owned(),
            width: 1920,
            height: 1080,
            fps: 30.0,
            codec: "hevc".to_owned(),
            dynamic_range: "sdr".to_owned(),
            stabilization: "off".to_owned(),
        },
        settings: SettingsSnapshot::new(),
        thermal_at_start: None,
        power_at_start: None,
        performance_hint: None,
    }
}

/// Включённый журнал с открытой записью: всё, что поток отдаст приёмнику, попадёт в файл.
pub(super) struct RecordingJournal {
    service: JournalService,
    path: PathBuf,
}

impl RecordingJournal {
    /// Журнал только с основой (ни одного слоя).
    pub(super) fn start(directory: &TempDirectory) -> Self {
        Self::start_with_layers(directory, LayerSet::empty())
    }

    /// Журнал с основой и перечисленными слоями.
    pub(super) fn start_with_layers(directory: &TempDirectory, layers: LayerSet) -> Self {
        let service = journal_service(directory);
        service.set_desired(JournalDesired::enabled(layers));
        let BeginOutcome::Started { path } = service.begin_recording(recording_start()) else {
            panic!("журнал включён: запись должна начаться");
        };
        Self { service, path }
    }

    pub(super) fn sink(&self) -> JournalSink {
        self.service.sink()
    }

    /// Закрывает запись (очередь дочерпана) и возвращает все строки файла.
    pub(super) fn finish(self) -> Vec<Value> {
        let EndOutcome::Finished(summary) = self.service.end_recording(RecordingJournalEnd::now()) else {
            panic!("запись должна закрыться штатно");
        };
        assert_eq!(summary.records_lost, 0, "очередь журнала не переполнялась");
        std::fs::read_to_string(&self.path)
            .expect("файл журнала")
            .lines()
            .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
            .collect()
    }
}

/// Строки заданного вида (`k`).
pub(super) fn lines_of_kind<'a>(lines: &'a [Value], kind: &str) -> Vec<&'a Value> {
    lines.iter().filter(|line| line["k"] == kind).collect()
}

/// События файла, кроме намеренных пропусков: кадры стенда рендер не забирает, и каждый следующий замещает прежний
/// (`frame_skipped`, проверяется в `journal_discards`).
pub(super) fn events_beyond_skips(lines: &[Value]) -> Vec<&Value> {
    lines_of_kind(lines, "event")
        .into_iter()
        .filter(|line| line["event"] != "frame_skipped")
        .collect()
}

/// Результат кадра с экспозицией, ISO и «заявленной длительностью кадра», зависящими от индекса кадра.
/// Метка экспозиции вернулась (как у штатного повторяющегося запроса): потерянная метка — отдельное событие основы,
/// его проверяют тесты слоёв (`journal_layers`), а не эти.
fn rich_result(timestamp: i64, index: u32) -> FrameCaptureDetails {
    let mut details = result_for(timestamp);
    details.result.three_a = details.result.three_a.with_exposure_stamp(ExposureStamp::Explicit);
    details.result.exposure_time = Some(Duration::from_micros(8_000 + u64::from(index)));
    details.result.sensitivity_iso = Some(100 + index);
    details.result.reported_frame_duration = Some(FrameDuration::from_nanos(33_333_333));
    details
}

/// Отдаёт кадр вместе с результатом (результат раньше кадра: пара замыкается на приёме кадра).
fn publish_paired(rig: &Rig, timestamp: i64, index: u32) {
    let millis = u64::from(index);
    rig.producer
        .offer_capture_result(rig.epoch, rich_result(timestamp, index), rig.at(millis));
    rig.producer
        .offer_frame(rig.epoch, rig.frame(timestamp), rig.at(millis));
}

/// Кадры ровным шагом, затем дыра в `lost` кадров перед последним. Возвращает метку кадра после дыры.
fn publish_steady_then_gap(rig: &Rig, steady_frames: u32, lost: i64) -> i64 {
    for index in 0..steady_frames {
        publish_paired(rig, FIRST + i64::from(index) * STEP, index);
    }
    let after_gap = FIRST + i64::from(steady_frames - 1) * STEP + (lost + 1) * STEP;
    publish_paired(rig, after_gap, steady_frames);
    after_gap
}

#[test]
fn every_published_frame_lands_in_the_journal_with_its_own_metadata() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = Rig::new(latest_wins_config());
    assert_eq!(rig.stream.attach_journal(journal.sink()), JournalAttachment::Attached);

    let frames: u32 = 6;
    for index in 0..frames {
        publish_paired(&rig, FIRST + i64::from(index) * STEP, index);
    }
    let lines = journal.finish();

    let records = lines_of_kind(&lines, "camera_frame");
    assert_eq!(
        records.len(),
        frames as usize,
        "по записи на каждый опубликованный кадр"
    );
    for (index, record) in (0..frames).zip(&records) {
        let timestamp = FIRST + i64::from(index) * STEP;
        assert_eq!(record["seq"], u64::from(index), "номера подряд с нуля");
        assert_eq!(record["sensor_ns"], timestamp);
        assert_eq!(record["frame_number"], frame_number_for(timestamp).0);
        assert_eq!(record["exposure_ns"], 8_000_000 + u64::from(index) * 1_000);
        assert_eq!(record["iso"], 100 + index);
        assert_eq!(
            record["frame_duration_ns"], 33_333_333,
            "заявленная длительность — как есть"
        );
        assert_eq!(record["meta"], "paired");
        assert!(
            record.get("missing_reason").is_none(),
            "причина пишется только при missing"
        );
        assert!(
            record["t"].as_u64().is_some_and(|t| t > 0),
            "запись несёт метку времени отдачи"
        );
    }
    assert!(events_beyond_skips(&lines).is_empty(), "ровный темп: потерь нет");
}

#[test]
fn a_frame_whose_metadata_never_arrived_is_journaled_as_missing_with_the_reason() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = Rig::new(latest_wins_config());
    rig.stream.attach_journal(journal.sink());

    // Кадр без результата ждёт пару; следующий приём после таймаута публикует его без метаданных.
    let lonely = FIRST;
    rig.producer.offer_frame(rig.epoch, rig.frame(lonely), rig.at(0));
    let timeout_ms = u64::from(latest_wins_config().pairing_timeout_ms);
    rig.producer
        .offer_frame(rig.epoch, rig.frame(FIRST + STEP), rig.at(timeout_ms + 1));
    let lines = journal.finish();

    let records = lines_of_kind(&lines, "camera_frame");
    assert_eq!(
        records.len(),
        1,
        "опубликован только дождавшийся таймаута кадр; второй ещё ждёт пару"
    );
    let record = records[0];
    assert_eq!(record["seq"], 0);
    assert_eq!(record["sensor_ns"], lonely);
    assert_eq!(record["meta"], "missing");
    assert_eq!(record["missing_reason"], "pairing_timed_out");
    for absent in ["frame_number", "exposure_ns", "iso", "frame_duration_ns"] {
        assert!(
            record.get(absent).is_none(),
            "чужие метаданные не подставляются: {absent}"
        );
    }
}

#[test]
fn a_camera_loss_is_journaled_with_exact_counts_and_leaves_the_counters_untouched() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let with_journal = Rig::new(latest_wins_config());
    with_journal.stream.attach_journal(journal.sink());
    let without_journal = Rig::new(latest_wins_config());

    let lost = 2;
    let after_gap = publish_steady_then_gap(&with_journal, 8, lost);
    publish_steady_then_gap(&without_journal, 8, lost);
    let lines = journal.finish();

    let losses = events_beyond_skips(&lines);
    assert_eq!(losses.len(), 1, "одна дыра — одно событие");
    let event = losses[0];
    assert_eq!(event["event"], "frame_lost");
    assert_eq!(event["reason"], "camera_lost");
    assert_eq!(event["lost_frames"], lost);
    assert_eq!(
        event["frame_number"],
        frame_number_for(after_gap).0,
        "номер кадра, на котором потеря замечена"
    );
    for unknown in ["seq", "sensor_ns", "pts_ns"] {
        assert!(
            event.get(unknown).is_none(),
            "у потерянных кадров ключей нет: {unknown}"
        );
    }
    // Событие стоит прямо перед записью кадра, раскрывшего дыру.
    let event_position = lines
        .iter()
        .position(|line| line["event"] == "frame_lost")
        .expect("событие есть");
    assert_eq!(lines[event_position + 1]["k"], "camera_frame");
    assert_eq!(lines[event_position + 1]["sensor_ns"], after_gap);

    assert_eq!(with_journal.stream.camera_losses().lost_frames, lost as u64);
    assert_eq!(
        with_journal.stream.camera_losses(),
        without_journal.stream.camera_losses(),
        "счётчик потерь камеры тот же, что без журнала"
    );
    assert_eq!(with_journal.stream.counters(), without_journal.stream.counters());
}

#[test]
fn journal_records_are_handed_over_after_the_hub_lock_is_released() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = Rig::new(latest_wins_config());
    rig.stream.attach_journal(journal.sink());

    // Контроль проверки: внутри `with_state` замок занят, и проверка это видит (иначе тест ничего не доказывает).
    let free_inside_state = rig.stream.hub.with_state(|_, _| rig.stream.hub.state_lock_is_free());
    assert!(
        !free_inside_state,
        "под замком хаба проверка обязана видеть занятый замок"
    );

    // Крючок срабатывает внутри замыкания `make` приёмника — в момент, когда запись реально собирается.
    let lock_was_free_at_emission = Rc::new(RefCell::new(Vec::<bool>::new()));
    let observed = Rc::clone(&lock_was_free_at_emission);
    let hub = Arc::clone(&rig.stream.hub);
    tests_probe::install(move || observed.borrow_mut().push(hub.state_lock_is_free()));

    publish_steady_then_gap(&rig, 8, 1);
    let emissions = lock_was_free_at_emission.borrow().clone();
    let lines = journal.finish();

    let expected_records = lines_of_kind(&lines, "camera_frame").len() + lines_of_kind(&lines, "event").len();
    assert_eq!(
        expected_records,
        9 + 1 + 8,
        "девять кадров, одно событие потери и восемь замещений (кадры никто не забирает)"
    );
    assert_eq!(emissions.len(), expected_records, "крючок видел каждую отданную запись");
    assert!(
        emissions.iter().all(|free| *free),
        "запись собирается только при свободном замке хаба: {emissions:?}"
    );
}

#[test]
fn a_disabled_journal_changes_nothing_and_writes_nothing() {
    let directory = TempDirectory::new();
    let service = journal_service(&directory);
    // Служба создана, но не включена: приёмник жив, журнал выключен.
    let plain = Rig::new(latest_wins_config());
    let with_disabled_sink = Rig::new(latest_wins_config());
    assert_eq!(
        with_disabled_sink.stream.attach_journal(JournalSink::disabled()),
        JournalAttachment::Attached
    );
    let with_switched_off_service = Rig::new(latest_wins_config());
    with_switched_off_service.stream.attach_journal(service.sink());

    let emissions = Rc::new(RefCell::new(0_u32));
    let counted = Rc::clone(&emissions);
    tests_probe::install(move || *counted.borrow_mut() += 1);

    for rig in [&plain, &with_disabled_sink, &with_switched_off_service] {
        publish_steady_then_gap(rig, 8, 2);
    }

    assert_eq!(*emissions.borrow(), 0, "выключенный журнал не собирает ни одной записи");
    for rig in [&with_disabled_sink, &with_switched_off_service] {
        assert_eq!(rig.stream.counters(), plain.stream.counters(), "счётчики потока те же");
        assert_eq!(rig.stream.camera_losses(), plain.stream.camera_losses());
    }
    assert_eq!(plain.stream.counters().frames_published, 9);
    assert_eq!(plain.stream.camera_losses().lost_frames, 2);
    assert!(matches!(service.begin_recording(recording_start()), BeginOutcome::Off));
    let files = std::fs::read_dir(directory.path()).expect("каталог").count();
    assert_eq!(files, 0, "выключенный журнал не создаёт файлов");
}

#[test]
fn a_second_attachment_is_refused_and_the_first_sink_keeps_receiving() {
    let directory = TempDirectory::new();
    let journal = RecordingJournal::start(&directory);
    let rig = Rig::new(latest_wins_config());
    assert_eq!(rig.stream.attach_journal(journal.sink()), JournalAttachment::Attached);
    assert_eq!(
        rig.stream.attach_journal(JournalSink::disabled()),
        JournalAttachment::AlreadyAttached
    );

    publish_paired(&rig, FIRST, 0);
    let lines = journal.finish();

    assert_eq!(
        lines_of_kind(&lines, "camera_frame").len(),
        1,
        "остался первый приёмник"
    );
}
