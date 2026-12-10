//! Решение об откате на запасную частоту кадров (решение 23).
//!
//! Видоискатель основной камеры просит 4:3@60 через вендорские ключи CamX. Если ключей нет,
//! бэкенд отвечает `Unsupported(FrameRateNotAchievable)`. Вместо отказа движок один раз
//! понижает частоту до запасной из конфига и сообщает об этом событием
//! `CameraEvent::StreamDegraded` — молчаливых откатов нет.
//!
//! Фронтальная камера при записи 50 к/с (решение владельца, видео 11): если видео переворачивают
//! назад -> фронт посреди записи, кодер получает каждый кадр фронта и при более медленной камере
//! дописывает дубль через один период файла. Дубли ровные, только если фронт идёт ровно на
//! половине частоты файла (50 -> 25, 60 -> 30): тогда каждый кадр повторён ровно дважды. Поэтому
//! для фронта сначала ищется «ровная половина» — но только если камера **сама заявила** её
//! точным диапазоном `[half, half]` в `ae_fps_ranges` (проверка возможностей, а не зашитое число).
//! Иначе — прежний откат на запасную частоту из конфига (30), с неровными дублями; такой случай
//! движок считает в `CameraCounters::front_uneven_frame_rate_fallbacks`, чтобы он не был тихим.
//!
//! Модуль — чистые функции без доступа к движку: само решение тестируется отдельно,
//! а исполняет его `reconcile::configure_session`.

use camera_contract::capabilities::{CameraCapabilities, FpsRange};
use camera_contract::ids::LensFacing;
use camera_contract::stream::{StreamMode, TargetFrameRate};

use crate::backend::{ConfigureFailure, UnsupportedStream};
use crate::config::FrameRateFallback;

/// Режим, на который надо откатиться после неудачной настройки `mode`, либо `None`,
/// если откат не положен.
///
/// Откат возможен только когда выполнены все условия сразу:
/// * сбой именно «частота недостижима» (отказ HAL, нет вырезки и т. п. частотой не лечатся);
/// * откат включён в конфиге, а его частота валидна;
/// * запрошенная частота строго выше запасной (иначе это не откат, а повтор того же или
///   повышение) — это же гарантирует, что повторный откат с запасного режима невозможен,
///   то есть цикла не будет.
pub(super) fn fallback_for(
    mode: StreamMode,
    failure: &ConfigureFailure,
    policy: FrameRateFallback,
) -> Option<StreamMode> {
    let ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable { .. }) = failure else {
        return None;
    };
    configured_fallback_mode(mode, policy)
}

/// Режим на запасной частоте из конфига, если она строго ниже запрошенной (общая часть ворот откатов).
fn configured_fallback_mode(mode: StreamMode, policy: FrameRateFallback) -> Option<StreamMode> {
    let FrameRateFallback::To { fps } = policy else {
        return None;
    };
    // Невалидную частоту ловит `CameraEngineConfig::validate`; здесь это просто «отката нет».
    let fallback_rate = TargetFrameRate::new(fps).ok()?;
    (mode.frame_rate > fallback_rate).then_some(StreamMode {
        frame_rate: fallback_rate,
        ..mode
    })
}

/// Во сколько раз частота файла выше частоты фронта при «ровной половине»: каждый кадр фронта
/// кодер повторяет ровно дважды.
const EVEN_DOUBLING_DIVISOR: u32 = 2;

/// Решение об откате частоты для конкретной камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FrameRateFallbackChoice {
    /// Отката нет: сбой не про частоту, откат выключен или запрошенная частота не выше запасной.
    NoFallback,
    /// Фронт на ровной половине запрошенной частоты (50 -> 25, 60 -> 30): камера заявила её
    /// точным диапазоном, кодер ровно удваивает каждый кадр.
    EvenHalfRate { mode: StreamMode },
    /// Запасная частота из конфига (решение 23), как было до видео 11.
    Configured {
        mode: StreamMode,
        cadence: FallbackDoublingCadence,
    },
}

impl FrameRateFallbackChoice {
    /// Режим, на который откатываемся, если откат положен.
    pub(super) fn fallback_mode(self) -> Option<StreamMode> {
        match self {
            Self::NoFallback => None,
            Self::EvenHalfRate { mode } | Self::Configured { mode, .. } => Some(mode),
        }
    }

    /// Это фронтальный откат с неровными дублями в файле — его движок обязан посчитать.
    pub(super) fn is_front_uneven_doubling(self) -> bool {
        matches!(
            self,
            Self::Configured {
                cadence: FallbackDoublingCadence::FrontUnevenDoubling,
                ..
            }
        )
    }
}

