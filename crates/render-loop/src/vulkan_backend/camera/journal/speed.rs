//! Записи слоя «Скорость и кодер» потока рендера: `video_step_cpu` (процессор шага по стадиям) и
//! `performance_hint` (что реально ушло системе подсказкой). Запись `encoder_present` лежит рядом с подачами
//! ([`super::encoder`]), потому что её ключ — факты подачи.
//!
//! # Правила слоя
//! * отдача только через `JournalSink::emit_speed_encoder(|| …)`: слой выключен — `make` не вызывается;
//! * записи слоя НЕ меняют записей основы (E20): здесь только отдельные виды, ключ шага тот же —
//!   (`seq`, `sensor_ns`);
//! * числа берутся у владельцев замера, а не измеряются заново (E21): длительность шага `cpu_ns` основы остаётся
//!   прежней меркой, стадии лежат внутри неё.

use std::time::Duration;

use frame_journal::record::{
    HintReportOutcome, HintTargetUpdate, PerformanceHintRecord, SpeedEncoderRecord, VideoStepCpuRecord,
};

use super::RenderJournal;
use super::steps::StepJournalFacts;
use crate::backend::{VideoStepHintDelivery, VideoStepHintReport, VideoStepTargetUpdate};

/// Сколько процессорного времени шаг потратил на каждую стадию (смысл стадий — в `session::step_cpu_stages`).
/// Сумма стадий не больше длительности шага: остаток — неразмеченная склейка.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StepCpuStages {
    /// Сбор прошлого слота в начале шага.
    pub collect: Duration,
    /// Подготовка кадра (импорт, параметры, геометрия, переход).
    pub prepare: Duration,
    /// Запись команд (шумодав, ISP и хвост, вторая камера).
    pub record: Duration,
    /// Работа с картинками кодера (до ISP, выбор маршрута, завершение записи в кодер).
    pub encoder: Duration,
    /// `vkQueueSubmit` шага.
    pub submit: Duration,
    /// Учёт после отправки и постановка показов кодеру.
    pub finish: Duration,
}

/// Очередь видео и картинки кодера на момент, когда шаг закончен.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StepQueueState {
    /// Сколько кадров камеры ждало в очереди видео на входе в пробуждение, где шёл шаг (общая очередь стрима не даёт
    /// неразрушающего чтения глубины, а повторное `take_queue_state` съело бы счётчики вытеснения).
    pub queued_frames: usize,
    /// Картинок кодера, отданных на показ и ждущих готовности GPU.
    pub encoder_images_in_flight: usize,
    /// Удержанных (заранее полученных и не использованных) картинок кодера.
    pub encoder_images_held: usize,
}

