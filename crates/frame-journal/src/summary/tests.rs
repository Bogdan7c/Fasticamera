//! Словарь сводки: сетка, форма записи и замороженная строка `shader_summary`.

use super::*;
use crate::record::{QueuedRecord, StampedRecord, StaticLabel, append_json_line};

fn side(value: u32) -> SummaryGridSide {
    SummaryGridSide::new(value).unwrap()
}

fn grid(columns: u32, rows: u32) -> JournalSummaryGrid {
    JournalSummaryGrid::new(side(columns), side(rows))
}

const FIELDS: &[&str] = &["clipped_px", "luma_q1023_sum"];

fn shape(grid: JournalSummaryGrid) -> SummaryShape {
    SummaryShape {
        stage: StaticLabel::new("video_tail"),
        variant: StaticLabel::new("ha_dual_lut"),
        unit: SummaryUnit::Pixel,
        field_names: FIELDS,
        grid,
        extent: SummaryExtent {
            width: 1920,
            height: 1080,
        },
        group: SummaryExtent { width: 64, height: 8 },
    }
}

fn frame() -> SummaryFrameKey {
    SummaryFrameKey {
        seq: 77,
        sensor_ns: 5_000,
        slot: 2,
    }
}

fn line_of(record: &ShaderSummaryRecord) -> String {
    let mut buffer = Vec::new();
    append_json_line(
        &StampedRecord {
            timestamp_ns: 42,
            ordinal: crate::ordinal::JournalOrdinal::from_raw(7),
            record: QueuedRecord::Summary(Box::new(record.pack_for_writer())),
        },
        &mut buffer,
    )
    .unwrap();
    String::from_utf8(buffer).unwrap()
}

#[test]
fn grid_side_accepts_exactly_one_to_the_hard_cap() {
    assert_eq!(SummaryGridSide::new(0), Err(SummaryGridError { side: 0 }));
    assert_eq!(SummaryGridSide::new(33), Err(SummaryGridError { side: 33 }));
    assert_eq!(SummaryGridSide::new(1).unwrap().get(), 1);
    assert_eq!(SummaryGridSide::new(32).unwrap(), SummaryGridSide::MAX);
    assert_eq!(SummaryGridSide::default().get(), 4);
    assert!(SummaryGridError { side: 33 }.to_string().contains("33"));
}

#[test]
fn grid_zone_count_limit_and_pack_round_trip() {
    let sixteen = JournalSummaryGrid::square(SummaryGridSide::MAX);
    assert_eq!(sixteen.zone_count(), 1024);
    assert_eq!(JournalSummaryGrid::default().zone_count(), 16);
    assert_eq!(sixteen.limited_to(side(8)), JournalSummaryGrid::square(side(8)));
    assert_eq!(
        grid(4, 32).limited_to(side(8)),
        grid(4, 8),
        "каждая сторона урезается отдельно"
    );
    assert_eq!(
        grid(4, 4).limited_to(side(8)),
        grid(4, 4),
        "мельче предела — без изменений"
    );
    for original in [grid(1, 1), grid(4, 4), grid(16, 3), grid(32, 32)] {
        assert_eq!(JournalSummaryGrid::unpack(original.pack()), original);
    }
    assert_eq!(
        JournalSummaryGrid::unpack(0),
        JournalSummaryGrid::DEFAULT,
        "неверная упаковка даёт сетку по умолчанию, а не панику"
    );
}

/// Замороженная строка: поля по порядку, `zones` — по полям, внутри поля зоны идут «строка за строкой».
#[test]
fn shader_summary_line_is_frozen_and_field_major() {
    // Сетка 2×2, два поля; слова — «зона за зоной»: [зона0: f0 f1][зона1: f0 f1]...
    let words = [1, 10, 2, 20, 3, 30, 4, 40];
    let record = ShaderSummaryRecord::new(frame(), shape(grid(2, 2)), &words).unwrap();
    let text = line_of(&record);
    assert_eq!(
        text,
        concat!(
            r#"{"t":42,"n":7,"k":"shader_summary","seq":77,"sensor_ns":5000,"slot":2,"stage":"video_tail","#,
            r#""variant":"ha_dual_lut","unit":"px","grid":[2,2],"extent":[1920,1080],"group":[64,8],"#,
            r#""zones":{"clipped_px":[1,2,3,4],"luma_q1023_sum":[10,20,30,40]}}"#,
            "\n"
        )
    );
    let parsed: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        QueuedRecord::Summary(Box::new(record.pack_for_writer())).kind_name(),
        "shader_summary"
    );
    assert_eq!(parsed["k"], "shader_summary");
}

