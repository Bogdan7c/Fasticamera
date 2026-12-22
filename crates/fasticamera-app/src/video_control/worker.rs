//! Тело рабочего потока `fasticamera-video-control`: ждёт команд, исполняет их по порядку, следит за записью
//! и носителем, публикует события и снимок.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use camera_screen::VideoCommandWatermark;

use super::config::VideoControlTiming;
use super::driver::VideoRecorderDriver;
use super::shared::{ControlShared, RecordingAtPanic, SeenGenerations, WorkSleep};
use super::shutdown_policy::refusal_during_shutdown;

const LOG_TARGET: &str = "fasticamera::video_control";

/// Запускает цикл службы; паника не глотается молча: служба помечается упавшей, экран получает событие.
pub(super) fn run(shared: Arc<ControlShared>, mut driver: VideoRecorderDriver, timing: VideoControlTiming) {
    let outcome = catch_unwind(AssertUnwindSafe(|| control_loop(&shared, &mut driver, &timing)));
    match outcome {
        Ok(()) => shared.mark_exited(),
        Err(payload) => {
            // Хук паники мог уже записать отчёт с местом; берём его, иначе — текст из payload.
            let report = crate::panic_report::take_last_panic_on_this_thread()
                .unwrap_or_else(|| crate::panic_report::PanicReport::from_payload(payload.as_ref()));
            tracing::error!(target: LOG_TARGET, panic = %report.log_text(), "служба видеозаписи упала");
            // Шла ли запись, спрашиваем у самого рекордера: паника могла случиться в той же итерации, что её начала,
            // и в опубликованных снимках записи ещё нет. Если не отвечает и он, верим снимку.
            let recording = match catch_unwind(AssertUnwindSafe(|| driver.is_recording_active())) {
                Ok(true) => RecordingAtPanic::Active,
                Ok(false) | Err(_) => RecordingAtPanic::NotActiveOrUnknown,
            };
            shared.mark_panicked(recording);
        }
    }
}

fn control_loop(shared: &ControlShared, driver: &mut VideoRecorderDriver, timing: &VideoControlTiming) {
    let mut seen = SeenGenerations::default();
    let mut watermark = VideoCommandWatermark::NOTHING_PROCESSED;
    loop {
        // Сроки посчитаны по часам приложения, а спит поток по настоящим: порт говорит, сколько спать до
        // перепроверки. Раннее пробуждение срок не «истекает» — каждая итерация сверяется с часами заново.
        let until_due = driver.next_wake_in(driver.now(), timing.recording_poll);
        let sleep = WorkSleep {
            until_due,
            real: driver.real_wait(until_due),
        };
        let inbox = shared.wait_for_work(&mut seen, sleep);
        if let Some(context) = inbox.context_change {
            driver.apply_context(context);
        }
        driver.apply_presence(inbox.presence);
        driver.apply_screen_attachment(inbox.screen_attached, driver.now());

        let mut events = Vec::new();
        if !inbox.shutdown_requested {
            // Возврат из фона (или конец записи) исполняет отложенный взвод ДО команд этой итерации: взвод экран
            // просил раньше команды, а старт, пришедший в той же пачке сразу после возврата, иначе упёрся бы в
            // «превью не взведено» (взвод шёл бы только в конце итерации).
            events.extend(driver.reconcile_preview_lifecycle(driver.now()));
        }
        for command in inbox.commands {
            // Порядок паузы приложения видит заявку на камеру ещё из очереди и во время исполнения (см. `shared`),
            // поэтому отдельно «держать заранее» здесь не нужно.
            match inbox
                .shutdown_requested
                .then(|| refusal_during_shutdown(&command.intent))
                .flatten()
            {
                // Служба выключается: начинать работу поздно. Отказ — честный исход команды, водяной знак идёт дальше.
                Some(outcome) => events.push(camera_screen::VideoRecorderEvent::CommandFinished {
                    id: command.id,
                    kind: command.intent.kind(),
                    outcome,
                }),
                None => events.extend(driver.execute(command.id, command.intent, &command.context)),
            }
            watermark = VideoCommandWatermark::through(command.id);
        }
        if inbox.shutdown_requested {
            // Все команды до выключения уже исполнены (в том числе стоп); активная запись сохраняется.
            events.extend(driver.finalize_for_shutdown());
            shared.publish_preview_hold(driver.is_preview_armed());
            shared.publish(events, driver.facts(), watermark);
            return;
        }
        events.extend(driver.settle_preview_if_due(driver.now()));
        events.extend(driver.poll_recording());
        // После остановки записи (фон, перегрев): снятие взвода в фоне, взвод по возврату — до публикации, чтобы
        // порядок паузы увидел «запись дописана и взвод снят» одним снимком.
        events.extend(driver.reconcile_preview_lifecycle(driver.now()));
        driver.refresh_storage_if_due(driver.now());
        shared.publish_preview_hold(driver.is_preview_armed());
        shared.publish(events, driver.facts(), watermark);
    }
}
