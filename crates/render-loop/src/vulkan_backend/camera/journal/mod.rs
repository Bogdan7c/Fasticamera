//! Выдача записей «чёрного ящика» потоком рендера (план flight-recorder, сессия 01): ось времени видео и сбои.
//!
//! # Кто чем владеет
//! * [`RenderJournal`] — единственная точка, через которую поток рендера отдаёт записи. Она живёт внутри
//!   `ViewfinderStats` (статистика переживает снятие surface и пересоздание цепочки), поэтому счётчик поколений
//!   swapchain растёт на всё время жизни бэкенда, а не одной surface;
//! * приёмник ([`frame_journal::JournalSink`]) по умолчанию выключен (`JournalSink::disabled()`): тогда ни одна запись
//!   не собирается, а решения конвейера от журнала не зависят ни при каком состоянии приёмника;
//! * [`steps`] — записи шага видео и время GPU шага; [`speed`] — записи слоя «Скорость и кодер» (процессор шага по
//!   стадиям, подсказка системе; показ кодеру — в [`encoder`]); `summary` — сводка шейдера видео-хвоста (слой «Обработка и
//!   зум»); [`encoder`] — подачи в кодер; [`loss`] — потери кадров, события
//!   сбоев и действия; [`screen`] — тики экрана и реальные времена показа.
//!
//! # Инварианты
//! 1. Отдача — только `JournalSink::emit_base(|| …)`: атомарная проверка и `try_send` фиксированной структуры, без
//!    замков, ожиданий и аллокаций. Здесь нет ни одного `String`/`Vec` на пути записи.
//! 2. Журнал только наблюдает: ни один метод этого модуля не возвращает значение, от которого зависело бы решение
//!    конвейера.
//! 3. Запись отдаёт тот, кто владеет состоянием, в момент его рождения. Исключение одно и названо там, где оно
//!    есть: повторный импорт буфера камеры ([`CameraSession`](super::session::CameraSession)) считает владелец кэша
//!    в другом crate-е, поэтому поток рендера замечает его сразу после вызова импорта (на этом же потоке).
//! 4. Свои причины и маршруты поток рендера переводит в метки журнала здесь, словари `frame-journal` их не знают.

pub(in crate::vulkan_backend::camera) mod denoise;
mod denoise_summary;
pub(in crate::vulkan_backend::camera) mod encoder;
mod exposure;
mod front_levels;
pub(in crate::vulkan_backend::camera) mod loss;
pub(in crate::vulkan_backend::camera) mod pace;
pub(in crate::vulkan_backend::camera) mod processing;
mod processing_repeat;
pub(in crate::vulkan_backend) mod screen;
mod screen_color;
pub(in crate::vulkan_backend::camera) mod sensor_delivery;
pub(in crate::vulkan_backend::camera) mod speed;
pub(in crate::vulkan_backend::camera) mod stabilization;
pub(in crate::vulkan_backend::camera) mod steps;
mod summary;
pub(in crate::vulkan_backend::camera) mod summary_failure;
mod summary_scratch;

use frame_journal::JournalSink;

use self::screen::ScreenJournalState;
use self::steps::StepGpuLedger;

