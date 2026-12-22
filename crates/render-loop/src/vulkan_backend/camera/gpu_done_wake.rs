//! Сигнал «GPU закончил»: будит поток рендера событием вместо опроса по таймеру (пакет P3b сессии video 11a).
//!
//! # Зачем
//! Видеопуть отдаёт кадр кодеру и показ экрана, когда GPU закончил работу. Раньше, пока работа была в полёте, поток
//! просыпался каждую миллисекунду и опрашивал fence'ы (~1000 пробуждений в секунду на 60 к/с: лишний CPU и батарея на
//! телефоне, который и так греется). Теперь каждый сабмит шага видео и кадра экрана с отложенным показом сигналит
//! значение общего timeline-семафора, а служебный поток-ожидатель ([`gpu_vulkan::sync::GpuCompletionWatch`]) по
//! достижении значения будит поток рендера через [`RenderWake::gpu_completed`]. Почему именно timeline-семафор, а не
//! fence или `sync_fd` — в документации модуля ожидателя.
//!
//! # Владелец и запасной путь
//! Сессия камеры владеет [`GpuDoneWake`]: сабмиты шагов и кадр экрана берут у него значение сигнала
//! ([`GpuDoneWake::next_signal`]) и сообщают о принятом сабмите ([`GpuDoneWake::note_submitted`]). Нет пульта потока
//! (стенд без потока) или ожидатель не запустился/остановился — сигнала нет, а поток по [`GpuDoneWake::mode`] возвращается
//! к опросу `gpu_poll_interval_us`; причина пишется в журнал один раз и видна в статусе (`GpuWakeMode`).

use std::sync::atomic::{AtomicBool, Ordering};

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::one_shot_queue::TimelineCompletion;
use gpu_vulkan::swapchain::PresentTiming;
use gpu_vulkan::sync::{CompletionWatchHealth, GpuCompletionWatch, TimelineSemaphore};
use shell_contract::turns;

use crate::path_timing::GpuWakeMode;
use crate::thread::RenderWake;

const LOG_TARGET: &str = "fasticamera::render::gpu_done";

/// Значение сигнала для одного сабмита: семафор и число, которое сабмит выставит по завершении.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend) struct CompletionSignal<'watch> {
    /// Общий timeline-семафор ожидателя.
    pub timeline: &'watch TimelineSemaphore,
    /// Значение, строго большее всех отправленных.
    pub value: u64,
}

impl<'watch> CompletionSignal<'watch> {
    /// Тот же сигнал для очереди одноразовой работы (`OneShotSubmitter::submit_signalling_timeline`).
    pub(in crate::vulkan_backend) fn as_timeline_completion(self) -> TimelineCompletion<'watch> {
        TimelineCompletion {
            timeline: self.timeline,
            value: self.value,
        }
    }
}

enum WakeSource {
    /// Пульта потока нет: будить некого.
    NotAttached,
    /// Поток-ожидатель запущен.
    Event(GpuCompletionWatch),
    /// Поток-ожидатель не запустился: запасной опрос.
    WaiterNotStarted,
}

/// Источник событий «GPU закончил» сессии камеры (см. модуль).
pub(in crate::vulkan_backend) struct GpuDoneWake {
    source: WakeSource,
    /// Остановку ожидателя пишем в журнал один раз.
    stop_logged: AtomicBool,
}

impl std::fmt::Debug for GpuDoneWake {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "GpuDoneWake({:?})", self.mode())
    }
}

impl GpuDoneWake {
    /// Без пульта потока: событий нет, поток опрашивает по таймеру (тестовые стенды без потока рендера).
    pub(in crate::vulkan_backend) fn not_attached() -> Self {
        Self {
            source: WakeSource::NotAttached,
            stop_logged: AtomicBool::new(false),
        }
    }

    /// Запускает поток-ожидатель, будящий `wake`. Отказ запуска — в журнал и запасной опрос.
    pub(in crate::vulkan_backend) fn attach(context: &GpuContext, wake: RenderWake) -> Self {
        // Пошаговый режим: ответы GPU поток получает внутри своего хода. Служебный поток-ожидатель будил бы его «когда
        // успеет» — посреди чужого хода или нет, зависело бы от загрузки ПК, поэтому он будить не должен.
        let wakes_render = !turns::driven_by_steps();
        let source = match GpuCompletionWatch::spawn(context, move || {
            if wakes_render {
                wake.gpu_completed();
            }
        }) {
            Ok(watch) => WakeSource::Event(watch),
            Err(error) => {
                tracing::warn!(
                    target: LOG_TARGET,
                    %error,
                    "поток ожидания GPU не запущен: завершение работы GPU замечается опросом по таймеру"
                );
                WakeSource::WaiterNotStarted
            }
        };
        Self {
            source,
            stop_logged: AtomicBool::new(false),
        }
    }

    /// Чем поток узнаёт о завершении работы GPU сейчас. Остановку ожидателя (ошибка Vulkan) замечает здесь и пишет в
    /// журнал один раз: дальше сигналов нет, нужен опрос.
    pub(in crate::vulkan_backend) fn mode(&self) -> GpuWakeMode {
        match &self.source {
            WakeSource::NotAttached => GpuWakeMode::NotAttached,
            WakeSource::WaiterNotStarted => GpuWakeMode::PollingWaiterNotStarted,
            WakeSource::Event(watch) => match watch.health() {
                CompletionWatchHealth::Running => GpuWakeMode::Event,
                CompletionWatchHealth::Failed { reason } => {
                    if !self.stop_logged.swap(true, Ordering::Relaxed) {
                        tracing::warn!(
                            target: LOG_TARGET,
                            %reason,
                            "поток ожидания GPU остановился: возврат к опросу завершения по таймеру"
                        );
                    }
                    GpuWakeMode::PollingWaiterStopped
                }
            },
        }
    }

    /// Значение сигнала для следующего сабмита, если события работают (`None` — опрос: сигнал ничего не даст).
    pub(in crate::vulkan_backend) fn next_signal(&self) -> Option<CompletionSignal<'_>> {
        match (&self.source, self.mode()) {
            (WakeSource::Event(watch), GpuWakeMode::Event) => Some(CompletionSignal {
                timeline: watch.timeline(),
                value: watch.next_value(),
            }),
            _ => None,
        }
    }

    /// Сигнал для кадра экрана: нужен только отложенному показу (немедленному событие «GPU закончил» ни к чему).
    pub(in crate::vulkan_backend) fn signal_for_screen_frame(
        &self,
        timing: PresentTiming,
    ) -> Option<CompletionSignal<'_>> {
        match timing {
            PresentTiming::AfterGpuDone => self.next_signal(),
            PresentTiming::Immediate => None,
        }
    }

    /// Сабмит с сигналом `signal` принят очередью: ожидатель начинает ждать его завершения. Отказавший сабмит не
    /// сообщается (резерв значения откатывает сам сабмит).
    pub(in crate::vulkan_backend) fn note_submitted(&self, signal: CompletionSignal<'_>) {
        if let WakeSource::Event(watch) = &self.source {
            watch.note_submitted(signal.value);
        }
    }
}