#[test]
fn cell_unit_is_written_as_cell() {
    let mut cell_shape = shape(grid(1, 1));
    cell_shape.unit = SummaryUnit::Cell;
    cell_shape.field_names = &["clipped_cells"];
    let record = ShaderSummaryRecord::new(frame(), cell_shape, &[9]).unwrap();
    assert!(line_of(&record).contains(r#""unit":"cell""#));
    assert!(line_of(&record).contains(r#""zones":{"clipped_cells":[9]}"#));
}

#[test]
fn record_keeps_only_the_used_words_and_roundtrips_accessors() {
    let words: Vec<u32> = (0..32).collect();
    let record = ShaderSummaryRecord::new(frame(), shape(grid(4, 4)), &words).unwrap();
    assert_eq!(record.zone_words(), words.as_slice());
    assert_eq!(record.frame(), frame());
    assert_eq!(record.shape().grid, grid(4, 4));
}

#[test]
fn malformed_shapes_are_rejected_with_a_reason() {
    let words = [0; 32];
    let ok = shape(grid(4, 4));

    assert_eq!(
        ShaderSummaryRecord::new(frame(), ok, &words[..31]).unwrap_err(),
        SummaryShapeError::WordCountMismatch {
            expected: 32,
            actual: 31
        }
    );
    let mut no_fields = ok;
    no_fields.field_names = &[];
    assert_eq!(
        ShaderSummaryRecord::new(frame(), no_fields, &[]).unwrap_err(),
        SummaryShapeError::NoFields
    );
    let mut many = ok;
    many.field_names = &["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m"];
    assert_eq!(
        ShaderSummaryRecord::new(frame(), many, &[0; 16 * 13]).unwrap_err(),
        SummaryShapeError::TooManyFields { count: 13 }
    );
    let mut duplicate = ok;
    duplicate.field_names = &["same", "same"];
    assert_eq!(
        ShaderSummaryRecord::new(frame(), duplicate, &words).unwrap_err(),
        SummaryShapeError::DuplicateFieldName { name: "same" }
    );
    let mut empty_group = ok;
    empty_group.group = SummaryExtent { width: 0, height: 8 };
    assert_eq!(
        ShaderSummaryRecord::new(frame(), empty_group, &words).unwrap_err(),
        SummaryShapeError::EmptyExtent
    );
}

/// Крайний случай: сетка 32×32 и 12 полей занимают весь массив записи.
#[test]
fn the_largest_record_fills_the_whole_word_array() {
    let mut largest = shape(JournalSummaryGrid::square(SummaryGridSide::MAX));
    largest.field_names = &["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
    let words = vec![7; MAX_SUMMARY_WORDS];
    let record = ShaderSummaryRecord::new(frame(), largest, &words).unwrap();
    assert_eq!(record.zone_words().len(), MAX_SUMMARY_WORDS);
    assert_eq!(MAX_SUMMARY_WORDS, 32 * 32 * 12);
}

/// Основная очередь не выросла от сводки: большие числа лежат в куче за `Box`, а не в записи очереди.
#[test]
fn base_queue_record_did_not_grow() {
    use std::mem::size_of;
    // Размер до сессии 01a (замороженное число): запись очереди; метка к ней — время (8 байт) и сквозной номер `n` (8).
    assert_eq!(size_of::<QueuedRecord>(), BASE_QUEUED_RECORD_SIZE, "QueuedRecord вырос");
    assert_eq!(
        size_of::<StampedRecord>(),
        BASE_QUEUED_RECORD_SIZE + 16,
        "StampedRecord вырос"
    );
    // Запись полосы сводок — отдельная и крупная: она не должна попасть в основную очередь.
    assert!(size_of::<ShaderSummaryRecord>() >= MAX_SUMMARY_WORDS * 4);
}

const BASE_QUEUED_RECORD_SIZE: usize = 96;

/// Слой `stabilization` тоже не растит основную очередь: его широкие записи едут по своей полосе, а в основной
/// очереди (в предыстории) лежит только `Box` на тело.
#[test]
fn stabilization_lane_record_is_wide_and_the_base_queue_stays_small() {
    use std::mem::size_of;

    use crate::record::{StabilizationLine, StabilizationRecord};
    // Самая крупная запись — полная сетка 17×17 (578 чисел `f32`): место полосы весит около 2,4 КБ.
    assert!(size_of::<StabilizationRecord>() >= 17 * 17 * 2 * 4);
    assert!(
        size_of::<StabilizationRecord>() < 4096,
        "место полосы слоя разрослось: {} байт",
        size_of::<StabilizationRecord>()
    );
    assert!(
        size_of::<StabilizationLine>() <= 16,
        "строка слоя в очереди — тег и указатель"
    );
    assert_eq!(size_of::<QueuedRecord>(), BASE_QUEUED_RECORD_SIZE);
}

/// Полоса `processing` не растит основную очередь: в ней (и в предыстории) лежит только `Box` на тело записи, а место
/// самой полосы — значение порядка килобайта (самая крупная запись — `denoise_align` с 24 плитками).
#[test]
fn processing_lane_record_is_kilobyte_sized_and_the_base_queue_stays_small() {
    use std::mem::size_of;

    use crate::record::{DENOISE_ALIGN_TILE_CAPACITY, DenoiseAlignTile, ProcessingLaneRecord, ProcessingLine};
    assert!(
        size_of::<ProcessingLaneRecord>() >= DENOISE_ALIGN_TILE_CAPACITY * size_of::<DenoiseAlignTile>(),
        "место полосы вмещает все плитки"
    );
    assert!(
        size_of::<ProcessingLaneRecord>() < 2048,
        "место полосы `processing` разрослось: {} байт",
        size_of::<ProcessingLaneRecord>()
    );
    assert!(
        size_of::<ProcessingLine>() <= 16,
        "строка полосы в очереди — тег и указатель"
    );
    assert_eq!(size_of::<QueuedRecord>(), BASE_QUEUED_RECORD_SIZE, "QueuedRecord вырос");
}

/// Размеры записи сводки на сетке 32×32: место полосы сводок (≈ 48 КБ) и то, что лежит в предыстории (только занятые
/// числа, а не весь массив).
#[test]
fn summary_lane_record_is_about_48_kib_and_prehistory_keeps_only_the_used_words() {
    use std::mem::size_of;
    assert!(size_of::<ShaderSummaryRecord>() >= MAX_SUMMARY_WORDS * 4);
    assert!(size_of::<ShaderSummaryRecord>() < MAX_SUMMARY_WORDS * 4 + 512);
    assert_eq!(MAX_SUMMARY_WORDS * 4, 49_152, "48 КБ под 32×32 зоны × 12 полей");
    // Сводка 4×4 × 2 поля: в строке потока записи лежат 32 слова, а не 12 288.
    let record = ShaderSummaryRecord::new(frame(), shape(grid(4, 4)), &[1; 4 * 4 * 2]).unwrap();
    let line = record.pack_for_writer();
    assert!(
        size_of_val(&line) < 512,
        "строка сводки в очереди не несёт массив слов: {} байт",
        size_of_val(&line)
    );
    assert_eq!(record.zone_words().len(), 32);
}

/// Приёмник-пустышка: сетка по умолчанию, сводка не собирается.
#[test]
fn disabled_sink_has_the_default_grid_and_never_builds_a_summary() {
    use crate::layer::JournalLayer;
    use crate::sink::JournalSink;
    use std::cell::Cell;

    let sink = JournalSink::disabled();
    let calls = Cell::new(0);
    sink.emit_shader_summary(JournalLayer::ProcessingZoom, || {
        calls.set(calls.get() + 1);
        ShaderSummaryRecord::new(frame(), shape(grid(1, 1)), &[0, 0])
    });
    assert_eq!(calls.get(), 0);
    assert_eq!(sink.summary_grid(), JournalSummaryGrid::DEFAULT);
}
