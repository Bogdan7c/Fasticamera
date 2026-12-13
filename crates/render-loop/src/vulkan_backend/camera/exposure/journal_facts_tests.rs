//! Факты AE для журнала: каждый исход замера сообщается наблюдателю из той же ветки, что растит счётчик (E21), и факты
//! кадра (`frame_facts`) совпадают с тем, что runner на самом деле решил.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала"
)]

use camera_contract::auto_exposure::{ExposureAuthority, ExposureTrackingPause};
use camera_contract::exposure_stamp::FrameExposureStamp;
use camera_contract::stream::ReadoutAspect;
use camera_contract::three_a::{MeteringRegion, PointRequestId, SensorPoint};
use scene_estimation::exposure::{
    CompletedExposureMeasurement, CpuExposureMeter, ExposureMeasurementError, SubmitError,
};

use super::test_support::*;
use super::*;

/// Наблюдатель, который запоминает все исходы.
#[derive(Default)]
struct Recorder {
    notes: Vec<MeteringNote>,
}

impl MeteringObserver for Recorder {
    fn note_metering(&mut self, note: MeteringNote) {
        self.notes.push(note);
    }
}

impl Recorder {
    fn count(&self, verdict: MeteringVerdict) -> u64 {
        self.notes.iter().filter(|note| note.verdict == verdict).count() as u64
    }
}

/// Исполнитель, который портит готовый замер: чужая область или отказ исполнителя.
enum Tamper {
    ForeignArea,
    Fail,
}

struct TamperingMeter {
    inner: CpuExposureMeter,
    tamper: Tamper,
}

impl ExposureMeter for TamperingMeter {
    fn submit(&mut self, request: ExposureMeteringRequest<'_>) -> Result<(), SubmitError> {
        self.inner.submit(request)
    }

    fn poll(&mut self) -> Option<CompletedExposureMeasurement> {
        let mut done = self.inner.poll()?;
        match self.tamper {
            Tamper::ForeignArea => done.area = MeteredArea::Point(PointRequestId(999)),
            Tamper::Fail => done.outcome = Err(ExposureMeasurementError::ProductOutOfRange),
        }
        Some(done)
    }
}

fn tampering(tamper: Tamper) -> Box<dyn ExposureMeter + Send> {
    Box::new(TamperingMeter {
        inner: CpuExposureMeter::new(AutoExposureConfig::default().metering).expect("конфиг замера"),
        tamper,
    })
}

struct AlwaysBusy;

impl ExposureMeter for AlwaysBusy {
    fn submit(&mut self, _request: ExposureMeteringRequest<'_>) -> Result<(), SubmitError> {
        Err(SubmitError::Busy)
    }

    fn poll(&mut self) -> Option<CompletedExposureMeasurement> {
        None
    }
}

/// Счётчики AE и наблюдатель обязаны сходиться по КАЖДОМУ из одиннадцати исходов (E21).
fn assert_notes_match_counters(harness: &Harness, recorder: &Recorder) {
    let counters = harness.runner.diagnostics().counters;
    let expected = [
        (MeteringVerdict::Accepted, counters.accepted),
        (MeteringVerdict::Failed, counters.failed),
        (MeteringVerdict::RejectedForeignArea, counters.rejected_foreign_area),
        (MeteringVerdict::RejectedStale, counters.rejected_stale),
        (MeteringVerdict::IgnoredManual, counters.ignored_manual),
        (MeteringVerdict::IgnoredHolding, counters.ignored_holding),
        (
            MeteringVerdict::SkippedNoPairedExposure,
            counters.skipped_no_paired_exposure,
        ),
        (
            MeteringVerdict::SkippedNoExposureStamp,
            counters.skipped_no_exposure_stamp,
        ),
        (MeteringVerdict::SkippedMeterBusy, counters.skipped_meter_busy),
        (
            MeteringVerdict::SkippedAreaUnavailable,
            counters.skipped_area_unavailable,
        ),
        (MeteringVerdict::StatisticsStale, counters.statistics_stale),
    ];
    for (verdict, counted) in expected {
        assert_eq!(
            recorder.count(verdict),
            counted,
            "{verdict:?}: наблюдатель и счётчик AE разошлись; заметки {:?}",
            recorder.notes
        );
    }
}

