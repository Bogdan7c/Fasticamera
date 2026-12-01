//! Чистая функция оценки вердикта сценария `video-probe` 06a.

use shell_contract::video_probe::VideoProbeOutcome;

use super::video_probe_report::VideoProbeObservation;
use crate::video_probe_config::VideoProbeRunMode;

/// Проверяет итоги прогона видеопробы; пустой список = прогон прошёл корректно.
pub fn evaluate_video_probe(obs: &VideoProbeObservation) -> Vec<String> {
    let mut violations = Vec::new();
    if let Some(failure) = &obs.camera_failure {
        violations.push(format!("камера/рендер отказали: {}", failure.describe()));
        return violations;
    }
    if let Some(err) = &obs.setup_error {
        violations.push(format!("подготовка пробы отказала: {err}"));
        return violations;
    }
    match obs.mode {
        VideoProbeRunMode::AbPower => {
            let Some(ab) = &obs.ab_power else {
                violations.push("нет отчёта A/B замера тока".to_owned());
                return violations;
            };
            if let Some(err) = &ab.run_error {
                violations.push(format!("ошибка A/B прогона: {err}"));
            }
            if let Some(rejection) = ab.rejection {
                violations.push(format!("замер тока отвергнут: {rejection:?}"));
            }
            if ab.on_frames_composed == 0 {
                violations.push("в окнах ON ни один кадр не дошёл до кодера".to_owned());
            }
        }
        VideoProbeRunMode::Single | VideoProbeRunMode::Endurance => match &obs.outcome {
            None => violations.push("прогон не вернул VideoProbeOutcome".to_owned()),
            Some(VideoProbeOutcome::EncoderStartFailed { reason }) => {
                violations.push(format!("кодер не запустился: {reason}"));
            }
            Some(VideoProbeOutcome::EncoderFailedMidStream { reason, .. }) => {
                violations.push(format!("кодер упал посреди записи: {reason}"));
            }
            Some(VideoProbeOutcome::StorageFull { reason, .. }) => {
                violations.push(format!("место на накопителе закончилось во время записи: {reason}"));
            }
            Some(VideoProbeOutcome::ThermalAborted { status, partial }) => {
                if partial.encoded_video_frames == 0 || obs.frames_submitted_to_surface == 0 {
                    violations.push(format!("тепловое прерывание ({status:?}) до кодирования кадров"));
                }
            }
            Some(VideoProbeOutcome::Recorded { .. } | VideoProbeOutcome::RecordedWithDrops { .. }) => {
                if obs.frames_submitted_to_surface == 0 {
                    violations.push("ни один кадр видоискателя не отправлен на поверхность кодера".to_owned());
                }
                if obs.video_frames_encoded == 0 {
                    violations.push("MediaCodec не закодировал ни одного видеокадра".to_owned());
                }
                if obs.audio && obs.audio_samples_encoded == 0 {
                    violations.push("включён звук, но ни одного пакета AAC не закодировано".to_owned());
                }
            }
        },
    }
    violations
}

#[cfg(test)]
mod tests {
    use shell_contract::video_probe::VideoProbeTrackStats;

    use super::*;
    use crate::video_probe_config::VideoProbeConfig;

    #[test]
    fn recorded_with_video_and_audio_passes() {
        let mut obs = VideoProbeObservation::from_config(&VideoProbeConfig::default());
        obs.frames_submitted_to_surface = 300;
        obs.video_frames_encoded = 300;
        obs.audio_samples_encoded = 230;
        obs.outcome = Some(VideoProbeOutcome::Recorded {
            stats: VideoProbeTrackStats::default(),
        });
        assert!(evaluate_video_probe(&obs).is_empty());
    }

    #[test]
    fn encoder_failure_mid_stream_produces_violation() {
        let mut obs = VideoProbeObservation::from_config(&VideoProbeConfig::default());
        obs.outcome = Some(VideoProbeOutcome::EncoderFailedMidStream {
            reason: "c2 error".to_owned(),
            partial: VideoProbeTrackStats::default(),
        });
        let violations = evaluate_video_probe(&obs);
        assert_eq!(violations.len(), 1);
        assert!(violations[0].contains("c2 error"));
    }
}
