//! Проба кодера перед записью: та же команда `ffmpeg`, что и в записи, на нескольких чёрных кадрах. Чего кодер не
//! умеет (или чего нет на машине), тому отказ при открытии с причиной, а не испорченный файл.
//!
//! Успех запоминается на процесс; отказ не запоминается: драйвер или программу могли поправить.

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::sync::mpsc::channel;
use std::sync::{Mutex, PoisonError};

use super::bitstream::AccessUnitSplitter;
use super::command::{VideoStreamFormat, video_args};
use super::config::DesktopRecorderConfig;
use super::process::{self, Spawned};

/// Удачные пробы этого процесса.
static PROVEN: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Проверяет, что формат `format` кодируется настройками `config`.
pub(super) fn ensure_encodable(config: &DesktopRecorderConfig, format: &VideoStreamFormat) -> Result<(), String> {
    let key = format!(
        "{} {:?} {:?} {:?} {}x{}@{}",
        config.ffmpeg_program,
        config.video_encoder,
        format.codec,
        format.pixels(),
        format.width,
        format.height,
        format.fps
    );
    if PROVEN.lock().unwrap_or_else(PoisonError::into_inner).contains(&key) {
        return Ok(());
    }
    run_probe(config, format).map_err(|reason| {
        format!(
            "кодер ПК не открылся для {:?} {:?} {}x{} @ {}: {reason}",
            format.codec,
            format.pixels(),
            format.width,
            format.height,
            format.fps
        )
    })?;
    PROVEN.lock().unwrap_or_else(PoisonError::into_inner).insert(key);
    Ok(())
}

fn run_probe(config: &DesktopRecorderConfig, format: &VideoStreamFormat) -> Result<(), String> {
    let frame_bytes = format
        .pixels()
        .frame_bytes(format.width, format.height)
        .ok_or("недопустимый размер кадра")?;
    let args = video_args(&config.video_encoder, config.encoder_async_depth.get(), format);
    let Spawned {
        guard,
        mut stdin,
        mut stdout,
    } = process::spawn(&config.ffmpeg_program, &args, config.pipe_bytes.get())?;
    let frames = config.probe_frames.get();
    let writer = process::spawn_thread("desktop-probe-input", move || {
        let black = vec![0_u8; frame_bytes];
        for _ in 0..frames {
            // Оборванная труба значит, что процесс вышел: причину скажет его stderr.
            if let Err(error) = stdin.write_all(&black) {
                tracing::debug!(%error, "проба кодера: кадр не принят");
                break;
            }
        }
    })?;
    let (sender, output) = channel();
    let reader = process::spawn_thread("desktop-probe-output", move || {
        let mut bytes = Vec::new();
        let read = stdout.read_to_end(&mut bytes).map(|_| bytes);
        // Получатель мог уже уйти по сроку.
        if sender.send(read).is_err() {
            tracing::debug!("проба кодера: вывод пришёл после срока");
        }
    })?;
    let answered = output.recv_timeout(config.packet_wait());
    if answered.is_err() {
        guard.kill();
    }
    let exit = guard.wait();
    process::join(writer);
    process::join(reader);
    let bytes = answered
        .map_err(|_timeout| {
            format!(
                "проба не ответила за {} мс: {}",
                config.packet_wait_ms,
                guard.stderr_tail()
            )
        })?
        .map_err(|error| format!("вывод пробы не читается: {error}"))?;
    exit?;
    let mut splitter = AccessUnitSplitter::new(format.codec);
    let mut units = Vec::new();
    splitter.push(&bytes, &mut units);
    splitter.finish(&mut units);
    let has_parameters = units.first().is_some_and(|unit| !unit.parameter_sets.is_empty());
    if units.len() != frames as usize || !has_parameters {
        return Err(format!(
            "проба дала {} кадров из {frames}, наборы параметров: {has_parameters}; {}",
            units.len(),
            guard.stderr_tail()
        ));
    }
    Ok(())
}
