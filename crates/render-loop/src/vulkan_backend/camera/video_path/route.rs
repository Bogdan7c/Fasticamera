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
//!
//! Размещение кадра в картинке кодера (вырезка QuickTake из `PHOTO`, поворот на 180° после переворота камеры) и заказ
//! полной картинки для фото НЕ причины отказа: они едут вместе с решением ([`DirectPlan`]) и выполняются тем же проходом
//! ISP. С копией остаются только случаи без кадра файла, без возможности устройства, по переключателю замеров и
//! настоящий масштаб.

use crate::config::EncoderWritePolicy;
use crate::path_timing::ThroughChainReason;
use crate::vulkan_backend::camera::pipelines::video_chain::FileWindowFit;
use isp_vulkan::video::{EncoderPlacement, FullPictureRequest};

/// Пойдёт ли в файл кадр этого шага (результат правил кормления кодера, посчитанных до ISP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FileFramePlan {
    /// Есть план записи живого кадра: кодер подключён, не на паузе, кадр не пропущен и не скрыт экраном.
    Planned,
    /// Кадра файла нет (пропуск правилами, скрыт экраном, кодер в сбое или не подключён).
    NotPlanned,
}

/// Режим `Dual-Cam` в этом шаге: какая камера стоит фоном файла. Основной ISP пишет кадр задней камеры; карточка
/// PiP с фронталкой рисуется поверх него уже в картинке кодера, поэтому при задней на фоне путь прямой. Свап слоёв
/// (фронталка на фоне, задняя в окошке) требует растянуть кадр второй цепочки на весь кадр файла — это масштаб.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum DualCamMode {
    /// `Dual-Cam` выключен: в файле один кадр основной камеры.
    Disabled,
    /// Включён, задняя на фоне, фронталка в окошке: карточка рисуется поверх прямой записи.
    RearIsBaseLayer,
    /// Включён, свап: фронталка на фоне, задняя в окошке.
    FrontIsBaseLayer,
}

/// Нужен ли кому-то после этого шага ПОЛНЫЙ кадр цепочки. Прямой шаг с половинным превью полный кадр не пишет, поэтому
/// читатель «прошлого полного кадра» заказывает его у ЭТОГО шага: тот пишет полную картинку тем же прямым проходом.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum FullFrameNeed {
    /// Полный кадр не нужен: превью полное (полная картинка пишется всегда) или читателей нет.
    NotNeeded,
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

/// Как прямой шаг пишет кадр: куда в картинке кодера лежит окно кадра цепочки и нужна ли полная собственная картинка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct DirectPlan {
    /// Окно и поворот кадра цепочки в картинке кодера.
    pub placement: EncoderPlacement,
    /// Заказана ли полная картинка цепочки тем же проходом (фото во время записи при половинном превью).
    pub full_picture: FullPictureRequest,
}

