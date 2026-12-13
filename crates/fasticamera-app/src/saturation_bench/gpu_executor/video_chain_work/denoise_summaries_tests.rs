//! Тесты правил «близнецы стадий шумодава действительно работали» (без GPU: счётчики кладутся напрямую).

use super::*;
use crate::saturation_bench::catalog::BenchInlineAlignment;

const FULL: VideoChainBenchDenoise = VideoChainBenchDenoise::Active {
    spatial: FusedSpatialBenchMode::ChromaOnlyHalfRes3x3,
    align: BenchInlineAlignment::On,
};
const TEMPORAL_ONLY: VideoChainBenchDenoise = VideoChainBenchDenoise::Active {
    spatial: FusedSpatialBenchMode::Off,
    align: BenchInlineAlignment::On,
};

/// Собранная стадия: `frames` кадров, слова не пустые.
fn collected(frames: u64) -> StageTally {
    StageTally {
        ready_frames: frames,
        not_run_frames: 0,
        variant: Some("catmull_rom"),
        zones: 16,
        word_sum: 1000,
    }
}

/// Прогон с заданными итогами стадий (порядок — `DenoiseSummaryStage::ALL`).
fn run_with(denoise: VideoChainBenchDenoise, tallies: [StageTally; STAGE_COUNT]) -> DenoiseSummaryRun {
    let mut run = DenoiseSummaryRun::new(BenchDenoiseSummary::Grid4x4, denoise).expect("режим собирается");
    run.tallies = tallies;
    run
}

/// Здоровый прогон полного шумодава: все четыре стадии собраны (временная — не на кадрах рестарта).
fn healthy_full() -> [StageTally; STAGE_COUNT] {
    [collected(100), collected(97), collected(100), collected(100)]
}

#[test]
fn a_healthy_full_denoiser_run_passes_and_its_note_names_every_stage() {
    let run = run_with(FULL, healthy_full());
    run.verify_after_run().expect("все стадии собраны");
    let note = run.digest_note().expect("со сводками заметка есть");
    for stage in DenoiseSummaryStage::ALL {
        assert!(
            note.contains(&format!("{}=catmull_rom/16z/", stage.journal_name())),
            "{note}"
        );
    }
    assert!(note.starts_with("denoise_summary=Grid4x4;"), "{note}");
}

#[test]
fn a_twin_that_never_collected_fails_the_row_by_name() {
    let mut tallies = healthy_full();
    tallies[2] = StageTally {
        not_run_frames: 100,
        ..StageTally::default()
    };
    let error = run_with(FULL, tallies)
        .verify_after_run()
        .expect_err("выдача пропущена");
    assert!(error.contains("denoise_readout"), "{error}");
}

#[test]
fn an_every_frame_stage_that_skipped_even_one_frame_fails_but_temporal_may_skip_restarts() {
    let mut tallies = healthy_full();
    tallies[0].not_run_frames = 1;
    let error = run_with(FULL, tallies)
        .verify_after_run()
        .expect_err("горячие пропустили кадр");
    assert!(error.contains("denoise_hot"), "{error}");

    let mut restarts = healthy_full();
    restarts[1].not_run_frames = 3;
    run_with(FULL, restarts)
        .verify_after_run()
        .expect("рестарты временной стадии законны");

    let mut never = healthy_full();
    never[1] = StageTally {
        not_run_frames: 100,
        ..StageTally::default()
    };
    let error = run_with(FULL, never).verify_after_run().expect_err("временная ни разу");
    assert!(error.contains("denoise_temporal"), "{error}");
}

#[test]
fn empty_words_fail_every_stage_except_hot_pixels_which_may_be_clean() {
    let mut tallies = healthy_full();
    tallies[0].word_sum = 0;
    run_with(FULL, tallies)
        .verify_after_run()
        .expect("чистая сцена без горячих пикселей — норма");

    tallies[3].word_sum = 0;
    let error = run_with(FULL, tallies)
        .verify_after_run()
        .expect_err("пустая пространственная");
    assert!(error.contains("denoise_spatial"), "{error}");
}

#[test]
fn a_temporal_only_scene_expects_no_spatial_stage_and_rejects_one() {
    let mut tallies = healthy_full();
    tallies[3] = StageTally::default();
    run_with(TEMPORAL_ONLY, tallies)
        .verify_after_run()
        .expect("пространственной стадии нет и не должно быть");

    let error = run_with(TEMPORAL_ONLY, healthy_full())
        .verify_after_run()
        .expect_err("пространственная собралась там, где её нет");
    assert!(error.contains("denoise_spatial"), "{error}");
}

#[test]
fn summaries_without_a_denoiser_are_a_build_error_and_off_is_inert() {
    let error = DenoiseSummaryRun::new(BenchDenoiseSummary::Grid16x16, VideoChainBenchDenoise::Off)
        .err()
        .expect("сводки без шумодава невозможны");
    assert!(error.contains("шумодав"), "{error}");

    let off =
        DenoiseSummaryRun::new(BenchDenoiseSummary::Off, VideoChainBenchDenoise::Off).expect("Off собирается везде");
    assert_eq!(off.request(), DenoiseSummaryRequest::Off);
    assert_eq!(off.digest_note(), None);
    off.verify_after_run().expect("у режима Off проверять нечего");
}

#[test]
fn every_catalog_grid_becomes_a_collect_request_with_that_grid() {
    for (mode, side) in [
        (BenchDenoiseSummary::Grid4x4, 4),
        (BenchDenoiseSummary::Grid16x16, 16),
        (BenchDenoiseSummary::Grid32x32, 32),
    ] {
        let run = DenoiseSummaryRun::new(mode, FULL).expect("режим собирается");
        assert_eq!(
            run.request(),
            DenoiseSummaryRequest::Collect(SummaryGrid::square(side).expect("сетка")),
            "{mode:?}"
        );
    }
}
