//! Стенд записи `.mov` со стабилизатором и НАСТОЯЩИМ движением: сценарий гироскопа (`motion_rig`) → настоящая
//! видеоцепочка на GPU ПК со стабилизатором → подставной кодер → настоящий `MovActiveEncoder` → файл `.mov`, плюс
//! настоящая служба журнала со слоем `stabilization`. Стенд собирает цепочку и доводит её до закрытых файлов; что
//! проверять в записанном, решает тест.

#![allow(dead_code, reason = "каждый сценарий берёт своё подмножество помощников")]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fasticamera::flight_recorder::MuxPacketJournal;
use fasticamera::video_recording::mov_session::{MovActiveEncoder, MovSessionParams, RustMuxAudioKind};
use frame_journal::record::MuxerBackend;
use frame_journal::{JournalLayer, LayerSet, SummaryGridSide};
use render_loop::viewfinder::RecordBoundary;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{ContainerFormat, VideoCodec, VideoColorProfile};
use video_output::ActiveVideoEncoder as _;

use crate::denoise_rig::FakeMotionSource;
use crate::lens_flip_rig::{BACK_SIZE, ENCODER_EXTENT};
use crate::live_orientation_rig::{Bench, BenchSetup, SpecOptions, stabilized_spec_with};
use crate::motion_rig::scenario::GyroScenario;
use crate::video_mov_support::hevc::{ClipSize, HevcClip, generate_clip_sized};
use crate::video_mov_support::journal::{ClosedJournal, JournalMode, StandJournal};
use crate::video_mov_support::session::PacketsFromEncoderLog;
use crate::video_mov_support::stand::{Scratch, VIDEO_FILE_NAME};
use crate::video_path_rig::held_limit::{HeldImagesLimit, default_held_images};
use crate::video_path_rig::{RecordingSink, arm};
use crate::viewfinder_rig::flush_encoder_presents;
use fasticamera::flight_recorder::JournalTime;

/// Срок остановки муксера: в норме остановка занимает миллисекунды, предел только от зависания.
const MUXER_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// План записи.
pub struct StabRecordingPlan {
    pub label: &'static str,
    pub scenario: GyroScenario,
    pub spec: SpecOptions,
    /// Кадров от взвода до подключения кодера.
    pub pre_roll_frames: usize,
    /// Кадров записи в файл.
    pub recorded_frames: usize,
}

/// Итог закрытой записи.
pub struct StabRecording {
    pub video_path: PathBuf,
    pub journal: ClosedJournal,
    /// `(present_id, pts_ns)` кадров, принятых подставным кодером, по порядку показов.
    pub presented: Vec<(u32, i64)>,
    /// Все отсчёты, отданные источником движения.
    pub emitted: Vec<shell_contract::motion::GyroSample>,
    pub scenario: GyroScenario,
    _scratch: Scratch,
}

/// Снимает запись по плану. `None` — GPU осознанно пропущен (выведена строка `SKIP`).
pub fn record(plan: StabRecordingPlan) -> Option<StabRecording> {
    let scratch = Scratch::new(plan.label);
    let clip_size = ClipSize {
        width: ENCODER_EXTENT.width,
        height: ENCODER_EXTENT.height,
    };
    let clip: Arc<HevcClip> = Arc::new(generate_clip_sized(scratch.path(), clip_size).expect("HEVC-клип для стенда"));
    let journal = StandJournal::with_layers(
        &scratch.path().join("flight-recorder"),
        JournalMode::Enabled,
        LayerSet::empty().with(JournalLayer::Stabilization),
        SummaryGridSide::DEFAULT,
    );
    let sink = journal.sink();

    let motion = FakeMotionSource::with_script(Arc::new(plan.scenario.clone()));
    let Some(mut bench) = Bench::start_with(BenchSetup {
        sensor_size: BACK_SIZE,
        journal: Some(sink.clone()),
        look_ahead_frames: plan.spec.look_ahead_frames,
        motion: Arc::clone(&motion),
    }) else {
        eprintln!("SKIP: нет GPU (сценарий `{}`)", plan.label);
        return None;
    };
    // Журнал потока кадров подключает владелец потока (в продукте — `raw_stream_wiring`): до первого кадра.
    assert_eq!(
        bench.stream.attach_journal(sink.clone()),
        raw_frame_stream::JournalAttachment::Attached,
        "журнал потока кадров подключился"
    );
    // Запись журнала начинается ДО первого кадра.
    journal.begin_mov_recording(VIDEO_FILE_NAME, 60.0, clip_size);

    let (recording_sink, encoder_log) = RecordingSink::new(bench.backend.context(), ENCODER_EXTENT, Vec::new());
    let video_path = scratch.path().join(VIDEO_FILE_NAME);
    let session = PacketsFromEncoderLog::new(Arc::clone(&clip), Arc::clone(&encoder_log), video_path.clone())
        .with_drain_journal(sink.clone());
    let params = MovSessionParams {
        container: ContainerFormat::Mov,
        target: VideoOutputTarget::FilePath {
            path: video_path.to_string_lossy().into_owned(),
        },
        codec: VideoCodec::Hevc,
        width: clip_size.width,
        height: clip_size.height,
        fps: 60,
        orientation_hint_degrees: 0,
        color: VideoColorProfile::Sdr8Rec709,
        hdr_peak_nits: 1000,
        sample_rate_hz: 48_000,
        channel_count: 2,
        audio_kind: RustMuxAudioKind::None,
        packet_journal: MuxPacketJournal::new(sink, MuxerBackend::RustMov, JournalTime::default()),
    };
    let encoder = MovActiveEncoder::start(Box::new(session), params, None, Arc::new(Mutex::new(None)))
        .expect("муксер .mov запустился");

    // Взвод со стабилизатором, предыстория, подключение кодера, запись, штатный стоп.
    let spec = stabilized_spec_with(plan.spec);
    arm(&mut bench.backend, spec);
    bench.drive(plan.pre_roll_frames);
    let (held_sink, _held) = HeldImagesLimit::new(Box::new(recording_sink), default_held_images());
    let starts_at = RecordBoundary::from_nanos(bench.now_ns);
    assert_eq!(
        bench
            .backend
            .attach_video_encoder_sink_for_test(Box::new(held_sink), starts_at, plan.spec.orientation),
        render_loop::viewfinder::VideoProbeCommandOutcome::Applied
    );
    bench.drive(plan.recorded_frames);
    bench.stop_normally();
    let finished_at = bench.now_ns;
    flush_encoder_presents(&mut bench.backend, finished_at);
    bench.finish();

    // Показы кодера закончились: муксер дочитывает пакеты и закрывает файл; журнал закрывается ПОСЛЕ файла.
    let presented = encoder_log.lock().expect("журнал кодера").presented.clone();
    let encoder = Box::new(encoder);
    encoder.finish(MUXER_FINISH_TIMEOUT).expect("муксер закрыл файл");
    let journal = journal.end_recording().expect("журнал включён: файл есть");
    Some(StabRecording {
        video_path,
        journal,
        presented,
        emitted: motion.emitted_samples(),
        scenario: plan.scenario,
        _scratch: scratch,
    })
}
