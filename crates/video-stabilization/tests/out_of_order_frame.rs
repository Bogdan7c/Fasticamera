//! Вредит ли стабилизатору кадр с меткой РАНЬШЕ последнего принятого (sim-04d, пункт 3).
//!
//! На тёплом обмене камер первый кадр новой камеры может иметь метку на миллисекунды раньше последнего кадра старой.
//! Поза такого кадра интегрируется честно (интервал назад даёт обратный поворот), но скорость считается как
//! `угол / dt`, а `dt` зажат снизу `1e-4 с`: несколько миллисекунд назад дают скорость в десятки раз выше настоящей.
//! Тест сравнивает запись С таким кадром с той же записью БЕЗ него и меряет: раздута ли угловая скорость, сужено ли
//! окно сглаживания у соседей, прыгнула ли поправка соседних кадров. Числа выводятся, пороги выбраны по ним.

#![allow(clippy::unwrap_used, clippy::expect_used, reason = "интеграционные тесты")]

#[path = "common/mod.rs"]
mod common;

use camera_contract::geometry::PixelSize;
use camera_motion::OpticalStabilization;
use video_contract::{PanResponseCurve, StabilizationMode, StabilizationSensitivity, StabilizationSettings};
use video_stabilization::{
    FrameStabilizationInput, StabilizedFrame, StabilizerConfig, StabilizerConfigSpec, StabilizerOutput, VideoStabilizer,
};

use common::{FRAME_DT_NS, frame_timing, full_4_3_rect, main_camera_geometry, stream, synthesize_gyro};

/// Номер кадра (в порядке подачи), после которого вставляется кадр с «прошлой» меткой.
const INSERT_AFTER: u64 = 20;
/// Идентификатор вставленного кадра (не пересекается с обычными).
const INSERTED_ID: u64 = 1_000;
/// Кадров записи без вставленного.
const FRAMES: u64 = 44;

/// Что вышло из прогона: кадры по идентификатору.
struct Run {
    frames: Vec<StabilizedFrame>,
}

impl Run {
    fn frame(&self, frame_id: u64) -> &StabilizedFrame {
        self.frames
            .iter()
            .find(|frame| frame.frame_id == frame_id)
            .expect("кадр вышел")
    }
}

/// Запись: поворот `pan_deg_s` град/с вокруг вертикали и дрожь 5 Гц по тангажу; при `earlier_by_ns` — вставленный кадр
/// новой камеры (другой поток), метка которого на столько раньше кадра `INSERT_AFTER`.
fn record(pan_deg_s: f64, inserted_offset_ns: Option<i64>) -> Run {
    let omega = 2.0 * std::f64::consts::PI * 5.0;
    let pan = pan_deg_s.to_radians();
    let gyro = synthesize_gyro(2_000_000_000, |t_s| [0.02 * omega * (omega * t_s).cos(), pan, 0.0]);
    let geometry = main_camera_geometry(OpticalStabilization::Absent);
    let config = StabilizerConfig::new(StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: StabilizationMode::Action,
            sensitivity: StabilizationSensitivity::try_from(60).expect("60"),
            pan_response: PanResponseCurve::AdaptiveRelease,
        },
        look_ahead_frames: 5,
        ..StabilizerConfigSpec::default()
    })
    .expect("config");
    let mut stabilizer = VideoStabilizer::new(config);
    stabilizer.ingest_gyro_samples(&gyro);
    let mut frames = Vec::new();
    let mut push = |stabilizer: &mut VideoStabilizer, frame_id: u64, exposure_start_ns: i64, stream_epoch: u64| {
        let output = stabilizer.push_frame(
            FrameStabilizationInput {
                frame_id,
                stream: stream("2", stream_epoch),
                geometry,
                valid_area: full_4_3_rect(),
                output_extent: PixelSize::new(3840, 2160),
                timing: frame_timing(exposure_start_ns, 0, 3072),
                image_alignment: None,
                user_zoom_crop: None,
                lens_facing: None,
            },
            None,
        );
        if let StabilizerOutput::Ready(frame) = output {
            frames.push(frame);
        }
    };
    let start_of = |index: u64| i64::try_from(index).expect("индекс") * FRAME_DT_NS + 50_000_000;
    for index in 0..FRAMES {
        push(&mut stabilizer, index, start_of(index), 1);
        if let Some(offset) = inserted_offset_ns.filter(|_| index == INSERT_AFTER) {
            // Кадр новой камеры: тот же момент съёмки, но метка раньше последнего кадра старой.
            push(&mut stabilizer, INSERTED_ID, start_of(index) + offset, 2);
        }
    }
    for output in stabilizer.flush() {
        if let StabilizerOutput::Ready(frame) = output {
            frames.push(frame);
        }
    }
    Run { frames }
}

/// Угол между поправками двух кадров, радианы.
fn correction_jump(first: &StabilizedFrame, second: &StabilizedFrame) -> f64 {
    let (a, b) = (first.facts.correction_rad(), second.facts.correction_rad());
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}

