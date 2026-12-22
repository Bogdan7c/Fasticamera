//! Часы порта доходят до очереди второй камеры: кадр без результата съёмки ждёт пару по ним, а не по настоящим.
//!
//! Координатор настоящий (headless Vulkan), импортёр подставной и отказывает: взятый из очереди кадр виден по
//! счётчику неудач второй камеры.

use std::sync::Arc;
use std::time::Duration;

use camera_contract::fixtures::camera_id;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::hardware_buffer_cache::{ImportCacheCounters, SubmissionSerial};
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use gpu_vulkan::swapchain::DisplayColorSpace;
use gpu_vulkan::validation::ValidationMode;
use isp_model::color::chromaticity::Chromaticity;
use isp_model::lens_shading::LensShadingControl;
use isp_model::look::model::LookModelSettings;
use isp_model::output::OutputProfile;
use isp_vulkan::viewfinder::ViewfinderIspConfig;
use look_contract::{LookSettings, ToneBaseModel};
use raw_frame_stream::{RawFrameLease, RawFrameStreamConfig, ViewfinderPacing};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::time_source::TimeSource;
use shell_contract::time_source::fake::ManualTimeSource;
use video_contract::VideoFps;

use super::super::still::test_support::{StreamRig, stream_passport};
use super::super::{CameraFrameImporter, CameraImportError, SharedImporterFactory};
use super::DualCamCoordinator;
use crate::config::ViewfinderToneConfig;
use crate::viewfinder::DualCamRenderConfig;

/// Срок спаривания кадра с результатом съёмки в этих тестах.
const PAIRING_TIMEOUT: Duration = Duration::from_millis(30);

struct RefusingImporter;

impl CameraFrameImporter for RefusingImporter {
    fn import_frame(&mut self, _: &RawFrameLease, _: SubmissionSerial) -> Result<MosaicSource, CameraImportError> {
        Err(CameraImportError::Platform("подставной импортёр".to_owned()))
    }
    fn retire_completed(&mut self, _: SubmissionSerial) {}
    fn release_all_imports_gpu_idle(&mut self) {}
    fn imports_alive(&self) -> usize {
        0
    }
    fn cache_counters(&self) -> ImportCacheCounters {
        ImportCacheCounters::default()
    }
}

fn context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) => {
            assert_eq!(
                std::env::var("FASTICAMERA_SKIP_GPU_TESTS").as_deref(),
                Ok("1"),
                "GPU недоступен: {error}"
            );
            eprintln!("ПРОПУСК GPU-теста: {error}");
            None
        }
    }
}

/// Координатор на ручных часах и поток второй камеры, в очереди которого лежит кадр без результата.
fn rig() -> Option<(DualCamCoordinator, StreamRig, Arc<ManualTimeSource>)> {
    let context = context_or_skip()?;
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0));
    let config = RawFrameStreamConfig {
        pairing_timeout_ms: u32::try_from(PAIRING_TIMEOUT.as_millis()).expect("мало"),
        // Тик показа берёт самый свежий кадр: без запаса, который придержал бы единственный.
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        ..RawFrameStreamConfig::default()
    };
    let camera = camera_id("1");
    let stream = StreamRig::with_passport(config, stream_passport(camera.as_str()));
    let importers = SharedImporterFactory::new(Box::new(|_| Ok(Box::new(RefusingImporter))));
    let coordinator = DualCamCoordinator::new(
        &context,
        Some(Arc::new(stream.stream.viewfinder())),
        &importers,
        ViewfinderIspConfig::default(),
        2,
        ViewfinderToneConfig::default(),
        Arc::new(LookModelSettings::default()),
        Arc::new(LookSettings::NEUTRAL),
        ToneBaseModel::Agx,
        LensShadingControl::default(),
        DualCamRenderConfig {
            enabled: true,
            ..DualCamRenderConfig::default()
        },
        time.clone(),
    )
    .expect("координатор собран");
    Some((coordinator, stream, time))
}

/// Пока часы порта стоят, кадр ждёт пару, сколько бы настоящего времени ни прошло; после их сдвига на срок он берётся.
fn assert_taken_only_after_port_timeout(
    coordinator: &mut DualCamCoordinator,
    time: &ManualTimeSource,
    mut poll: impl FnMut(&mut DualCamCoordinator),
) {
    poll(coordinator);
    std::thread::sleep(PAIRING_TIMEOUT * 3);
    poll(coordinator);
    assert_eq!(
        coordinator.diagnostics().secondary_frame_failures,
        0,
        "часы порта стоят"
    );

    time.advance(PAIRING_TIMEOUT);
    poll(coordinator);
    assert_eq!(
        coordinator.diagnostics().secondary_frame_failures,
        1,
        "срок по порту вышел"
    );
}

#[test]
fn the_screen_tick_waits_for_the_pair_on_port_time() {
    let Some((mut coordinator, mut stream, time)) = rig() else {
        return;
    };
    stream.offer_awaiting_result_at(time.instant());
    assert_taken_only_after_port_timeout(&mut coordinator, &time, |coordinator| {
        let _prepared = coordinator.prepare_tick(
            SubmissionSerial(1),
            DisplayColorSpace::Srgb,
            OutputProfile::srgb(),
            Chromaticity::D65,
            true,
        );
    });
}

#[test]
fn the_armed_front_step_waits_for_the_pair_on_port_time() {
    let Some((mut coordinator, mut stream, time)) = rig() else {
        return;
    };
    coordinator.activate_paired_fronts(VideoFps::Fps30, 2);
    stream.offer_awaiting_result_at(time.instant());
    assert_taken_only_after_port_timeout(&mut coordinator, &time, |coordinator| {
        let _step = coordinator.poll_front_step(
            SubmissionSerial(1),
            DisplayColorSpace::Srgb,
            OutputProfile::srgb(),
            Chromaticity::D65,
            true,
        );
    });
}
