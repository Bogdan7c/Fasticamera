//! Честная фаза видеопути у фейкового рендера: `Disarm` асинхронен, как у настоящего (пакет C).
//!
//! Настоящий рендер отвечает на `Disarm` сразу (`Applied`), а фаза `Disarmed` наступает позже — после хвоста стопа и
//! простоя шагов на GPU. Фейк по умолчанию живёт без диагностики видоискателя (фазы нет вовсе), и приложению не
//! на что опереться. Тест, которому нужна фаза, вызывает `FakeRender::publish_viewfinder_diagnostics`: тогда
//! фаза выводится из журнала команд, а момент `Disarmed` задаётся [`DisarmCompletion`].
//!
//! Файл подключается из `fakes.rs` и поэтому собирается в нескольких тестовых крейтах: то, что часть из них не
//! использует, не должно давать предупреждений.
#![allow(dead_code, reason = "файл общий для нескольких тестовых крейтов, каждый берёт своё")]

use std::sync::Mutex;
use std::time::{Duration, Instant};

use render_loop::thread::RenderStatus;
use render_loop::viewfinder::{
    EncoderLoss, HorizonFactsBoard, HorizonReport, VideoPathPhase, VideoProbeCommandKind, VideoProbeCommandOutcome,
};

use super::FakeRender;

/// Когда у фейка наступает фаза `Disarmed` после принятого `Disarm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DisarmCompletion {
    /// Сразу вместе с командой (рендер без хвоста и без шагов в полёте).
    #[default]
    Immediately,
    /// Через `Duration` после команды: хвост стопа и простой шагов.
    After(Duration),
    /// Никогда: GPU завис, рендер так и не доделал снятие.
    Never,
}

/// Сценарий поведения фейка: фаза видеопути и скриптованные ответы на команды кодеру.
#[derive(Debug, Default)]
pub struct PathPhaseScript {
    completion: Mutex<DisarmCompletion>,
    disarm_issued_at: Mutex<Option<Instant>>,
    /// `Some((вид, потеря))`: на команду этого вида рендер отвечает `EncoderLost(потеря)` вместо `Applied`.
    encoder_lost_on: Mutex<Option<(VideoProbeCommandKind, EncoderLoss)>>,
    /// Узкая доска фактов горизонта: у настоящего рендера её пишет поток после каждого кадра (см. [`FakeRender::publish_horizon_board`]).
    horizon_board: HorizonFactsBoard,
}

impl PathPhaseScript {
    /// Фиксирует момент принятой команды `Disarm` (зовёт фейк рендера).
    pub fn note_disarm_issued(&self) {
        *self.disarm_issued_at.lock().unwrap() = Some(Instant::now());
    }

    /// Ответ рендера на команду, если сценарий его подменяет (`None` — штатный `Applied`).
    pub fn scripted_outcome(&self, kind: VideoProbeCommandKind) -> Option<VideoProbeCommandOutcome> {
        match *self.encoder_lost_on.lock().unwrap() {
            Some((lost_kind, loss)) if lost_kind == kind => Some(VideoProbeCommandOutcome::EncoderLost(loss)),
            _ => None,
        }
    }

    /// Дописывает в снимок статуса фазу пути, выведенную из журнала команд (если диагностика видоискателя есть).
    pub fn publish_into(&self, status: &mut RenderStatus, commands: &[VideoProbeCommandKind]) {
        let Some(viewfinder) = status.backend.viewfinder.as_mut() else {
            return;
        };
        let mut phase = VideoPathPhase::Disarmed;
        for (index, kind) in commands.iter().enumerate() {
            let is_last = index + 1 == commands.len();
            phase = match kind {
                VideoProbeCommandKind::Arm | VideoProbeCommandKind::DetachEncoder => VideoPathPhase::Armed,
                VideoProbeCommandKind::AttachEncoder => VideoPathPhase::Recording,
                VideoProbeCommandKind::Disarm if !is_last || self.disarm_is_complete() => VideoPathPhase::Disarmed,
                // Снятие принято, но рендер ещё доделывает: путь остаётся взведённым.
                VideoProbeCommandKind::Disarm => phase,
                _ => phase,
            };
        }
        viewfinder.video_probe.phase = phase;
    }

    fn disarm_is_complete(&self) -> bool {
        let issued_at = *self.disarm_issued_at.lock().unwrap();
        match (*self.completion.lock().unwrap(), issued_at) {
            (DisarmCompletion::Immediately, _) => true,
            (DisarmCompletion::After(delay), Some(at)) => at.elapsed() >= delay,
            (DisarmCompletion::After(_), None) => false,
            (DisarmCompletion::Never, _) => false,
        }
    }
}

impl PathPhaseScript {
    /// Доска фактов горизонта этого фейка (её читает экран).
    pub fn horizon_board(&self) -> HorizonFactsBoard {
        self.horizon_board.clone()
    }
}

impl FakeRender {
    /// Как поток рендера в конце кадра: публикует на доску факты горизонта из ТОГО ЖЕ статуса (с выведенной фазой пути),
    /// который отдал бы `observe()`. Путь снят — на доске «фактов нет», как и у настоящего рендера.
    pub fn publish_horizon_board(&self) {
        let mut status = self.status.lock().unwrap().clone();
        self.path_phase
            .publish_into(&mut status, &self.video_commands.lock().unwrap());
        let probe = status
            .backend
            .viewfinder
            .as_ref()
            .map(|viewfinder| &viewfinder.video_probe);
        self.path_phase.horizon_board.publish(HorizonReport::from_probe(probe));
    }

    /// Когда после `Disarm` наступит фаза `Disarmed` (по умолчанию — сразу).
    pub fn complete_disarm(&self, completion: DisarmCompletion) {
        *self.path_phase.completion.lock().unwrap() = completion;
    }

    /// На команду вида `kind` рендер отвечает «кодер потерян» (`None` — штатно).
    pub fn lose_encoder_on(&self, scripted: Option<(VideoProbeCommandKind, EncoderLoss)>) {
        *self.path_phase.encoder_lost_on.lock().unwrap() = scripted;
    }
}
