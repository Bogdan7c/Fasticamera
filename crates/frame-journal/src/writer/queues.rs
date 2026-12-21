//! Принимающие концы полос приёмника и слияние их содержимого в порядке времени.

use std::sync::mpsc::Receiver;

use crate::config::JournalConfig;
use crate::record::{QueuedRecord, StampedProcessing, StampedRecord, StampedStabilization, StampedThreeA};
use crate::summary::StampedSummary;

/// Получатели основной очереди и полос (сводок, слоя `stabilization`, `processing` и `three_a`). Живут у потока записи; между его
/// запусками лежат в `QueueSlot`.
pub(crate) struct WriterQueues {
    pub records: Receiver<StampedRecord>,
    pub summaries: Receiver<StampedSummary>,
    pub stabilization: Receiver<StampedStabilization>,
    pub processing: Receiver<StampedProcessing>,
    pub three_a: Receiver<StampedThreeA>,
}

impl WriterQueues {
    /// Вычерпывает все полосы, не блокируясь, и отдаёт записи в порядке меток времени.
    ///
    /// За такт берётся не больше ёмкости каждой полосы, чтобы нагруженный продюсер не запер цикл потока.
    /// Порядок внутри каждой полосы сохраняется; при равных метках порядок полос такой: основа, сводки, слой
    /// `stabilization`, полоса `processing`, полоса `three_a`. Сводка и запись слоя упаковываются здесь, на потоке записи: аллокация не касается
    /// горячего пути. Метка строки (`t`) — момент отдачи записи продюсером, а не время сенсора кадра.
    pub(crate) fn drain_in_time_order(&self, config: &JournalConfig) -> Vec<StampedRecord> {
        let base: Vec<StampedRecord> = std::iter::from_fn(|| self.records.try_recv().ok())
            .take(config.queue_capacity)
            .collect();
        let summaries = std::iter::from_fn(|| self.summaries.try_recv().ok())
            .take(config.summary_queue_capacity)
            .map(|stamped| StampedRecord {
                timestamp_ns: stamped.timestamp_ns,
                ordinal: stamped.ordinal,
                record: QueuedRecord::Summary(Box::new(stamped.record.pack_for_writer())),
            });
        let stabilization = std::iter::from_fn(|| self.stabilization.try_recv().ok())
            .take(config.stabilization_queue_capacity)
            .map(|stamped| StampedRecord {
                timestamp_ns: stamped.timestamp_ns,
                ordinal: stamped.ordinal,
                record: QueuedRecord::Stabilization(stamped.record.pack_for_writer()),
            });
        let processing = std::iter::from_fn(|| self.processing.try_recv().ok())
            .take(config.processing_queue_capacity)
            .map(|stamped| StampedRecord {
                timestamp_ns: stamped.timestamp_ns,
                ordinal: stamped.ordinal,
                record: QueuedRecord::Processing(stamped.record.pack_for_writer()),
            });
        let three_a = std::iter::from_fn(|| self.three_a.try_recv().ok())
            .take(config.three_a_queue_capacity)
            .map(|stamped| StampedRecord {
                timestamp_ns: stamped.timestamp_ns,
                ordinal: stamped.ordinal,
                record: QueuedRecord::ThreeA(stamped.record.pack_for_writer()),
            });
        // Слияние попарное, по порядку полос: основа со сводками, результат со слоем `stabilization`, результат с полосой
        // `processing`, результат с полосой `three_a` (при равных метках первым остаётся уже слитое, то есть порядок
        // полос при равенстве — тот же).
        merge_by_timestamp(
            merge_by_timestamp(
                merge_by_timestamp(merge_by_timestamp(base, summaries), stabilization),
                processing,
            ),
            three_a,
        )
    }
}

