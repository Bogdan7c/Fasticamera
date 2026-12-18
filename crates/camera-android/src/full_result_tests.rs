//! Тесты полного ответа: сборка капли по фейковому источнику, счётчики, переключатель.

use camera_contract::raw_metadata::{EntryType, RawMetadataBlob};

use super::*;

/// Фейковый источник: теги и их сырые записи в заданном порядке.
struct FakeRawMetadata {
    tags: Result<Vec<u32>, i32>,
    entries: Vec<(u32, OwnedLookup)>,
}

enum OwnedLookup {
    Present(EntryType, u32, Vec<u8>),
    Unreadable(i32),
    UnknownType(u8),
}

impl RawMetadataReader for FakeRawMetadata {
    fn all_tags(&self) -> Result<Vec<u32>, i32> {
        self.tags.clone()
    }

    fn raw_entry(&self, tag: u32) -> RawEntryLookup<'_> {
        match self.entries.iter().find(|(code, _)| *code == tag) {
            None => RawEntryLookup::Absent,
            Some((_, OwnedLookup::Present(kind, count, payload))) => RawEntryLookup::Present(RawEntry {
                kind: *kind,
                count: *count,
                payload,
            }),
            Some((_, OwnedLookup::Unreadable(status))) => RawEntryLookup::Unreadable { status: *status },
            Some((_, OwnedLookup::UnknownType(code))) => RawEntryLookup::UnknownType { code: *code },
        }
    }
}

fn sample_source() -> FakeRawMetadata {
    FakeRawMetadata {
        tags: Ok(vec![0x10, 0x8000_0020, 0x30]),
        entries: vec![
            (
                0x10,
                OwnedLookup::Present(EntryType::Int64, 1, 123_456_789_i64.to_le_bytes().to_vec()),
            ),
            (
                0x8000_0020,
                OwnedLookup::Present(
                    EntryType::Float,
                    2,
                    [1.5_f32.to_le_bytes(), (-2.0_f32).to_le_bytes()].concat(),
                ),
            ),
            (0x30, OwnedLookup::Present(EntryType::Byte, 3, vec![9, 8, 7])),
        ],
    }
}

#[test]
fn blob_contains_every_entry_of_the_source_with_the_same_bytes_in_order() {
    let diagnostics = FullResultDiagnostics::default();
    let mut out = Vec::new();
    write_full_blob(&sample_source(), &diagnostics, &mut out);

    let blob = RawMetadataBlob::parse(&out).expect("капля читается");
    let entries: Vec<_> = blob.entries().collect::<Result<_, _>>().expect("записи");
    assert_eq!(entries.len(), 3);
    assert_eq!((entries[0].tag, entries[0].kind), (0x10, EntryType::Int64));
    assert_eq!(entries[0].payload, 123_456_789_i64.to_le_bytes());
    assert_eq!(entries[1].tag, 0x8000_0020, "вендорский тег сохранён как есть");
    assert_eq!(
        entries[1].float_values().expect("float").collect::<Vec<_>>(),
        [1.5, -2.0]
    );
    assert_eq!(entries[2].payload, [9, 8, 7]);

    let snapshot = diagnostics.snapshot();
    assert_eq!(snapshot.blobs_written, 1);
    assert_eq!(snapshot.blob_entries_written, 3);
    assert_eq!(snapshot.blob_entries_skipped, 0);
    assert_eq!(snapshot.blob_bytes_written, out.len() as u64);
}

#[test]
fn unreadable_unknown_and_vanished_entries_are_skipped_and_counted_not_swallowed() {
    let mut source = sample_source();
    source.tags = Ok(vec![0x10, 0x11, 0x12, 0x13, 0x30]);
    source.entries.push((0x11, OwnedLookup::Unreadable(-10_000)));
    source.entries.push((0x12, OwnedLookup::UnknownType(77)));
    // тег 0x13 есть в списке, но записи нет: Absent.
    let diagnostics = FullResultDiagnostics::default();
    let mut out = Vec::new();
    write_full_blob(&source, &diagnostics, &mut out);

    let blob = RawMetadataBlob::parse(&out).expect("капля читается");
    let tags: Vec<u32> = blob.entries().map(|entry| entry.expect("запись").tag).collect();
    assert_eq!(tags, [0x10, 0x30], "в каплю попали только прочитанные");
    let snapshot = diagnostics.snapshot();
    assert_eq!((snapshot.blob_entries_written, snapshot.blob_entries_skipped), (2, 3));
    assert_eq!(snapshot.blob_failures, 0);
}

#[test]
fn entry_with_inconsistent_size_is_skipped_instead_of_corrupting_the_blob() {
    let mut source = sample_source();
    source.tags = Ok(vec![0x10, 0x40]);
    // Заявлены 2 значения int32 (8 байт), а байт пять.
    source
        .entries
        .push((0x40, OwnedLookup::Present(EntryType::Int32, 2, vec![0; 5])));
    let diagnostics = FullResultDiagnostics::default();
    let mut out = Vec::new();
    write_full_blob(&source, &diagnostics, &mut out);

    let blob = RawMetadataBlob::parse(&out).expect("капля читается");
    assert_eq!(blob.entries().filter_map(Result::ok).count(), 1);
    assert_eq!(diagnostics.snapshot().blob_entries_skipped, 1);
}

#[test]
fn failure_to_list_tags_yields_a_readable_empty_blob_and_a_failure_count() {
    let source = FakeRawMetadata {
        tags: Err(-10_001),
        entries: Vec::new(),
    };
    let diagnostics = FullResultDiagnostics::default();
    let mut out = vec![0xEE];
    write_full_blob(&source, &diagnostics, &mut out);

    assert_eq!(out[0], 0xEE, "чужие байты в начале буфера не тронуты");
    let blob = RawMetadataBlob::parse(&out[1..]).expect("капля читается");
    assert_eq!(blob.declared_entries(), 0);
    assert_eq!(diagnostics.snapshot().blob_failures, 1);
}

#[test]
fn copy_counters_track_count_total_max_and_failures() {
    let diagnostics = FullResultDiagnostics::default();
    diagnostics.record_copy(Duration::from_micros(40));
    diagnostics.record_copy(Duration::from_micros(250));
    diagnostics.record_copy(Duration::from_micros(10));
    diagnostics.record_copy_failure();

    let snapshot = diagnostics.snapshot();
    assert_eq!(snapshot.copies, 3);
    assert_eq!(snapshot.copy_nanos_total, 300_000);
    assert_eq!(snapshot.copy_nanos_max, 250_000);
    assert_eq!(snapshot.copy_failures, 1);
    assert_eq!(snapshot.blobs_written, 0, "копия капель не пишет");
}

#[test]
fn switch_is_off_by_default_and_clones_share_the_state() {
    let switch = FullResultCopySwitch::new();
    assert_eq!(switch.mode(), FullResultCopyMode::Off);

    let seen_by_callbacks = switch.clone();
    switch.set_mode(FullResultCopyMode::On);
    assert_eq!(
        seen_by_callbacks.mode(),
        FullResultCopyMode::On,
        "колбэки видят выбор приложения"
    );
    switch.set_mode(FullResultCopyMode::Off);
    assert_eq!(seen_by_callbacks.mode(), FullResultCopyMode::Off);
}