/// Точка отдачи записей потока рендера в журнал. См. документацию модуля.
#[derive(Debug, Default)]
pub(in crate::vulkan_backend) struct RenderJournal {
    sink: JournalSink,
    /// Шаги видео, ждущие времени GPU (по слотам ресурсов).
    steps: StepGpuLedger,
    /// Состояние записей экрана: поколение swapchain, факты тика.
    screen: ScreenJournalState,
    /// Для какого файла журнала и после какого включения слоя записано полное состояние обработки (повтор состояния,
    /// FR36; см. `processing_repeat`).
    processing_params_repeat: processing_repeat::ProcessingParamsRepeat,
    /// Какое пространство экрана уже названо и для какого файла (см. `screen_color`).
    screen_color: screen_color::ScreenColorMemory,
    /// Последний отданный коэффициент зума (отдаётся только при изменении).
    last_zoom_ratio: Option<f32>,
    /// Какие стадии уже записали событие «сводка шейдера недоступна» в этом взводе (раз за взвод, см. `summary`).
    summary_unavailable_reported: summary::UnavailableReported,
    /// Черновик слов зон сводки: одно выделение за жизнь журнала, на кадр памяти не берётся (см. `summary_scratch`).
    summary_scratch: summary::SummaryScratch,
    /// Глубина очереди видео на входе в последнее пробуждение шагов (для записи `video_step_cpu`).
    queue_depth_at_wake: usize,
    /// Сколько стабилизаторов создано за жизнь потока рендера (номер экземпляра в записях слоя `stabilization`).
    stabilizer_instances: stabilization::StabilizerInstanceCounter,
    /// Курсор сырых отсчётов гироскопа: один на журнал, общий для всех экземпляров стабилизатора.
    gyro_cursor: stabilization::SharedGyroCursor,
}

impl RenderJournal {
    /// Журнал с приёмником `sink` (выключенный приёмник — журнал-пустышка).
    pub(in crate::vulkan_backend) fn new(sink: JournalSink) -> Self {
        Self {
            sink,
            ..Self::default()
        }
    }

    /// Приёмник (клонируют владельцы, которым запись нужна вне статистики: стабилизатор, правила видеопробы).
    pub(in crate::vulkan_backend) fn sink(&self) -> &JournalSink {
        &self.sink
    }

    /// Включён ли журнал: подготовка данных ради записи нужна только тогда.
    pub(in crate::vulkan_backend::camera) fn is_active(&self) -> bool {
        self.sink.is_base_active()
    }
}

