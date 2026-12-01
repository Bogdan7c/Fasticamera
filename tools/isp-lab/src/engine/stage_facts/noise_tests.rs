//! Модель шума стадий из настоящей таблицы устройства репозитория: камера и ISO из паспорта → модель; ISO вне таблицы,
//! кадр без ISO, нет файла, чужое устройство — различимые исходы со словами.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение"
)]

use camera_contract::frame_passport::{FrameCaptureMeta, RawFramePassport};
use noise_model::{NoModelReason, NoiseModelOutcome, NoiseModelProvenance};

use super::*;
use crate::config::default_noise_table_path;
use crate::series_source::SeriesSource;
use crate::test_series::{TestDir, write_series};

/// Открытая тестовая серия (основная камера «2», ISO 400, устройство как у таблицы репозитория).
fn opened(label: &str) -> (TestDir, SeriesSource) {
    let dir = TestDir::new(label);
    let directory = write_series(dir.path(), "noise");
    let source = SeriesSource::open(&directory).unwrap();
    (dir, source)
}

/// Паспорт кадра с другим ISO.
fn with_iso(passport: &RawFramePassport, iso: u32) -> RawFramePassport {
    let mut changed = passport.clone();
    let FrameCaptureMeta::Paired(details) = &mut changed.capture else {
        panic!("у кадра 0 тестовой серии есть результат камеры");
    };
    details.result.sensitivity_iso = Some(iso);
    changed
}

#[test]
fn the_repository_table_gives_a_ready_model_for_camera_and_iso_of_the_passport() {
    let (_dir, mut source) = opened("table-ready");
    let noise = SeriesNoise::for_series(&load_noise_table(&default_noise_table_path()), source.manifest());
    assert_eq!(noise.problem(), None);
    let passport = source.frame(0).unwrap().passport;
    match noise.resolve(&passport) {
        FrameNoise::Resolved(NoiseModelOutcome::Ready { provenance, .. }) => {
            assert!(
                matches!(provenance, NoiseModelProvenance::DeviceTable { .. }),
                "модель — из таблицы, а не из профиля телефона: {provenance:?}"
            );
        }
        other => panic!("ждали модель, получили {other:?}"),
    }
    // ISO вне таблицы камеры «2» (100…6400) — исход источника как есть, а не модель соседнего ISO.
    assert_eq!(
        noise.resolve(&with_iso(&passport, 25_600)),
        FrameNoise::Resolved(NoiseModelOutcome::Unavailable(NoModelReason::IsoOutsideTable {
            min: 100,
            max: 6400
        }))
    );
}

#[test]
fn a_frame_without_iso_is_named_not_guessed() {
    let (_dir, mut source) = opened("table-no-iso");
    let noise = SeriesNoise::for_series(&load_noise_table(&default_noise_table_path()), source.manifest());
    // Записанный кадр 2 — кадр камеры 3: у него нет метаданных (тестовая серия).
    let passport = source.frame(2).unwrap().passport;
    assert_eq!(
        noise.resolve(&passport),
        FrameNoise::SourceUnavailable("у кадра нет ISO в результате камеры".to_owned())
    );
}

#[test]
fn a_missing_or_foreign_table_is_a_named_problem_and_never_a_phone_profile_fallback() {
    let (dir, mut source) = opened("table-missing");
    let missing = dir.path().join("нет-такой-таблицы.json");
    let noise = SeriesNoise::for_series(&load_noise_table(&missing), source.manifest());
    let problem = noise.problem().expect("таблицы нет — это причина").to_owned();
    assert!(problem.contains("нет-такой-таблицы.json"), "{problem}");
    let passport = source.frame(0).unwrap().passport;
    assert_eq!(noise.resolve(&passport), FrameNoise::SourceUnavailable(problem));

    // Таблица другого телефона: разбор сверяет устройство с серией.
    let real = std::fs::read_to_string(default_noise_table_path()).unwrap();
    let foreign_path = dir.path().join("foreign.json");
    std::fs::write(&foreign_path, real.replace("CPH2447", "CPH9999")).unwrap();
    let foreign = SeriesNoise::for_series(&load_noise_table(&foreign_path), source.manifest());
    let problem = foreign.problem().expect("чужая таблица — причина");
    assert!(problem.contains("CPH9999") && problem.contains("CPH2447"), "{problem}");
    assert!(matches!(foreign.resolve(&passport), FrameNoise::SourceUnavailable(_)));
}
