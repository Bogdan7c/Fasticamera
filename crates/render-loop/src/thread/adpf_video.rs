//! Подсказка системе о работе ШАГА ВИДЕО (ADPF, пакет P7 сессии video 11a): инструмент замера, не продукт.
//!
//! Часть модуля ADPF потока рендера ([`super::AdpfReporter`]): ему же принадлежит правило «что является единицей
//! работы». Пока видеопуть взведён и переключатель `video_path_ab.performance_hint` включён, единица работы —
//! шаг видео (кадр камеры), а не кадр экрана:
//! * фактическая длительность = время GPU шага (метки шага) + время CPU шага; оба числа приходят от бэкенда как
//!   факты ([`VideoStepWork`]), решений бэкенд не принимает;
//! * период = период кадров камеры (сконфигурированная частота потока, а не такт экрана: шаги идут по приходу
//!   кадра камеры, 60 Гц экрана и 120 Гц режима дисплея к ним отношения не имеют);
//! * цель = период × доля из переключателя; смена частоты камеры (60 → 30) обновляет цель в живой сессии.
//!
//! # Что было до этого
//! Существующий отчёт ADPF привязан к кадрам ЭКРАНА: CPU — `render_and_present`, GPU — метки кадра показа, период
//! — период дисплея. Работа шага видео (ISP, шумодав, варп, запись в кодер — основная цена видеорежима) в нём не
//! участвует вовсе, а цель считается от периода экрана; для видео он давал бы системе «кадр занимает 1–2 мс».
//! Поэтому в режиме шагов видео кадры экрана отдельно НЕ отчитываются (их работа в видеорежиме — малая добавка,
//! а смешивать два ритма в одной сессии нельзя: цель дёргалась бы на каждом кадре). Сессия экрана на это время
//! закрывается ([`super::AdpfReporter::video_workload_changed`]) и создаётся заново после снятия взвода.
//!
//! # Сессия
//! Создаётся ЛЕНИВО на первой готовой работе шага (цель зависит от периода камеры, а он известен только с
//! кадром) и на потоке рендера (`current_thread`). Закрывается снятием взвода видеопути или остановкой потока
//! (`Drop`). Отказ создания — честное `Unsupported`/`Failed` и НИКАКИХ повторов на каждом кадре: следующая попытка
//! только при новом взводе видеопути. Отказ отчёта или смены цели — счётчик и запись в журнал, сессия живёт.

use std::sync::Arc;
use std::time::Duration;

use shell_contract::performance_hint::{FrameWork, PerformanceHintError, PerformanceHintService};

use super::{ActiveSession, AdpfSessionState, LOG_TARGET, TARGET_UPDATE_MIN_CHANGE};
use crate::backend::{
    VideoStepHintDelivery, VideoStepHintReport, VideoStepHintReporting, VideoStepTargetUpdate, VideoStepWork,
};
use crate::config::VideoPerformanceHint;
use crate::viewfinder::VideoWorkload;

/// Снимок состояния подсказки по шагам видео (часть статуса потока: попадает в отчёт `video-budget`).
/// Счётчики накопительные за жизнь потока; текст ошибки в снимок не входит (он `Copy`) — он пишется в журнал.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VideoStepHintStatus {
    /// Действующий переключатель (значение из конфига запуска).
    pub mode: VideoPerformanceHint,
    /// Состояние сессии: `Disabled` — выключено; `Pending` — включено, сессия создастся на первой работе шага;
    /// `Active` — сессия действует; `Unsupported`/`Failed` — создание не удалось (повтор при новом взводе).
    pub session: AdpfSessionState,
    /// Действующая цель длительности шага (`None` — сессии нет).
    pub target: Option<Duration>,
    /// Фактическая длительность (CPU + GPU) последнего отправленного отчёта.
    pub last_actual: Option<Duration>,
    /// Сколько сессий создано.
    pub sessions_created: u64,
    /// Сколько раз создание сессии не удалось (включая «не поддерживается»).
    pub session_create_failures: u64,
    /// Сколько раз цель отправлена заново (смена частоты камеры).
    pub target_updates: u64,
    /// Сколько смен цели не удалось.
    pub target_update_failures: u64,
    /// Сколько отчётов о шагах принято системой.
    pub reports_sent: u64,
    /// Отчёты, которые система отвергла.
    pub report_failures: u64,
    /// Шаги, чьи числа не годились для отчёта (нулевая длительность, нулевой период) — не отправлялись.
    pub invalid_steps: u64,
}

