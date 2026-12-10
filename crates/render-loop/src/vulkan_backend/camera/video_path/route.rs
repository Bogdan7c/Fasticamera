//! Решение о маршруте кадра файла в шаге видео: писать готовый кадр ISP прямо в картинку кодера или идти прежним
//! путём (собственная картинка цепочки и проход переноса).
//!
//! Решение принимается ДО записи ISP: от него зависит, куда пишет хвост цепочки. Поэтому модуль чистый (без GPU) и
//! опирается только на факты, которые известны до ISP: план записи кадра, переключатель, пайплайны цепочки, окно
//! будущего кадра, режим `Dual-Cam`. Два последних условия (приёмник умеет писать прямо, картинка получена заранее)
//! проверяет сама сессия кодера в момент захвата картинки ([`super::encoder::EncoderSession::claim_direct_write_target`])
//! и сообщает причину отказа тем же словарём [`ThroughChainReason`].
//!
//! Порядок проверок задаёт, какая причина попадёт в счётчик, когда не выполнено сразу несколько условий: сначала то,
//! что делает кадр файла невозможным (нет кадра), потом настройки, потом свойства цепочки и окна.

use crate::config::EncoderWritePolicy;
use crate::path_timing::ThroughChainReason;
use crate::vulkan_backend::camera::pipelines::video_chain::FileWindowFit;

/// Пойдёт ли в файл кадр этого шага (результат правил кормления кодера, посчитанных до ISP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FileFramePlan {
    /// Есть план записи живого кадра: кодер подключён, не на паузе, кадр не пропущен и не скрыт экраном.
    Planned,
    /// Кадра файла нет (пропуск правилами, скрыт экраном, кодер в сбое или не подключён).
    NotPlanned,
}

/// Включён ли `Dual-Cam`: пара решается ПОСЛЕ ISP, поэтому выход задней может уйти в PiP (там нужен кадр цепочки).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum DualCamMode {
    Disabled,
    Enabled,
}

/// Нужен ли кому-то после этого шага ПОЛНЫЙ кадр цепочки. Прямой шаг с половинным превью полный кадр не пишет, поэтому
/// читатель «прошлого полного кадра» должен заказать его заранее — решением о маршруте ЭТОГО шага.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FullFrameNeed {
    /// Полный кадр не нужен: превью полное (полная картинка пишется всегда) или читателей нет.
    NotNeeded,
    /// Дубль кадра фронтальной камеры возьмёт его на следующем шаге.
    FrontDuplicate,
    /// Заказано фото во время записи.
    Photo,
}

/// Факты, по которым выбирается маршрут шага до записи ISP.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct RouteInputs {
    pub file_frame: FileFramePlan,
    pub policy: EncoderWritePolicy,
    pub chain_window: FileWindowFit,
    pub dual_cam: DualCamMode,
    pub full_frame: FullFrameNeed,
}

/// Итог предварительного решения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum RouteChoice {
    /// Условия выполнены: остаётся захватить картинку кодера (её отсутствие — отдельные причины).
    TryDirect,
    /// Шаг идёт прежним путём по названной причине.
    ThroughChain(ThroughChainReason),
}

