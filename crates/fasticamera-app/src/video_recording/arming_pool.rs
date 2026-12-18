//! Потребность пула кадров взведённого видеопути: что держим на потоке `RawFrameStream` и вступила ли она в силу.
//!
//! Пул фиксируется на начале потока камеры (`begin_stream`), поэтому поставить потребность мало: она работает
//! только для потока, начатого ПОСЛЕ неё. [`PoolDemandHold`] помнит два числа:
//! * `held` — что принял поток кадров (последнее успешное `set_video_pool_demand`); база — потребность, с которой
//!   поток `PHOTO` создан ([`super::pool_demand::VideoPoolPlan::photo_baseline`]);
//! * `in_effect` — с какой потребностью начат ТЕКУЩИЙ поток камеры, насколько это знает владелец взвода. Обновляется
//!   только когда сам взвод перенастроил камеру ([`StreamChange::Restarted`]) — других перезапусков он не видит, и в
//!   этом ошибка в безопасную сторону (лишнее предупреждение, а не молчание).
//!
//! Взвод ставит потоку запас под самый глубокий режим стабилизации ([`super::pool_demand::armed_pool_demand`]), поэтому
//! смена режима при той же камере пул не исчерпывает. Но если ТЕКУЩАЯ запись нуждается в большем, чем есть у
//! действующего потока (поток не перезапускали, а запас ему не достался), пул мал для записи — владелец взвода обязан
//! сказать об этом громко ([`PoolDemandEffect::NotInEffectYet`]), а не молча считать задачу выполненной.

use std::sync::Arc;

use raw_frame_stream::VideoPoolDemand;

use super::arming::VideoArmFailure;
use crate::viewfinder_pacing_control::VideoPoolDemandControl;

const LOG_TARGET: &str = "fasticamera::video_arming";

/// Что случилось с потоком камеры при применении плана взвода.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StreamChange {
    /// Камеру перенастроили: начался новый поток, пул зафиксирован под потребность, поставленную до этого.
    Restarted,
    /// Режим потока уже нужный: перезапуска нет, пул остался прежним.
    KeptAsIs,
    /// Камеры (или базы потока) нет: пул не фиксируется, потока нет.
    NoStream,
}

/// Почему рост потребности не вступит в силу без перезапуска потока (для журнала и счётчика).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolShortfallCause {
    /// Режим потока уже нужный (кадрирование и частота те же, например взвод 4:3 при 30 к/с на базовом потоке 4:3 при
    /// 30 к/с): камера не перенастраивается. Команда «пересоздай сессию» в `camera-core` есть (`CameraHandle::restart_stream`,
    /// ею пользуется сборка потоков сцены), но взвод видеозаписи её не посылает, поэтому пул остаётся прежним. Подключать
    /// ли её сюда — решение владельца.
    SameStreamMode,
    /// QuickTake из `PHOTO` (решение владельца Q4): камеру НЕ перенастраиваем намеренно, запись идёт на потоке фото. Шаги
    /// в полёте уже в базе потока фото, поэтому сюда попадает только поток, созданный без базы.
    QuickTakeKeepsStream,
}

/// Вступила ли потребность пула в силу для текущего потока камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PoolDemandEffect {
    /// Поток начат с этой потребностью или потока нет: пул достаточен.
    InEffect,
    /// Потребность выросла, а поток не перезапускался: пул остаётся прежним до ближайшего перезапуска потока.
    NotInEffectYet {
        /// Что нужно записи сейчас.
        wanted: VideoPoolDemand,
        /// С чем начат текущий поток.
        in_effect: VideoPoolDemand,
        cause: PoolShortfallCause,
    },
}

/// Владелец потребности пула на стороне взвода.
pub(super) struct PoolDemandHold {
    control: Option<Arc<dyn VideoPoolDemandControl>>,
    /// Потребность, с которой создан поток `PHOTO`; к ней возвращает снятие взвода.
    baseline: VideoPoolDemand,
    held: VideoPoolDemand,
    in_effect: VideoPoolDemand,
    /// Сколько раз взвод закончился с ростом потребности без перезапуска потока (накопительно).
    shortfalls: u64,
}

