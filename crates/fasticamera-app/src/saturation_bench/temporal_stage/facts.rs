//! Факты кадра серии стенда ([`SequenceFrameFacts`], их знает генератор серии) → факты кадра временного слоя
//! ([`TemporalFrameFacts`], их в продукте дадут паспорт кадра, модель шума и модуль движения).
//!
//! Паритет «GPU ↔ CPU» ошибку ЗДЕСЬ не поймает (обе стороны получают одни и те же факты), поэтому перевод — чистая
//! функция со своими тестами и с проверкой «серия действительно складывается» в интеграционном тесте ПК.

use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use camera_contract::frame_passport::FrameSequence;
use camera_contract::ids::CameraId;
use camera_motion::{NoMotionReason, PixelDistance, StreamEpoch, StreamKey, TargetToReference};
use denoise_model::{AlignmentReference, FrameAlignment, FrameExposure, NoiseThresholds, PlaneOrigin, PlaneTransform};
use denoise_vulkan::TemporalFrameFacts;
use isp_vulkan::saturation::{PlaneShift, PreviousFrameShift, SequenceFrameFacts, SequenceNoiseFacts};
use noise_model::{ChannelNoise, NoiseModel, NoiseModelOutcome, NoiseModelProvenance, QuadPosition};

/// Камера синтетического потока стенда (в ключе потока; настоящей камеры за серией нет).
const BENCH_CAMERA_ID: &str = "saturation_bench";
/// Выдержка кадра 0 серии: серия задаёт экспозицию ОТНОСИТЕЛЬНО кадра 0, слою нужно произведение «выдержка × ISO».
const SEQUENCE_START_EXPOSURE: Duration = Duration::from_millis(10);
/// ISO всех кадров серии: ступень экспозиции серии — это свет, а коэффициенты шума серии от кадра к кадру одни,
/// поэтому ступень переводится в выдержку, а не в ISO (ISO менял бы шум, которого в серии нет).
const SEQUENCE_ISO: u32 = 100;
/// Ожидаемая ошибка известного сдвига серии, пиксели: сдвиги точны до шага сетки генератора (1/256 px).
const SEQUENCE_SHIFT_ERROR_PX: f64 = 1.0 / 256.0;

/// Почему факты не собраны (модель шума серии нечисловая или отрицательная — генератор такое не даёт).
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
#[error("факты кадра серии для временного слоя: {reason}")]
pub struct FactsConversionError {
    pub reason: String,
}

/// Факты кадра для слоя (см. модуль).
pub fn temporal_facts(facts: &SequenceFrameFacts) -> Result<TemporalFrameFacts, FactsConversionError> {
    Ok(TemporalFrameFacts {
        stream: StreamKey {
            camera: CameraId::new(BENCH_CAMERA_ID).map_err(|error| FactsConversionError {
                reason: error.to_string(),
            })?,
            // Поколение потока стенда — эпоха потока слоя: новый поток отпечатка = чужая память.
            epoch: StreamEpoch(facts.stream.0),
        },
        sequence: FrameSequence(facts.sequence),
        noise: noise_thresholds(facts.noise)?,
        alignment: alignment(facts.to_previous_frame),
        // Синтетическая серия стенда задаёт точный попарный сдвиг `t → t−1` (без дрейфа);
        // в опорной памяти трекер сам накапливает его относительно якоря.
        alignment_reference: AlignmentReference::PreviousFrame,
        exposure: exposure(facts.exposure_relative_to_start),
    })
}

/// Пороги шума: та же модель, по которой генератор серии клал шум (`дисперсия = shot · s + read` в единицах
/// нормированного сенсора, одна на все четыре места ячейки; в плоскости после усиления `g` — `g·shot·p + g²·read`).
pub(crate) fn noise_thresholds(noise: SequenceNoiseFacts) -> Result<NoiseThresholds, FactsConversionError> {
    let channel = ChannelNoise {
        shot: f64::from(noise.shot_variance_per_unit),
        read: f64::from(noise.read_variance),
    };
    let model = NoiseModel::from_channels([channel; QuadPosition::COUNT]).map_err(|error| FactsConversionError {
        reason: error.to_string(),
    })?;
    // Происхождение модели слою не нужно (`NoiseThresholds::from_outcome` его отбрасывает, DN39); своего варианта
    // «модель известна генератору» у источника нет и ради стенда не заводится.
    Ok(NoiseThresholds::from_outcome(NoiseModelOutcome::Ready {
        model,
        provenance: NoiseModelProvenance::PhoneProfile,
    }))
}

/// Совмещение с прошлым кадром потока: известный сдвиг — чистый перенос; начала потока — «нет ответа» (не «стоит»).
fn alignment(previous: PreviousFrameShift) -> FrameAlignment {
    match previous {
        // Прошлого кадра нет: память чужая или пустая. Учёт начнёт её заново и без этого (первый кадр потока), но
        // «нет данных» не подменяется ни неподвижностью, ни нулевым сдвигом.
        PreviousFrameShift::StreamStart => FrameAlignment::Unavailable(NoMotionReason::DifferentStream),
        PreviousFrameShift::Known(shift) => FrameAlignment::Aligned {
            transform: PlaneTransform::from_buffer(&translation(shift), PlaneOrigin { left: 0, top: 0 }),
            expected_error: PixelDistance(SEQUENCE_SHIFT_ERROR_PX),
        },
    }
}

