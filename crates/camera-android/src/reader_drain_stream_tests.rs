//! Слив reader-а в НАСТОЯЩИЙ поток кадров: исчерпание пула — это задержка кадра, а не потеря камеры.
//!
//! Поддельный здесь только reader (очередь итогов `acquire`); поток — реальный `RawFrameStream`, так что
//! видно, что счётчики, которые потом читает рекордер серий, говорят правду.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ptr::NonNull;
use std::sync::Arc;

use camera_contract::capabilities::FpsRange;
use camera_contract::fixtures::main_wide_camera;
use camera_contract::geometry::PixelSize;
use camera_contract::lens_shading::LensShadingCalibrations;
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, ResolvedStream, TargetFrameRate};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig, ReleaseFences, ViewfinderPacing, ViewfinderPoll};
use shell_contract::clock::{BoottimeNanos, MonotonicNanos};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;
use shell_contract::sync_fence::GpuWaitFence;
use shell_contract::time_source::fake::ManualTimeSource;

use super::*;
use crate::stream_passport::build_stream_passport;

/// Шаг 30 к/с и метка первого кадра, нс.
const STEP: i64 = 33_333_333;
const FIRST: i64 = 1_000_000_000;

/// Кадр-пустышка: буфер — байт в куче.
struct HeapFrame {
    storage: Box<u8>,
}

// SAFETY: указатель ведёт на байт в куче, который живёт, пока жив сам `HeapFrame`.
unsafe impl ProducerFrame for HeapFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        let pointer = NonNull::from(&*self.storage).cast::<std::ffi::c_void>();
        // SAFETY: см. выше — буфер живёт не меньше заимствования.
        unsafe { BorrowedHardwareBuffer::from_raw(pointer) }
    }

    fn return_to_producer(self: Box<Self>, _release: ReleaseFences) {}
}

fn frame(index: i64) -> AcquireOutcome {
    AcquireOutcome::Frame(OfferedFrame {
        sensor_timestamp: SensorTimestamp::from_nanos(FIRST + index * STEP),
        acquire_fence: GpuWaitFence::already_signaled(),
        frame: Box::new(HeapFrame { storage: Box::new(0) }),
    })
}

/// Reader по сценарию: заранее заданная очередь итогов `acquire`, проба CPU не нужна.
struct ScriptedReader {
    script: RefCell<VecDeque<AcquireOutcome>>,
}

impl ScriptedReader {
    fn new(script: Vec<AcquireOutcome>) -> Self {
        Self {
            script: RefCell::new(script.into()),
        }
    }
}

impl ReaderOps for ScriptedReader {
    fn acquire_next_frame(&self) -> AcquireOutcome {
        self.script.borrow_mut().pop_front().unwrap_or(AcquireOutcome::NoBuffer)
    }

    fn copy_first_row(&self, _frame: &dyn ProducerFrame) -> Result<usize, i32> {
        Err(-1)
    }
}

/// Стоящие часы: `BOOTTIME` заведомо позже меток всех кадров сценария.
fn steady_clock() -> Arc<ManualTimeSource> {
    ManualTimeSource::starting_at(
        MonotonicNanos::from_nanos(0),
        BoottimeNanos::from_nanos(FIRST + 1_000 * STEP),
    )
}

/// Поток с видоискателем «самый свежий» без кольца: каждый кадр сразу виден потребителю.
fn started_stream() -> (RawFrameStream, RawFrameProducer, StreamEpoch) {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        snapshot_ring_budget_bytes: 0,
        // Без результатов кадр не ждёт пару: уходит потребителю сразу (с честным «метаданных нет»).
        max_pending_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let resolved = ResolvedStream {
        camera: main_wide_camera().id,
        raw_format: RawFormat::Raw10,
        buffer_size: PixelSize::new(4096, 3072),
        readout: ReadoutAspect::FourByThree,
        frame_rate: TargetFrameRate::new(30).expect("30 к/с допустимо"),
    };
    let passport = build_stream_passport(
        &resolved,
        &main_wide_camera().capabilities,
        FrameRateMechanism::PublicAeTargetRange {
            range: FpsRange { min: 30, max: 30 },
        },
        &LensShadingCalibrations::none(),
    )
    .expect("паспорт потока");
    let producer = stream.producer();
    let epoch = producer.begin_stream(Arc::new(passport)).epoch;
    (stream, producer, epoch)
}

