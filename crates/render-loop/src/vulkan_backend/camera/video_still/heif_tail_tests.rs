//! Тесты хвоста HEIF-видеофото на настоящем GPU (RADV, `HeadlessPresentation`, validation FULL).
//!
//! Главное доказательство пакета P4b: подключение кодера фото идёт НЕ на вызывающем потоке (на телефоне именно оно
//! стояло на пути кадра видео). Тест подставляет подключение, которое ждёт ворот: пока ворота закрыты, вызывающий
//! поток обязан вернуться из `spawn`, а ответа ещё нет; после открытия — ответ приходит с рабочего потока.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use ash::vk;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::one_shot_queue::{OneShotSubmitter, WorkStatus};
use gpu_vulkan::validation::ValidationMode;
use shell_contract::surface::{NativeSurface, PlatformWindow, SurfaceGeneration};
use shell_contract::time_source::SystemTimeSource;

use super::*;
use crate::viewfinder::{StillResponder, VideoStillAnswer};

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
/// Размер кадра хвоста: маленький, как у стенда.
const EXTENT: vk::Extent2D = vk::Extent2D { width: 64, height: 32 };
/// Сколько тест ждёт «должно случиться быстро» (ответ после открытия ворот).
const EVENTUALLY: Duration = Duration::from_secs(10);
/// Сколько ворота держатся закрытыми, если тест их не открыл: тест упадёт, а не повиснет.
const GATE_PATIENCE: Duration = Duration::from_secs(5);
/// Вызов `spawn` не должен занимать и малой доли ожидания ворот: он только создаёт поток.
const SPAWN_BUDGET: Duration = Duration::from_millis(500);

fn context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(
        DeviceProfile::HeadlessPresentation,
        ValidationMode::FULL,
    )) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. Установите {SKIP_ENV}=1, чтобы пропустить GPU-тесты осознанно"),
    }
}

struct FakeWindow;

impl PlatformWindow for FakeWindow {
    fn raw_window(&self) -> NonNull<c_void> {
        NonNull::dangling()
    }
}

/// Картинка кадра в раскладке «источник копирования» (как её оставляет компоновка видеофото).
fn image_ready_for_copy(context: &GpuContext) -> Rgba8StorageImage {
    let image = Rgba8StorageImage::new(context, EXTENT).expect("картинка кадра");
    let mut submitter = OneShotSubmitter::new(context, 1).expect("очередь подготовки");
    let work = submitter
        .submit(Vec::new(), |command_buffer| {
            image.record_prepare_for_compute_write(command_buffer);
            image.record_compute_write_to_transfer_read(command_buffer);
            Ok::<(), gpu_vulkan::error::GpuError>(())
        })
        .expect("подготовка раскладки");
    let deadline = Instant::now() + EVENTUALLY;
    loop {
        match submitter.poll(&work) {
            WorkStatus::Completed(_) => return image,
            WorkStatus::Pending => {
                assert!(Instant::now() < deadline, "подготовка картинки не завершилась");
                std::thread::sleep(Duration::from_millis(1));
            }
            WorkStatus::Failed(error) => panic!("подготовка картинки сорвалась: {error:?}"),
        }
    }
}

const IDENTITY: AwbFrameIdentity = AwbFrameIdentity {
    sequence: 41,
    sensor_timestamp_nanos: 4_100,
    frame_number: None,
};

fn tail_job(context: &GpuContext) -> (HeifTailJob, Receiver<VideoStillAnswer>) {
    let (sender, receiver) = mpsc::sync_channel(1);
    let job = HeifTailJob {
        image: image_ready_for_copy(context),
        surface: NativeSurface::new(SurfaceGeneration::new(1), Box::new(FakeWindow)),
        extent: EXTENT,
        identity: IDENTITY,
        ticket: JobTicket::new(StillResponder::new(sender), Instant::now()),
    };
    (job, receiver)
}

/// Подключение за воротами: сообщает, на каком потоке оно вызвано, ждёт ворот и только потом подключает по-настоящему.
struct GatedAttacher {
    entered_on: SyncSender<ThreadId>,
    gate: Receiver<()>,
    after_attach: fn(&mut EncoderInputTarget),
}