/// Настоящий файл журнала для модульных тестов (общий с интеграционными тестами потока рендера).
#[cfg(test)]
#[path = "../../../../tests/flight_journal_rig/probe.rs"]
pub(in crate::vulkan_backend) mod test_probe;

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::steps::{StepJournalFacts, StepTiming};
    use super::test_probe::JournalProbe;
    use crate::path_timing::{StepGpuSample, StepRoute, ThroughChainReason};
    use crate::viewfinder::AwbFrameIdentity;
    use crate::vulkan_backend::camera::look_ahead::QueuedFrameKey;
    use crate::vulkan_backend::camera::pipelines::motion_bridge::AlignOutcome;
    use crate::vulkan_backend::camera::video_path::look_ahead_discard::DiscardedLookAheadFrame;
    use crate::vulkan_backend::camera::video_path::step_ring::StepSlot;
    use crate::vulkan_backend::camera::viewfinder_stats::ViewfinderStats;
    use frame_journal::LayerSet;
    use frame_journal::record::{AlignmentFate, FrameDiscardCause};
    use motion_vulkan::{InlineAlignDiagnostics, InlineAlignModel, InlineAlignStatus, InlineModelFTest};

    fn identity(sequence: u64) -> AwbFrameIdentity {
        AwbFrameIdentity {
            sequence,
            sensor_timestamp_nanos: 1_000 + i64::try_from(sequence).unwrap_or(0),
            frame_number: None,
        }
    }

    fn gpu_sample() -> StepGpuSample {
        StepGpuSample {
            denoise_align: Duration::from_micros(100),
            isp_warp: Duration::from_micros(200),
            encoder_compose: Some(Duration::from_micros(50)),
            step_total: Duration::from_micros(400),
        }
    }

    #[test]
    fn the_align_record_carries_the_solvers_f_test_and_writes_null_when_there_was_none() {
        let layers = LayerSet::from_names(["denoise"]).expect("имя слоя");
        let probe = JournalProbe::recording_with_layers("journal-align-f-test", layers, 4);
        let mut journal = super::RenderJournal::new(probe.sink());
        let judged = Some(InlineModelFTest {
            f_ratio: 12.5,
            rss_perspective_px2: 0.75,
        });
        for (sequence, resource_slot, model, model_f_test) in [
            (61, 0, InlineAlignModel::Perspective, judged),
            (62, 1, InlineAlignModel::Translation, None),
        ] {
            let verdict = InlineAlignDiagnostics {
                status: InlineAlignStatus::AppliedImageFit,
                model,
                usable_tiles: 24,
                inlier_tiles: 22,
                attempted_tiles: 24,
                required_inliers: 12,
                residual_px: 0.25,
                expected_error_px: 0.125,
                model_f_test,
                frame_to_anchor: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                did_soft_rebase: false,
                did_promote_kf: false,
            };
            let slot = StepSlot {
                index: resource_slot,
                resource_slot,
            };
            let timing = StepTiming {
                wait: Duration::ZERO,
                cpu: Duration::ZERO,
            };
            journal.note_step(
                StepJournalFacts::submitted(identity(sequence), slot, StepRoute::Direct, true),
                timing,
            );
            let outcome = AlignOutcome { verdict, tiles: None };
            journal.note_denoise_align_collected(resource_slot, Some(outcome), AlignmentFate::Accepted);
        }
        let file = probe.finish();

        let lines = file.of_kind("denoise_align");
        let numbers: Vec<_> = lines
            .iter()
            .map(|line| (line["model_f_ratio"].clone(), line["model_rss_perspective"].clone()))
            .collect();
        assert_eq!(numbers, [(12.5.into(), 0.75.into()), (().into(), ().into())]);
    }

    #[test]
    fn the_gpu_reset_event_is_journaled_only_when_the_reset_really_happened() {
        let probe = JournalProbe::recording("journal-align-fate");
        let mut journal = super::RenderJournal::new(probe.sink());
        // Решатель оба раза просит сброс; выполнен он только там, где опора под вердиктом ещё стояла.
        let verdict = InlineAlignDiagnostics {
            status: InlineAlignStatus::FallbackReset,
            model: InlineAlignModel::None,
            usable_tiles: 40,
            inlier_tiles: 3,
            attempted_tiles: 48,
            required_inliers: 12,
            residual_px: 0.0,
            expected_error_px: 0.0,
            model_f_test: None,
            frame_to_anchor: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
            did_soft_rebase: false,
            did_promote_kf: false,
        };
        for (sequence, resource_slot, fate) in [(51, 0, AlignmentFate::Stale), (52, 1, AlignmentFate::AnchorReset)] {
            let slot = StepSlot {
                index: resource_slot,
                resource_slot,
            };
            let timing = StepTiming {
                wait: Duration::ZERO,
                cpu: Duration::ZERO,
            };
            journal.note_step(
                StepJournalFacts::submitted(identity(sequence), slot, StepRoute::Direct, true),
                timing,
            );
            journal.note_denoise_align_collected(resource_slot, Some(AlignOutcome { verdict, tiles: None }), fate);
        }
        let file = probe.finish();

        let resets: Vec<u64> = file
            .events("denoise_gpu_reset")
            .iter()
            .filter_map(|event| event["seq"].as_u64())
            .collect();
        assert_eq!(resets, [52]);
    }

    #[test]
    fn a_step_is_journaled_at_submit_and_its_gpu_time_follows_with_the_same_keys_and_slot() {
        let probe = JournalProbe::recording("journal-steps");
        let mut journal = super::RenderJournal::new(probe.sink());
        let slot = StepSlot {
            index: 2,
            resource_slot: 5,
        };
        let failed_slot = StepSlot {
            index: 0,
            resource_slot: 3,
        };
        let timing = StepTiming {
            wait: Duration::from_micros(7),
            cpu: Duration::from_micros(9),
        };
        let route = StepRoute::ThroughChainImage(ThroughChainReason::NoFileFrame);
        journal.note_step(StepJournalFacts::submitted(identity(41), slot, route, true), timing);
        // Сорванный сабмит: запись шага есть, времени GPU у шага не будет.
        journal.note_step(
            StepJournalFacts::submit_failed(identity(42), failed_slot, StepRoute::Direct),
            timing,
        );
        journal.note_step_gpu(3, Some(gpu_sample()));
        journal.note_step_gpu(5, Some(gpu_sample()));
        let file = probe.finish();

        let steps = file.of_kind("video_step");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0]["outcome"], "submitted");
        assert_eq!(steps[0]["route"], "through_chain_no_file_frame");
        assert_eq!(
            (steps[0]["wait_ns"].as_u64(), steps[0]["cpu_ns"].as_u64()),
            (Some(7_000), Some(9_000))
        );
        assert_eq!(steps[0]["slot"], 2, "слот кольца шагов, а не слот ресурсов");
        assert_eq!(steps[1]["outcome"], "submit_failed");
        let gpu = file.of_kind("video_step_gpu");
        assert_eq!(gpu.len(), 1, "время GPU только у принятого шага: {gpu:?}");
        assert_eq!((gpu[0]["seq"].as_u64(), gpu[0]["slot"].as_u64()), (Some(41), Some(2)));
    }

    #[test]
    fn the_gpu_time_of_an_accepted_step_is_journaled_once_with_the_parts_of_the_step() {
        let probe = JournalProbe::recording("journal-gpu");
        let mut journal = super::RenderJournal::new(probe.sink());
        let slot = StepSlot {
            index: 1,
            resource_slot: 4,
        };
        let timing = StepTiming {
            wait: Duration::ZERO,
            cpu: Duration::from_micros(1),
        };
        journal.note_step(
            StepJournalFacts::submitted(identity(7), slot, StepRoute::Direct, false),
            timing,
        );
        journal.note_step_gpu(4, Some(gpu_sample()));
        journal.note_step_gpu(4, Some(gpu_sample()));
        let file = probe.finish();

        assert_eq!(file.of_kind("video_step")[0]["outcome"], "isp_record_failed");
        let gpu = file.of_kind("video_step_gpu");
        assert_eq!(gpu.len(), 1, "время GPU шага отдаётся один раз");
        assert_eq!(gpu[0]["seq"], 7);
        assert_eq!(gpu[0]["slot"], 1);
        assert_eq!(
            (
                gpu[0]["gpu_total_ns"].as_u64(),
                gpu[0]["denoise_align_ns"].as_u64(),
                gpu[0]["isp_warp_ns"].as_u64(),
                gpu[0]["encoder_compose_ns"].as_u64()
            ),
            (Some(400_000), Some(100_000), Some(200_000), Some(50_000))
        );
    }

    #[test]
    fn a_disabled_journal_keeps_no_state_and_emits_nothing() {
        let mut journal = super::RenderJournal::default();
        let slot = StepSlot {
            index: 0,
            resource_slot: 0,
        };
        let timing = StepTiming {
            wait: Duration::ZERO,
            cpu: Duration::ZERO,
        };
        journal.note_step(
            StepJournalFacts::submitted(identity(1), slot, StepRoute::Direct, true),
            timing,
        );
        assert!(
            journal.steps.awaiting.is_empty(),
            "выключенный журнал учёта шагов не ведёт"
        );
        journal.note_zoom_applied(2.0);
        assert!(
            journal.last_zoom_ratio.is_none(),
            "и зум не запоминает: включённый позже получит его с первого кадра"
        );
    }

    #[test]
    fn zoom_is_journaled_on_change_only_and_never_when_not_finite() {
        let probe = JournalProbe::recording("journal-zoom");
        let mut journal = super::RenderJournal::new(probe.sink());
        for ratio in [1.0, 1.0, 2.0, f32::NAN, 2.0, 1.0] {
            journal.note_zoom_applied(ratio);
        }
        let file = probe.finish();
        let ratios: Vec<f64> = file
            .actions("zoom")
            .iter()
            .map(|record| record["ratio"].as_f64().expect("ratio"))
            .collect();
        assert_eq!(ratios, vec![1.0, 2.0, 1.0]);
    }

    #[test]
    fn failures_counted_by_the_video_probe_reach_the_journal_at_the_moment_they_are_counted() {
        let probe = JournalProbe::recording("journal-probe-events");
        let mut stats = ViewfinderStats::new(8).with_journal(probe.sink());
        let video_probe = stats.video_probe_mut();
        video_probe.note_teardown_blocking_fallback();
        video_probe.note_step_submit_failure();
        video_probe.note_step_submit_failure();
        video_probe.note_step_ring_leaked();
        video_probe.note_video_chain_leaked();
        video_probe.note_clock_failure();
        video_probe.note_encoder_lost(crate::viewfinder::EncoderLoss {
            cause: crate::viewfinder::EncoderLossCause::PainterRebuilt,
            last_written_sensor_ts_ns: None,
        });
        let frame = |seq: u64, owed_to_file: bool| DiscardedLookAheadFrame {
            key: QueuedFrameKey {
                seq,
                sensor_ns: i64::try_from(seq).expect("номер") * 1_000,
            },
            owed_to_file,
        };
        video_probe.note_lookahead_discarded(&[frame(1, true), frame(2, true)], FrameDiscardCause::StreamEnded);
        video_probe.note_lookahead_discarded(
            &[frame(3, false), frame(4, false), frame(5, false)],
            FrameDiscardCause::PathClosed,
        );
        let file = probe.finish();

        let count = |name: &str| file.events(name).len();
        assert_eq!(count("teardown_blocking_fallback"), 1);
        assert_eq!(count("step_submit_failed"), 2, "каждый срыв сабмита — событие");
        assert_eq!(count("step_ring_leaked"), 1);
        assert_eq!(count("video_chain_leaked"), 1);
        assert_eq!(count("video_clock_failed"), 1);
        assert_eq!(count("encoder_lost"), 1);
        // Сброс окна look-ahead больше не пишет безымянных потерь: каждый кадр назван выбросом с ключом и причиной.
        assert!(file.events("frame_lost").is_empty(), "безымянных потерь нет");
        let discarded: Vec<(u64, i64, &str)> = file
            .events("frame_discarded")
            .iter()
            .map(|record| {
                (
                    record["seq"].as_u64().expect("seq"),
                    record["sensor_ns"].as_i64().expect("sensor_ns"),
                    record["cause"].as_str().expect("cause"),
                )
            })
            .collect();
        assert_eq!(
            discarded,
            vec![
                (1, 1_000, "stream_ended"),
                (2, 2_000, "stream_ended"),
                (3, 3_000, "path_closed"),
                (4, 4_000, "path_closed"),
                (5, 5_000, "path_closed"),
            ],
            "выбросы названы при записи и без неё"
        );
        assert!(
            file.events("frame_discarded")
                .iter()
                .all(|record| record["place"] == "stabilizer_look_ahead")
        );
        let diagnostics = video_probe.snapshot();
        assert_eq!(diagnostics.lookahead_frames_discarded, 5, "счётчик считает все кадры");
        assert_eq!(
            diagnostics.drops_render_not_live, 2,
            "потеря файла — только кадры, которые файлу причитались"
        );
    }

    #[test]
    fn every_isp_record_failure_is_journaled_even_when_the_text_log_is_throttled() {
        let probe = JournalProbe::recording("journal-isp-failure");
        let mut stats = ViewfinderStats::new(8).with_journal(probe.sink());
        let now = Instant::now();
        let reports: Vec<_> = (0..5)
            .map(|_| stats.note_isp_record_failure("тот же отказ".to_owned(), now))
            .collect();
        let file = probe.finish();
        assert_eq!(file.events("isp_record_failed").len(), 5, "журналу — каждый сбой");
        let logged = reports
            .iter()
            .filter(|report| {
                matches!(
                    report,
                    crate::vulkan_backend::camera::isp_failure_log::FailureReport::Log { .. }
                )
            })
            .count();
        assert!(logged < 5, "а текстовый лог при этом прореживается ({logged} из 5)");
    }
}
