//! E10 для слоёв `exposure` и `white` (flight-recorder 05): журнал только наблюдает. Один и тот же сценарий на настоящем
//! `VulkanDisplayBackend` (RADV, headless) прогоняется трижды — без журнала, с журналом только в основе и с журналом со
//! всеми слоями продукта — и на КАЖДОМ кадре сравнивается бит в бит:
//! * картинка видоискателя (хеш всех пикселей), экспозиция, стоявшая на кадре;
//! * последовательность предложений движку (поколение и цель) — ящик предложений читается после каждого кадра;
//! * применённое и целевое белое, ход перехода, поколение указания;
//! * счётчики AE (все одиннадцать исходов замера и опубликованные предложения) и расписание статистики.
//!
//! Сценарий задевает всё, что умеет писать журнал: ступенька света, тап, смена частоты замера, кадры без пары, плавная
//! смена белой, замок. Прогон без журнала повторяется: если он не равен сам себе, стенд недетерминирован, и сравнение
//! ничего не доказывало бы. Стенд не проходит вхолостую: во включённом прогоне проверяется, что записи слоёв были.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod ae_rig;
mod awb_support;
mod flight_journal_rig;
mod support;
mod vulkan_support;
mod white_engine;

use std::num::NonZeroU32;
use std::time::Duration;

use ae_rig::{AeRig, DARK_START_PRODUCT, RigSetup, RigStream, SCENE_SCALE, SceneLayout, TILE_COUNT, rig_journaled};
use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::three_a::{AeAfLock, MeteringRegion, PointRequestId, SensorPoint};
use camera_contract::white::{WhiteDirective, WhiteTransition};
use flight_journal_rig::{JournalFile, JournalProbe};
use frame_journal::{JournalLayer, JournalSink, LayerSet};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::AutoExposureConfig;
use render_loop::viewfinder::{AutoExposureCounters, StatisticsDiagnostics, ViewfinderCommand};
use vulkan_support::held_white;

/// Белая кадра: применённая и целевая (биты температуры и Duv), переход идёт, поколение указания.
#[derive(Debug, Clone, PartialEq)]
struct WhiteFacts {
    applied: Option<(u64, u64)>,
    target: Option<(u64, u64)>,
    transition_active: bool,
    directive_generation: Option<u64>,
}

/// Всё, что наблюдается снаружи на одном кадре.
#[derive(Debug, Clone, PartialEq)]
struct FrameFacts {
    picture: u64,
    sensor_product_bits: u64,
    /// Последнее предложение в ящике: поколение и цель (биты `f64`).
    proposal: Option<(u64, u64)>,
    white: WhiteFacts,
    counters: AutoExposureCounters,
    schedule: Option<StatisticsDiagnostics>,
}