impl EncoderAttacher for GatedAttacher {
    fn attach(
        &self,
        context: &GpuContext,
        surface: PresentationSurface,
        extent: vk::Extent2D,
    ) -> Result<EncoderInputTarget, EncoderAttachError> {
        let _ = self.entered_on.send(std::thread::current().id());
        // Ворота не открыли за терпение: подключение сообщает отказом, а не висит.
        let gate_opened = self.gate.recv_timeout(GATE_PATIENCE).is_ok();
        let mut target = if gate_opened {
            EncoderInputTarget::attach(context, surface, extent)?
        } else {
            // Нулевой размер — заведомый отказ настоящего подключения: тест увидит ошибку, а не зависание.
            EncoderInputTarget::attach(context, surface, vk::Extent2D { width: 0, height: 0 })?
        };
        (self.after_attach)(&mut target);
        Ok(target)
    }
}

fn gated_attacher(after_attach: fn(&mut EncoderInputTarget)) -> (GatedAttacher, Receiver<ThreadId>, SyncSender<()>) {
    let (entered_sender, entered_receiver) = mpsc::sync_channel(1);
    let (gate_sender, gate_receiver) = mpsc::sync_channel(1);
    let attacher = GatedAttacher {
        entered_on: entered_sender,
        gate: gate_receiver,
        after_attach,
    };
    (attacher, entered_receiver, gate_sender)
}

fn leave_target_as_is(_target: &mut EncoderInputTarget) {}

/// Подключение, которое отказывает всегда (нулевой размер не принимает даже настоящий `attach`).
struct RefusingAttacher;

impl EncoderAttacher for RefusingAttacher {
    fn attach(
        &self,
        context: &GpuContext,
        surface: PresentationSurface,
        _extent: vk::Extent2D,
    ) -> Result<EncoderInputTarget, EncoderAttachError> {
        EncoderInputTarget::attach(context, surface, vk::Extent2D { width: 0, height: 0 })
    }
}

/// Корень пакета: пока подключение кодера занято (ворота закрыты), вызывающий поток возвращается из `spawn`
/// немедленно, ответа ещё нет, а подключение выполняется НА ДРУГОМ потоке. После открытия ворот приложение получает
/// успешный ответ HEIF с кадром в поверхности кодера. Положить подключение обратно на вызывающий поток — тест падает:
/// `spawn` не вернулся бы до открытия ворот.
#[test]
fn the_encoder_attach_runs_on_the_worker_thread_while_the_caller_is_free() {
    let Some(context) = context_or_skip() else { return };
    let (job, answers) = tail_job(&context);
    let (attacher, entered_on, gate) = gated_attacher(leave_target_as_is);

    let before_spawn = Instant::now();
    let tail = HeifTail::spawn(&context, job, attacher, SystemTimeSource::shared())
        .unwrap_or_else(|refused| panic!("{}", refused.reason));
    assert!(
        before_spawn.elapsed() < SPAWN_BUDGET,
        "вызывающий поток вернулся из spawn без ожидания подключения кодера: {:?}",
        before_spawn.elapsed()
    );
    let attach_thread = entered_on
        .recv_timeout(EVENTUALLY)
        .expect("подключение кодера началось на рабочем потоке");
    assert_ne!(
        attach_thread,
        std::thread::current().id(),
        "подключение кодера выполняется не на вызывающем потоке"
    );
    assert!(
        matches!(answers.try_recv(), Err(mpsc::TryRecvError::Empty)),
        "пока подключение занято, ответа нет"
    );
    assert!(!tail.is_finished());

    gate.send(()).expect("открываем ворота подключения");
    let captured = answers
        .recv_timeout(EVENTUALLY)
        .expect("ответ пришёл после открытия ворот")
        .expect("фото HEIF снято");
    assert_eq!(captured.kind, VideoStillKind::Heif);
    assert_eq!((captured.width, captured.height), (EXTENT.width, EXTENT.height));
    assert_eq!(captured.pixels, VideoStillPixels::InEncoderSurface);
    assert_eq!(captured.sequence, IDENTITY.sequence);
    assert_eq!(captured.sensor_timestamp_nanos, IDENTITY.sensor_timestamp_nanos);

    let report = tail
        .cancel_and_finish(EVENTUALLY)
        .unwrap_or_else(|_| panic!("хвост закончился"));
    assert!(report.unanswered.is_none(), "ответ ушёл, билет не остался");
    assert!(report.retired.is_none(), "показ закончен, отложенной цели нет");
    context.wait_idle().expect("GPU простаивает");
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}

