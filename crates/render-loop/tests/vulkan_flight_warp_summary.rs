//! Одна сводка хвоста — две записи журнала (flight-recorder, сессия 03) на настоящем `VulkanDisplayBackend` (RADV,
//! headless): `video_tail` слоя `processing_zoom` и `video_warp` слоя `stabilization`. Что доказывается:
//! * каждая запись пишется только при своём слое; при одном слое `stabilization` двойник хвоста тоже строится и собирается;
//! * числа `video_tail` не зависят от того, включён ли второй слой; `edge_px` у обеих записей кадра один и тот же;
//! * у хвоста без варпа (`ha`) записи `video_warp` нет;
//! * сетка кропа цифрового зума — сама себе «неподвижная камера»: сдвиг 0, края нет, запас до края пересчитан в пиксели
//!   сенсора шагом уменьшенной плоскости (реальная сетка `video-stabilization` через `convert_warp_grid`);
//! * оба слоя выключены — двойников нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod flight_journal_rig;
mod flight_summary_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::collections::BTreeSet;

use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::{Geometry, Scene, SummaryStand, VIDEO_EXTENT, summaries_of_stage, unsigned};
use frame_journal::{JournalLayer, LayerSet};
use viewfinder_rig::CellValues;

/// Имена семи полей записи `video_tail` (внешний контракт записи).
const TAIL_FIELDS: [&str; 7] = [
    "clipped_px",
    "crushed_px",
    "over_range_px",
    "out_of_gamut_px",
    "luma_q1023_sum",
    "high_lut_weight_q255_sum",
    "edge_px",
];

fn zoom_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::ProcessingZoom)
}

fn mid_grey() -> CellValues {
    CellValues {
        red: 300,
        green: 300,
        blue: 300,
    }
}

fn step_keys(file: &JournalFile, kind: &str) -> BTreeSet<(u64, i64)> {
    file.of_kind(kind)
        .into_iter()
        .map(|record| (unsigned(record, "seq"), JournalFile::int(record, "sensor_ns")))
        .collect()
}

// ---- 9. один проход хвоста — две записи: `video_tail` (processing_zoom) и `video_warp` (stabilization) ----

/// Имена пяти полей записи `video_warp` (внешний контракт записи; словарь `isp-vulkan` здесь продублирован).
const WARP_FIELDS: [&str; 5] = [
    "edge_px",
    "edge_margin_q4_min",
    "edge_overrun_q4_max",
    "still_shift_q4_max",
    "still_shift_q4_sum",
];

fn stabilization_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::Stabilization)
}

/// Записывает `FRAMES` кадров стенда с включёнными слоями `layers`; возвращает файл журнала и признак «двойники
/// построены». `None` — GPU пропущен.
fn record_frames_with_layers(
    label: &str,
    layers: LayerSet,
    geometry: Geometry,
    frames: usize,
) -> Option<(JournalFile, bool)> {
    let probe = JournalProbe::recording_with_layers(label, layers, 4);
    let mut stand = SummaryStand::start_with_geometry(probe.sink(), vec![Scene::flat(mid_grey())], |_| 0, geometry)?;
    stand.deliver_frames(frames);
    let has_twins = stand.backend.video_chain_has_tail_summary();
    stand.finish();
    Some((probe.finish(), has_twins))
}

/// Геометрия, при которой варпа нет: сенсор равен выходу, кроп ровно по центру 1:1 (хвост `ha`).
const UNWARPED: Geometry = Geometry {
    sensor: camera_contract::geometry::PixelSize::new(1280, 720),
    extent: VIDEO_EXTENT,
};