/// Сливает две последовательности, каждая из которых уже идёт в своём порядке, по меткам времени.
fn merge_by_timestamp(base: Vec<StampedRecord>, summaries: impl Iterator<Item = StampedRecord>) -> Vec<StampedRecord> {
    let mut summaries = summaries.peekable();
    if summaries.peek().is_none() {
        return base;
    }
    let mut merged = Vec::with_capacity(base.len());
    let mut base = base.into_iter().peekable();
    loop {
        let take_summary = match (base.peek(), summaries.peek()) {
            (Some(base_next), Some(summary_next)) => summary_next.timestamp_ns < base_next.timestamp_ns,
            (None, Some(_)) => true,
            (_, None) => false,
        };
        let next = if take_summary { summaries.next() } else { base.next() };
        match next {
            Some(record) => merged.push(record),
            None => return merged,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::{ActionRecord, BaseRecord};

    fn stamped(timestamp_ns: u64, summary: bool) -> StampedRecord {
        let record = if summary {
            // Метка сводки в тесте различается по виду записи; содержимое сводки здесь неважно.
            QueuedRecord::journal_event(crate::record::JournalOwnEvent::JournalRecordsLost {
                count: 1,
                lane: crate::record::LossLane::Summary,
                detail: Box::new(crate::record::LostRecordsDetail::none()),
            })
        } else {
            BaseRecord::Action(ActionRecord::PhotoInRecording).into()
        };
        StampedRecord {
            timestamp_ns,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(timestamp_ns),
            record,
        }
    }

    fn order(records: &[StampedRecord]) -> Vec<(u64, bool)> {
        records
            .iter()
            .map(|record| (record.timestamp_ns, record.event_summary_marker()))
            .collect()
    }

    impl StampedRecord {
        fn event_summary_marker(&self) -> bool {
            self.record.event_name().is_some()
        }
    }

    #[test]
    fn merge_keeps_each_lane_order_and_puts_base_first_on_equal_stamps() {
        let base = vec![
            stamped(1, false),
            stamped(5, false),
            stamped(5, false),
            stamped(9, false),
        ];
        let summaries = vec![stamped(2, true), stamped(5, true), stamped(10, true)];
        let merged = merge_by_timestamp(base, summaries.into_iter());
        assert_eq!(
            order(&merged),
            vec![
                (1, false),
                (2, true),
                (5, false),
                (5, false),
                (5, true),
                (9, false),
                (10, true)
            ]
        );
    }

    #[test]
    fn merge_without_summaries_returns_the_base_untouched() {
        let base = vec![stamped(3, false), stamped(1, false)]; // порядок очереди не пересортировывается
        let merged = merge_by_timestamp(base, std::iter::empty());
        assert_eq!(order(&merged), vec![(3, false), (1, false)]);
    }

    #[test]
    fn merge_of_only_summaries_keeps_them_all() {
        let merged = merge_by_timestamp(Vec::new(), vec![stamped(4, true), stamped(6, true)].into_iter());
        assert_eq!(order(&merged), vec![(4, true), (6, true)]);
    }

    /// Настоящие полосы: порядок по меткам времени, а при равной метке — основа, сводка, слой `stabilization`.
    #[test]
    fn drain_orders_five_lanes_by_stamp_and_breaks_ties_base_summary_stabilization_processing_three_a() {
        use std::sync::mpsc::sync_channel;

        use crate::record::{
            AePointReleasedRecord, ExposureRecord, PointReleaseReason, PointReleaseResult, ProcessingLaneRecord,
            ProcessingZoomRecord, StabControlOp, StabControlRecord, StabilizationRecord, StampedProcessing,
            StampedStabilization, StampedThreeA, ThreeARecord, ZoomPlanChangedRecord, ZoomPlanKind,
        };
        use crate::summary::{
            JournalSummaryGrid, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey, SummaryShape, SummaryUnit,
        };

        let (record_sender, records) = sync_channel(8);
        let (summary_sender, summaries) = sync_channel(8);
        let (stabilization_sender, stabilization) = sync_channel(8);
        let (processing_sender, processing) = sync_channel(8);
        let (three_a_sender, three_a) = sync_channel(8);
        let queues = WriterQueues {
            records,
            summaries,
            stabilization,
            processing,
            three_a,
        };
        let summary_at = |timestamp_ns: u64| StampedSummary {
            timestamp_ns,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(timestamp_ns),
            record: ShaderSummaryRecord::new(
                SummaryFrameKey {
                    seq: 1,
                    sensor_ns: 1,
                    slot: 0,
                },
                SummaryShape {
                    stage: crate::record::StaticLabel::new("video_tail"),
                    variant: crate::record::StaticLabel::new("v"),
                    unit: SummaryUnit::Pixel,
                    field_names: &["a"],
                    grid: JournalSummaryGrid::DEFAULT,
                    extent: SummaryExtent { width: 8, height: 8 },
                    group: SummaryExtent { width: 8, height: 8 },
                },
                &[0; 16],
            )
            .unwrap(),
        };
        let control_at = |timestamp_ns: u64| StampedStabilization {
            timestamp_ns,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(timestamp_ns),
            record: StabilizationRecord::StabControl(StabControlRecord {
                instance: 1,
                op: StabControlOp::Reset,
                orientation: None,
                before_frame_id: 0,
            }),
        };
        let plan_changed_at = |timestamp_ns: u64| StampedProcessing {
            timestamp_ns,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(timestamp_ns),
            record: ProcessingLaneRecord::ProcessingZoom(ProcessingZoomRecord::ZoomPlanChanged(
                ZoomPlanChangedRecord {
                    seq: 1,
                    sensor_ns: 1,
                    from: ZoomPlanKind::Wide,
                    to: ZoomPlanKind::Sharp,
                    switches: 1,
                },
            )),
        };
        let point_released_at = |timestamp_ns: u64| StampedThreeA {
            timestamp_ns,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(timestamp_ns),
            record: ThreeARecord::Exposure(ExposureRecord::AePointReleased(AePointReleasedRecord {
                request: Some(1),
                cause: PointReleaseReason::SceneChanged,
                outcome: PointReleaseResult::Released,
            })),
        };
        // Слой `stabilization`: метки 3, 5, 9; сводка: 5, 7; основа: 5, 8; полоса `processing`: 1, 5, 9; полоса
        // `three_a`: 5, 6, 9. Равные метки (5 и 9) — по порядку полос: основа, сводка, слой `stabilization`, полоса
        // `processing`, полоса `three_a`.
        three_a_sender.send(point_released_at(5)).unwrap();
        three_a_sender.send(point_released_at(6)).unwrap();
        three_a_sender.send(point_released_at(9)).unwrap();
        processing_sender.send(plan_changed_at(1)).unwrap();
        processing_sender.send(plan_changed_at(5)).unwrap();
        processing_sender.send(plan_changed_at(9)).unwrap();
        stabilization_sender.send(control_at(3)).unwrap();
        stabilization_sender.send(control_at(5)).unwrap();
        stabilization_sender.send(control_at(9)).unwrap();
        summary_sender.send(summary_at(5)).unwrap();
        summary_sender.send(summary_at(7)).unwrap();
        record_sender.send(stamped(5, false)).unwrap();
        record_sender.send(stamped(8, false)).unwrap();

        let drained = queues.drain_in_time_order(&JournalConfig::default());
        let order: Vec<(u64, &str)> = drained
            .iter()
            .map(|record| (record.timestamp_ns, record.record.kind_name()))
            .collect();
        assert_eq!(
            order,
            vec![
                (1, "zoom_plan_changed"),
                (3, "stab_control"),
                (5, "action"),
                (5, "shader_summary"),
                (5, "stab_control"),
                (5, "zoom_plan_changed"),
                (5, "ae_point_released"),
                (6, "ae_point_released"),
                (7, "shader_summary"),
                (8, "action"),
                (9, "stab_control"),
                (9, "zoom_plan_changed"),
                (9, "ae_point_released"),
            ]
        );
    }
}