#[test]
fn every_outcome_reaches_the_observer_from_the_branch_that_counts_it() {
    let scene = uniform_scene(DARK_VALUE);
    let mut harness = Harness::new();
    let mut recorder = Recorder::default();
    let stream = Arc::clone(&harness.stream);

    // Принятые замеры: цель сцены на 2 EV темнее — замер называет нужное произведение.
    for _ in 0..4 {
        let passport = frame_at(&harness.stream, harness.next_index, Some(UNIT_EXPOSURE));
        harness.step_passport_observed(&passport, &scene, &mut recorder);
    }
    assert_eq!(recorder.count(MeteringVerdict::Accepted), 4);
    let accepted = recorder.notes.last().expect("замер");
    let measurement = accepted.measurement.expect("у принятого замера есть числа");
    assert_close_ev(
        measurement.required_product.seconds_iso(),
        required_product(DARK_VALUE),
        0.1,
        "числа замера в записи — те же, что посчитал исполнитель",
    );
    assert_eq!(accepted.area, MeteredArea::WholeFrame);
    assert_eq!(accepted.failure, None);

    // Кадр без спаренного результата и кадр с потерянной меткой экспозиции: замера нет, причина названа.
    let missing = missing_frame(&stream, harness.next_index);
    harness.step_passport_observed(&missing, &scene, &mut recorder);
    let lost_stamp = stamped_frame_at(
        &stream,
        harness.next_index,
        Some(UNIT_EXPOSURE),
        FrameExposureStamp::Lost,
    );
    harness.step_passport_observed(&lost_stamp, &scene, &mut recorder);
    let skipped_pair = &recorder.notes[recorder.notes.len() - 2];
    assert_eq!(skipped_pair.verdict, MeteringVerdict::SkippedNoPairedExposure);
    assert_eq!(
        skipped_pair.frame.sequence, missing.sequence.0,
        "ключ — кадр, который не измерен"
    );
    assert!(skipped_pair.measurement.is_none());
    assert_eq!(
        recorder.notes.last().expect("исход").verdict,
        MeteringVerdict::SkippedNoExposureStamp
    );

    // Кадр потока прошлого поколения: статистика чужая.
    let old_plan_stream = harness
        .runner
        .plan_frame(&frame_at(&stream, 500, Some(UNIT_EXPOSURE)))
        .stream;
    harness.stream = new_stream();
    harness.next_index = 1_000;
    harness
        .runner
        .plan_frame(&frame_at(&harness.stream, 1_000, Some(UNIT_EXPOSURE)));
    let late = frame_at(&stream, 500, Some(UNIT_EXPOSURE));
    harness.runner.ingest_statistics_observed(
        old_plan_stream,
        identity_of(&late),
        &facts_of(&late),
        &scene,
        &mut recorder,
    );
    assert_eq!(recorder.count(MeteringVerdict::StatisticsStale), 1);

    // Занятый исполнитель, ручная экспозиция, пауза слежения, устаревший по метке кадр.
    harness.runner.meter = Box::new(AlwaysBusy);
    harness.next_index = 1_001;
    let passport = frame_at(&harness.stream, harness.next_index, Some(UNIT_EXPOSURE));
    harness.step_passport_observed(&passport, &scene, &mut recorder);
    assert_eq!(recorder.count(MeteringVerdict::SkippedMeterBusy), 1);

    harness.runner.meter = Box::new(CpuExposureMeter::new(AutoExposureConfig::default().metering).expect("конфиг"));
    for (directive, frames) in [
        (
            ExposureDirective {
                authority: ExposureAuthority::Manual,
                ..ExposureDirective::DEFAULT
            },
            2,
        ),
        (
            ExposureDirective {
                pause: ExposureTrackingPause::Paused,
                ..ExposureDirective::DEFAULT
            },
            2,
        ),
    ] {
        harness.directives.publish(directive);
        for _ in 0..frames {
            let passport = frame_at(&harness.stream, harness.next_index, Some(UNIT_EXPOSURE));
            harness.step_passport_observed(&passport, &scene, &mut recorder);
        }
    }
    assert_eq!(recorder.count(MeteringVerdict::IgnoredManual), 2);
    assert_eq!(recorder.count(MeteringVerdict::IgnoredHolding), 2);
    harness.directives.publish(ExposureDirective::DEFAULT);
    // Кадр с меткой времени старше уже принятого: замер устарел.
    harness
        .runner
        .plan_frame(&frame_at(&harness.stream, 2_000, Some(UNIT_EXPOSURE)));
    for index in [2_001, 2_002] {
        let passport = frame_at(&harness.stream, index, Some(UNIT_EXPOSURE));
        harness.step_passport_observed(&passport, &scene, &mut recorder);
    }
    let older = frame_at(&harness.stream, 1_500, Some(UNIT_EXPOSURE));
    harness.step_passport_observed(&older, &scene, &mut recorder);
    assert_eq!(
        recorder.count(MeteringVerdict::RejectedStale),
        1,
        "{:?}",
        recorder.notes
    );

    // Чужая область и отказ исполнителя.
    harness.runner.meter = tampering(Tamper::ForeignArea);
    let passport = frame_at(&harness.stream, 3_000, Some(UNIT_EXPOSURE));
    harness.step_passport_observed(&passport, &scene, &mut recorder);
    assert_eq!(recorder.count(MeteringVerdict::RejectedForeignArea), 1);
    assert_eq!(
        recorder.notes.last().expect("исход").area,
        MeteredArea::Point(PointRequestId(999)),
        "область замера — та, по которой он посчитан, а не действующая"
    );
    harness.runner.meter = tampering(Tamper::Fail);
    let passport = frame_at(&harness.stream, 3_001, Some(UNIT_EXPOSURE));
    harness.step_passport_observed(&passport, &scene, &mut recorder);
    let failed = recorder.notes.last().expect("исход");
    assert_eq!(failed.verdict, MeteringVerdict::Failed);
    assert_eq!(failed.failure, Some(MeasurementFailure::ProductOutOfRange));
    assert!(failed.measurement.is_none());

    assert_notes_match_counters(&harness, &recorder);
    assert!(
        recorder.notes.len() >= 13,
        "сценарий прошёл вхолостую: {} исходов",
        recorder.notes.len()
    );
}

