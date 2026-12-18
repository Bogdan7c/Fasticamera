//! Подключение кодера у `CameraSession`: запуск построения цели на служебном потоке, установка готового приёмника
//! в видеопуть, отмена и очередь итогов для журнала команд.
//!
//! Владение: подключение «в полёте» держит [`EncoderAttachSlot`] контроллера видеопути (см.
//! `video_path/encoder_attach.rs`); здесь — переходы фаз, которые трогают видеопуть и измеритель.
//!
//! Граница записи. Пока цель строится, видоискатель идёт штатно, и выходы видеоцепочки уходят на экран без записи.
//! При установке готового приёмника [`CameraSession::attach_video_encoder`] поднимает действующую границу старта над
//! самым новым из ушедших выходов и считает их (`gap_frames`): файл начинается с первого кадра ПОСЛЕ готовности
//! кодера, ни один кадр после границы подключением не теряется, а сдвиг начала виден в отчёте `recording_start`.

use std::time::Instant;

use super::super::pipelines::CameraPipelines;
use super::super::video_path::encoder_attach::{AttachPoll, AttachRequestFacts, EncoderSinkBuild, ReadyEncoderAttach};
use super::CameraSession;
use crate::path_timing::EncoderAttachTiming;
use crate::viewfinder::{VideoProbeCommandOutcome, VideoProbeCommandRecord};

impl CameraSession {
    /// Подключает пульт пробуждения потока рендера к слоту подключения кодера: служебный поток будит им поток
    /// рендера, когда цель готова.
    pub(in crate::vulkan_backend) fn set_encoder_attach_wake(&mut self, wake: crate::thread::RenderWake) {
        self.video_path.encoder_attach_mut().set_wake(wake);
    }

    /// Запускает построение приёмника кодера на служебном потоке и сразу возвращается: поток рендера не ждёт цель.
    /// `received_at` — момент получения команды (от него считается, сколько запись ждала кодер). Запрос уже
    /// проверен [`Self::check_encoder_request`]. Итог — [`VideoProbeCommandOutcome::AttachInFlight`] или отказ запуска.
    pub(in crate::vulkan_backend) fn begin_encoder_attach(
        &mut self,
        build: EncoderSinkBuild,
        request: AttachRequestFacts,
        received_at: Instant,
    ) -> VideoProbeCommandOutcome {
        match self.video_path.encoder_attach_mut().begin(build, request, received_at) {
            Ok(()) => VideoProbeCommandOutcome::AttachInFlight,
            Err(refusal) => refusal,
        }
    }

    /// Опрос подключения на пробуждении потока: готовый приёмник устанавливается в видеопуть здесь же, на потоке
    /// рендера. Ничего не ждёт. Итог подключения (успех или отказ установки) попадает в очередь итогов.
    pub(in crate::vulkan_backend) fn poll_encoder_attach(&mut self, pipelines: &mut CameraPipelines) {
        let ReadyEncoderAttach {
            sink,
            request,
            measurements,
        } = match self.video_path.encoder_attach_mut().poll() {
            AttachPoll::Ready(ready) => *ready,
            AttachPoll::Idle | AttachPoll::Building | AttachPoll::Failed => return,
        };
        let install_started = Instant::now();
        let outcome = self.attach_video_encoder(pipelines, sink, request.starts_at, request.file_orientation);
        let installed_at = Instant::now();
        if outcome == VideoProbeCommandOutcome::Applied {
            self.viewfinder
                .path_timing()
                .record_encoder_attach(EncoderAttachTiming {
                    attach_number: 0,
                    command_on_render_thread: measurements.command_on_render_thread,
                    job_start_delay: measurements.job_start_delay,
                    build: measurements.build_stages,
                    job_total: measurements.job_total,
                    ready_to_install: measurements.ready_to_install,
                    install_on_render_thread: installed_at.saturating_duration_since(install_started),
                    command_to_installed: installed_at.saturating_duration_since(measurements.command_received_at),
                });
        }
        self.video_path.encoder_attach_mut().complete(outcome);
    }

    /// Отменяет подключение кодера в полёте (стоп или снятие взвода до готовности цели). `true` — оно было.
    pub(in crate::vulkan_backend) fn cancel_encoder_attach(&mut self) -> bool {
        self.video_path.encoder_attach_mut().cancel()
    }

    /// Итоги подключения кодера, завершившегося после ответа на команду (каждый выдаётся один раз).
    pub(in crate::vulkan_backend) fn drain_finished_video_commands(&mut self) -> Vec<VideoProbeCommandRecord> {
        let mut finished = self.video_path.encoder_attach_mut().drain_finished();
        finished.extend(self.drain_finished_scene_events());
        finished
    }
}
