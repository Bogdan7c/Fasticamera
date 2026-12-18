//! Тесты капли полного ответа: построить → разобрать побитово, порча → ошибка с местом.

use super::*;

/// Собирает образец со всеми шестью типами: ровно то, что платформа отдаёт в ответе камеры.
fn sample_blob() -> Vec<u8> {
    let mut out = Vec::new();
    let mut writer = BlobWriter::begin(&mut out);
    writer
        .push_entry(0x1_0001, EntryType::Byte, 3, &[7, 8, 9])
        .expect("byte");
    writer
        .push_entry(0x1_0002, EntryType::Int32, 2, &[1, 0, 0, 0, 0xff, 0xff, 0xff, 0xff])
        .expect("int32");
    writer
        .push_entry(0x1_0003, EntryType::Float, 1, &1.5_f32.to_le_bytes())
        .expect("float");
    writer
        .push_entry(0x1_0004, EntryType::Int64, 1, &(-5_i64).to_le_bytes())
        .expect("int64");
    writer
        .push_entry(0x8000_0001, EntryType::Double, 1, &0.25_f64.to_le_bytes())
        .expect("double");
    let mut rational = Vec::new();
    rational.extend_from_slice(&3_i32.to_le_bytes());
    rational.extend_from_slice(&(-7_i32).to_le_bytes());
    writer
        .push_entry(0x1_0006, EntryType::Rational, 1, &rational)
        .expect("rational");
    // Запись без значений тоже законна (платформа иногда отдаёт пустое поле).
    writer.push_entry(0x1_0007, EntryType::Int32, 0, &[]).expect("пустая");
    writer.finish();
    out
}

#[test]
fn built_blob_parses_back_bit_for_bit() {
    let blob = sample_blob();
    let parsed = RawMetadataBlob::parse(&blob).expect("заголовок");
    assert_eq!(parsed.declared_entries(), 7);

    let entries: Vec<BlobEntry<'_>> = parsed.entries().collect::<Result<_, _>>().expect("записи");
    let tags: Vec<u32> = entries.iter().map(|entry| entry.tag).collect();
    assert_eq!(
        tags,
        [0x1_0001, 0x1_0002, 0x1_0003, 0x1_0004, 0x8000_0001, 0x1_0006, 0x1_0007]
    );

    assert_eq!(entries[0].kind, EntryType::Byte);
    assert_eq!(entries[0].payload, [7, 8, 9]);
    assert_eq!(entries[1].int32_values().expect("int32").collect::<Vec<_>>(), [1, -1]);
    assert_eq!(entries[2].float_values().expect("float").collect::<Vec<_>>(), [1.5]);
    assert_eq!(entries[3].payload, (-5_i64).to_le_bytes());
    assert_eq!(entries[4].payload, 0.25_f64.to_le_bytes());
    assert_eq!(entries[5].kind, EntryType::Rational);
    assert_eq!(&entries[5].payload[..4], 3_i32.to_le_bytes());
    assert_eq!(&entries[5].payload[4..], (-7_i32).to_le_bytes());
    assert_eq!((entries[6].count, entries[6].payload.len()), (0, 0));
    // Значения чужого типа не «угадываются»: тип другой — ответа нет.
    assert!(entries[0].int32_values().is_none());
}

#[test]
fn header_layout_is_fixed_by_the_format() {
    let blob = sample_blob();
    assert_eq!(&blob[..4], b"FCMD");
    assert_eq!(blob[4], 1, "версия");
    assert_eq!(&blob[5..8], [0, 0, 0], "резерв");
    assert_eq!(&blob[8..12], 7_u32.to_le_bytes(), "число записей");
    // Первая запись: tag LE | type | count LE | значения.
    assert_eq!(&blob[12..16], 0x1_0001_u32.to_le_bytes());
    assert_eq!(blob[16], 0, "тип byte");
    assert_eq!(&blob[17..21], 3_u32.to_le_bytes());
    assert_eq!(&blob[21..24], [7, 8, 9]);
}

#[test]
fn empty_blob_is_valid_and_has_no_entries() {
    let mut out = Vec::new();
    let size = BlobWriter::begin(&mut out).finish();
    assert_eq!(size, BLOB_HEADER_BYTES);
    let parsed = RawMetadataBlob::parse(&out).expect("заголовок");
    assert_eq!(parsed.entries().count(), 0);
}