/// Сводка вреда: на сколько изменились соседи вставленного кадра по сравнению с записью без него.
struct Harm {
    /// Скорость вставленного кадра, рад/с.
    inserted_speed: f64,
    /// Скорость того же места без вставки (кадр `INSERT_AFTER`), рад/с.
    normal_speed: f64,
    /// Наибольший скачок поправки соседей (кадры вокруг вставки), радианы.
    max_neighbor_correction_jump: f64,
    /// Наименьшая доля окна у соседей при вставке и без неё.
    narrowing_with: f64,
    narrowing_without: f64,
    /// Наибольшее изменение скорости соседей, рад/с.
    max_neighbor_speed_change: f64,
}

fn measure(pan_deg_s: f64, offset_ms: i64) -> Harm {
    let without = record(pan_deg_s, None);
    let with = record(pan_deg_s, Some(offset_ms * 1_000_000));
    let neighbors: Vec<u64> = (INSERT_AFTER.saturating_sub(8)..=INSERT_AFTER + 8).collect();
    let mut max_jump: f64 = 0.0;
    let mut max_speed_change: f64 = 0.0;
    let (mut narrowing_with, mut narrowing_without) = (1.0_f64, 1.0_f64);
    for id in &neighbors {
        let (a, b) = (without.frame(*id), with.frame(*id));
        max_jump = max_jump.max(correction_jump(a, b));
        max_speed_change = max_speed_change.max((a.local_angular_speed_rad_s - b.local_angular_speed_rad_s).abs());
        narrowing_with = narrowing_with.min(b.facts.look_ahead.narrowing);
        narrowing_without = narrowing_without.min(a.facts.look_ahead.narrowing);
    }
    Harm {
        inserted_speed: with.frame(INSERTED_ID).local_angular_speed_rad_s,
        normal_speed: without.frame(INSERT_AFTER).local_angular_speed_rad_s,
        max_neighbor_correction_jump: max_jump,
        narrowing_with,
        narrowing_without,
        max_neighbor_speed_change: max_speed_change,
    }
}

/// Обычный шаг поправки между соседними кадрами записи без вставки (для масштаба: на что похожа «норма»), радианы.
fn typical_correction_step(pan_deg_s: f64) -> f64 {
    let run = record(pan_deg_s, None);
    (INSERT_AFTER - 8..INSERT_AFTER + 8)
        .map(|id| correction_jump(run.frame(id), run.frame(id + 1)))
        .fold(0.0, f64::max)
}

#[test]
fn a_frame_with_an_earlier_mark_does_not_change_how_its_neighbours_are_stabilized_beyond_any_extra_frame() {
    for pan in [30.0, 60.0] {
        let control = measure(pan, 8);
        let typical_step = typical_correction_step(pan);
        for earlier_ms in [-1_i64, -5, -10] {
            let harm = measure(pan, earlier_ms);
            // Окно сглаживания соседей не сужено сильнее, чем без вставки.
            assert!(
                (harm.narrowing_with - harm.narrowing_without).abs() < 1e-9,
                "pan={pan} {earlier_ms} мс: окно соседей сужено {:.3} вместо {:.3}",
                harm.narrowing_with,
                harm.narrowing_without
            );
            // Скорости соседей не вздуты (сама вставленный кадр — отдельный вопрос ниже).
            assert!(
                harm.max_neighbor_speed_change < 0.05,
                "pan={pan} {earlier_ms} мс: скорость соседей изменилась на {:.3} рад/с",
                harm.max_neighbor_speed_change
            );
            // Поправка соседей прыгает не больше, чем от обычного лишнего кадра В ПОРЯДКЕ, плюс не более 1 мрад
            // (около 3 пикселей 4K при фокусе 2866 px) и не больше типичного шага поправки между кадрами.
            assert!(
                harm.max_neighbor_correction_jump <= control.max_neighbor_correction_jump + 0.001,
                "pan={pan} {earlier_ms} мс: поправка соседей прыгнула на {:.6} рад против {:.6} у кадра в порядке",
                harm.max_neighbor_correction_jump,
                control.max_neighbor_correction_jump
            );
            assert!(
                harm.max_neighbor_correction_jump <= typical_step.max(0.005),
                "pan={pan} {earlier_ms} мс: прыжок {:.6} рад больше обычного шага {:.6} рад между кадрами",
                harm.max_neighbor_correction_jump,
                typical_step
            );
        }
    }
}

#[test]
fn only_the_reported_speed_of_the_earlier_frame_itself_is_inflated_it_is_a_journal_value() {
    // Документирует найденное: `dt` зажат снизу `1e-4 с`, поэтому угол за миллисекунды НАЗАД делится на крохотный
    // интервал. Значение уходит только в отчёт кадра (журнал `stab_output`), решений по нему стабилизатор не принимает.
    for pan in [30.0, 60.0] {
        let harm = measure(pan, -5);
        assert!(
            harm.inserted_speed > 20.0 * harm.normal_speed,
            "скорость вставленного кадра раздута: {:.2} против обычных {:.2} рад/с",
            harm.inserted_speed,
            harm.normal_speed
        );
    }
}