#[test]
fn the_measured_frame_is_the_frame_the_measurement_belongs_to_not_the_one_that_collected_it() {
    // Исполнитель «с задержкой»: ответ на кадр N забирается на кадре N+1.
    struct DelayedMeter {
        inner: CpuExposureMeter,
        hold: Option<CompletedExposureMeasurement>,
    }
    impl ExposureMeter for DelayedMeter {
        fn submit(&mut self, request: ExposureMeteringRequest<'_>) -> Result<(), SubmitError> {
            self.inner.submit(request)
        }
        fn poll(&mut self) -> Option<CompletedExposureMeasurement> {
            if let Some(done) = self.hold.take() {
                return Some(done);
            }
            self.hold = self.inner.poll();
            None
        }
    }
    let mut harness = Harness::new();
    harness.runner.meter = Box::new(DelayedMeter {
        inner: CpuExposureMeter::new(AutoExposureConfig::default().metering).expect("конфиг"),
        hold: None,
    });
    let scene = uniform_scene(DARK_VALUE);
    let mut recorder = Recorder::default();
    let first = frame_at(&harness.stream, 10, Some(UNIT_EXPOSURE));
    let second = frame_at(&harness.stream, 11, Some(UNIT_EXPOSURE));
    harness.next_index = 11;
    harness.step_passport_observed(&first, &scene, &mut recorder);
    assert!(recorder.notes.is_empty(), "ответа ещё нет");
    harness.step_passport_observed(&second, &scene, &mut recorder);
    let note = recorder.notes.first().expect("ответ на первый кадр пришёл на втором");
    assert_eq!(note.frame.sequence, 10);
    assert_eq!(note.frame.sensor_timestamp_nanos, first.sensor_timestamp.as_nanos());
}

