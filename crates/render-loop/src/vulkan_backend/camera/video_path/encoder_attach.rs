//! Подключение приёмника кодера вне потока рендера (`AttachEncoder` не останавливает видоискатель).
//!
//! # Зачем
//! Построение цели кодера (поверхность, swapchain на 18 картинок 4K, представления, компоновщики) занимало 85–640 мс
//! и раньше шло прямо в обработчике команды на потоке рендера. Всё это время поток не принимал кадры камеры: очередь
//! переполнялась, камера теряла буферы, видоискатель замирал, а в начале файла оставалась дыра.
//!
//! # Устройство
//! * [`EncoderAttachSlot`] — владелец подключения «в полёте»: одно задание на служебном потоке, канал результата,
//!   пульт пробуждения и очередь итогов для журнала команд. Больше им никто не владеет.
//! * Задание строит приёмник и отдаёт его по каналу: цель принадлежит ровно одному потоку в каждый момент, поэтому
//!   внешняя синхронизация Vulkan (`VkSurfaceKHR` и `VkSwapchainKHR` в `vkCreateSwapchainKHR`, swapchain в
//!   `vkAcquireNextImageKHR` и `vkQueuePresentKHR`) соблюдена: передача через канал — барьер памяти между потоками.
//!   Очередь Vulkan задание не трогает (она под замком контекста и нужна только потоку рендера).
//! * Поток рендера на пробуждениях опрашивает слот без ожидания ([`EncoderAttachSlot::poll`]) и сам устанавливает
//!   готовый приёмник в видеопуть. Всё, что видит видеопуть (граница старта, заморозка ориентации), происходит
//!   в момент установки, на потоке рендера, одним вызовом.
//!
//! # Инварианты
//! * В полёте не больше одного подключения.
//! * Приёмник никогда не уничтожается на потоке рендера «молча»: брошенное подключение (отмена, снятие пути, закрытие
//!   сессии) освобождает свой приёмник на служебном потоке, когда построение закончится.
//! * Любой исход подключения (успех, отказ цели, отмена, падение служебного потока) становится ровно одной
//!   записью итога для журнала команд.

use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::{Duration, Instant};

#[cfg(not(target_os = "android"))]
use shell_contract::turns;
use video_stabilization::VideoOrientationHint;

use crate::path_timing::EncoderTargetBuildStages;
use crate::thread::RenderWake;
use crate::viewfinder::{RecordBoundary, VideoProbeCommandKind, VideoProbeCommandOutcome, VideoProbeCommandRecord};
use crate::vulkan_backend::camera::video_probe::VideoProbeSinkBackend;

const LOG_TARGET: &str = "fasticamera::render::video_path";

/// Итог построения приёмника: готовый приёмник или исход-отказ (причина сбоя цели).
pub(in crate::vulkan_backend) type SinkBuildResult = Result<Box<dyn VideoProbeSinkBackend>, VideoProbeCommandOutcome>;

/// Работа служебного потока: построить приёмник (в бою — `VulkanVideoEncoderSink::attach`, в стенде — подставной).
pub(in crate::vulkan_backend) type EncoderSinkBuild = Box<dyn FnOnce() -> SinkBuildResult + Send + 'static>;

/// Параметры запроса, нужные при установке готового приёмника (приходят с командой, живут до установки).
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend) struct AttachRequestFacts {
    /// Граница старта, которую запросило приложение (до установки выходы цепочки могут её обогнать).
    pub starts_at: RecordBoundary,
    /// Ориентация файла: ею замораживается «верх» стабилизатора на время записи.
    pub file_orientation: VideoOrientationHint,
}

/// Что служебный поток отдаёт потоку рендера.
struct JobReport {
    sink: SinkBuildResult,
    /// От запуска задания до начала работы потока.
    start_delay: Duration,
    /// Работа задания целиком.
    total: Duration,
    /// Когда результат готов (для замера ожидания установки).
    finished_at: Instant,
}