#[test]
fn writer_appends_after_existing_bytes_and_reports_its_own_size() {
    let mut out = vec![0xAA, 0xBB];
    let mut writer = BlobWriter::begin(&mut out);
    assert_eq!(writer.start_offset(), 2);
    writer.push_entry(1, EntryType::Byte, 1, &[5]).expect("запись");
    let written = writer.finish();
    assert_eq!(&out[..2], [0xAA, 0xBB], "чужие байты не тронуты");
    assert_eq!(written, out.len() - 2);
    let parsed = RawMetadataBlob::parse(&out[2..]).expect("капля после чужих байт");
    assert_eq!(parsed.declared_entries(), 1);
    assert_eq!(parsed.entries().count(), 1);
}

#[test]
fn writer_rejects_payload_of_the_wrong_size_and_leaves_the_buffer_untouched() {
    let mut out = Vec::new();
    let mut writer = BlobWriter::begin(&mut out);
    let before = writer.start_offset();
    let error = writer
        .push_entry(9, EntryType::Int32, 2, &[0; 7])
        .expect_err("7 байт вместо 8");
    assert_eq!(
        error,
        BlobBuildError::PayloadSizeMismatch {
            tag: 9,
            kind: EntryType::Int32,
            count: 2,
            expected_bytes: 8,
            actual_bytes: 7,
        }
    );
    assert_eq!(writer.entry_count(), 0, "неудачная запись не считается");
    writer.finish();
    assert_eq!(out.len(), before + BLOB_HEADER_BYTES, "в буфере только заголовок");
}

#[test]
fn find_returns_the_entry_and_none_for_an_absent_tag() {
    let blob = sample_blob();
    let parsed = RawMetadataBlob::parse(&blob).expect("заголовок");
    let found = parsed.find(0x1_0004).expect("разбор").expect("запись есть");
    assert_eq!(found.kind, EntryType::Int64);
    assert_eq!(parsed.find(0xDEAD).expect("разбор"), None);
}

#[test]
fn truncated_header_names_how_many_bytes_there_were() {
    let error = RawMetadataBlob::parse(b"FCM").expect_err("короткая капля");
    assert_eq!(error, BlobError::HeaderTruncated { available: 3 });
}

#[test]
fn wrong_magic_version_and_reserved_bytes_are_rejected() {
    let mut blob = sample_blob();
    blob[0] = b'X';
    assert!(matches!(RawMetadataBlob::parse(&blob), Err(BlobError::BadMagic { .. })));

    let mut blob = sample_blob();
    blob[4] = 2;
    assert_eq!(
        RawMetadataBlob::parse(&blob).expect_err("версия"),
        BlobError::UnsupportedVersion { found: 2 }
    );

    let mut blob = sample_blob();
    blob[6] = 1;
    assert_eq!(
        RawMetadataBlob::parse(&blob).expect_err("резерв"),
        BlobError::ReservedNotZero { found: [0, 1, 0] }
    );
}

#[test]
fn blob_cut_inside_payload_reports_entry_and_offset() {
    let blob = sample_blob();
    // Обрезаем посреди значений второй записи (int32 × 2): заголовок первой записи 12..21, значения 21..24,
    // заголовок второй 24..33, её значения 33..41.
    let cut = &blob[..36];
    let parsed = RawMetadataBlob::parse(cut).expect("заголовок цел");
    let mut entries = parsed.entries();
    assert!(entries.next().expect("первая").is_ok());
    assert_eq!(
        entries.next().expect("вторая").expect_err("обрыв"),
        BlobError::PayloadTruncated {
            entry_index: 1,
            tag: 0x1_0002,
            offset: 33,
            needed: 8,
            available: 3,
        }
    );
    assert!(entries.next().is_none(), "после ошибки итератор закончен");
}

#[test]
fn blob_cut_inside_entry_header_reports_the_offset() {
    let blob = sample_blob();
    let cut = &blob[..28]; // заголовок второй записи начинается на 24 и обрывается.
    let parsed = RawMetadataBlob::parse(cut).expect("заголовок цел");
    let error = parsed.entries().find_map(Result::err).expect("обрыв");
    assert_eq!(
        error,
        BlobError::EntryHeaderTruncated {
            entry_index: 1,
            offset: 24,
            needed: ENTRY_HEADER_BYTES,
            available: 4,
        }
    );
}