#[test]
fn frame_facts_show_what_the_runner_decided_and_the_proposal_only_on_the_frame_that_published_it() {
    let mut harness = Harness::new();
    let scene = uniform_scene(DARK_VALUE);
    assert_eq!(harness.runner.frame_facts().proposal_published, None);
    let mut published_frames = 0_u64;
    let mut last = None;
    for _ in 0..30 {
        harness.step(Some(UNIT_EXPOSURE), &scene);
        last = Some(harness.runner.frame_facts());
        published_frames += u64::from(last.expect("факты").proposal_published.is_some());
    }
    assert_eq!(
        published_frames,
        harness.published(),
        "предложение в записи кадра есть ровно там, где счётчик опубликованных вырос (E21)"
    );
    let facts = last.expect("факты");
    let diagnostics = harness.runner.diagnostics();
    assert_eq!(facts.authority, ExposureAuthority::Automatic);
    assert_eq!(facts.tracking, ExposureTrackingPause::Running);
    assert_eq!(facts.metering, PointOfInterest::WholeFrame);
    assert_eq!(facts.target_log2_seconds_iso, diagnostics.target_log2_seconds_iso);
    assert!(facts.target_log2_seconds_iso.is_some(), "после замеров цель есть");
    assert_eq!(facts.convergence, diagnostics.convergence);
    assert_eq!(facts.quality, diagnostics.quality);
    assert_eq!(facts.display_gain_ev, Some(diagnostics.display_gain_ev));
    assert_eq!(facts.buffer_size, Some(BUFFER));
}

#[test]
fn frame_facts_follow_the_directive_generation_and_have_no_gain_for_a_frame_without_a_pair() {
    let mut harness = Harness::new();
    let scene = uniform_scene(DARK_VALUE);
    harness.step(Some(UNIT_EXPOSURE), &scene);
    assert_eq!(
        harness.runner.frame_facts().directive_generation,
        None,
        "движок ещё ничего не публиковал"
    );
    harness.directives.publish(point_directive(0.25, 0.75, 4));
    harness.step(Some(UNIT_EXPOSURE), &scene);
    let facts = harness.runner.frame_facts();
    assert_eq!(facts.directive_generation, Some(1));
    assert!(
        matches!(
            facts.metering,
            PointOfInterest::Point {
                request: PointRequestId(4),
                ..
            }
        ),
        "область — по указанию движка: {:?}",
        facts.metering
    );
    // Кадр без пары: подтяжка не определена, а не «ноль».
    let stream = Arc::clone(&harness.stream);
    let missing = missing_frame(&stream, harness.next_index);
    harness.step_passport_observed(&missing, &scene, &mut NoMeteringObserver);
    assert_eq!(harness.runner.frame_facts().display_gain_ev, None);
}

#[test]
fn a_region_outside_the_grid_is_reported_as_unavailable_with_the_tap_area_and_still_matches_the_counter() {
    let mut harness = Harness::new();
    harness.stream = stream_of(ReadoutAspect::SixteenByNine, 36);
    // Верхние 12,5 % активной области в режиме 16:9 не читаются: тап по y = 0,02 вне сетки.
    let region = MeteringRegion::new(SensorPoint::new(0.5, 0.02).expect("точка"), 0.02).expect("регион");
    harness.directives.publish(ExposureDirective {
        metering: PointOfInterest::Point {
            region,
            request: PointRequestId(7),
        },
        ..ExposureDirective::DEFAULT
    });
    let mut recorder = Recorder::default();
    for _ in 0..2 {
        let passport = frame_at(&harness.stream, harness.next_index, Some(UNIT_EXPOSURE));
        harness.step_passport_observed(&passport, &uniform_scene(DARK_VALUE), &mut recorder);
    }
    assert_eq!(recorder.count(MeteringVerdict::SkippedAreaUnavailable), 2);
    assert!(
        recorder
            .notes
            .iter()
            .all(|note| note.area == MeteredArea::Point(PointRequestId(7)) && note.measurement.is_none())
    );
    assert_notes_match_counters(&harness, &recorder);
}
