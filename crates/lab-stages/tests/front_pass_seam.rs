//! Шов стадии над нормированной плоскостью переднего прохода (`NormalizedPlaneFrontPass::record_with_mosaic_stage`) на
//! настоящем GPU (RADV, полная validation) с учебными стадиями стенда — тот же шов, что у цепочки V4.
//!
//! Итоги, которые проверяются (плоскость читается после кадра — это то, что получит следующий проход):
//! * стадия «на месте» (эхо) — плоскость по формуле эха над плоскостью без стадии;
//! * стадия «чтение соседей» (среднее соседей) — плоскость = среднее соседей плоскости без стадии, в той же
//!   плоскости прохода (буфер для следующего прохода не меняется от режима);
//! * смешанная цепочка (эхо → среднее) — последовательный эталон: пинг-понг цепочки стенда через вход и черновик
//!   переднего прохода без копий;
//! * пустой слот — плоскость без стадии бит в бит.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

mod support;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::raw_mosaic_preview::ValidArea;
use gpu_vulkan::saturation::HostRawFrame;
use isp_model::params::IspParams;
use isp_vulkan::quality::{
    MosaicStage, MosaicStageSlot, NeighbourStagePlanes, NormalizedPlaneFrontInput, NormalizedPlaneFrontPass,
    NormalizedPlaneFrontPassConfig, StreamGeneration,
};
use isp_vulkan::saturation::Raw10Frame;
use lab_stages::stages::teaching_echo::{HISTORY_WEIGHT, STAGE as ECHO};
use lab_stages::stages::teaching_neighbour_mean::STAGE as MEAN;
use lab_stages::{SettingsSet, StageActivity, StageChain, StageGpuSetup, StageId, StageRegistry};
use support::capture::{echoed, max_abs_difference, neighbour_mean};
use support::{HEIGHT, WIDTH, assert_no_validation_errors, extent, frame, gpu_context_or_skip, params, probe_frame};

/// Допуск сверки с CPU: деление в шейдере среднего (OpFDiv) — до 2,5 ULP, значения плоскости ≤ 1.
const TOLERANCE: f32 = 2e-6;
/// Доля прошлого кадра учебного эха.
const ECHO_WEIGHT: f32 = 0.5;

/// Передний проход с запасом плоскостей для стадии «чтение соседей» и стадии стенда в одном слоте.
struct FrontBench {
    context: GpuContext,
    front: NormalizedPlaneFrontPass,
    chain: StageChain,
    params: IspParams,
}

impl FrontBench {
    fn new(context: &GpuContext) -> Self {
        let config = NormalizedPlaneFrontPassConfig {
            frame_slots: 1,
            neighbour_stage_planes: NeighbourStagePlanes::Reserved,
            ..NormalizedPlaneFrontPassConfig::default()
        };
        let chain = StageChain::new(
            &StageGpuSetup {
                context,
                extent: extent(),
                frame_slots: 1,
            },
            &StageRegistry::builtin(),
        )
        .unwrap();
        Self {
            context: context.clone(),
            front: NormalizedPlaneFrontPass::new(context, extent(), &config).unwrap(),
            chain,
            params: params(),
        }
    }

    /// Включает ровно `enabled` (эхо — с долей [`ECHO_WEIGHT`]).
    fn enable(&mut self, enabled: &[StageId]) {
        let registry = StageRegistry::builtin();
        let mut set = SettingsSet::defaults(&registry);
        for stage in enabled {
            set.set_activity(*stage, StageActivity::Enabled).unwrap();
        }
        set.set_knob(ECHO.id, HISTORY_WEIGHT.id, f64::from(ECHO_WEIGHT))
            .unwrap();
        self.chain.apply(&set);
    }