/// Перенос «точка цели → где она в опорном кадре»: `(x, y) → (x + dx, y + dy)` (смысл `PlaneShift`).
fn translation(shift: PlaneShift) -> TargetToReference {
    TargetToReference {
        matrix: [
            [1.0, 0.0, f64::from(shift.dx)],
            [0.0, 1.0, f64::from(shift.dy)],
            [0.0, 0.0, 1.0],
        ],
    }
}

/// Экспозиция кадра: выдержка кадра 0 × относительная экспозиция кадра, ISO постоянный (см. [`SEQUENCE_ISO`]).
fn exposure(relative_to_start: f32) -> FrameExposure {
    let seconds = SEQUENCE_START_EXPOSURE.as_secs_f64() * f64::from(relative_to_start);
    match Duration::try_from_secs_f64(seconds)
        .ok()
        .and_then(|time| ExposureProduct::from_result(time, SEQUENCE_ISO))
    {
        Some(product) => FrameExposure::Known(product),
        // Генератор серии даёт только конечный множитель > 0; иначе — честное «не сообщена», а не подстановка.
        None => FrameExposure::Unreported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use isp_vulkan::quality::StreamGeneration;
    use noise_model::AppliedGain;

    fn sequence_facts(previous: PreviousFrameShift, relative: f32) -> SequenceFrameFacts {
        SequenceFrameFacts {
            frame_in_sequence: 1,
            sequence_length: 8,
            to_previous_frame: previous,
            to_sequence_start: PlaneShift { dx: 0.25, dy: -0.5 },
            exposure_relative_to_start: relative,
            previous_exposure_relative_to_start: 1.0,
            noise: SequenceNoiseFacts {
                shot_variance_per_unit: 5.0e-4,
                read_variance: 4.0e-6,
            },
            stream: StreamGeneration(2),
            sequence: 9,
        }
    }

    #[test]
    fn a_known_shift_becomes_a_translation_to_the_previous_frame_and_stream_start_is_no_data() {
        let shift = PlaneShift { dx: 0.75, dy: -0.25 };
        let facts = temporal_facts(&sequence_facts(PreviousFrameShift::Known(shift), 1.0)).unwrap();
        let FrameAlignment::Aligned { transform, .. } = facts.alignment else {
            panic!("известный сдвиг — совмещение: {:?}", facts.alignment);
        };
        let moved = transform.map(denoise_model::PlanePoint::sample_centre(10, 20)).unwrap();
        // Центр отсчёта (10, 20) — (10,5; 20,5); в опорном кадре он в (11,25; 20,25).
        assert_eq!((moved.x, moved.y), (11.25, 20.25), "{moved:?}");
        assert_eq!((facts.sequence, facts.stream.epoch), (FrameSequence(9), StreamEpoch(2)));
        let start = temporal_facts(&sequence_facts(PreviousFrameShift::StreamStart, 1.0)).unwrap();
        assert!(
            matches!(start.alignment, FrameAlignment::Unavailable(_)),
            "начало потока — «нет ответа», а не неподвижность: {:?}",
            start.alignment
        );
    }

    #[test]
    fn noise_thresholds_reproduce_the_generator_variance_in_plane_units() {
        let facts = temporal_facts(&sequence_facts(PreviousFrameShift::StreamStart, 1.0)).unwrap();
        let NoiseThresholds::Ready(noise) = facts.noise else {
            panic!("модель шума серии известна: {:?}", facts.noise);
        };
        let (gain, value) = (2.0, 0.3);
        let variance = noise
            .variance_in_plane(QuadPosition::all()[3], value as f32, AppliedGain::new(gain).unwrap())
            .unwrap()
            .value();
        // g · shot · p + g² · read (см. `SequenceNoiseFacts`).
        let expected = gain * f64::from(5.0e-4_f32) * f64::from(value as f32) + gain * gain * f64::from(4.0e-6_f32);
        assert!((variance - expected).abs() < 1e-12, "{variance} против {expected}");
    }

    #[test]
    fn an_exposure_step_scales_the_exposure_time_and_keeps_the_iso() {
        let base = temporal_facts(&sequence_facts(PreviousFrameShift::StreamStart, 1.0)).unwrap();
        let darker = temporal_facts(&sequence_facts(PreviousFrameShift::StreamStart, 0.5)).unwrap();
        let (FrameExposure::Known(base), FrameExposure::Known(darker)) = (base.exposure, darker.exposure) else {
            panic!("экспозиция серии известна");
        };
        assert!((darker.seconds_iso() / base.seconds_iso() - 0.5).abs() < 1e-9);
        assert!((base.seconds_iso() - 0.01 * 100.0).abs() < 1e-9);
        let broken = temporal_facts(&sequence_facts(PreviousFrameShift::StreamStart, f32::NAN)).unwrap();
        assert_eq!(broken.exposure, FrameExposure::Unreported);
    }
}
