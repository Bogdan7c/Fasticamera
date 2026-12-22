//! Стенд записи `.mov` с НАСТОЯЩИМ шумодавом: сцена шумодава (`scene.rs`) → видеоцепочка на GPU ПК (продукт 1080p60:
//! шумодав включён, пространственный слой `chroma_half3x3`) → подставной кодер → настоящий `MovActiveEncoder` → файл
//! `.mov`, плюс настоящая служба журнала со слоями `denoise` и `processing_zoom`. Стенд собирает цепочку, снимает
//! счётчики старых диагностик до и после записи и доводит её до закрытых файлов; что проверять, решает тест.

#![allow(dead_code, reason = "каждый сценарий берёт своё подмножество помощников")]

pub mod counters;
pub mod scene;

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

use crate::video_mov_support::hevc::{ClipSize, HevcClip, generate_clip_sized};
use crate::video_mov_support::journal::{ClosedJournal, JournalMode, StandJournal};
use crate::video_mov_support::session::PacketsFromEncoderLog;
use crate::video_mov_support::stand::{Scratch, VIDEO_FILE_NAME};
use crate::video_path_rig::RecordingSink;
use crate::video_path_rig::held_limit::{HeldImagesLimit, default_held_images};
use crate::viewfinder_rig::{GRAY_TS, flush_encoder_presents};
use crate::zoom_switch_rig::{
    FILE, SceneGenerator, SceneNoise, ScenePattern, Stabilization, SwitchBench, SwitchGeometry,
};
use counters::{CounterSnapshot, CounterWindow};
use fasticamera::flight_recorder::JournalTime;

/// Срок остановки муксера: в норме остановка занимает миллисекунды, предел только от зависания.
const MUXER_FINISH_TIMEOUT: Duration = Duration::from_secs(10);

/// Очереди журнала с запасом: стенд гонит кадры быстрее реального времени, а у шумодава ~10 записей на кадр (потерь быть
/// не должно, тест проверяет `records_lost == 0`).
const PROCESSING_QUEUE_CAPACITY: usize = 4096;
const SUMMARY_QUEUE_CAPACITY: usize = 512;

/// Шаг меток сенсора между кадрами стенда (как у `live_orientation_rig::FRAME_STEP_NS`).
pub const FRAME_STEP_NS: i64 = crate::live_orientation_rig::FRAME_STEP_NS;

/// Окно предыстории журнала у стенда с ПОЗДНИМ началом файла: короткое, чтобы тесту не ждать секунды.
const LATE_START_PREHISTORY_MS: u64 = 100;
/// Пауза перед поздним началом файла: заведомо дольше окна предыстории, поэтому всё, что камера записала до неё, в файл
/// уже не попадает (как на телефоне, где поток открыт задолго до нажатия «Запись»).
const LATE_START_PAUSE: Duration = Duration::from_millis(4 * LATE_START_PREHISTORY_MS);

/// Когда начинается файл журнала относительно кадров камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JournalStart {
    /// До первого кадра: файл содержит всё с рождения цепочки (так идут прежние сценарии).
    BeforeFirstFrame,
    /// После кадров предыстории и паузы дольше окна предыстории журнала: камера работала давно и ничего не менялось —
    /// продукт пишет первую запись об обработке только повтором состояния (FR36).
    AfterPreRollPastThePrehistory,
}

/// План записи.
#[derive(Debug, Clone, Copy)]
pub struct DenoiseRecordingPlan {
    pub label: &'static str,
    /// Сцена: функция кадра по его номеру (`scene::product_scene`, `scene::fast_pan_scene`).
    pub scene: SceneGenerator,
    /// Сторона сетки зон сводок.
    pub grid_side: u32,
    /// Кадров от взвода до подключения кодера (память шумодава успевает накопиться).
    pub pre_roll_frames: usize,
    /// Кадров записи в файл.
    pub recorded_frames: usize,
    /// После какого по счёту кадра записи (с нуля) отдать команду зума `2×`; `None` — зума нет.
    pub zoom_after_recorded_frame: Option<usize>,
    /// Когда начинается файл журнала.
    pub journal_start: JournalStart,
}

/// Итог закрытой записи.
pub struct DenoiseRecording {
    pub video_path: PathBuf,
    pub journal: ClosedJournal,
    /// Показания старых диагностик до записи, перед остановкой и после неё.
    pub counters: CounterWindow,
    /// Номер кадра камеры (счёт с `1`) первого кадра, что ушёл кодеру.
    pub first_recorded_frame: i64,
    _scratch: Scratch,
}

/// Метка сенсора кадра камеры номер `number` (счёт с `1`): ровно так её считает стенд.
pub fn sensor_ns_of(number: i64) -> i64 {
    GRAY_TS + FRAME_STEP_NS * number
}

