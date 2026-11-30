use camera_contract::geometry::PixelSize;

use super::*;

fn rect(left: u32, top: u32, width: u32, height: u32) -> PixelRect {
    PixelRect {
        left,
        top,
        size: PixelSize::new(width, height),
    }
}

/// Читает окно `width × height` из среза с шагом `stride` (как его прочтёт пирамида).
fn read_window(samples: &[u16], stride: usize, width: usize, height: usize) -> Vec<u16> {
    (0..height)
        .flat_map(|row| samples[row * stride..row * stride + width].to_vec())
        .collect()
}

#[test]
fn window_is_read_from_the_right_place_of_the_region() {
    // Область 4×3 со значениями «номер пикселя»; окно 2×2 с отступом (1, 1) — пиксели 5,6,9,10.
    let samples: Vec<u16> = (0..12).collect();
    let window = window_samples(&samples, rect(0, 0, 4, 3), rect(1, 1, 2, 2));
    assert_eq!(read_window(window, 4, 2, 2), vec![5, 6, 9, 10]);
}

#[test]
fn window_offsets_are_relative_to_the_region_origin() {
    let samples: Vec<u16> = (0..16).collect();
    let window = window_samples(&samples, rect(10, 20, 4, 4), rect(12, 21, 2, 2));
    assert_eq!(read_window(window, 4, 2, 2), vec![6, 7, 10, 11]);
}

#[test]
fn a_window_outside_the_region_reads_nothing_instead_of_foreign_samples() {
    let samples: Vec<u16> = (0..16).collect();
    assert!(window_samples(&samples, rect(10, 20, 4, 4), rect(8, 21, 2, 2)).is_empty());
}