/// Подключение в полёте.
struct PendingEncoderAttach {
    receiver: Receiver<JobReport>,
    request: AttachRequestFacts,
    /// Когда рендер получил команду (от этого момента запись ждёт кодер).
    command_received_at: Instant,
    /// Синхронная часть команды на потоке рендера (проверка и запуск задания).
    command_on_render_thread: Duration,
}

/// Готовый к установке приёмник с замерами подключения.
pub(in crate::vulkan_backend::camera) struct ReadyEncoderAttach {
    pub sink: Box<dyn VideoProbeSinkBackend>,
    pub request: AttachRequestFacts,
    /// Замеры до установки; поток рендера дополняет их установкой.
    pub measurements: AttachMeasurements,
}

/// Замеры подключения, снятые до установки (после установки добавляются `install_on_render_thread` и итог).
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct AttachMeasurements {
    pub command_received_at: Instant,
    pub command_on_render_thread: Duration,
    pub job_start_delay: Duration,
    pub job_total: Duration,
    pub build_stages: EncoderTargetBuildStages,
    /// От готовности приёмника до его выдачи потоку рендера.
    pub ready_to_install: Duration,
}

/// Исход опроса слота.
pub(in crate::vulkan_backend::camera) enum AttachPoll {
    /// Подключения в полёте нет.
    Idle,
    /// Цель ещё строится.
    Building,
    /// Приёмник готов: его нужно установить в видеопуть (в `Box`: вариант заметно больше остальных).
    Ready(Box<ReadyEncoderAttach>),
    /// Цель не построена: итог уже в очереди итогов (отказ с причиной или падение служебного потока).
    Failed,
}

/// Владелец подключения кодера «в полёте» и очереди итогов (см. описание модуля).
#[derive(Default)]
pub(in crate::vulkan_backend::camera) struct EncoderAttachSlot {
    pending: Option<PendingEncoderAttach>,
    /// Пульт пробуждения потока рендера: задание будит его по готовности (`None` — стенд без потока рендера).
    wake: Option<RenderWake>,
    /// Итоги, ждущие журнала команд.
    finished: Vec<VideoProbeCommandRecord>,
}

impl EncoderAttachSlot {
    /// Подключает пульт пробуждения потока рендера.
    pub fn set_wake(&mut self, wake: RenderWake) {
        self.wake = Some(wake);
    }

    /// Идёт ли подключение (цель строится или готова, но ещё не установлена).
    pub fn is_in_flight(&self) -> bool {
        self.pending.is_some()
    }

    /// Запускает построение приёмника на служебном потоке. Не ждёт его. `Err` — задание не запущено (поток не
    /// стартовал, подключение уже идёт), итог-отказ возвращается вызывающему; `build` при этом отпущен, а вместе
    /// с ним и поверхность окна, которую он держит.
    pub fn begin(
        &mut self,
        build: EncoderSinkBuild,
        request: AttachRequestFacts,
        command_received_at: Instant,
    ) -> Result<(), VideoProbeCommandOutcome> {
        if self.pending.is_some() {
            return Err(VideoProbeCommandOutcome::AlreadyAttached);
        }
        let (sender, receiver) = channel::<JobReport>();
        let wake = self.wake.clone();
        let spawned_at = Instant::now();
        let spawn = std::thread::Builder::new()
            .name("fasticamera-encoder-attach".to_owned())
            .spawn(move || {
                let started_at = Instant::now();
                let sink = build();
                let report = JobReport {
                    sink,
                    start_delay: started_at.saturating_duration_since(spawned_at),
                    total: started_at.elapsed(),
                    finished_at: Instant::now(),
                };
                if let Err(unclaimed) = sender.send(report) {
                    // Подключение отменено, пока цель строилась: она никому не нужна. Освобождаем её здесь, а не на
                    // потоке рендера: ожидание простоя и уничтожение swapchain не должны останавливать видоискатель.
                    release_unclaimed_sink(unclaimed.0.sink);
                }
                if let Some(wake) = wake {
                    wake.wake_now();
                }
            });
        let thread = match spawn {
            Ok(thread) => thread,
            Err(error) => {
                tracing::error!(target: LOG_TARGET, %error, "не удалось запустить поток подключения кодера");
                return Err(VideoProbeCommandOutcome::Rejected {
                    reason: format!("не удалось запустить поток подключения кодера: {error}"),
                });
            }
        };
        // Пошаговый режим: поток рендера ждёт цель здесь же, в своём ходу, — первый опрос отвечает одинаково в каждом
        // прогоне. В живом режиме поток отпускается и доживает сам (ответ заберёт `poll`).
        #[cfg(not(target_os = "android"))]
        if turns::driven_by_steps() && thread.join().is_err() {
            tracing::error!(target: LOG_TARGET, "поток подключения кодера упал");
        }
        #[cfg(target_os = "android")]
        drop(thread);
        self.pending = Some(PendingEncoderAttach {
            receiver,
            request,
            command_received_at,
            command_on_render_thread: command_received_at.elapsed(),
        });
        Ok(())
    }