impl PoolDemandHold {
    /// `baseline` — потребность, с которой создан поток до любого взвода (поток `PHOTO`).
    pub(super) fn new(baseline: VideoPoolDemand) -> Self {
        // База по владению: никто, кроме взвода, потребность не меняет, поэтому она известна без чтения у потока.
        Self {
            control: None,
            baseline,
            held: baseline,
            in_effect: baseline,
            shortfalls: 0,
        }
    }

    pub(super) fn connect(&mut self, control: Arc<dyn VideoPoolDemandControl>) {
        self.control = Some(control);
    }

    /// Ставит потребность потоку кадров, если она отличается от удерживаемой. Отказ потока — типизированный сбой.
    pub(super) fn apply(&mut self, wanted: VideoPoolDemand) -> Result<(), VideoArmFailure> {
        if self.held == wanted {
            return Ok(());
        }
        if let Some(control) = &self.control {
            control
                .set_video_pool_demand(wanted)
                .map_err(|error| VideoArmFailure::PoolDemandRejected {
                    demand: wanted,
                    detail: error.to_string(),
                })?;
        }
        self.held = wanted;
        Ok(())
    }

    /// Подменяет базу потока `PHOTO` (бюджеты запуска известны позже создания рекордера). Допустимо только пока поток
    /// не трогали: удерживаемое и действующее значения, равные старой базе, переходят на новую вместе с ней.
    pub(super) fn rebase_baseline(&mut self, baseline: VideoPoolDemand) {
        if self.held == self.baseline {
            self.held = baseline;
        }
        if self.in_effect == self.baseline {
            self.in_effect = baseline;
        }
        self.baseline = baseline;
    }

    /// Возвращает базу потока `PHOTO` (не нуль: в пуле остаются шаги в полёте под QuickTake и look-ahead под `VIDEO`).
    pub(super) fn restore_baseline(&mut self) -> Result<(), VideoArmFailure> {
        self.apply(self.baseline)
    }

    /// Учитывает, что стало с потоком камеры после применения потребности.
    pub(super) fn note_stream_change(&mut self, change: StreamChange) {
        if change == StreamChange::Restarted {
            self.in_effect = self.held;
        }
    }

    /// Хватает ли пула действующего потока тому, что нужно записи СЕЙЧАС (`needed`). Нехватка без перезапуска потока —
    /// предупреждение и счётчик. Сравнивается именно текущая нужда, а не запас под все режимы: запас, не вошедший в
    /// поток, ещё не дыра (режим, которому он нужен, потребует и перенастройки), а нехватка для текущего режима — дыра.
    pub(super) fn assess(
        &mut self,
        change: StreamChange,
        cause: PoolShortfallCause,
        needed: VideoPoolDemand,
    ) -> PoolDemandEffect {
        let short = needed.look_ahead_frames > self.in_effect.look_ahead_frames
            || needed.in_flight_frames > self.in_effect.in_flight_frames;
        if !short || change == StreamChange::NoStream {
            return PoolDemandEffect::InEffect;
        }
        self.shortfalls += 1;
        let effect = PoolDemandEffect::NotInEffectYet {
            wanted: needed,
            in_effect: self.in_effect,
            cause,
        };
        match cause {
            PoolShortfallCause::SameStreamMode => tracing::warn!(
                target: LOG_TARGET,
                wanted = ?needed,
                in_effect = ?self.in_effect,
                "потребность пула выросла, а поток камеры не перезапускается: пул мал до ближайшего перезапуска потока"
            ),
            PoolShortfallCause::QuickTakeKeepsStream => tracing::info!(
                target: LOG_TARGET,
                wanted = ?needed,
                in_effect = ?self.in_effect,
                "QuickTake не перенастраивает камеру (решение Q4): пул остаётся прежним"
            ),
        }
        effect
    }

    /// Накопительное число взводов, где потребность выросла без перезапуска потока.
    pub(super) fn shortfalls(&self) -> u64 {
        self.shortfalls
    }
}