#[test]
fn declared_entry_count_larger_than_the_data_is_an_error() {
    let mut blob = sample_blob();
    blob[8..12].copy_from_slice(&8_u32.to_le_bytes());
    let parsed = RawMetadataBlob::parse(&blob).expect("заголовок");
    let error = parsed.entries().find_map(Result::err).expect("восьмой записи нет");
    assert!(
        matches!(error, BlobError::EntryHeaderTruncated { entry_index: 7, .. }),
        "{error}"
    );
}

#[test]
fn trailing_bytes_after_declared_entries_are_an_error() {
    let mut blob = sample_blob();
    let clean_len = blob.len();
    blob.extend_from_slice(&[1, 2, 3]);
    let parsed = RawMetadataBlob::parse(&blob).expect("заголовок");
    let error = parsed.entries().find_map(Result::err).expect("лишние байты");
    assert_eq!(
        error,
        BlobError::TrailingBytes {
            declared: 7,
            offset: clean_len,
        }
    );
}

#[test]
fn unknown_entry_type_is_an_error_with_tag_and_offset() {
    let mut blob = sample_blob();
    blob[16] = 9; // тип первой записи
    let parsed = RawMetadataBlob::parse(&blob).expect("заголовок");
    let error = parsed.entries().next().expect("запись").expect_err("тип 9");
    assert_eq!(
        error,
        BlobError::UnknownType {
            entry_index: 0,
            tag: 0x1_0001,
            code: 9,
            offset: 16,
        }
    );
}

#[test]
fn huge_declared_count_does_not_overflow_or_allocate() {
    let mut out = Vec::new();
    let mut writer = BlobWriter::begin(&mut out);
    writer.push_entry(1, EntryType::Byte, 1, &[0]).expect("запись");
    writer.finish();
    // Портим count первой записи на u32::MAX: 8 × 4 ГБ не должно ни переполнить счёт, ни паниковать.
    out[17..21].copy_from_slice(&u32::MAX.to_le_bytes());
    out[16] = EntryType::Rational.code();
    let parsed = RawMetadataBlob::parse(&out).expect("заголовок");
    let error = parsed.entries().next().expect("запись").expect_err("значений нет");
    assert!(
        matches!(
            error,
            BlobError::PayloadTruncated { .. } | BlobError::PayloadSizeOverflow { .. }
        ),
        "{error}"
    );
}

#[test]
fn entry_type_codes_match_the_platform_codes_and_roundtrip() {
    // Коды ACAMERA_TYPE_*: byte 0, int32 1, float 2, int64 3, double 4, rational 5.
    let all = [
        (EntryType::Byte, 0, 1),
        (EntryType::Int32, 1, 4),
        (EntryType::Float, 2, 4),
        (EntryType::Int64, 3, 8),
        (EntryType::Double, 4, 8),
        (EntryType::Rational, 5, 8),
    ];
    for (kind, code, size) in all {
        assert_eq!(kind.code(), code);
        assert_eq!(kind.element_bytes(), size);
        assert_eq!(EntryType::from_code(code), Some(kind));
    }
    assert_eq!(EntryType::from_code(6), None);
}

/// Подставная ручка ответа: пишет заранее заданную каплю (так её будет использовать рекордер).
struct FixedResult(Vec<u8>);

impl FullCaptureResult for FixedResult {
    fn write_blob(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.0);
    }
}

#[test]
fn full_capture_result_handle_writes_its_blob_from_another_thread() {
    let handle: FullCaptureResultHandle = Arc::new(FixedResult(sample_blob()));
    let writer_thread = std::thread::spawn({
        let handle = Arc::clone(&handle);
        move || {
            let mut out = Vec::new();
            handle.write_blob(&mut out);
            out
        }
    });
    let written = writer_thread.join().expect("поток записи");
    assert_eq!(written, sample_blob());
}

#[test]
fn description_errors_name_the_camera() {
    let camera = CameraId::new("3").expect("id");
    let unknown = DescriptionError::UnknownCamera { camera: camera.clone() };
    assert!(unknown.to_string().contains('3'));
    let unavailable = DescriptionError::Unavailable {
        camera,
        reason: "менеджер недоступен".to_owned(),
    };
    assert!(unavailable.to_string().contains("менеджер недоступен"));
}