/// Снимает запись по плану. `None` — GPU осознанно пропущен (выведена строка `SKIP`).
pub fn record(plan: DenoiseRecordingPlan) -> Option<DenoiseRecording> {
    let scratch = Scratch::new(plan.label);
    let clip_size = ClipSize {
        width: FILE.width,
        height: FILE.height,
    };
    let clip: Arc<HevcClip> = Arc::new(generate_clip_sized(scratch.path(), clip_size).expect("HEVC-клип для стенда"));
    let layers = LayerSet::empty()
        .with(JournalLayer::Denoise)
        .with(JournalLayer::ProcessingZoom);
    let journal = StandJournal::with_config(
        &scratch.path().join("flight-recorder"),
        JournalMode::Enabled,
        layers,
        SummaryGridSide::new(plan.grid_side).expect("допустимая сторона сетки"),
        frame_journal::JournalConfig {
            processing_queue_capacity: PROCESSING_QUEUE_CAPACITY,
            summary_queue_capacity: SUMMARY_QUEUE_CAPACITY,
            prehistory_ms: match plan.journal_start {
                JournalStart::BeforeFirstFrame => frame_journal::JournalConfig::default().prehistory_ms,
                JournalStart::AfterPreRollPastThePrehistory => LATE_START_PREHISTORY_MS,
            },
            ..StandJournal::stand_config()
        },
    );
    let sink = journal.sink();

    let mut rig = SwitchBench::start_scene_sized(
        SwitchGeometry::DEFAULT,
        SceneNoise::Noisy,
        ScenePattern::Generated(plan.scene),
        None,
        Stabilization::Off,
        None,
        sink.clone(),
    )
    .or_else(|| {
        eprintln!("SKIP: нет GPU (сценарий `{}`)", plan.label);
        None
    })?;
    // Журнал потока кадров подключает владелец потока (в продукте — `raw_stream_wiring`): до первого кадра.
    assert_eq!(
        rig.bench.stream.attach_journal(sink.clone()),
        raw_frame_stream::JournalAttachment::Attached,
        "журнал потока кадров подключился"
    );
    // Обычно запись журнала начинается ДО первого кадра: предыстория (кадры до кодера) попадает в журнал, но не в файл.
    if plan.journal_start == JournalStart::BeforeFirstFrame {
        journal.begin_mov_recording(VIDEO_FILE_NAME, 60.0, clip_size);
    }

    let (recording_sink, encoder_log) = RecordingSink::new(rig.bench.backend.context(), FILE, Vec::new());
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

    // Предыстория: взведённая цепочка копит память шумодава, кодера ещё нет. Кадры — с осевшей видеокартой, как на
    // телефоне: иначе опора совмещения зависит от нагрузки ПК (см. `frame_without_picture_gpu_settled`).
    for _ in 0..plan.pre_roll_frames {
        rig.frame_without_picture_gpu_settled();
    }
    // Поздний файл журнала: камера крутилась дольше окна предыстории, потом нажали «Запись».
    if plan.journal_start == JournalStart::AfterPreRollPastThePrehistory {
        std::thread::sleep(LATE_START_PAUSE);
        journal.begin_mov_recording(VIDEO_FILE_NAME, 60.0, clip_size);
    }
    // «Нажатие Record»: первый снимок старых счётчиков, затем подключение кодера.
    let before = CounterSnapshot::take(&mut rig);
    let (held_sink, _held) = HeldImagesLimit::new(Box::new(recording_sink), default_held_images());
    let starts_at = RecordBoundary::from_nanos(rig.bench.now_ns);
    assert_eq!(
        rig.bench
            .backend
            .attach_video_encoder_sink_for_test(Box::new(held_sink), starts_at, Default::default()),
        render_loop::viewfinder::VideoProbeCommandOutcome::Applied
    );
    let first_recorded_frame = i64::try_from(plan.pre_roll_frames).expect("число кадров") + 1;
    for index in 0..plan.recorded_frames {
        rig.frame_without_picture_gpu_settled();
        if plan.zoom_after_recorded_frame == Some(index) {
            rig.set_zoom(2.0);
        }
    }
    // Тик перед нажатием «Стоп»: второй снимок; затем штатный стоп и третий снимок (хвост стопа учтён).
    let at_stop = CounterSnapshot::take(&mut rig);
    rig.bench.stop_normally();
    let finished_at = rig.bench.now_ns;
    flush_encoder_presents(&mut rig.bench.backend, finished_at);
    let after = CounterSnapshot::take(&mut rig);
    rig.finish();

    // Показы кодера закончились: муксер дочитывает пакеты и закрывает файл; журнал закрывается ПОСЛЕ файла.
    let encoder = Box::new(encoder);
    encoder.finish(MUXER_FINISH_TIMEOUT).expect("муксер закрыл файл");
    let journal = journal.end_recording().expect("журнал включён: файл есть");
    Some(DenoiseRecording {
        video_path,
        journal,
        counters: CounterWindow { before, at_stop, after },
        first_recorded_frame,
        _scratch: scratch,
    })
}
