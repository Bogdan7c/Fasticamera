use std::sync::Arc;

use ash::vk;
use camera_contract::geometry::PixelSize;
use gpu_vulkan::compute::DescriptorResource;
use isp_model::cfa::{BayerPattern, RgbChannel};
use isp_model::lens_shading::{LensShadingGainMap, LensShadingSampling, LensShadingSkipReason, LensShadingStep};
use isp_model::params::IspParams;
use isp_model::tone::agx_settings::AgxSettings;
use isp_model::tone::base::ToneBase;

use super::*;
use crate::quality::test_params::{quality_params, quality_params_with_base};

const EXTENT: vk::Extent2D = vk::Extent2D { width: 16, height: 12 };

/// Крутая несимметричная карта 5×4 (усиления 1…3,5, у каналов разные).
fn steep_map() -> Arc<LensShadingGainMap> {
    let (columns, rows) = (5_u32, 4_u32);
    let points = (0..rows)
        .flat_map(|row| {
            (0..columns).map(move |column| {
                let base = 1.0 + 0.5 * column as f32 + 0.3 * row as f32;
                [base, base * 1.1, base * 1.05, base * 1.2]
            })
        })
        .collect();
    Arc::new(LensShadingGainMap::new(columns, rows, points).unwrap())
}

fn with_map(params: &IspParams) -> IspParams {
    IspParams {
        lens_shading: LensShadingStep::Apply(steep_map()),
        ..params.clone()
    }
}

fn words(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks_exact(4)
        .map(|word| u32::from_ne_bytes([word[0], word[1], word[2], word[3]]))
        .collect()
}

#[test]
fn uniform_rows_follow_the_glsl_block_member_order() {
    // Имена строк блока в порядке объявления в шейдере — тот же порядок, что пишет `uniform_bytes`.
    let header = include_str!("../shaders/mosaic_plane_meaning.glsl");
    let block = header
        .split("uniform PlaneMeaningParameters {")
        .nth(1)
        .and_then(|rest| rest.split("} plane_meaning;").next())
        .expect("блок в заголовке");
    let members: Vec<&str> = block
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with("//") && !line.is_empty())
        .collect();
    assert_eq!(
        members,
        [
            "vec4 black_levels;",
            "vec4 white_and_gains;",
            "uvec4 layout_and_policy;",
            "vec4 uniform_clip;"
        ]
    );

    let params = quality_params(BayerPattern::GRBG);
    let facts = PlaneMeaningFacts::for_levels_pass(&params, EXTENT);
    assert_eq!(facts.floor_policy(), MosaicPlaneFloor::ClampedAtZero);
    let bytes = facts.uniform_bytes();
    assert_eq!(bytes.len() as u64, PLANE_MEANING_UNIFORM_BYTES);
    let words = words(&bytes);
    let gains = params.white_balance.as_array();
    assert_eq!(words[0..4], params.levels.black_pattern().map(f32::to_bits));
    assert_eq!(
        words[4..8],
        [params.levels.white(), gains[0], gains[1], gains[2]].map(f32::to_bits)
    );
    // GRBG — код 1; прежняя основа — политика 0 и уровень 1,0, нижняя граница 0.
    assert_eq!(words[8..12], [1, 0, 0, 0]);
    assert_eq!(words[12..16], [1.0_f32.to_bits(), 0, 0, 0]);

    let vf_facts = PlaneMeaningFacts::for_viewfinder_front_pass(&params, EXTENT);
    assert_eq!(vf_facts.floor_policy(), MosaicPlaneFloor::SignedBelowBlack);
    let vf_words = self::words(&vf_facts.uniform_bytes());
    assert_eq!(vf_words[8..12], [1, 0, 1, 1]);
}

#[test]
fn legacy_clips_uniformly_and_agx_per_point_with_the_reference_white_level() {
    let legacy = PlaneMeaningFacts::for_levels_pass(&with_map(&quality_params(BayerPattern::RGGB)), EXTENT);
    assert_eq!(legacy.clip_policy(), PlaneClipPolicy::UniformClip { level: 1.0 });
    assert_eq!(legacy.clip_level(7, 5), 1.0);

    let agx_params = with_map(&quality_params_with_base(
        BayerPattern::RGGB,
        ToneBase::Agx(AgxSettings::default()),
    ));
    let agx = PlaneMeaningFacts::for_levels_pass(&agx_params, EXTENT);
    assert_eq!(agx.clip_policy(), PlaneClipPolicy::PerPointWhiteLevel);
    assert_eq!(words(&agx.uniform_bytes())[9], 1, "политика «свой белый точки» в блоке");
    let field = WhiteLevelField::new(
        &agx_params.lens_shading,
        &agx_params.white_balance,
        CropInValidArea::whole(PixelSize::new(EXTENT.width, EXTENT.height)),
        LensShadingSampling::PerSample,
    );
    let mut levels = Vec::new();
    for y in 0..EXTENT.height {
        for x in 0..EXTENT.width {
            assert_eq!(agx.clip_level(x, y), field.level_at(x, y), "({x}, {y})");
            levels.push(agx.clip_level(x, y));
        }
    }
    // Карта крутая: белый точки меняется по кадру (иначе проверка ничего бы не различала).
    assert!(levels.iter().any(|level| *level != levels[0]));
}

