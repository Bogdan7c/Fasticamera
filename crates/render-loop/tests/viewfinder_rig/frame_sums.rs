//! Стенд видоискателя с приёмником сумм и картинок кадров (тесты готовых кадров записи).

use std::collections::HashMap;
use std::sync::Arc;

use gpu_vulkan::hardware_buffer_cache::ImportCacheCounters;
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend as _;
use render_loop::config::RenderLoopConfig;
use render_loop::vulkan_backend::SharedFrameSumSink;

use super::{CellValues, MANUAL_KELVIN, Returned, SURFACE_SIZE, UniformImporter, ViewfinderBench};
use super::{frame_timestamp, stream_passport};
use crate::support::{Journal, fake_surface};
use crate::vulkan_support::{headless_camera_backend_with_frame_sums_or_skip, held_white};

impl ViewfinderBench {
    /// `start_with_scenes`, где каждый кадр экрана и кодера отдаётся ещё и в `frame_sums`.
    pub fn start_with_frame_sums(
        render_config: &RenderLoopConfig,
        scenes: &[CellValues],
        frame_sums: SharedFrameSumSink,
    ) -> Option<Self> {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_max_frames: 0,
            video_queue_demand: raw_frame_stream::VideoQueueDemand::VideoDepth,
            ..RawFrameStreamConfig::default()
        });
        let cells: HashMap<i64, CellValues> = scenes
            .iter()
            .enumerate()
            .map(|(index, scene)| (frame_timestamp(index), *scene))
            .collect();
        let white = held_white(MANUAL_KELVIN);
        let scope_labels = white.scope_labels.clone();
        let mut backend = headless_camera_backend_with_frame_sums_or_skip(
            render_config,
            stream.viewfinder(),
            Box::new(move |context| {
                Ok(Box::new(UniformImporter {
                    context: context.clone(),
                    cells: cells.clone(),
                    entries: HashMap::new(),
                    counters: ImportCacheCounters::default(),
                }))
            }),
            white,
            frame_sums,
        )?;
        let journal = Arc::new(Journal::default());
        backend
            .attach(fake_surface(&journal, 1), SURFACE_SIZE)
            .expect("surface присоединяется");
        let passport = Arc::new(stream_passport());
        let epoch = stream.producer().begin_stream(Arc::clone(&passport)).epoch;
        Some(Self {
            backend,
            stream,
            passport,
            epoch,
            returned: Arc::new(Returned::default()),
            scope_labels,
            frame_index: 0,
            shown_frames: 0,
        })
    }
}
