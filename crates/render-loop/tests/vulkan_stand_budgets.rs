//! Бюджеты ожидания GPU у ПК-стенда (пакет P11 сессии video 11a).
//!
//! Стенд обязан ждать GPU заметно дольше продуктовых «телефонных» 100 и 150 мс: на ПК полный прогон делит одну GPU
//! между десятками процессов, и короткое окно, когда она у соседей, раньше давало ложные `TimedOut` и «утёкшие»
//! после `detach` объекты. Сам продукт при этом не меняется: его бюджеты проверяются здесь же, чтобы подъём стенда
//! не оказался незаметной правкой продукта.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod vulkan_support;

use std::time::Duration;

use gpu_vulkan::validation::ValidationMode;
use render_loop::config::RenderLoopConfig;
use render_loop::vulkan_backend::VulkanBackendConfig;
use vulkan_support::{STAND_GPU_WAIT_BUDGET, stand_backend_config};

#[test]
fn stand_waits_for_the_shared_gpu_far_longer_than_the_phone_budgets_without_touching_the_product_ones() {
    let render_config = RenderLoopConfig::default();
    let product =
        VulkanBackendConfig::from_render_config(&render_config, ValidationMode::FULL).expect("конфиг продукта");
    // Продуктовые бюджеты остаются телефонными: оболочка ждёт квитанцию освобождения не дольше 450 мс.
    assert_eq!(
        (product.acquire_timeout, product.teardown_timeout),
        (Duration::from_millis(100), Duration::from_millis(150)),
        "продуктовые бюджеты acquire и detach не менялись"
    );

    let stand = stand_backend_config(&render_config).expect("конфиг стенда");
    assert_eq!(
        (stand.acquire_timeout, stand.teardown_timeout),
        (STAND_GPU_WAIT_BUDGET, STAND_GPU_WAIT_BUDGET),
        "стенд ждёт GPU в acquire и при освобождении цепочки одним щедрым бюджетом"
    );
    assert!(
        STAND_GPU_WAIT_BUDGET >= product.teardown_timeout * 20,
        "щедрый бюджет стенда переживает любую паузу общей GPU: {STAND_GPU_WAIT_BUDGET:?}"
    );
    assert!(
        STAND_GPU_WAIT_BUDGET <= Duration::from_secs(30),
        "бюджет конечен: настоящее зависание GPU стенд всё же ловит"
    );
}