/// Как кодер будет дублировать кадры камеры после отката на запасную частоту из конфига.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FallbackDoublingCadence {
    /// Камера не фронтальная: кодер её кадры не дублирует (задняя на половине была бы рваной,
    /// поэтому половину для неё и не ищем).
    NotFrontCamera,
    /// Фронт, и запасная частота сама делит запрошенную нацело (60 -> 30 без заявленного
    /// `[30, 30]`): дубли всё равно ровные.
    FrontEvenDoubling,
    /// Фронт, ровная половина не заявлена, а запасная частота не делит запрошенную
    /// (50 -> 30): дубли в файле неровные. Считается движком.
    FrontUnevenDoubling,
}

/// Откат частоты с учётом возможностей камеры: для фронта — ровная половина, если она заявлена,
/// иначе — запасная из конфига ([`fallback_for`]).
///
/// Ворота те же, что у [`fallback_for`]: если откат на запасную не положен (сбой не про частоту,
/// откат выключен, запрошенная не выше запасной), половину тоже не ищем. Поэтому фронт на 24 или
/// 30 к/с не откатывается никуда, а цикла откатов по-прежнему нет: после отката частота уже не
/// выше запасной (половина 50 и 60 — 25 и 30 — не выше 30).
///
/// `camera` — возможности камеры, на которой не прошла настройка; `None` значит, что камеры нет
/// в каталоге (штатно не бывает) — тогда половину не ищем и считаем её не фронтальной.
pub(super) fn choose_frame_rate_fallback(
    mode: StreamMode,
    failure: &ConfigureFailure,
    policy: FrameRateFallback,
    camera: Option<&CameraCapabilities>,
) -> FrameRateFallbackChoice {
    let Some(configured) = fallback_for(mode, failure, policy) else {
        return FrameRateFallbackChoice::NoFallback;
    };
    let Some(capabilities) = camera.filter(|capabilities| capabilities.facing == LensFacing::Front) else {
        return FrameRateFallbackChoice::Configured {
            mode: configured,
            cadence: FallbackDoublingCadence::NotFrontCamera,
        };
    };
    if let Some(half_rate) = advertised_even_half_rate(mode.frame_rate, &capabilities.ae_fps_ranges) {
        return FrameRateFallbackChoice::EvenHalfRate {
            mode: StreamMode {
                frame_rate: half_rate,
                ..mode
            },
        };
    }
    let requested_fps = mode.frame_rate.frames_per_second();
    let configured_fps = configured.frame_rate.frames_per_second();
    // `configured_fps` > 0: `TargetFrameRate` не бывает нулевой, проверка кратности безопасна.
    let cadence = if requested_fps.is_multiple_of(configured_fps) {
        FallbackDoublingCadence::FrontEvenDoubling
    } else {
        FallbackDoublingCadence::FrontUnevenDoubling
    };
    FrameRateFallbackChoice::Configured {
        mode: configured,
        cadence,
    }
}

/// Какой по счёту это откат при настройке сессии. Нужен затем, чтобы заявленная, но отвергнутая при настройке
/// ровная половина (`[25, 25]` есть в каталоге, а HAL не принял) не обрывала запись отказом, и при этом цикла
/// откатов не возникало: после неё положен ровно один откат на запасную частоту.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfigureAttempt {
    /// Первая попытка, а также попытка на запасной частоте из конфига: дальше действуют обычные ворота
    /// [`choose_frame_rate_fallback`] (откат только строго вниз).
    Regular,
    /// Попытка на заявленной ровной половине `rejected_half` вместо запрошенного режима `requested`.
    OnEvenHalfRate { requested: StreamMode },
}

/// Единственный откат после отвергнутой заявленной половины: на запасную частоту из конфига (50 -> 25 не прошло ->
/// 30). Откат не тихий: его вид — [`FallbackDoublingCadence`] — позволяет движку посчитать неровные дубли, а
/// потолок камеры затем перезапишется запасной частотой.
///
/// Цикла нет: исход возвращает `Regular`-попытку на запасной частоте, а её ворота не пускают дальше. Если запасная
/// частота совпала с отвергнутой половиной (60 -> 30 не прошло), повторять нечего — `NoFallback`.
pub(super) fn choose_fallback_after_rejected_even_half(
    requested: StreamMode,
    rejected_half: StreamMode,
    failure: &ConfigureFailure,
    policy: FrameRateFallback,
) -> FrameRateFallbackChoice {
    // Заявленная камерой половина, но отвергнутая при настройке, на телефоне приходит как `STREAM_CONFIGURE_FAIL`
    // (`RejectedByHal`), а не как `FrameRateNotAchievable` (его бэкенд говорит только о частоте без точного
    // диапазона). Оба вида — «частота половины не прошла»; прочие отказы (камера пропала, ошибка бэкенда,
    // другой режим) частотой не лечатся.
    let rate_rejected = matches!(
        failure,
        ConfigureFailure::RejectedByHal { .. }
            | ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable { .. })
    );
    let Some(configured) = rate_rejected
        .then(|| configured_fallback_mode(requested, policy))
        .flatten()
    else {
        return FrameRateFallbackChoice::NoFallback;
    };
    if configured.frame_rate == rejected_half.frame_rate {
        return FrameRateFallbackChoice::NoFallback;
    }
    let cadence = if requested
        .frame_rate
        .frames_per_second()
        .is_multiple_of(configured.frame_rate.frames_per_second())
    {
        FallbackDoublingCadence::FrontEvenDoubling
    } else {
        FallbackDoublingCadence::FrontUnevenDoubling
    };
    FrameRateFallbackChoice::Configured {
        mode: configured,
        cadence,
    }
}