#[test]
fn sample_gain_is_the_reference_shading_gain_times_the_colour_balance() {
    for pattern in [
        BayerPattern::RGGB,
        BayerPattern::GRBG,
        BayerPattern::GBRG,
        BayerPattern::BGGR,
    ] {
        let params = with_map(&quality_params(pattern));
        let facts = PlaneMeaningFacts::for_levels_pass(&params, EXTENT);
        assert!(matches!(facts.lens_shading(), PlaneLensShading::PerSample(map) if map.columns() == 5));
        for y in 0..EXTENT.height {
            for x in 0..EXTENT.width {
                let color = pattern.channel_at(x, y);
                let shading = params.lens_shading.gain_for_sample(
                    (x, y),
                    PixelSize::new(EXTENT.width, EXTENT.height),
                    color,
                    LensShadingSampling::PerSample,
                );
                assert_eq!(facts.sample_color(x, y), color);
                assert_eq!(
                    facts.sample_gain(x, y),
                    shading * params.white_balance.gain(color),
                    "{pattern:?} ({x}, {y})"
                );
            }
        }
    }
}

#[test]
fn skipped_shading_is_reported_as_not_applied_and_the_gain_is_the_balance_alone() {
    let params = IspParams {
        lens_shading: LensShadingStep::Skip(LensShadingSkipReason::DisabledByControl),
        ..quality_params(BayerPattern::BGGR)
    };
    let facts = PlaneMeaningFacts::for_levels_pass(&params, EXTENT);
    assert_eq!(
        facts.lens_shading(),
        PlaneLensShading::NotApplied(LensShadingSkipReason::DisabledByControl)
    );
    // BGGR: (0, 0) синий, (1, 0) зелёный.
    assert_eq!(facts.sample_gain(0, 0), params.white_balance.gain(RgbChannel::Blue));
    assert_eq!(facts.sample_gain(1, 0), params.white_balance.gain(RgbChannel::Green));
}

#[test]
fn saturation_threshold_is_the_lower_of_gain_and_clip() {
    let params = with_map(&quality_params(BayerPattern::RGGB));
    let facts = PlaneMeaningFacts::for_levels_pass(&params, EXTENT);
    // Правый нижний угол: g > 1 (карта ≈ 3, баланс красного > 1) — порог = обрезка 1,0.
    let (x, y) = (EXTENT.width - 2, EXTENT.height - 2);
    assert!(facts.sample_gain(x, y) > 1.0);
    assert_eq!(facts.saturation_threshold(x, y), 1.0);
    assert!(facts.is_clipped(x, y, 1.0) && facts.is_saturated_or_clipped(x, y, 1.0));
    assert!(!facts.is_saturated_or_clipped(x, y, 0.999));
    // Инвариант нынешних писателей: g ≥ clip в каждом отсчёте (карта ≥ 1, баланс ≥ 1, белый точки — наименьшее g_c),
    // значит порог — уровень обрезки, и «насыщен или обрезан» = «обрезан». Ломается — менять документацию признака.
    let agx = PlaneMeaningFacts::for_levels_pass(
        &with_map(&quality_params_with_base(
            BayerPattern::RGGB,
            ToneBase::Agx(AgxSettings::default()),
        )),
        EXTENT,
    );
    for meaning in [&facts, &agx] {
        for y in 0..EXTENT.height {
            for x in 0..EXTENT.width {
                assert!(meaning.sample_gain(x, y) >= meaning.clip_level(x, y), "({x}, {y})");
                assert_eq!(
                    meaning.saturation_threshold(x, y),
                    meaning.clip_level(x, y),
                    "({x}, {y})"
                );
            }
        }
    }
}

#[test]
fn bindings_of_the_wrong_kind_are_refused() {
    let uniform = DescriptorResource::UniformBuffer {
        buffer: vk::Buffer::null(),
        range_bytes: PLANE_MEANING_UNIFORM_BYTES,
    };
    let storage = DescriptorResource::ReadOnlyBuffer {
        buffer: vk::Buffer::null(),
        range_bytes: 48,
    };
    let bindings = PlaneMeaningBindings::new(uniform, storage).unwrap();
    assert_eq!((bindings.parameters(), bindings.lens_shading_map()), (uniform, storage));
    assert!(matches!(
        PlaneMeaningBindings::new(storage, storage),
        Err(QualityError::InvalidInput { what }) if what.contains("uniform")
    ));
    assert!(matches!(
        PlaneMeaningBindings::new(uniform, uniform),
        Err(QualityError::InvalidInput { what }) if what.contains("карта")
    ));
}
