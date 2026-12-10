//! RADV-тесты двухслойного GPU-компоновщика [`PipCompositor`] (`Dual-Cam`, сессия `video 09`).
//!
//! Проверяют:
//! 1. Композицию основного слоя (`MODE_QUADRANTS`) и скруглённого окошка PiP (`MODE_GRADIENT`):
//!    скруглённые углы не затирают фон, внутренняя светлая рамка и мягкая тень видны,
//!    цвета внутри PiP и снаружи соответствуют источникам.
//! 2. Перемещение, изменение размера и свап слоёв `base ↔ pip` без пересборки пайплайна.
//! 3. Избирательное мягкое размытие только основного слоя (`base.blur_radius_px`) при чётком PiP.
//! 4. Отсутствие утечек объектов Vulkan и ошибок validation (`VVL = 0/0`).

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение — сигнал провала проверки"
)]

mod common;
mod compute_kit_rig;

use ash::vk;
use common::{assert_no_validation_errors, gpu_context_or_skip};
use compute_kit_rig::{MODE_GRADIENT, MODE_QUADRANTS, PatternRig, storage_image};
use gpu_vulkan::compositor::{BackgroundColor, CompositeViewOptions, LogicalRect};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::offscreen::OffscreenTarget;
use gpu_vulkan::pip_compositor::{PipCardStyle, PipCompositeRequest, PipCompositor, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{StorageFormatPolicy, StorageImagePreviousUse};
use gpu_vulkan::test_pattern::SurfaceTransform;

#[test]
fn pip_compositor_renders_rounded_card_moves_resizes_swaps_and_selectively_blurs() {
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    {
        let (w, h) = (64_u32, 64_u32);
        let extent = vk::Extent2D { width: w, height: h };

        let rear_img = storage_image(&context, w, h, StorageFormatPolicy::PreferTenBitUnorm);
        let mut rear_rig = PatternRig::new(&context, rear_img.format(), MODE_QUADRANTS);
        rear_rig.bind(0, &rear_img);
        run_one_shot_blocking(&context, |cb| {
            rear_rig.record(
                cb,
                0,
                &rear_img,
                StorageImagePreviousUse::NotUsedYet,
                ConsumerStage::Fragment,
            )
        })
        .unwrap();

        let front_img = storage_image(&context, w, h, StorageFormatPolicy::PreferTenBitUnorm);
        let mut front_rig = PatternRig::new(&context, front_img.format(), MODE_GRADIENT);
        front_rig.bind(0, &front_img);
        run_one_shot_blocking(&context, |cb| {
            front_rig.record(
                cb,
                0,
                &front_img,
                StorageImagePreviousUse::NotUsedYet,
                ConsumerStage::Fragment,
            )
        })
        .unwrap();

        let mut compositor = PipCompositor::new(&context, OffscreenTarget::FORMAT, 2).unwrap();
        let full_window = SourceWindow::full(extent);

        // 1. Правое верхнее скруглённое окошко (36, 8, 24, 28) поверх квадрантов.
        let card1 = PipCardStyle {
            rect: LogicalRect {
                x: 36,
                y: 8,
                width: 24,
                height: 28,
            },
            corner_radius_px: 6.0,
            border_width_px: 2.0,
            border_color: [1.0, 1.0, 1.0, 0.85],
            shadow_offset_px: [0.0, 3.0],
            shadow_spread_px: 5.0,
            shadow_alpha: 0.55,
        };
        let mut target1 = OffscreenTarget::new(&context, w, h).unwrap();
        target1
            .render(|cb, pt| {
                compositor.record(
                    cb,
                    pt,
                    &PipCompositeRequest {
                        transform: SurfaceTransform::Identity,
                        destination: LogicalRect::covering(extent),
                        background: BackgroundColor::BLACK,
                        frame_slot: 0,
                        base: PipLayerSource {
                            image: rear_img.sampled_view(),
                            window: full_window,
                            blur_radius_px: 0.0,
                        },
                        pip: PipLayerSource {
                            image: front_img.sampled_view(),
                            window: full_window,
                            blur_radius_px: 0.0,
                        },
                        pip_card: card1,
                        view: CompositeViewOptions::PASSTHROUGH,
                    },
                )
            })
            .unwrap();
        let frame1 = target1.readback().unwrap();
        compositor.release_slot_after_fence(0).unwrap();

        // Снаружи слева-сверху — чистый красный квадрант фона.
        let tl = frame1.pixel(10, 10).unwrap();
        assert!(
            tl[0] > 240 && tl[1] < 15 && tl[2] < 15,
            "верх-лево должен быть красным: {tl:?}"
        );
        // Центр PiP — градиент фронталки (синий канал ~64), а не зелёный квадрант [0,255,0].
        let pip_mid = frame1.pixel(48, 22).unwrap();
        assert!(
            (i32::from(pip_mid[2]) - 64).abs() <= 4,
            "внутри PiP синий должен быть ~64: {pip_mid:?}"
        );
        assert!(
            pip_mid[1] < 200,
            "внутри PiP не должно быть зелёного квадранта: {pip_mid:?}"
        );
        // Срезанный угол (36, 8) вне скругления — остаётся фоновым зелёным (плюс лёгкая тень), но не градиент/рамка.
        let corner_cut = frame1.pixel(36, 8).unwrap();
        assert!(
            corner_cut[1] > corner_cut[0] + 40 && corner_cut[1] > corner_cut[2] + 40,
            "угол карточки должен быть скруглён и оставлять зелёный фон: {corner_cut:?}"
        );
        // Тень снизу под карточкой (48, 38) темнее чистого белого квадранта [255,255,255].
        let shadow_px = frame1.pixel(48, 38).unwrap();
        assert!(shadow_px[0] < 230, "под карточкой должна быть тень: {shadow_px:?}");

        // 2. Перемещение и уменьшение карточки в левый низ (6, 38, 20, 20) — без пересборки пайплайна.
        let card2 = PipCardStyle::ios_default(LogicalRect {
            x: 6,
            y: 38,
            width: 20,
            height: 20,
        });
        let mut target2 = OffscreenTarget::new(&context, w, h).unwrap();
        target2
            .render(|cb, pt| {
                compositor.record(
                    cb,
                    pt,
                    &PipCompositeRequest {
                        transform: SurfaceTransform::Identity,
                        destination: LogicalRect::covering(extent),
                        background: BackgroundColor::BLACK,
                        frame_slot: 1,
                        base: PipLayerSource {
                            image: rear_img.sampled_view(),
                            window: full_window,
                            blur_radius_px: 0.0,
                        },
                        pip: PipLayerSource {
                            image: front_img.sampled_view(),
                            window: full_window,
                            blur_radius_px: 0.0,
                        },
                        pip_card: card2,
                        view: CompositeViewOptions::PASSTHROUGH,
                    },
                )
            })
            .unwrap();
        let frame2 = target2.readback().unwrap();
        compositor.release_slot_after_fence(1).unwrap();

        let old_spot = frame2.pixel(48, 22).unwrap();
        assert!(
            old_spot[1] > 240 && old_spot[0] < 15,
            "старое место справа-сверху должно вернуться к зелёному фону: {old_spot:?}"
        );
        let new_pip_mid = frame2.pixel(16, 48).unwrap();
        assert!(
            (i32::from(new_pip_mid[2]) - 64).abs() <= 4,
            "новое место PiP слева-снизу должно показывать градиент: {new_pip_mid:?}"
        );

        // 3. Свап base ↔ pip + избирательное размытие только фона (имитация 0.6× ↔ 1×).
        let mut target3 = OffscreenTarget::new(&context, w, h).unwrap();
        target3
            .render(|cb, pt| {
                compositor.record(
                    cb,
                    pt,
                    &PipCompositeRequest {
                        transform: SurfaceTransform::Identity,
                        destination: LogicalRect::covering(extent),
                        background: BackgroundColor::BLACK,
                        frame_slot: 0,
                        base: PipLayerSource {
                            image: front_img.sampled_view(),
                            window: full_window,
                            blur_radius_px: 3.0,
                        },
                        pip: PipLayerSource {
                            image: rear_img.sampled_view(),
                            window: full_window,
                            blur_radius_px: 0.0,
                        },
                        pip_card: card2,
                        view: CompositeViewOptions::PASSTHROUGH,
                    },
                )
            })
            .unwrap();
        let frame3 = target3.readback().unwrap();
        compositor.release_slot_after_fence(0).unwrap();

        let swapped_bg = frame3.pixel(10, 10).unwrap();
        assert!(
            (i32::from(swapped_bg[2]) - 64).abs() <= 6,
            "после свапа фон должен стать градиентом фронталки: {swapped_bg:?}"
        );
        // Внутри окошка теперь задние квадранты (при (16, 48) это сине-зелёный/белый центр или правый-верх окошка).
        // Точка (11, 43) попадает в верхне-левую четверть окошка (красный квадрант задней!).
        let swapped_pip_tl = frame3.pixel(11, 43).unwrap();
        assert!(
            swapped_pip_tl[0] > 230 && swapped_pip_tl[1] < 20,
            "после свапа внутри PiP должен быть красный квадрант задней без размытия: {swapped_pip_tl:?}"
        );
    }

    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}

/// Двухслойная композиция не поддерживает поворот показа и говорит об этом ошибкой, а не молча рисует картинку без
/// контр-вращения, которое вызывающий считает применённым. Окно без поворота компонуется как обычно.
#[test]
fn pip_compositor_refuses_a_layer_window_with_display_roll_instead_of_ignoring_it() {
    use gpu_vulkan::display_roll::DisplayRoll;
    use gpu_vulkan::error::GpuError;
    use gpu_vulkan::sampled_texture::{SampledTexture, TextureDesc, TextureFormat};

    let Some(context) = gpu_context_or_skip() else { return };
    {
        let extent = vk::Extent2D { width: 16, height: 16 };
        let texels: Vec<u8> = (0..16 * 16).flat_map(|index| [index as u8, 40, 200, 255]).collect();
        let texture = SampledTexture::upload(
            &context,
            &TextureDesc {
                extent,
                format: TextureFormat::Rgba8Unorm,
                label: "pip-roll-source",
            },
            &texels,
        )
        .unwrap();
        let card = PipCardStyle {
            rect: LogicalRect {
                x: 8,
                y: 8,
                width: 8,
                height: 8,
            },
            corner_radius_px: 1.0,
            border_width_px: 0.0,
            border_color: [1.0; 4],
            shadow_offset_px: [0.0, 0.0],
            shadow_spread_px: 0.0,
            shadow_alpha: 0.0,
        };
        let layer = |window: SourceWindow| PipLayerSource {
            image: texture.sampled_view(),
            window,
            blur_radius_px: 0.0,
        };
        let plain = SourceWindow::full(extent);
        let rolled = plain.with_display_roll(DisplayRoll::new(0.2).unwrap());
        let mut compositor = PipCompositor::new(&context, OffscreenTarget::FORMAT, 1).unwrap();
        let mut attempt = |base: SourceWindow, pip: SourceWindow| {
            compositor.release_slot_after_fence(0).unwrap();
            let mut target = OffscreenTarget::new(&context, 16, 16).unwrap();
            target.render(|cb, pt| {
                compositor.record(
                    cb,
                    pt,
                    &PipCompositeRequest {
                        transform: SurfaceTransform::Identity,
                        destination: LogicalRect::covering(extent),
                        background: BackgroundColor::BLACK,
                        frame_slot: 0,
                        base: layer(base),
                        pip: layer(pip),
                        pip_card: card,
                        view: CompositeViewOptions::PASSTHROUGH,
                    },
                )
            })
        };
        assert!(attempt(plain, plain).is_ok(), "окна без поворота компонуются");
        for (what, base, pip) in [("основной слой", rolled, plain), ("слой окошка", plain, rolled)]
        {
            let error = attempt(base, pip).expect_err(what);
            assert!(
                matches!(error, GpuError::InvalidArgument { .. }) && error.to_string().contains("поворот показа"),
                "{what}: {error:?}"
            );
        }
    }
    assert_no_validation_errors(&context);
}

/// Карточка PiP, нарисованная ПОВЕРХ уже готового основного кадра (`record_card_over`, `loadOp = LOAD`, предумноженное
/// смешивание), даёт тот же кадр, что однопроходная композиция `record`: это путь `Dual-Cam` при прямой записи ISP в
/// картинку кодера (основной кадр уже лежит в цели, копировать и пересчитывать его нельзя).
///
/// Допуск: не более 2 кодов на канал из 255 (округление смешивания цели против арифметики шейдера); вне прямоугольника
/// карточки с тенью цель остаётся побитно равной основному кадру.
#[test]
fn pip_card_drawn_over_an_existing_frame_equals_the_single_pass_composite() {
    const TOLERANCE_CODES: i32 = 2;
    let Some(context) = gpu_context_or_skip() else { return };
    let baseline = context.live_objects();
    {
        let (w, h) = (64_u32, 64_u32);
        let extent = vk::Extent2D { width: w, height: h };
        let rear_img = storage_image(&context, w, h, StorageFormatPolicy::PreferTenBitUnorm);
        let mut rear_rig = PatternRig::new(&context, rear_img.format(), MODE_QUADRANTS);
        rear_rig.bind(0, &rear_img);
        run_one_shot_blocking(&context, |cb| {
            rear_rig.record(
                cb,
                0,
                &rear_img,
                StorageImagePreviousUse::NotUsedYet,
                ConsumerStage::Fragment,
            )
        })
        .unwrap();
        let front_img = storage_image(&context, w, h, StorageFormatPolicy::PreferTenBitUnorm);
        let mut front_rig = PatternRig::new(&context, front_img.format(), MODE_GRADIENT);
        front_rig.bind(0, &front_img);
        run_one_shot_blocking(&context, |cb| {
            front_rig.record(
                cb,
                0,
                &front_img,
                StorageImagePreviousUse::NotUsedYet,
                ConsumerStage::Fragment,
            )
        })
        .unwrap();

        let full_window = SourceWindow::full(extent);
        let layer = |image: &gpu_vulkan::storage_image::StorageImage| PipLayerSource {
            image: image.sampled_view(),
            window: full_window,
            blur_radius_px: 0.0,
        };
        let card = PipCardStyle {
            rect: LogicalRect {
                x: 36,
                y: 8,
                width: 24,
                height: 28,
            },
            corner_radius_px: 6.0,
            border_width_px: 2.0,
            border_color: [1.0, 1.0, 1.0, 0.85],
            shadow_offset_px: [0.0, 3.0],
            shadow_spread_px: 5.0,
            shadow_alpha: 0.55,
        };
        // Карточка за пределами цели и без тени: однопроходный вариант рисует чистый основной кадр.
        let card_out_of_frame = PipCardStyle {
            rect: LogicalRect {
                x: 1000,
                y: 1000,
                width: 8,
                height: 8,
            },
            shadow_alpha: 0.0,
            border_width_px: 0.0,
            ..card
        };
        let request = |pip_card: PipCardStyle, frame_slot: usize| PipCompositeRequest {
            transform: SurfaceTransform::Identity,
            destination: LogicalRect::covering(extent),
            background: BackgroundColor::BLACK,
            frame_slot,
            base: layer(&rear_img),
            pip: layer(&front_img),
            pip_card,
            view: CompositeViewOptions::PASSTHROUGH,
        };
        let mut compositor = PipCompositor::new(&context, OffscreenTarget::FORMAT, 3).unwrap();

        // Эталон: однопроходная композиция.
        let mut single_pass = OffscreenTarget::new(&context, w, h).unwrap();
        single_pass
            .render(|cb, pt| compositor.record(cb, pt, &request(card, 0)))
            .unwrap();
        let expected = single_pass.readback().unwrap();
        compositor.release_slot_after_fence(0).unwrap();

        // Основной кадр отдельно, затем карточка поверх него.
        let mut base_only = OffscreenTarget::new(&context, w, h).unwrap();
        base_only
            .render(|cb, pt| compositor.record(cb, pt, &request(card_out_of_frame, 1)))
            .unwrap();
        let base_frame = base_only.readback().unwrap();
        compositor.release_slot_after_fence(1).unwrap();
        base_only
            .render(|cb, pt| compositor.record_card_over(cb, pt, &request(card, 2)))
            .unwrap();
        let over = base_only.readback().unwrap();
        compositor.release_slot_after_fence(2).unwrap();

        let mut inside_changed_pixels = 0_u32;
        let mut worst = 0_i32;
        for y in 0..h {
            for x in 0..w {
                let (got, want, base) = (
                    over.pixel(x, y).unwrap(),
                    expected.pixel(x, y).unwrap(),
                    base_frame.pixel(x, y).unwrap(),
                );
                let diff = (0..3)
                    .map(|c| (i32::from(got[c]) - i32::from(want[c])).abs())
                    .max()
                    .unwrap();
                worst = worst.max(diff);
                assert!(
                    diff <= TOLERANCE_CODES,
                    "({x},{y}): карточка поверх {got:?} против однопроходного {want:?}"
                );
                if got != base {
                    inside_changed_pixels += 1;
                }
            }
        }
        // Карточка с тенью реально изменила кадр (иначе равенство ничего не доказывает) и не вышла за свой прямоугольник.
        assert!(
            inside_changed_pixels > 24 * 28 / 2,
            "карточка не нарисована: изменено {inside_changed_pixels}"
        );
        for (x, y) in [(2, 2), (2, 60), (60, 60), (10, 30), (30, 62)] {
            assert_eq!(
                over.pixel(x, y),
                base_frame.pixel(x, y),
                "({x},{y}) вне карточки и тени остаётся основным кадром"
            );
        }
        eprintln!("карточка поверх кадра: наибольшее отличие от однопроходного {worst} кодов");
    }
    assert_no_validation_errors(&context);
    assert_eq!(context.live_objects(), baseline);
}