/// Хеш FNV-1a 64 бита по словам.
fn fnv1a(words: impl IntoIterator<Item = u32>) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for word in words {
        for byte in word.to_le_bytes() {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    hash
}

fn facts_of(rig: &mut AeRig) -> FrameFacts {
    let image = rig
        .backend
        .read_viewfinder_image()
        .expect("readback")
        .expect("изображение видоискателя есть");
    let picture = fnv1a(
        [image.width, image.height].into_iter().chain(
            image
                .pixels
                .iter()
                .flat_map(|pixel| [pixel[0].to_bits(), pixel[1].to_bits(), pixel[2].to_bits()]),
        ),
    );
    let proposal = rig
        .proposals
        .latest()
        .map(|(generation, proposal)| (generation.0, proposal.target.seconds_iso().to_bits()));
    let sensor_product_bits = rig.history.last().map_or(0, |shot| shot.sensor_product.to_bits());
    let viewfinder = rig.viewfinder();
    let reading = |reading: Option<render_loop::viewfinder::WhiteReading>| {
        reading.map(|reading| (reading.temperature_kelvin.to_bits(), reading.duv.to_bits()))
    };
    let white = &viewfinder.white_balance;
    FrameFacts {
        picture,
        sensor_product_bits,
        proposal,
        white: WhiteFacts {
            applied: reading(white.applied_white),
            target: reading(white.target_white),
            transition_active: white.transition_active,
            directive_generation: white.directive_generation,
        },
        counters: viewfinder.auto_exposure.expect("AE включён").counters,
        schedule: viewfinder.statistics,
    }
}

fn directive(kelvin: f64, transition: WhiteTransition) -> WhiteDirective {
    WhiteDirective {
        white: WhiteBalanceSetting {
            temperature: ColorTemperature::from_kelvin(kelvin).expect("температура"),
            tint: Tint::NEUTRAL,
        },
        transition,
        request: None,
        from_answer: None,
    }
}

/// Сценарий: каждый кадр возвращает факты.
fn play(sink: JournalSink) -> Option<Vec<FrameFacts>> {
    let links = held_white(2800.0);
    let (mut rig, journal) = rig_journaled(
        RigSetup {
            auto_exposure: Some(AutoExposureConfig::default()),
            white_balance: Some(links.clone()),
            scene: "checker_bb2800",
            start_product: DARK_START_PRODUCT,
            scene_scale: SCENE_SCALE,
            allow_clipping: false,
            layout: SceneLayout::PerTile(
                (0..TILE_COUNT)
                    .map(|index| 0.25 + 0.7 * ((index * 37) % 101) as f64 / 100.0)
                    .collect(),
            ),
            stream: RigStream::Reference,
        },
        sink,
    )?;
    let mut facts = Vec::new();
    let mut run = |rig: &mut AeRig, frames: usize, paired: bool| {
        for _ in 0..frames {
            rig.step_with(paired);
            facts.push(facts_of(rig));
        }
    };
    run(&mut rig, 25, true);
    rig.light *= 4.0;
    run(&mut rig, 15, true);
    rig.tap(
        MeteringRegion::new(SensorPoint::new(0.7, 0.4).expect("точка"), 0.1).expect("регион"),
        PointRequestId(3),
    );
    run(&mut rig, 15, true);
    rig.backend
        .apply_viewfinder_command(ViewfinderCommand::SetStatisticsPeriod(
            NonZeroU32::new(1).expect("период"),
        ));
    run(&mut rig, 10, true);
    run(&mut rig, 2, false);
    rig.backend
        .apply_viewfinder_command(ViewfinderCommand::SetStatisticsPeriod(
            NonZeroU32::new(15).expect("период"),
        ));
    run(&mut rig, 10, true);
    links
        .directives
        .publish(directive(6500.0, WhiteTransition::Over(Duration::from_millis(300))));
    run(&mut rig, 25, true);
    rig.set_lock(AeAfLock::Locked);
    run(&mut rig, 10, true);
    rig.finish(&journal);
    Some(facts)
}

fn first_difference(reference: &[FrameFacts], other: &[FrameFacts]) -> Option<String> {
    if reference.len() != other.len() {
        return Some(format!("число кадров: {} против {}", reference.len(), other.len()));
    }
    (0..reference.len())
        .find(|index| reference[*index] != other[*index])
        .map(|index| format!("кадр {index}: {:?} против {:?}", reference[index], other[index]))
}

#[test]
fn the_journal_changes_nothing_the_camera_does_whatever_layers_are_on() {
    let Some(reference) = play(JournalSink::disabled()) else {
        return;
    };
    let repeat = play(JournalSink::disabled()).expect("GPU есть");
    assert_eq!(
        first_difference(&reference, &repeat),
        None,
        "прогон без журнала не равен сам себе: стенд недетерминирован, сравнение бессмысленно"
    );

    // Только основа: журнал включён, слоёв нет.
    let base = JournalProbe::recording("exposure-isolation-base");
    let with_base = play(base.sink()).expect("GPU есть");
    let base_file = base.finish();
    assert_eq!(
        first_difference(&reference, &with_base),
        None,
        "журнал с основой изменил поведение"
    );
    assert!(
        base_file.of_kind("ae_frame").is_empty(),
        "слоёв нет — записей слоёв нет"
    );

    // Все слои продукта.
    let all = JournalProbe::recording_with_layers(
        "exposure-isolation-all",
        JournalLayer::PRODUCT
            .iter()
            .fold(LayerSet::empty(), |set, layer| set.with(*layer)),
        8,
    );
    let with_layers = play(all.sink()).expect("GPU есть");
    let file: JournalFile = all.finish();
    assert_eq!(
        first_difference(&reference, &with_layers),
        None,
        "журнал со слоями изменил поведение"
    );

    // Стенд не прошёл вхолостую: записи слоёв были и сходятся со счётчиками последнего кадра.
    let last = with_layers.last().expect("кадры");
    assert_eq!(file.records_lost, 0);
    assert_eq!(
        file.of_kind("ae_frame").len(),
        with_layers.len(),
        "запись на каждый кадр обработки"
    );
    assert_eq!(file.of_kind("white_frame").len(), with_layers.len());
    let accepted = file
        .of_kind("ae_metering")
        .iter()
        .filter(|record| record["verdict"] == "accepted")
        .count() as u64;
    assert_eq!(accepted, last.counters.accepted);
    assert!(!file.actions("metering_period").is_empty());
    let proposals = file
        .of_kind("ae_frame")
        .iter()
        .filter(|record| record.get("proposal").is_some())
        .count() as u64;
    assert_eq!(proposals, last.counters.proposals_published);
    assert!(
        file.of_kind("shader_summary")
            .iter()
            .any(|record| record["stage"] == "ae_tiles"),
        "плитки автоматики записаны"
    );
}