    /// Кадр `raw` через передний проход: без стадии ([`ChainUse::NoStage`]) или со слотом цепочки; плоскость после
    /// кадра и ресурс её буфера (по нему видно, что следующий проход читает тот же буфер).
    fn run(&mut self, raw: &Raw10Frame, sequence: u64, use_chain: ChainUse) -> (Vec<f32>, String) {
        let host = HostRawFrame::new(&self.context, raw.width, raw.height, raw.row_stride_bytes, &raw.bytes).unwrap();
        let source = host.source();
        let input = NormalizedPlaneFrontInput {
            source: &source,
            params: &self.params,
            valid_area: ValidArea {
                left: 0,
                top: 0,
                width: WIDTH,
                height: HEIGHT,
            },
            stream: StreamGeneration(1),
            sequence,
        };
        let context = self.context.clone();
        let front = &mut self.front;
        let chain = &mut self.chain;
        run_one_shot_blocking(&context, |command_buffer| {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            let slot = match use_chain {
                ChainUse::NoStage => MosaicStageSlot::Empty,
                ChainUse::ChainSlot => chain.slot(),
            };
            front
                .record_with_mosaic_stage(command_buffer, 0, &input, slot)
                .map_err(|error| gpu_vulkan::error::GpuError::InvalidState {
                    what: error.to_string(),
                })?;
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            Ok(())
        })
        .unwrap();
        self.front.release_slot_after_fence(0).unwrap();
        self.chain.release_slot_after_fence(0).unwrap();
        let plane = self.front.plane_for_next_pass().unwrap();
        let values = plane
            .buffer()
            .read_back_blocking()
            .unwrap()
            .chunks_exact(4)
            .map(|bytes| f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .collect();
        (values, format!("{:?}", plane.buffer().read_write_binding()))
    }
}

/// Подавать ли стадию стенда в кадр.
#[derive(Debug, Clone, Copy)]
enum ChainUse {
    NoStage,
    ChainSlot,
}

#[test]
fn front_pass_routes_in_place_neighbour_and_mixed_stages_into_its_plane() {
    let Some(context) = gpu_context_or_skip() else { return };
    let mut bench = FrontBench::new(&context);
    let (first_raw, second_raw) = (probe_frame(), frame(7));
    let (first, plane_buffer) = bench.run(&first_raw, 1, ChainUse::NoStage);
    let (second, _) = bench.run(&second_raw, 2, ChainUse::NoStage);
    assert!(max_abs_difference(&first, &second) > 0.01, "кадры должны различаться");

    // Пустой слот — бит в бит прежняя плоскость.
    bench.enable(&[]);
    let (empty, _) = bench.run(&first_raw, 3, ChainUse::ChainSlot);
    assert_eq!(
        empty.iter().map(|value| value.to_bits()).collect::<Vec<_>>(),
        first.iter().map(|value| value.to_bits()).collect::<Vec<_>>()
    );

    // «На месте»: первый кадр начинает память (плоскость без изменений), второй — по формуле эха.
    bench.enable(&[ECHO.id]);
    let (echo_first, echo_buffer) = bench.run(&first_raw, 4, ChainUse::ChainSlot);
    assert!(max_abs_difference(&echo_first, &first) <= TOLERANCE);
    let (echo_second, _) = bench.run(&second_raw, 5, ChainUse::ChainSlot);
    let expected_echo = echoed(&second, &first, ECHO_WEIGHT);
    assert!(
        max_abs_difference(&echo_second, &expected_echo) <= TOLERANCE,
        "эхо: {}",
        max_abs_difference(&echo_second, &expected_echo)
    );
    assert!(max_abs_difference(&echo_second, &second) > 0.01, "эхо меняет плоскость");

    // «Чтение соседей»: итог в той же плоскости прохода, равен среднему соседей плоскости без стадии.
    bench.enable(&[MEAN.id]);
    let (mean, mean_buffer) = bench.run(&first_raw, 6, ChainUse::ChainSlot);
    let expected_mean = neighbour_mean(&first, 1.0);
    assert!(
        max_abs_difference(&mean, &expected_mean) <= TOLERANCE,
        "среднее: {}",
        max_abs_difference(&mean, &expected_mean)
    );
    assert!(max_abs_difference(&mean, &first) > 0.01, "среднее меняет плоскость");
    assert_eq!(echo_buffer, plane_buffer, "следующий проход читает тот же буфер");
    assert_eq!(mean_buffer, plane_buffer, "следующий проход читает тот же буфер");

    // Смешанная цепочка (порядок реестра: эхо → среднее), два кадра: эхо начинает память на первом.
    bench.chain.reset_memory(lab_stages::MemoryReset::Requested);
    bench.enable(&[ECHO.id, MEAN.id]);
    let (_, _) = bench.run(&first_raw, 7, ChainUse::ChainSlot);
    let (mixed, _) = bench.run(&second_raw, 8, ChainUse::ChainSlot);
    let expected_mixed = neighbour_mean(&echoed(&second, &first, ECHO_WEIGHT), 1.0);
    assert!(
        max_abs_difference(&mixed, &expected_mixed) <= TOLERANCE,
        "эхо → среднее: {}",
        max_abs_difference(&mixed, &expected_mixed)
    );
    assert_no_validation_errors(&context);
}