/// Сбой подключения кодера — типизированный отказ с названием этапа, а не молчание и не ответ об успехе; хвост
/// заканчивается без отложенной цели.
#[test]
fn a_failed_encoder_attach_answers_a_refusal_naming_the_attach_stage() {
    let Some(context) = context_or_skip() else { return };
    let (job, answers) = tail_job(&context);
    let tail = HeifTail::spawn(&context, job, RefusingAttacher, SystemTimeSource::shared())
        .unwrap_or_else(|refused| panic!("{}", refused.reason));
    let refusal = answers
        .recv_timeout(EVENTUALLY)
        .expect("ответ пришёл")
        .expect_err("подключение отказало: ответ — отказ");
    assert!(refusal.contains("attach поверхности HEIF видеофото"), "{refusal}");
    let report = tail
        .cancel_and_finish(EVENTUALLY)
        .unwrap_or_else(|_| panic!("хвост закончился"));
    assert!(report.retired.is_none() && report.unanswered.is_none());
}

/// Остановка не виснет на подключении кодера: `cancel_and_finish` возвращается за свой срок с `None` (поток доживает),
/// а закрытие сессии не ждёт драйвер бесконечно. Потом ворота открываются, поток доживает и отвечает сам.
#[test]
fn cancelling_a_tail_stuck_in_the_encoder_attach_returns_within_its_wait() {
    let Some(context) = context_or_skip() else { return };
    let (job, answers) = tail_job(&context);
    let (attacher, entered_on, gate) = gated_attacher(leave_target_as_is);
    let tail = HeifTail::spawn(&context, job, attacher, SystemTimeSource::shared())
        .unwrap_or_else(|refused| panic!("{}", refused.reason));
    entered_on.recv_timeout(EVENTUALLY).expect("подключение началось");

    let wait = Duration::from_millis(60);
    let started = Instant::now();
    let Err(still_running) = tail.cancel_and_finish(wait) else {
        panic!("хвост ещё в подключении кодера: остановка не должна была дождаться его конца");
    };
    assert!(
        started.elapsed() < wait + Duration::from_millis(400),
        "остановка вернулась за свой срок: {:?}",
        started.elapsed()
    );

    // Хвост остался у владельца: открываем ворота, он доживает и отвечает сам (поток дожидаемся: без этого
    // процесс теста мог бы завершиться посреди разбора объектов Vulkan).
    gate.send(()).expect("открываем ворота");
    let answer = answers
        .recv_timeout(EVENTUALLY)
        .expect("брошенный хвост всё равно отвечает");
    assert!(answer.is_ok(), "{answer:?}");
    let report = still_running.into_report();
    assert!(report.unanswered.is_none() && report.retired.is_none());
}

/// Показ, который опросом не дождаться (устройство без `VK_EXT_swapchain_maintenance1`), хвост не держит у себя: кадр
/// показан — ответ об успехе уходит, а цель с доказательством отдаётся потоку рендера (`retired`) и разбирается там.
#[cfg(feature = "fault-injection")]
#[test]
fn a_presentation_that_cannot_be_polled_is_answered_and_handed_over_for_the_owner_to_finish() {
    let Some(context) = context_or_skip() else { return };
    let (job, answers) = tail_job(&context);
    let (attacher, _entered_on, gate) = gated_attacher(EncoderInputTarget::force_device_wide_wait_for_test);
    gate.send(()).expect("ворота открыты заранее");
    let tail = HeifTail::spawn(&context, job, attacher, SystemTimeSource::shared())
        .unwrap_or_else(|refused| panic!("{}", refused.reason));

    let captured = answers
        .recv_timeout(EVENTUALLY)
        .expect("ответ пришёл")
        .expect("кадр показан, фото снято");
    assert_eq!(captured.kind, VideoStillKind::Heif);
    let report = tail
        .cancel_and_finish(EVENTUALLY)
        .unwrap_or_else(|_| panic!("хвост закончился"));
    let retired = report.retired.expect("цель отдана владельцу на доработку");
    assert!(report.unanswered.is_none());
    // Владелец разбирает цель (на простое устройства): поверхность кодера возвращается, ничего не течёт.
    retired
        .target
        .detach(&retired.proof)
        .expect("цель разобрана владельцем");
    context.wait_idle().expect("GPU простаивает");
    assert_eq!(
        context.validation_report().errors,
        0,
        "{:?}",
        context.validation_report()
    );
}
