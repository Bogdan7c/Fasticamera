//! Свёртка мер по кадрам: настоящие меры `denoise-metrics` на маленькой синтетической сцене с известным шумом,
//! таблица сверяется с тем, что должна показать (шум, фактура, сдвиг, мерцание).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сообщение о провале"
)]

use denoise_metrics::{
    CfaLayout, FlickerAccumulator, FrameMeter, MeasureSettings, MosaicPlane, ReferenceBuilder, ZoneThresholds,
};

use super::*;

const WIDTH: usize = 96;
const HEIGHT: usize = 64;
const NOISE_SIGMA: f32 = 0.01;

/// Воспроизводимый шум: xorshift, равномерный в ±√3·σ (СКО = σ).
struct Noise(u64);

impl Noise {
    fn next(&mut self) -> f32 {
        let mut state = self.0;
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        self.0 = state;
        let unit = (state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32 / (1_u64 << 24) as f32;
        (unit * 2.0 - 1.0) * 3.0_f32.sqrt() * NOISE_SIGMA
    }
}

/// Чистая сцена: градиент по x (0,9·t², есть все четыре зоны яркости) и мелкая шахматка в верхней половине — есть фактура и все зоны яркости.
fn clean_scene() -> Vec<f32> {
    (0..HEIGHT)
        .flat_map(|y| {
            (0..WIDTH).map(move |x| {
                let position = x as f32 / WIDTH as f32;
                let base = 0.9 * position * position;
                let detail = if y < HEIGHT / 2 && (x + y) % 2 == 0 { 0.03 } else { 0.0 };
                base + detail
            })
        })
        .collect()
}

fn plane(samples: Vec<f32>) -> MosaicPlane {
    MosaicPlane::new(WIDTH, HEIGHT, CfaLayout::Bggr, samples).unwrap()
}

/// Кадр = чистая сцена + шум.
fn noisy_frame(clean: &[f32], noise: &mut Noise) -> Vec<f32> {
    clean.iter().map(|value| value + noise.next()).collect()
}

struct Run {
    table: MeasureTable,
    per_frame: Vec<FrameMeasures>,
}

/// Прогоняет `measured` кадров через `process(clean, before)` → «после» и сворачивает меры.
fn run(clean: &[f32], measured: usize, process: impl Fn(&[f32], &[f32]) -> Vec<f32>) -> Run {
    let mut noise = Noise(7);
    let mut builder = ReferenceBuilder::new();
    for _ in 0..24 {
        builder.add_frame(&plane(noisy_frame(clean, &mut noise))).unwrap();
    }
    let reference = builder.finish().unwrap();
    let meter = FrameMeter::new(&reference, MeasureSettings::default()).unwrap();
    let thresholds = ZoneThresholds::default();
    let mut before_flicker = FlickerAccumulator::new(&reference, &thresholds).unwrap();
    let mut after_flicker = FlickerAccumulator::new(&reference, &thresholds).unwrap();
    let mut per_frame = Vec::new();
    for _ in 0..measured {
        let before = noisy_frame(clean, &mut noise);
        let after = process(clean, &before);
        let (before, after) = (plane(before), plane(after));
        per_frame.push(meter.measure(&before, &after).unwrap());
        before_flicker.add_frame(&before).unwrap();
        after_flicker.add_frame(&after).unwrap();
    }
    let (before_report, after_report) = (before_flicker.finish().unwrap(), after_flicker.finish().unwrap());
    let table = build_table(
        MeasureConditions {
            measured_frames: measured,
            reference_frames: 24,
            flicker_pairs: before_report.frame_pairs,
            gaps_in_measured_frames: 0,
            milliseconds_per_measured_frame: 1.0,
        },
        &per_frame,
        &before_report,
        &after_report,
    );
    Run { table, per_frame }
}

fn value(measurement: &Measurement<f64>) -> f64 {
    *measurement.as_value().expect("мера должна быть вычислена")
}

fn row(table: &MeasureTable, zone: Zone) -> ZoneRow {
    match table.zone(zone) {
        Measurement::Value(row) => *row,
        Measurement::Unavailable(reason) => panic!("зона {zone:?}: {reason:?}"),
    }
}

#[test]
fn an_untouched_frame_keeps_all_noise_all_texture_and_all_flicker_in_every_zone() {
    let clean = clean_scene();
    let run = run(&clean, 6, |_, before| before.to_vec());
    for zone in Zone::ALL {
        let row = row(&run.table, zone);
        assert!(
            (value(&row.luma_noise.remaining_share) - 1.0).abs() < 1e-9,
            "{zone:?} шум яркости"
        );
        assert!(
            (value(&row.color_noise.remaining_share) - 1.0).abs() < 1e-9,
            "{zone:?} шум цвета"
        );
        // Необработанный кадр хранит всю фактуру (плюс свой шум, поэтому не ровно 1): ни стёртой, ни выдуманной.
        let texture = value(&row.texture_retention);
        assert!((0.85..1.25).contains(&texture), "{zone:?} фактура {texture}");
        // Среднее «после» отличается от эталона только шумом самого кадра.
        assert!(
            row.luma_shift.absolute.abs() < 2e-3,
            "{zone:?} сдвиг среднего {}",
            row.luma_shift.absolute
        );
        let flicker = value_flicker(&row);
        assert!((flicker - 1.0).abs() < 1e-9, "{zone:?} мерцание {flicker}");
    }
    assert_eq!(run.table.measured_frames, 6);
    assert_eq!(run.table.flicker_pairs, 5);
}

fn value_flicker(row: &ZoneRow) -> f64 {
    let Measurement::Value(flicker) = row.flicker else {
        panic!("мерцание не определено")
    };
    value(&flicker.luma_ratio)
}

#[test]
fn halving_the_noise_halves_the_remaining_share_and_the_flicker_without_touching_the_mean() {
    let clean = clean_scene();
    let run = run(&clean, 8, |clean, before| {
        clean
            .iter()
            .zip(before)
            .map(|(clean, before)| clean + 0.5 * (before - clean))
            .collect()
    });
    for zone in [Zone::Shadows, Zone::Midtones] {
        let row = row(&run.table, zone);
        let share = value(&row.luma_noise.remaining_share);
        assert!((0.4..0.6).contains(&share), "{zone:?}: осталось шума яркости {share}");
        let flicker = value_flicker(&row);
        assert!((0.4..0.6).contains(&flicker), "{zone:?}: мерцание {flicker}");
        assert!(
            row.luma_shift.absolute.abs() < 1e-3,
            "{zone:?}: среднее сдвинулось на {}",
            row.luma_shift.absolute
        );
    }
}

#[test]
fn a_brightness_shift_shows_up_as_the_mean_shift_of_every_zone_with_a_relative_value() {
    let clean = clean_scene();
    let run = run(&clean, 4, |_, before| before.iter().map(|value| value + 0.01).collect());
    for zone in [Zone::Shadows, Zone::Midtones] {
        let row = row(&run.table, zone);
        assert!(
            (row.luma_shift.absolute - 0.01).abs() < 1e-3,
            "{zone:?}: сдвиг {}",
            row.luma_shift.absolute
        );
        let relative = value(&row.luma_shift.relative);
        assert!(
            (relative - 0.01 / row.reference_mean_luma).abs() < 0.1 * relative,
            "{zone:?}: относительный {relative}"
        );
    }
}

#[test]
fn table_values_are_the_mean_of_the_per_frame_measures() {
    let clean = clean_scene();
    let run = run(&clean, 5, |clean, before| {
        clean
            .iter()
            .zip(before)
            .map(|(clean, before)| clean + 0.7 * (before - clean))
            .collect()
    });
    let zone = Zone::Midtones;
    let per_frame: Vec<f64> = run
        .per_frame
        .iter()
        .map(|frame| value(&frame.zone(zone).as_value().unwrap().texture_retention))
        .collect();
    let expected = per_frame.iter().sum::<f64>() / per_frame.len() as f64;
    assert!((value(&row(&run.table, zone).texture_retention) - expected).abs() < 1e-12);
    let before_rms: Vec<f64> = run
        .per_frame
        .iter()
        .map(|frame| frame.zone(zone).as_value().unwrap().luma_noise.before_rms)
        .collect();
    let expected_before = before_rms.iter().sum::<f64>() / before_rms.len() as f64;
    assert!((row(&run.table, zone).luma_noise.before_rms - expected_before).abs() < 1e-12);
}

#[test]
fn a_zone_without_samples_stays_an_explicit_reason_not_a_zero() {
    // Только тёмная сцена: света и середина пусты.
    let clean = vec![0.004; WIDTH * HEIGHT];
    let run = run(&clean, 4, |_, before| before.to_vec());
    assert!(matches!(
        run.table.zone(Zone::Highlights),
        Measurement::Unavailable(Unavailable::NoSamples)
    ));
    assert!(matches!(run.table.zone(Zone::DeepShadows), Measurement::Value(_)));
}