/// Отчёты ADPF по шагам видео (см. модуль).
pub(super) struct VideoStepHints {
    service: Arc<dyn PerformanceHintService>,
    /// Взведён ли видеопуть (по последнему `workload_changed`).
    armed: bool,
    session: Option<ActiveSession>,
    status: VideoStepHintStatus,
}

impl VideoStepHints {
    pub(super) fn new(mode: VideoPerformanceHint, service: Arc<dyn PerformanceHintService>) -> Self {
        let mut hints = Self {
            service,
            armed: false,
            session: None,
            status: VideoStepHintStatus::default(),
        };
        hints.set_mode(mode);
        hints
    }

    /// Задаёт переключатель на старте потока.
    pub(super) fn set_mode(&mut self, mode: VideoPerformanceHint) {
        self.status.mode = mode;
        self.status.session = if mode.is_enabled() {
            AdpfSessionState::Pending
        } else {
            AdpfSessionState::Disabled
        };
    }

    /// Снимок для статуса.
    pub(super) fn status(&self) -> VideoStepHintStatus {
        self.status
    }

    /// Единица работы ADPF сейчас — шаг видео: переключатель включён и видеопуть взведён. Пока это так, кадры
    /// экрана отдельно не отчитываются.
    pub(super) fn takes_over_work_reports(&self) -> bool {
        self.status.mode.is_enabled() && self.armed
    }

    /// Поток сообщает состояние видеопути на каждой итерации; действует только смена. Снятие взвода закрывает
    /// сессию (`Drop` у системы), новый взвод даёт новую попытку создания, в том числе после отказа.
    pub(super) fn workload_changed(&mut self, workload: VideoWorkload) {
        let armed = workload == VideoWorkload::Armed;
        if armed == self.armed {
            return;
        }
        self.armed = armed;
        if !self.status.mode.is_enabled() {
            return;
        }
        self.session = None;
        self.status.target = None;
        // И после снятия, и после взвода подсказка включена, а сессии нет: она ждёт первой работы шага (при снятии
        // — следующего взвода). Это «ждёт», а не «выключена».
        self.status.session = AdpfSessionState::Pending;
    }

    /// Работы шагов, чьи метки GPU собраны: по одному отчёту на шаг. Вне взведённого пути (или при выключенном
    /// переключателе) работы отбрасываются без единого вызова системы.
    ///
    /// Возвращает факты: что реально отправлено системе по каждому шагу (отчёт и смена цели) — для журнала «чёрного
    /// ящика»; решений журнал не принимает. Шаг, чьи числа не годились и ничего не ушло, фактов не даёт. Пока
    /// подсказка выключена или бэкенду факты не нужны (`reporting`), возвращается пустой список без аллокации: отправка
    /// системе и счётчики статуса от этого не зависят.
    pub(super) fn steps_finished(
        &mut self,
        works: &[VideoStepWork],
        reporting: VideoStepHintReporting,
    ) -> Vec<VideoStepHintReport> {
        let mut sent = Vec::new();
        if !self.takes_over_work_reports() {
            return sent;
        }
        for work in works {
            let Some(target) = self.target_for(work) else {
                continue;
            };
            if self.status.session == AdpfSessionState::Pending {
                self.create_session(target);
            }
            if self.session.is_none() {
                // Не поддерживается или не создалась: повторов на каждом шаге нет, остальные работы пропадают.
                return sent;
            }
            let target_update = self.update_target_if_changed(target);
            let report = self.report(work, target_update);
            if reporting == VideoStepHintReporting::Wanted {
                sent.extend(report);
            }
        }
        sent
    }

    /// Цель шага: период кадров камеры × доля из переключателя. `None` — число не годится (нулевой период).
    fn target_for(&mut self, work: &VideoStepWork) -> Option<Duration> {
        let VideoPerformanceHint::VideoStep { target_fraction } = self.status.mode else {
            return None;
        };
        if work.camera_frame_period.is_zero() {
            self.status.invalid_steps += 1;
            return None;
        }
        Some(work.camera_frame_period.mul_f64(target_fraction.get()))
    }