/// Выбирает маршрут по фактам шага (см. порядок проверок в описании модуля).
pub(in crate::vulkan_backend::camera) fn choose_route(inputs: &RouteInputs) -> RouteChoice {
    if inputs.file_frame == FileFramePlan::NotPlanned {
        return RouteChoice::ThroughChain(ThroughChainReason::NoFileFrame);
    }
    if !inputs.policy.routes_directly() {
        return RouteChoice::ThroughChain(ThroughChainReason::DisabledBySwitch);
    }
    match inputs.chain_window {
        FileWindowFit::NoDirectPipelines => {
            return RouteChoice::ThroughChain(ThroughChainReason::DirectWriteUnavailable);
        }
        FileWindowFit::SizeDiffers => {
            return RouteChoice::ThroughChain(ThroughChainReason::ChainSizeDiffersFromFile);
        }
        FileWindowFit::RelativeRotation => {
            return RouteChoice::ThroughChain(ThroughChainReason::RelativeRotation);
        }
        FileWindowFit::Identity => {}
    }
    if inputs.dual_cam == DualCamMode::Enabled {
        return RouteChoice::ThroughChain(ThroughChainReason::DualCamPip);
    }
    match inputs.full_frame {
        FullFrameNeed::NotNeeded => RouteChoice::TryDirect,
        FullFrameNeed::FrontDuplicate => RouteChoice::ThroughChain(ThroughChainReason::FullFrameForFrontDuplicate),
        FullFrameNeed::Photo => RouteChoice::ThroughChain(ThroughChainReason::FullFrameForPhoto),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Все условия прямой записи выполнены; тесты по одному ломают условие.
    fn direct_inputs() -> RouteInputs {
        RouteInputs {
            file_frame: FileFramePlan::Planned,
            policy: EncoderWritePolicy::Direct,
            chain_window: FileWindowFit::Identity,
            dual_cam: DualCamMode::Disabled,
            full_frame: FullFrameNeed::NotNeeded,
        }
    }

    #[test]
    fn when_every_condition_holds_the_step_tries_direct_write() {
        assert_eq!(choose_route(&direct_inputs()), RouteChoice::TryDirect);
    }

    #[test]
    fn each_broken_condition_names_its_own_reason() {
        let table = [
            (
                RouteInputs {
                    file_frame: FileFramePlan::NotPlanned,
                    ..direct_inputs()
                },
                ThroughChainReason::NoFileFrame,
            ),
            (
                RouteInputs {
                    policy: EncoderWritePolicy::CopyWithStorageUsage,
                    ..direct_inputs()
                },
                ThroughChainReason::DisabledBySwitch,
            ),
            (
                RouteInputs {
                    policy: EncoderWritePolicy::Copy,
                    ..direct_inputs()
                },
                ThroughChainReason::DisabledBySwitch,
            ),
            (
                RouteInputs {
                    chain_window: FileWindowFit::NoDirectPipelines,
                    ..direct_inputs()
                },
                ThroughChainReason::DirectWriteUnavailable,
            ),
            (
                RouteInputs {
                    chain_window: FileWindowFit::SizeDiffers,
                    ..direct_inputs()
                },
                ThroughChainReason::ChainSizeDiffersFromFile,
            ),
            (
                RouteInputs {
                    chain_window: FileWindowFit::RelativeRotation,
                    ..direct_inputs()
                },
                ThroughChainReason::RelativeRotation,
            ),
            (
                RouteInputs {
                    dual_cam: DualCamMode::Enabled,
                    ..direct_inputs()
                },
                ThroughChainReason::DualCamPip,
            ),
            (
                RouteInputs {
                    full_frame: FullFrameNeed::FrontDuplicate,
                    ..direct_inputs()
                },
                ThroughChainReason::FullFrameForFrontDuplicate,
            ),
            (
                RouteInputs {
                    full_frame: FullFrameNeed::Photo,
                    ..direct_inputs()
                },
                ThroughChainReason::FullFrameForPhoto,
            ),
        ];
        for (inputs, reason) in table {
            assert_eq!(choose_route(&inputs), RouteChoice::ThroughChain(reason), "{inputs:?}");
        }
    }

    #[test]
    fn a_missing_file_frame_wins_over_every_other_reason() {
        let inputs = RouteInputs {
            file_frame: FileFramePlan::NotPlanned,
            policy: EncoderWritePolicy::Copy,
            chain_window: FileWindowFit::RelativeRotation,
            dual_cam: DualCamMode::Enabled,
            full_frame: FullFrameNeed::Photo,
        };
        assert_eq!(
            choose_route(&inputs),
            RouteChoice::ThroughChain(ThroughChainReason::NoFileFrame),
            "шаг без кадра файла нельзя записать как «не прямой по настройке»: знаменатель доли прямых шагов исказился бы"
        );
    }
}