#[test]
fn one_tail_pass_gives_a_video_tail_record_for_zoom_and_a_video_warp_record_for_stabilization() {
    const FRAMES: usize = 6;
    let Some((zoom_only, zoom_twins)) =
        record_frames_with_layers("warp-split-zoom", zoom_layer(), Geometry::DEFAULT, FRAMES)
    else {
        return;
    };
    let Some((both, both_twins)) = record_frames_with_layers(
        "warp-split-both",
        zoom_layer().with(JournalLayer::Stabilization),
        Geometry::DEFAULT,
        FRAMES,
    ) else {
        return;
    };
    assert!(zoom_twins && both_twins, "двойники построены");

    // Только `processing_zoom`: ровно прежняя запись — `video_tail` с семью полями, записи `video_warp` нет.
    let zoom_tail = summaries_of_stage(&zoom_only, "video_tail");
    assert_eq!(zoom_tail.len(), FRAMES);
    assert!(
        summaries_of_stage(&zoom_only, "video_warp").is_empty(),
        "слой стабилизации выключен"
    );
    for summary in &zoom_tail {
        let fields: Vec<_> = summary.record["zones"]
            .as_object()
            .expect("зоны")
            .keys()
            .cloned()
            .collect();
        let mut expected: Vec<_> = TAIL_FIELDS.iter().map(|name| (*name).to_owned()).collect();
        let mut actual = fields;
        expected.sort();
        actual.sort();
        assert_eq!(
            actual, expected,
            "поля video_tail не изменились (ровно семь прежних): {}",
            summary.record
        );
    }

    // Оба слоя: по ОБЕИМ записям на каждый кадр, с теми же ключами; цвета `video_tail` те же, что без второго слоя.
    let both_tail = summaries_of_stage(&both, "video_tail");
    let both_warp = summaries_of_stage(&both, "video_warp");
    assert_eq!((both_tail.len(), both_warp.len()), (FRAMES, FRAMES));
    let tail_keys: BTreeSet<_> = both_tail
        .iter()
        .map(|summary| (summary.seq, summary.sensor_ns))
        .collect();
    let warp_keys: BTreeSet<_> = both_warp
        .iter()
        .map(|summary| (summary.seq, summary.sensor_ns))
        .collect();
    assert_eq!(tail_keys, warp_keys, "обе записи описывают одни и те же кадры");
    assert_eq!(tail_keys, step_keys(&both, "video_step"), "и это кадры шагов");
    for (tail, zoom_tail) in both_tail.iter().zip(&zoom_tail) {
        for field in TAIL_FIELDS {
            assert_eq!(
                tail.field(field),
                zoom_tail.field(field),
                "поле {field} записи video_tail не зависит от того, включён ли слой стабилизации"
            );
        }
    }
    for warp in &both_warp {
        assert_eq!(warp.record["stage"], "video_warp");
        assert!(
            warp.record["variant"]
                .as_str()
                .is_some_and(|name| name.starts_with("warp_")),
            "{}",
            warp.record
        );
        assert_eq!(warp.record["unit"], "px");
        let zones = warp.record["zones"].as_object().expect("зоны");
        let mut names: Vec<_> = zones.keys().map(String::as_str).collect();
        let mut expected: Vec<_> = WARP_FIELDS.to_vec();
        names.sort_unstable();
        expected.sort_unstable();
        assert_eq!(names, expected, "поля записи video_warp");
        assert_eq!((warp.columns, warp.rows), (4, 4));
        for field in WARP_FIELDS {
            assert_eq!(warp.field(field).len(), 16, "по числу на зону у поля {field}");
        }
        // `edge_px` общее для обеих записей кадра: одно поле шейдера, то же число.
        let tail = both_tail
            .iter()
            .find(|tail| tail.seq == warp.seq)
            .expect("запись video_tail того же кадра");
        assert_eq!(warp.field("edge_px"), tail.field("edge_px"));
        // Поля варпа лежат на своих местах: запас до края — реальные положительные числа в средних зонах, а не копия
        // счётчика `edge_px` (нули), сдвиг у сетки кропа нулевой.
        assert!(
            warp.field("edge_margin_q4_min").iter().any(|&margin| margin > 16),
            "запас до края посчитан: {}",
            warp.record
        );
    }
}