    fn create_session(&mut self, target: Duration) {
        let created = self
            .service
            .current_thread()
            .and_then(|thread| self.service.create_session(&[thread], target));
        match created {
            Ok(session) => {
                self.status.sessions_created += 1;
                self.status.session = AdpfSessionState::Active;
                self.status.target = Some(target);
                self.session = Some(ActiveSession { session, target });
                tracing::info!(
                    target: LOG_TARGET,
                    hint = ?self.status.mode,
                    target_us = target.as_micros(),
                    "сессия ADPF для шагов видео создана"
                );
            }
            Err(error) => {
                self.status.session_create_failures += 1;
                self.status.session = match error {
                    PerformanceHintError::Unsupported { .. } => AdpfSessionState::Unsupported,
                    PerformanceHintError::Failed { .. } | PerformanceHintError::InvalidWork(_) => {
                        AdpfSessionState::Failed
                    }
                };
                tracing::warn!(
                    target: LOG_TARGET,
                    %error,
                    "сессия ADPF для шагов видео не создана: подсказок не будет до нового взвода видеопути"
                );
            }
        }
    }

    /// Отправляет новую цель, если она ушла от действующей сильнее порога. Итог — что было с целью: не менялась,
    /// отправлена или отвергнута системой (прежняя цель остаётся).
    fn update_target_if_changed(&mut self, target: Duration) -> VideoStepTargetUpdate {
        let Some(active) = self.session.as_mut() else {
            return VideoStepTargetUpdate::Unchanged;
        };
        let current = active.target.as_secs_f64();
        let change = (target.as_secs_f64() - current).abs() / current.max(f64::MIN_POSITIVE);
        if change < TARGET_UPDATE_MIN_CHANGE {
            return VideoStepTargetUpdate::Unchanged;
        }
        match active.session.update_target(target) {
            Ok(()) => {
                active.target = target;
                self.status.target = Some(target);
                self.status.target_updates += 1;
                VideoStepTargetUpdate::Sent
            }
            Err(error) => {
                // Прежняя цель остаётся; следующая попытка — на следующем шаге (вызов дешёвый).
                self.status.target_update_failures += 1;
                tracing::warn!(target: LOG_TARGET, %error, "цель ADPF для шагов видео не обновлена");
                VideoStepTargetUpdate::Failed
            }
        }
    }

    /// Отчёт о шаге системе. `None` — числа шага не годились, вызова системе не было (журналу сообщать нечего).
    fn report(&mut self, work: &VideoStepWork, target_update: VideoStepTargetUpdate) -> Option<VideoStepHintReport> {
        let active = self.session.as_mut()?;
        let total = work.cpu.saturating_add(work.gpu);
        let frame = match FrameWork::new(work.started_at, total, work.cpu, Some(work.gpu)) {
            Ok(frame) => frame,
            Err(invalid) => {
                self.status.invalid_steps += 1;
                tracing::warn!(target: LOG_TARGET, error = %invalid, "работа шага видео не годится для отчёта ADPF");
                return None;
            }
        };
        let delivery = match active.session.report_frame(&frame) {
            Ok(()) => {
                self.status.reports_sent += 1;
                self.status.last_actual = Some(total);
                VideoStepHintDelivery::Sent
            }
            Err(error) => {
                // Журнал только на первом отказе: на каждый шаг (60 в секунду) он засорил бы лог.
                if self.status.report_failures == 0 {
                    tracing::warn!(target: LOG_TARGET, %error, "отчёт ADPF о шаге видео отвергнут (дальше — только счётчик)");
                }
                self.status.report_failures += 1;
                VideoStepHintDelivery::Failed
            }
        };
        Some(VideoStepHintReport {
            frame: work.frame,
            target: active.target,
            actual: total,
            cpu: work.cpu,
            gpu: work.gpu,
            delivery,
            target_update,
        })
    }
}

#[cfg(test)]
#[path = "adpf_video_tests.rs"]
mod tests;
