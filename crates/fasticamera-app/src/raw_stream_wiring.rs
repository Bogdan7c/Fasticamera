//! Создание ОДНОГО потока RAW-кадров в composition root и его наблюдательных сервисов.
//!
//! Поток создаётся до запуска рендера и камеры: камера получает `producer()`, рендер —
//! `viewfinder()`, сценарии — [`RawStreamServices`]. Модуль нейтрален к платформе, поэтому
//! правила («неверный конфиг не роняет приложение», «наблюдатель видит те же счётчики, что пишет
//! производитель») проверяются на ПК с настоящим `RawFrameStream`.

use std::sync::Arc;

use camera_android::CpuAccessProbe;
use frame_journal::JournalSink;
use raw_frame_stream::{JournalAttachment, RawFrameStream, RawFrameStreamConfig, RawFrameStreamConfigError};

use shell_contract::time_source::SharedTimeSource;

use crate::clock_offset::PortClocks;
use crate::raw_stream_services::RawStreamServices;

const LOG_TARGET: &str = "fasticamera::raw_stream::wiring";

/// Созданный поток и (если был) отказ конфига.
pub struct RawStreamCreation {
    pub stream: RawFrameStream,
    /// Конфиг, из которого поток создан на самом деле.
    pub effective_config: RawFrameStreamConfig,
    /// Почему переданный конфиг не принят. Тогда поток собран из значений по умолчанию, а камера
    /// не запустится (её валидация отвергает тот же конфиг) — рендер при этом показывает чёрный экран.
    pub rejected_config: Option<RawFrameStreamConfigError>,
}

/// Создаёт поток без журнала. Неверный конфиг не роняет приложение: поток всё равно нужен рендеру (канал
/// видоискателя), поэтому он строится на значениях по умолчанию, а отказ возвращается и логируется.
pub fn create_raw_stream(config: &RawFrameStreamConfig) -> RawStreamCreation {
    create_journaled_raw_stream(config, JournalSink::disabled())
}

/// То же, что [`create_raw_stream`], но поток сразу получает приёмник журнала «чёрный ящик» (`camera_frame` на
/// каждый опубликованный кадр, `frame_lost` на потерю камеры). Приёмник подключается на ОБОИХ путях — и при верном
/// конфиге, и при откате на значения по умолчанию: журнал не должен зависеть от того, годился ли конфиг потока.
pub fn create_journaled_raw_stream(config: &RawFrameStreamConfig, journal: JournalSink) -> RawStreamCreation {
    match config.validate() {
        Ok(()) => RawStreamCreation {
            stream: attach_journal(RawFrameStream::new(config.clone()), journal),
            effective_config: config.clone(),
            rejected_config: None,
        },
        Err(error) => {
            tracing::error!(
                target: LOG_TARGET,
                error = %error,
                "camera.raw_stream неверен: поток создан на значениях по умолчанию, камера не запустится"
            );
            let fallback = RawFrameStreamConfig::default();
            RawStreamCreation {
                stream: attach_journal(RawFrameStream::new(fallback.clone()), journal),
                effective_config: fallback,
                rejected_config: Some(error),
            }
        }
    }
}

/// Подключает приёмник журнала к только что созданному потоку. Подключение разовое; «уже подключён» у свежего потока
/// невозможно, но об этом не молчим.
fn attach_journal(stream: RawFrameStream, journal: JournalSink) -> RawFrameStream {
    if stream.attach_journal(journal) == JournalAttachment::AlreadyAttached {
        tracing::error!(target: LOG_TARGET, "у свежесозданного потока кадров уже есть приёмник журнала");
    }
    stream
}

/// Наблюдательные сервисы для сценариев над созданным потоком. `probe` — рубильник пробы CPU,
/// который отдал бэкенд камеры (клоны делят одно состояние); `time` — часы приложения (смещение шкал для задержек).
pub fn observe_stream(
    creation: &RawStreamCreation,
    probe: CpuAccessProbe,
    time: SharedTimeSource,
) -> RawStreamServices {
    RawStreamServices::new(
        Arc::new(creation.stream.clone()),
        probe,
        Arc::new(PortClocks::new(time)),
        creation.effective_config.clone(),
    )
    .with_pacing_control(Arc::new(creation.stream.clone()))
    .with_video_pool_demand_control(Arc::new(creation.stream.clone()))
}

#[cfg(test)]
#[path = "raw_stream_wiring_tests.rs"]
mod tests;