#[test]
fn a_digital_zoom_crop_is_its_own_still_camera_so_the_warp_record_shows_no_shift_and_no_edge() {
    let Some((file, _)) = record_frames_with_layers("warp-zoom-crop", stabilization_layer(), Geometry::DEFAULT, 5)
    else {
        return;
    };
    // Кадр 16:9 из сенсора 4:3 берёт сетка кропа (`WarpGrid::from_crop_rect`): «неподвижная камера» совпадает с ней, а
    // кроп лежит внутри мозаики. Записи едут с реальной сеткой `video-stabilization` через `convert_warp_grid`: если
    // «неподвижная камера» не доехала (или доехала неверной), сдвиг был бы не нулевым, а записи не было бы вовсе.
    let warp = summaries_of_stage(&file, "video_warp");
    assert_eq!(warp.len(), 5);
    for summary in &warp {
        assert!(
            summary.field("still_shift_q4_max").iter().all(|&shift| shift <= 1),
            "{}",
            summary.record
        );
        assert!(
            summary
                .field("still_shift_q4_sum")
                .iter()
                .all(|&sum| sum <= summary.zone_pixels(0, 0)),
            "{}",
            summary.record
        );
        assert!(
            summary.field("edge_px").iter().all(|&count| count == 0),
            "{}",
            summary.record
        );
        assert!(
            summary.field("edge_overrun_q4_max").iter().all(|&overrun| overrun == 0),
            "{}",
            summary.record
        );
        // Поле обработки видео по горизонтали ровно равно кропу: пиксели первого и последнего столбцов выбираются НА
        // границе мозаики (запас 0, но это не край: шум округления `f32` не должен делать из них `edge_px` — проверено
        // выше `edge_px == 0`). Средние столбцы зон от границы далеко.
        let margins = summary.field("edge_margin_q4_min");
        for row in 0..4 {
            let at = |column: usize| margins[row * 4 + column];
            assert!(
                at(0) <= 4 && at(3) <= 4,
                "крайние столбцы лежат на границе поля: {}",
                summary.record
            );
            assert!(
                at(1) > 16 && at(2) > 16,
                "средние столбцы далеко от границы: {}",
                summary.record
            );
        }
        // Поле по вертикали шире кропа на запас стабилизации (16 ячеек ≈ 32 пикселя сенсора, с выравниванием 30..34):
        // верхняя и нижняя строки зон видят этот запас в ПИКСЕЛЯХ СЕНСОРА (четверти: 100..168), хотя плоскость уменьшена в
        // 1,5 раза (шаг 1,5 пикселя сенсора на пиксель плоскости): без пересчёта шагом получилось бы ~90, с обратным — ~60.
        for (row, label) in [(0_usize, "верхняя"), (3, "нижняя")] {
            for column in [1_usize, 2] {
                let margin = margins[row * 4 + column];
                assert!(
                    (100..=168).contains(&margin),
                    "{label} строка, столбец {column}: запас {margin} четвертей пикселя сенсора: {}",
                    summary.record
                );
            }
        }
    }
    assert!(
        summaries_of_stage(&file, "video_tail").is_empty(),
        "слой «Обработка и зум» выключен"
    );
}

#[test]
fn stabilization_alone_builds_the_twin_and_writes_only_the_warp_record() {
    let Some((file, has_twins)) =
        record_frames_with_layers("warp-stabilization-only", stabilization_layer(), Geometry::DEFAULT, 4)
    else {
        return;
    };
    assert!(has_twins, "один слой стабилизации строит двойник хвоста");
    assert_eq!(summaries_of_stage(&file, "video_warp").len(), 4);
    assert!(
        summaries_of_stage(&file, "video_tail").is_empty(),
        "video_tail пишется только при слое processing_zoom"
    );
    // Уровни (`front_levels`) — тоже слой «Обработка и зум»: без него их нет.
    assert!(summaries_of_stage(&file, "front_levels").is_empty());
    assert!(file.events("shader_summary_unavailable").is_empty());
}

#[test]
fn a_tail_without_warp_has_no_warp_record_even_with_the_stabilization_layer_on() {
    let Some((file, has_twins)) = record_frames_with_layers(
        "warp-unwarped",
        zoom_layer().with(JournalLayer::Stabilization),
        UNWARPED,
        4,
    ) else {
        return;
    };
    assert!(has_twins);
    let tail = summaries_of_stage(&file, "video_tail");
    assert_eq!(tail.len(), 4);
    assert!(
        tail.iter().all(|summary| summary.record["variant"]
            .as_str()
            .is_some_and(|name| name.starts_with("ha_"))),
        "геометрия стенда без варпа: хвост `ha`"
    );
    assert!(
        summaries_of_stage(&file, "video_warp").is_empty(),
        "у хвоста без варпа записи video_warp нет"
    );
}

#[test]
fn with_both_layers_off_the_twin_is_not_built() {
    let probe = JournalProbe::recording("warp-layers-off");
    let Some(mut stand) = SummaryStand::start(probe.sink(), vec![Scene::flat(mid_grey())], |_| 0) else {
        return;
    };
    stand.deliver_frames(3);
    assert!(
        !stand.backend.video_chain_has_tail_summary(),
        "ни одного слоя сводок: двойников нет"
    );
    stand.finish();
    let file = probe.finish();
    assert!(file.of_kind("shader_summary").is_empty());
}