/// Итог предварительного решения.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum RouteChoice {
    /// Условия выполнены: остаётся захватить картинку кодера (её отсутствие — отдельные причины).
    TryDirect(DirectPlan),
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
    let placement = match inputs.chain_window {
        FileWindowFit::NoDirectPipelines => {
            return RouteChoice::ThroughChain(ThroughChainReason::DirectWriteUnavailable);
        }
        FileWindowFit::NeedsScale => {
            return RouteChoice::ThroughChain(ThroughChainReason::ChainNeedsScale);
        }
        FileWindowFit::RelativeQuarterTurn => {
            return RouteChoice::ThroughChain(ThroughChainReason::RelativeQuarterTurn);
        }
        FileWindowFit::Placed(placement) => placement,
    };
    if inputs.dual_cam == DualCamMode::FrontIsBaseLayer {
        return RouteChoice::ThroughChain(ThroughChainReason::FrontCameraIsBaseLayer);
    }
    let full_picture = match inputs.full_frame {
        FullFrameNeed::NotNeeded => FullPictureRequest::NotRequested,
        FullFrameNeed::Photo => FullPictureRequest::Requested,
    };
    RouteChoice::TryDirect(DirectPlan {
        placement,
        full_picture,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Все условия прямой записи выполнены; тесты по одному ломают условие.
    fn direct_inputs() -> RouteInputs {
        RouteInputs {
            file_frame: FileFramePlan::Planned,
            policy: EncoderWritePolicy::Direct,
            chain_window: FileWindowFit::Placed(EncoderPlacement::WHOLE_FRAME),
            dual_cam: DualCamMode::Disabled,
            full_frame: FullFrameNeed::NotNeeded,
        }
    }

    #[test]
    fn when_every_condition_holds_the_step_tries_direct_write() {
        assert_eq!(
            choose_route(&direct_inputs()),
            RouteChoice::TryDirect(DirectPlan {
                placement: EncoderPlacement::WHOLE_FRAME,
                full_picture: FullPictureRequest::NotRequested,
            })
        );
    }

    #[test]
    fn a_cropped_and_turned_window_and_a_photo_order_stay_direct_and_travel_with_the_decision() {
        use isp_vulkan::video::PlacementTurn;
        let placement = EncoderPlacement {
            window_origin: ash::vk::Offset2D { x: 0, y: 360 },
            turn: PlacementTurn::HalfTurn,
        };
        let inputs = RouteInputs {
            chain_window: FileWindowFit::Placed(placement),
            full_frame: FullFrameNeed::Photo,
            ..direct_inputs()
        };
        assert_eq!(
            choose_route(&inputs),
            RouteChoice::TryDirect(DirectPlan {
                placement,
                full_picture: FullPictureRequest::Requested,
            }),
            "вырезка QuickTake, переворот камеры и фото во время записи не уводят шаг на копию"
        );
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
                    chain_window: FileWindowFit::NeedsScale,
                    ..direct_inputs()
                },
                ThroughChainReason::ChainNeedsScale,
            ),
            (
                RouteInputs {
                    chain_window: FileWindowFit::RelativeQuarterTurn,
                    ..direct_inputs()
                },
                ThroughChainReason::RelativeQuarterTurn,
            ),
            (
                RouteInputs {
                    dual_cam: DualCamMode::FrontIsBaseLayer,
                    ..direct_inputs()
                },
                ThroughChainReason::FrontCameraIsBaseLayer,
            ),
        ];
        for (inputs, reason) in table {
            assert_eq!(choose_route(&inputs), RouteChoice::ThroughChain(reason), "{inputs:?}");
        }
    }

    #[test]
    fn dual_cam_with_the_rear_camera_as_the_base_layer_stays_direct_and_only_the_swap_needs_the_copy() {
        let rear_is_base = RouteInputs {
            dual_cam: DualCamMode::RearIsBaseLayer,
            ..direct_inputs()
        };
        assert!(matches!(choose_route(&rear_is_base), RouteChoice::TryDirect(_)));
        let front_is_base = RouteInputs {
            dual_cam: DualCamMode::FrontIsBaseLayer,
            ..direct_inputs()
        };
        assert_eq!(
            choose_route(&front_is_base),
            RouteChoice::ThroughChain(ThroughChainReason::FrontCameraIsBaseLayer)
        );
    }

    #[test]
    fn a_missing_file_frame_wins_over_every_other_reason() {
        let inputs = RouteInputs {
            file_frame: FileFramePlan::NotPlanned,
            policy: EncoderWritePolicy::Copy,
            chain_window: FileWindowFit::RelativeQuarterTurn,
            dual_cam: DualCamMode::FrontIsBaseLayer,
            full_frame: FullFrameNeed::Photo,
        };
        assert_eq!(
            choose_route(&inputs),
            RouteChoice::ThroughChain(ThroughChainReason::NoFileFrame),
            "шаг без кадра файла нельзя записать как «не прямой по настройке»: знаменатель доли прямых шагов исказился бы"
        );
    }
}