    /// Опрос без ожидания. Готовый приёмник выходит из слота (слот свободен), отказ цели записывается итогом.
    pub fn poll(&mut self) -> AttachPoll {
        let Some(pending) = self.pending.as_ref() else {
            return AttachPoll::Idle;
        };
        let report = match pending.receiver.try_recv() {
            Ok(report) => report,
            Err(TryRecvError::Empty) => return AttachPoll::Building,
            Err(TryRecvError::Disconnected) => {
                // Служебный поток закончился, не отдав результат: упал внутри построения цели.
                self.pending = None;
                tracing::error!(target: LOG_TARGET, "поток подключения кодера завершился без результата");
                self.complete(VideoProbeCommandOutcome::Rejected {
                    reason: "поток подключения кодера завершился без результата".to_owned(),
                });
                return AttachPoll::Failed;
            }
        };
        let Some(pending) = self.pending.take() else {
            return AttachPoll::Idle;
        };
        match report.sink {
            Ok(sink) => {
                let build_stages = sink.build_stages().unwrap_or_default();
                AttachPoll::Ready(Box::new(ReadyEncoderAttach {
                    sink,
                    request: pending.request,
                    measurements: AttachMeasurements {
                        command_received_at: pending.command_received_at,
                        command_on_render_thread: pending.command_on_render_thread,
                        job_start_delay: report.start_delay,
                        job_total: report.total,
                        build_stages,
                        ready_to_install: report.finished_at.elapsed(),
                    },
                }))
            }
            Err(outcome) => {
                self.complete(outcome);
                AttachPoll::Failed
            }
        }
    }

    /// Отменяет подключение в полёте. Приёмник, который задание достроит, отпустит само задание. Итог — запись
    /// [`VideoProbeCommandOutcome::AttachCancelled`]. `false` — подключения в полёте не было, ничего не изменилось.
    pub fn cancel(&mut self) -> bool {
        if self.pending.take().is_none() {
            return false;
        }
        self.complete(VideoProbeCommandOutcome::AttachCancelled);
        true
    }

    /// Записывает итог подключения кодера (журнал команд узнает его при следующем опросе).
    pub fn complete(&mut self, outcome: VideoProbeCommandOutcome) {
        self.finished.push(VideoProbeCommandRecord {
            kind: VideoProbeCommandKind::AttachEncoder,
            outcome,
        });
    }

    /// Отдаёт накопленные итоги (каждый — один раз).
    pub fn drain_finished(&mut self) -> Vec<VideoProbeCommandRecord> {
        std::mem::take(&mut self.finished)
    }
}

/// Приёмник, которого никто не ждёт: отпускается с ожиданием простоя на служебном потоке.
fn release_unclaimed_sink(sink: SinkBuildResult) {
    if let Ok(sink) = sink
        && let Err(error) = sink.detach()
    {
        tracing::warn!(target: LOG_TARGET, %error, "ошибка отпускания неиспользованного приёмника кодера");
    }
}

#[cfg(test)]
#[path = "encoder_attach_tests.rs"]
mod tests;