/// Ровная половина запрошенной частоты, если камера заявила её точным диапазоном `[half, half]`.
///
/// Только точный диапазон: широкий `[15, 30]` разрешает автоэкспозиции плавать внутри него, и
/// частота кадров перестала бы быть ровной половиной файла.
fn advertised_even_half_rate(requested: TargetFrameRate, advertised: &[FpsRange]) -> Option<TargetFrameRate> {
    let requested_fps = requested.frames_per_second();
    if !requested_fps.is_multiple_of(EVEN_DOUBLING_DIVISOR) {
        return None;
    }
    let half_fps = requested_fps / EVEN_DOUBLING_DIVISOR;
    let exact_half = FpsRange {
        min: half_fps,
        max: half_fps,
    };
    if !advertised.contains(&exact_half) {
        return None;
    }
    // Половина чётной валидной частоты не меньше 1, а строго ниже запрошенной — проверка на
    // всякий случай: откат обязан идти только вниз, иначе возможен цикл повторов.
    TargetFrameRate::new(half_fps)
        .ok()
        .filter(|half_rate| *half_rate < requested)
}

#[cfg(test)]
#[path = "frame_rate_fallback_choice_tests.rs"]
mod choice_tests;

#[cfg(test)]
mod tests {
    use camera_contract::raw_format::RawFormat;
    use camera_contract::stream::ReadoutAspect;

    use super::*;

    fn mode_at(fps: u32) -> StreamMode {
        StreamMode {
            raw_format: RawFormat::Raw10,
            readout: ReadoutAspect::FourByThree,
            frame_rate: TargetFrameRate::new(fps).expect("валидная частота"),
        }
    }

    fn not_achievable(fps: u32) -> ConfigureFailure {
        ConfigureFailure::Unsupported(UnsupportedStream::FrameRateNotAchievable {
            requested: TargetFrameRate::new(fps).expect("валидная частота"),
        })
    }

    #[test]
    fn lowers_only_the_frame_rate_and_keeps_format_and_readout() {
        let fallback = fallback_for(mode_at(60), &not_achievable(60), FrameRateFallback::To { fps: 30 });
        assert_eq!(fallback, Some(mode_at(30)));
    }

    #[test]
    fn other_failures_do_not_trigger_fallback() {
        let policy = FrameRateFallback::To { fps: 30 };
        let rejected = ConfigureFailure::RejectedByHal { detail: "x".to_owned() };
        let readout = ConfigureFailure::Unsupported(UnsupportedStream::ReadoutNotAvailable {
            readout: ReadoutAspect::FourByThree,
        });
        assert_eq!(fallback_for(mode_at(60), &rejected, policy), None);
        assert_eq!(fallback_for(mode_at(60), &readout, policy), None);
        assert_eq!(
            fallback_for(mode_at(60), &ConfigureFailure::DeviceDisconnected, policy),
            None
        );
    }

    #[test]
    fn no_fallback_when_requested_rate_is_not_above_fallback() {
        let policy = FrameRateFallback::To { fps: 30 };
        assert_eq!(fallback_for(mode_at(30), &not_achievable(30), policy), None);
        assert_eq!(fallback_for(mode_at(24), &not_achievable(24), policy), None);
    }

    #[test]
    fn disabled_policy_never_falls_back() {
        assert_eq!(
            fallback_for(mode_at(60), &not_achievable(60), FrameRateFallback::Disabled),
            None
        );
    }

    #[test]
    fn invalid_fallback_rate_means_no_fallback_instead_of_panic() {
        let policy = FrameRateFallback::To { fps: 0 };
        assert_eq!(fallback_for(mode_at(60), &not_achievable(60), policy), None);
    }
}