/// Число для записи: насыщение вместо паники (запись не должна ронять поток).
fn count_for_record(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// Длительность в нс для записи (насыщение вместо паники).
fn nanos_of(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

impl RenderJournal {
    /// Включён ли слой «Скорость и кодер»: секундомеры стадий и чтение очереди нужны только тогда (E13).
    pub(in crate::vulkan_backend::camera) fn is_speed_encoder_active(&self) -> bool {
        self.sink.is_layer_active(frame_journal::JournalLayer::SpeedEncoder)
    }

    /// Запоминает глубину очереди видео на входе в пробуждение (читается при записи `video_step_cpu` шагов этого
    /// пробуждения). Не решение конвейера: значение нужно только журналу.
    pub(in crate::vulkan_backend::camera) fn note_queue_depth_at_wake(&mut self, queued_frames: usize) {
        self.queue_depth_at_wake = queued_frames;
    }

    /// Глубина очереди на входе в пробуждение (для состава очереди шага).
    pub(in crate::vulkan_backend::camera) fn queue_depth_at_wake(&self) -> usize {
        self.queue_depth_at_wake
    }

    /// Шаг видео дошёл до исхода сабмита: запись `video_step_cpu` рядом с записью основы `video_step` (тот же
    /// `seq`/`sensor_ns`/`slot`, тот же момент). Слой выключен — запись не собирается.
    pub(in crate::vulkan_backend::camera) fn note_step_cpu(
        &self,
        step: StepJournalFacts,
        stages: StepCpuStages,
        queue: StepQueueState,
    ) {
        self.sink.emit_speed_encoder(|| {
            SpeedEncoderRecord::VideoStepCpu(VideoStepCpuRecord {
                seq: step.identity.sequence,
                sensor_ns: step.identity.sensor_timestamp_nanos,
                slot: u32::try_from(step.slot.index).unwrap_or(u32::MAX),
                collect_ns: nanos_of(stages.collect),
                prepare_ns: nanos_of(stages.prepare),
                record_ns: nanos_of(stages.record),
                encoder_ns: nanos_of(stages.encoder),
                submit_ns: nanos_of(stages.submit),
                finish_ns: nanos_of(stages.finish),
                queued_frames: count_for_record(queue.queued_frames),
                encoder_images_in_flight: count_for_record(queue.encoder_images_in_flight),
                encoder_images_held: count_for_record(queue.encoder_images_held),
            })
        });
    }

    /// Поток рендера отправил системе подсказку о шаге: запись `performance_hint` с ключом ЭТОГО шага (отчёт несёт
    /// ключ с самой работой шага, поэтому позднее время GPU не уезжает к соседнему кадру).
    pub(in crate::vulkan_backend) fn note_video_step_hint(&self, report: &VideoStepHintReport) {
        self.sink.emit_speed_encoder(|| {
            SpeedEncoderRecord::PerformanceHint(PerformanceHintRecord {
                seq: report.frame.sequence,
                sensor_ns: report.frame.sensor_timestamp_ns,
                target_ns: nanos_of(report.target),
                actual_ns: nanos_of(report.actual),
                cpu_ns: nanos_of(report.cpu),
                gpu_ns: nanos_of(report.gpu),
                report: match report.delivery {
                    VideoStepHintDelivery::Sent => HintReportOutcome::Sent,
                    VideoStepHintDelivery::Failed => HintReportOutcome::Failed,
                },
                target_update: match report.target_update {
                    VideoStepTargetUpdate::Unchanged => HintTargetUpdate::Unchanged,
                    VideoStepTargetUpdate::Sent => HintTargetUpdate::Sent,
                    VideoStepTargetUpdate::Failed => HintTargetUpdate::Failed,
                },
            })
        });
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::{JournalLayer, LayerSet};

    use super::super::test_probe::JournalProbe;
    use super::*;
    use crate::backend::VideoStepFrame;
    use crate::path_timing::StepRoute;
    use crate::viewfinder::AwbFrameIdentity;
    use crate::vulkan_backend::camera::video_path::step_ring::StepSlot;

    fn speed_probe(label: &str) -> JournalProbe {
        JournalProbe::recording_with_layers(label, LayerSet::empty().with(JournalLayer::SpeedEncoder), 4)
    }

    fn step_facts(sequence: u64, ring_slot: usize) -> StepJournalFacts {
        StepJournalFacts::submitted(
            AwbFrameIdentity {
                sequence,
                sensor_timestamp_nanos: 1_000 + i64::try_from(sequence).unwrap_or(0),
                frame_number: None,
            },
            StepSlot {
                index: ring_slot,
                resource_slot: 7,
            },
            StepRoute::Direct,
            true,
        )
    }

    fn stages() -> StepCpuStages {
        StepCpuStages {
            collect: Duration::from_micros(1),
            prepare: Duration::from_micros(2),
            record: Duration::from_micros(3),
            encoder: Duration::from_micros(4),
            submit: Duration::from_micros(5),
            finish: Duration::from_micros(6),
        }
    }

    #[test]
    fn counts_and_durations_saturate_instead_of_wrapping() {
        assert_eq!(count_for_record(3), 3);
        assert_eq!(count_for_record(usize::MAX), u32::MAX);
        assert_eq!(nanos_of(Duration::from_micros(5)), 5_000);
        assert_eq!(nanos_of(Duration::MAX), u64::MAX);
    }

    #[test]
    fn a_step_cpu_record_carries_the_keys_of_its_step_each_stage_and_the_queue() {
        let probe = speed_probe("speed-step-cpu");
        let journal = RenderJournal::new(probe.sink());
        journal.note_step_cpu(
            step_facts(41, 2),
            stages(),
            StepQueueState {
                queued_frames: 3,
                encoder_images_in_flight: 2,
                encoder_images_held: 1,
            },
        );
        let file = probe.finish();

        let records = file.of_kind("video_step_cpu");
        assert_eq!(records.len(), 1, "{:?}", file.lines);
        let record = records[0];
        let fields = [
            "seq",
            "sensor_ns",
            "slot",
            "collect_ns",
            "prepare_ns",
            "record_ns",
            "encoder_ns",
            "submit_ns",
            "finish_ns",
            "queued_frames",
            "encoder_images_in_flight",
            "encoder_images_held",
        ]
        .map(|field| record[field].as_i64().unwrap_or(-1));
        assert_eq!(
            fields,
            [41, 1_041, 2, 1_000, 2_000, 3_000, 4_000, 5_000, 6_000, 3, 2, 1]
        );
    }

    #[test]
    fn with_the_layer_off_no_step_cpu_or_hint_record_is_written_but_the_base_stays_possible() {
        let probe = JournalProbe::recording("speed-layer-off");
        let journal = RenderJournal::new(probe.sink());
        assert!(!journal.is_speed_encoder_active());
        journal.note_step_cpu(step_facts(1, 0), stages(), StepQueueState::default());
        journal.note_video_step_hint(&hint_report(
            1,
            VideoStepHintDelivery::Sent,
            VideoStepTargetUpdate::Sent,
        ));
        let file = probe.finish();
        assert!(file.of_kind("video_step_cpu").is_empty());
        assert!(file.of_kind("performance_hint").is_empty());

        let probe = speed_probe("speed-layer-on");
        assert!(RenderJournal::new(probe.sink()).is_speed_encoder_active());
        drop(probe.finish());
    }

    fn hint_report(
        sequence: u64,
        delivery: VideoStepHintDelivery,
        target_update: VideoStepTargetUpdate,
    ) -> VideoStepHintReport {
        VideoStepHintReport {
            frame: VideoStepFrame {
                sequence,
                sensor_timestamp_ns: 9_000 + i64::try_from(sequence).unwrap_or(0),
            },
            target: Duration::from_micros(10_500),
            actual: Duration::from_millis(14),
            cpu: Duration::from_millis(2),
            gpu: Duration::from_millis(12),
            delivery,
            target_update,
        }
    }

    #[test]
    fn a_hint_record_names_the_step_what_was_sent_and_every_outcome_maps_to_its_own_label() {
        let probe = speed_probe("speed-hint");
        let journal = RenderJournal::new(probe.sink());
        let cases = [
            (VideoStepHintDelivery::Sent, VideoStepTargetUpdate::Unchanged),
            (VideoStepHintDelivery::Failed, VideoStepTargetUpdate::Sent),
            (VideoStepHintDelivery::Sent, VideoStepTargetUpdate::Failed),
        ];
        for (index, (delivery, target_update)) in cases.into_iter().enumerate() {
            journal.note_video_step_hint(&hint_report(10 + index as u64, delivery, target_update));
        }
        let file = probe.finish();

        let records = file.of_kind("performance_hint");
        let labels: Vec<(u64, String, String)> = records
            .iter()
            .map(|record| {
                (
                    record["seq"].as_u64().expect("seq"),
                    record["report"].as_str().expect("report").to_owned(),
                    record["target_update"].as_str().expect("target_update").to_owned(),
                )
            })
            .collect();
        assert_eq!(
            labels,
            [
                (10, "sent".to_owned(), "unchanged".to_owned()),
                (11, "failed".to_owned(), "sent".to_owned()),
                (12, "sent".to_owned(), "failed".to_owned()),
            ]
        );
        let first = records[0];
        assert_eq!(
            [
                first["sensor_ns"].as_i64(),
                first["target_ns"].as_i64(),
                first["actual_ns"].as_i64(),
                first["cpu_ns"].as_i64(),
                first["gpu_ns"].as_i64()
            ],
            [
                Some(9_010),
                Some(10_500_000),
                Some(14_000_000),
                Some(2_000_000),
                Some(12_000_000)
            ]
        );
    }
}