/// Один проход слива reader-а `reader` в поток.
fn drain_into(producer: &RawFrameProducer, epoch: StreamEpoch, reader: &ScriptedReader) -> DrainOutcome {
    let gate = CallbackGate::new();
    let diagnostics = BackendDiagnostics::new(4);
    let probe = CpuAccessProbe::default();
    drain_available_frames(&DrainPorts {
        gate: &gate,
        diagnostics: &diagnostics,
        ops: reader,
        offers: producer,
        epoch,
        probe: &probe,
        time: steady_clock().as_ref(),
    })
}

/// Видоискатель забирает кадр и отпускает его (буфер возвращается камере). Возвращает (номер, метка).
fn take_and_return(stream: &RawFrameStream) -> (u64, i64) {
    match stream.viewfinder().poll_for_vsync(Instant::now()) {
        ViewfinderPoll::NewFrame(lease) => {
            let seen = (
                lease.passport().sequence.0,
                lease.passport().sensor_timestamp.as_nanos(),
            );
            lease.release_unused();
            seen
        }
        other => panic!("кадр не дошёл до видоискателя: {other:?}"),
    }
}

/// Первый проход: пять кадров (поток набрал опору темпа), потом «все maxImages на руках» — кадр 5 остался
/// в очереди reader-а.
fn first_pass_until_pool_exhausted() -> ScriptedReader {
    ScriptedReader::new(vec![
        frame(0),
        frame(1),
        frame(2),
        frame(3),
        frame(4),
        AcquireOutcome::PoolExhausted,
    ])
}

#[test]
fn pool_exhaustion_delays_a_frame_but_the_stream_counts_no_camera_loss() {
    let (stream, producer, epoch) = started_stream();
    let mut delivered = Vec::new();

    assert_eq!(
        drain_into(&producer, epoch, &first_pass_until_pool_exhausted()),
        DrainOutcome::PoolExhausted { frames: 5 }
    );
    // Потребитель вернул кадр камере — буфер освободился.
    delivered.push(take_and_return(&stream));

    // Проход 2: reader отдаёт отложенный кадр 5 и следующий кадр 6 (оба судятся по опоре темпа).
    let second_pass = ScriptedReader::new(vec![frame(5), frame(6)]);
    assert_eq!(
        drain_into(&producer, epoch, &second_pass),
        DrainOutcome::Drained { frames: 2 }
    );
    delivered.push(take_and_return(&stream));

    assert_eq!(stream.counters().dropped_pool_exhausted, 1, "исчерпание пула посчитано");
    assert_eq!(stream.camera_losses().lost_frames, 0, "но кадр не потерян");
    assert_eq!(stream.counters().frames_offered, 7, "все семь кадров дошли до потока");
    assert_eq!(stream.counters().frames_published, 7);
    // Видоискатель «самый свежий» видит только последний кадр каждого прохода (4 и 6), поэтому
    // сплошность номеров здесь держат счётчики выше (`frames_published == 7`, `lost_frames == 0`), а
    // это сравнение — лишь то, что отложенный кадр не сдвинул номер и метку последнего кадра.
    assert_eq!(delivered, vec![(4, FIRST + 4 * STEP), (6, FIRST + 6 * STEP)]);
}

#[test]
fn a_frame_that_never_left_the_reader_is_a_camera_loss() {
    let (stream, producer, epoch) = started_stream();
    // Тот же сценарий, но кадр 5 reader так и не отдал: после исчерпания пришёл сразу кадр 6.
    drain_into(&producer, epoch, &first_pass_until_pool_exhausted());
    drain_into(&producer, epoch, &ScriptedReader::new(vec![frame(6)]));
    assert_eq!(stream.counters().dropped_pool_exhausted, 1);
    assert_eq!(stream.camera_losses().lost_frames, 1, "настоящая потеря видна");
}
