use super::*;

const RAW10_CODE: u32 = 0x25;
const RAW16_CODE: u32 = 0x20;

fn description(format_code: u32, width: u32, height: u32, stride: u32) -> BufferDescription {
    BufferDescription {
        format_code,
        width,
        height,
        stride,
        usage: tags::USAGE_GPU_SAMPLED_IMAGE | tags::USAGE_CPU_READ_RARELY,
    }
}

#[test]
fn raw10_stride_is_already_in_bytes_and_length_matches_measured_frame() {
    // Замер на телефоне: 4096×3072, шаг 5120 Б, кадр 15 728 640 Б.
    let layout = CpuFrameLayout::from_description(&description(RAW10_CODE, 4096, 3072, 5120)).expect("раскладка");
    assert_eq!(layout.format(), RawFormat::Raw10);
    assert_eq!(layout.row_stride_bytes(), 5120);
    assert_eq!(layout.byte_len(), 15_728_640);
    assert_eq!((layout.width(), layout.height()), (4096, 3072));
}

#[test]
fn raw10_wide_sensor_with_padding_uses_stride_not_width() {
    // Ширик 4000 px: строка 5000 Б, шаг 5040 Б, кадр 15 120 000 Б.
    let layout = CpuFrameLayout::from_description(&description(RAW10_CODE, 4000, 3000, 5040)).expect("раскладка");
    assert_eq!(layout.row_stride_bytes(), 5040);
    assert_eq!(layout.byte_len(), 15_120_000);
}

#[test]
fn raw16_stride_is_in_pixels_and_doubles_into_bytes() {
    let layout = CpuFrameLayout::from_description(&description(RAW16_CODE, 4000, 3000, 4032)).expect("раскладка");
    assert_eq!(layout.format(), RawFormat::Raw16);
    assert_eq!(layout.row_stride_bytes(), 8064);
    assert_eq!(layout.byte_len(), 8064 * 3000);
}

#[test]
fn stride_smaller_than_row_is_rejected_for_both_formats() {
    // RAW10: строка 5000 Б, а шаг 4999 — короче.
    assert_eq!(
        CpuFrameLayout::from_description(&description(RAW10_CODE, 4000, 3000, 4999)),
        Err(CpuFrameReadError::StrideTooSmall {
            row_stride_bytes: 4999,
            min_row_bytes: 5000
        })
    );
    // RAW16: 4000 px = 8000 Б, шаг 3999 px = 7998 Б.
    assert_eq!(
        CpuFrameLayout::from_description(&description(RAW16_CODE, 4000, 3000, 3999)),
        Err(CpuFrameReadError::StrideTooSmall {
            row_stride_bytes: 7998,
            min_row_bytes: 8000
        })
    );
}

#[test]
fn raw10_row_with_width_not_multiple_of_four_rounds_up() {
    // 5 px × 10 бит = 50 бит → 7 байт.
    assert!(CpuFrameLayout::from_description(&description(RAW10_CODE, 5, 2, 7)).is_ok());
    assert!(matches!(
        CpuFrameLayout::from_description(&description(RAW10_CODE, 5, 2, 6)),
        Err(CpuFrameReadError::StrideTooSmall { min_row_bytes: 7, .. })
    ));
}

#[test]
fn unknown_format_and_empty_frame_are_named() {
    // 0x23 — YUV_420_888.
    assert_eq!(
        CpuFrameLayout::from_description(&description(0x23, 100, 100, 100)),
        Err(CpuFrameReadError::UnsupportedFormat { format_code: 0x23 })
    );
    assert_eq!(
        CpuFrameLayout::from_description(&description(RAW10_CODE, 0, 100, 100)),
        Err(CpuFrameReadError::EmptyFrame { width: 0, height: 100 })
    );
    assert_eq!(
        CpuFrameLayout::from_description(&description(RAW16_CODE, 100, 0, 100)),
        Err(CpuFrameReadError::EmptyFrame { width: 100, height: 0 })
    );
}

#[test]
fn buffer_without_cpu_read_usage_is_a_distinct_error() {
    let mut gpu_only = description(RAW10_CODE, 4096, 3072, 5120);
    gpu_only.usage = tags::USAGE_GPU_SAMPLED_IMAGE;
    assert_eq!(
        CpuFrameLayout::from_description(&gpu_only),
        Err(CpuFrameReadError::NoCpuReadUsage {
            buffer_usage: tags::USAGE_GPU_SAMPLED_IMAGE
        })
    );
}

#[test]
fn size_overflow_is_reported_instead_of_wrapping() {
    // Шаг ≈ 8,6·10⁹ Б × высота ≈ 4,3·10⁹ строк ≈ 3,7·10¹⁹ > u64::MAX: на 64-битной цели это переполнение.
    let result = CpuFrameLayout::from_description(&description(RAW16_CODE, 16, u32::MAX, u32::MAX));
    assert!(
        matches!(result, Err(CpuFrameReadError::SizeOverflow { .. })),
        "получено {result:?}"
    );
}

#[test]
fn lock_status_einval_is_distinguished_from_other_failures() {
    assert_eq!(classify_lock_status(-libc::EINVAL), CpuFrameReadError::LockRejected);
    assert_eq!(
        classify_lock_status(-libc::ENOMEM),
        CpuFrameReadError::LockFailed { status: -libc::ENOMEM }
    );
    assert_eq!(classify_lock_status(-1), CpuFrameReadError::LockFailed { status: -1 });
}
