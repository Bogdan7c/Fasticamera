# Доказательные тесты

Все тесты временные, писались в отдельной копии репозитория (git worktree) и после прогона удалены. Продуктовый код не менялся.

## Находка 1 — ДОКАЗАНО ТЕСТОМ
- **Команда:** `cargo test -p isp-vulkan --lib audit_nan -- --nocapture`
- **Итог прогона:** `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 201 filtered out`. Во всех 6 вариантах (3 случая × 2 формата: `Rgba16Float`, `A2B10G10R10Unorm`) вышло `Parity { max_abs: 0.0, over_one_lsb: 0.0, math_excess: 0.0 }`.
- **Что именно показано:** `compare_with_reference` выдаёт идеальные числа для картинки с NaN: с одним NaN, со всеми 16 пикселями NaN и с NaN в эталоне. Вердикт тоже «прошло»: `ParityMeasure::math_violations(ErrorAllowance::Standard)` и `ParityMeasure::violations(ErrorAllowance::Standard)` возвращают пустой список, а пустой список по документации значит «кадр прошёл». Причина: `f32::max` пропускает NaN, а `NaN > ONE_LSB` даёт false.
- **Текст теста** (дописывается в конец `mod tests` в `crates/isp-vulkan/src/saturation/parity/metrics.rs`):
```rust
    // ВРЕМЕННЫЙ доказательный тест аудита (находка 1): NaN в картинке GPU или в эталоне не попадает ни в одну меру.
    // После исправления перевернуть: ожидать, что NaN даёт нарушение (`math_violations` НЕ пусто или явная ошибка).
    #[test]
    fn audit_nan_pixels_pass_the_parity_ruler() {
        use super::super::allowance::ErrorAllowance;
        use super::super::ruler::ParityMeasure;
        let reference = [[0.4_f32, 0.4, 0.4]; 16];
        let clean = [[0.4_f32, 0.4, 0.4, 1.0]; 16];
        let mut one_nan = clean;
        one_nan[5][1] = f32::NAN;
        let all_nan = [[f32::NAN, f32::NAN, f32::NAN, 1.0]; 16];
        let mut nan_reference = reference;
        nan_reference[3] = [f32::NAN; 3];
        let cases: [(&str, &[[f32; 4]], &[[f32; 3]]); 3] = [
            ("один NaN в GPU", &one_nan, &reference),
            ("все NaN в GPU", &all_nan, &reference),
            ("NaN в эталоне", &clean, &nan_reference),
        ];
        for (label, gpu, reference) in cases {
            for format in [StorageImageFormat::Rgba16Float, StorageImageFormat::A2B10G10R10Unorm] {
                let parity = compare_with_reference(gpu, (4, 4), format, reference, (4, 4)).unwrap();
                println!("{label} {format:?}: {parity:?}");
                // Дефект: меры как у идеально совпавшей картинки.
                assert_eq!(parity, Parity { max_abs: 0.0, over_one_lsb: 0.0, math_excess: 0.0 }, "{label}");
                let measure = ParityMeasure { half: parity, ten_bit: parity,
                    ten_bit_format: StorageImageFormat::A2B10G10R10Unorm };
                // Дефект: вердикт «нарушений нет» (пустой список = кадр прошёл).
                assert!(measure.math_violations(ErrorAllowance::Standard).is_empty(), "{label}");
                assert!(measure.violations(ErrorAllowance::Standard).is_empty(), "{label}");
            }
        }
    }
```
- **Как превратить в регрессионный тест исправления:** перевернуть оба утверждения о вердикте: `math_violations(...)` должен быть НЕ пуст, то есть NaN считается нарушением (или `compare_with_reference` возвращает явную ошибку `ParityError`). Утверждение `assert_eq!(parity, Parity{0,0,0})` убрать или заменить на «меры NaN/бесконечность либо счётчик плохих пикселей > 0».
- **Оговорки:** тест проверяет только меру на ПК. Он не доказывает, что GPU в продукте реально выдаёт NaN. Он показывает другое: если GPU выдаст NaN, линейка (на ПК и в `gpu-saturation-bench` на телефоне) этого не заметит. `ParityMeasure` в тесте собран руками из той же `Parity`; GPU-путь `ParityRuler::measure` не запускался.

## Находка 2 — ДОКАЗАНО ТЕСТОМ (через ветку ошибки до сабмита; отдельного шва для отказа vkEndCommandBuffer/vkQueueSubmit2 нет)
- **Команда:** `cargo test -p gpu-vulkan --features fault-injection,test-support --test audit_stuck_frame -- --nocapture` (headless-показ `DeviceProfile::HeadlessPresentation` + `PresentationSurface::Headless`, полная validation, RADV; окон нет)
- **Итог прогона:** `test result: ok. 1 passed; 0 failed`. Вывод:
  - сорванный сабмит: `submit=NotSubmitted outcome=Err(Gpu(InvalidState { what: "семафор экспорта уже сигналится и ждёт экспорта" }))`
  - acquire №0, №1, №2: `Err(Gpu(InvalidState { what: "кадр 1 выдан и не завершён (present/abandon_frame)" }))`
  - recreate №0, №1, №2: `Err(Gpu(InvalidState { what: "нельзя пересоздать swapchain, пока кадр 1 не завершён" }))`
  - `needs_recreate = Ok(false)`: цель даже не просит пересоздания; `detach: Ok(())`; validation: 0 ошибок, 0 предупреждений.
- **Что именно показано:** после успешного acquire сабмит кадра сорвался внутри `FrameRing::end_and_submit_with_sync`. В `SwapchainState::present` (`crates/gpu-vulkan/src/swapchain/state.rs:378–380`) это ветка `Err(error) => return SyncedPresent::failed_before_submit(error)`, и `outstanding_frame` она НЕ снимает. Кадр уже поглощён вызовом `present_with_sync`, поэтому отдать его через `abandon_frame`/`discard_unpresented_frame` вызывающему нечем. Причину отказа сняли (семафор освобождён, GPU простаивает), но каждый следующий acquire и recreate всё равно получает `InvalidState`. Выход только один: detach.
- **Как сорван сабмит:** у `InjectedFault` есть `StuckGpu`, `RecreateFailsAfterSwapchainCreated`, `AcquireFailsAfterImageAcquired`, `WithoutPresentFences`. Шва «сабмит/EndCommandBuffer падает» среди них нет. Поэтому использован законный путь без правки продукта: занятый `ExportableSemaphore` (токен прошлого сабмита не экспортирован). Тогда `reserve_for_signal()` возвращает `InvalidState` в начале `end_and_submit_with_sync` (`crates/gpu-vulkan/src/frame_ring.rs:251–256`). Отказы `vkEndCommandBuffer` и `vkQueueSubmit2` (`submit_slot`, через `run_step`/`context.submit`) возвращаются из того же `end_and_submit_with_sync` и попадают в ту же ветку `present` (state.rs:380). Значит, состояние цели остаётся таким же. Это видно по чтению кода, тест этого не исполнял.
- **Текст теста** (новый файл `crates/gpu-vulkan/tests/audit_stuck_frame.rs`):
```rust
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "тест")]
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::swapchain::{AcquireOutcome, DisplayTarget, DisplayTargetConfig, PresentRequest, PresentSync,
    PresentationSurface, SubmitProgress, SwapchainError};
use gpu_vulkan::sync::ExportableSemaphore;
use gpu_vulkan::validation::ValidationMode;
use shell_contract::surface::SurfaceSize;

const SIZE: SurfaceSize = SurfaceSize { width_px: 64, height_px: 48 };

fn is_invalid_state(result: &Result<impl std::fmt::Debug, SwapchainError>) -> bool {
    matches!(result, Err(SwapchainError::Gpu(GpuError::InvalidState { .. })))
}

// После исправления перевернуть: acquire после сорванного сабмита НЕ InvalidState (Ready или NeedsRecreate),
// recreate — Ok.
#[test]
fn audit_failed_submit_after_acquire_locks_the_display_target() {
    let context =
        GpuContext::new(&GpuContextConfig::new(DeviceProfile::HeadlessPresentation, ValidationMode::FULL)).unwrap();
    let mut target = DisplayTarget::attach(&context, PresentationSurface::Headless,
        DisplayTargetConfig { requested_size: Some(SIZE), ..DisplayTargetConfig::default() })
        .map_err(|error| error.error).unwrap();
    let export = ExportableSemaphore::new(&context).unwrap();
    // Кадр 0: успешный сабмит, токен экспорта НЕ забираем — семафор экспорта остаётся занятым.
    let AcquireOutcome::Ready(frame) = target.acquire_frame().unwrap() else { panic!() };
    let first = target.present_with_sync(frame, PresentRequest::default(),
        &PresentSync::none().export_release_after_submit(&export));
    assert_eq!(first.submit, SubmitProgress::Submitted);
    let pending = first.release_signal.unwrap();
    // Кадр 1: acquire прошёл, сабмит сорвался внутри `end_and_submit_with_sync`.
    let AcquireOutcome::Ready(frame) = target.acquire_frame().unwrap() else { panic!() };
    let refused = target.present_with_sync(frame, PresentRequest::default(),
        &PresentSync::none().export_release_after_submit(&export));
    println!("сорванный сабмит: submit={:?} outcome={:?}", refused.submit, refused.outcome);
    assert_eq!(refused.submit, SubmitProgress::NotSubmitted);
    // Причину отказа снимаем: семафор свободен.
    pending.export().unwrap();
    context.wait_idle().unwrap();
    // Дефект: цель заперта навсегда.
    for attempt in 0..3 {
        let acquire = target.acquire_frame();
        println!("acquire #{attempt}: {acquire:?}");
        assert!(is_invalid_state(&acquire), "acquire #{attempt}: {acquire:?}");
        let recreate = target.recreate(None);
        println!("recreate #{attempt}: {recreate:?}");
        assert!(is_invalid_state(&recreate), "recreate #{attempt}: {recreate:?}");
    }
    println!("needs_recreate = {:?}", target.needs_recreate());
    let detached = target.detach();
    println!("detach: {:?}", detached.as_ref().map(|_| ()).map_err(|error| format!("{error:?}")));
    context.wait_idle().unwrap();
    println!("validation: {:?}", context.validation_report());
}
```
- **Как превратить в регрессионный тест исправления:** в цикле заменить `assert!(is_invalid_state(&acquire))` на «acquire возвращает `Ready` или `NeedsRecreate`», а `assert!(is_invalid_state(&recreate))` на `recreate(None).is_ok()`. После этого acquire должен снова дать `Ready`. Хорошо бы дополнительно проверить `needs_recreate() == Ok(true)` и 0 ошибок validation. Для честного покрытия отказов `vkEndCommandBuffer`/`vkQueueSubmit2` нужен новый шов, например `InjectedFault::SubmitFailsAfterAcquire`, проверяемый в `present` перед `end_and_submit_with_sync`. Сейчас его нет.
- **Оговорки:** исполнена только ветка отказа «занятый семафор экспорта» (ошибка вызывающего, она бывает раньше `vkEndCommandBuffer`). Что `vkEndCommandBuffer`/`vkQueueSubmit2` ведут в ту же ветку, видно по коду, тестом это не исполнено. После настоящего отказа `vkQueueSubmit2` fence слота остаётся несброшенным/несигнальным (комментарий в frame_ring.rs:240–242), и даже со снятым `outstanding_frame` следующий acquire упрётся в таймаут слота. Это отдельный вопрос, тест его не касается. Отдельно: после отказа командный буфер кадра остаётся в состоянии записи; validation в этом прогоне на это не ругнулась.

## Находка 3 — ДОКАЗАНО ТЕСТОМ (для обоих порядков переиспользования ёмкость 12 даёт 0 попаданий)
- **Настоящие числа в коде:**
  - ёмкость кэша импортов у видоискателя: `DEFAULT_CAMERA_IMPORT_CACHE_CAPACITY = 12`, файл `crates/render-loop/src/vulkan_backend/config.rs:76`, подставляется по умолчанию в `:97`, используется в `crates/render-loop/src/vulkan_backend.rs:204`;
  - кольцо снимков: `snapshot_ring_max_frames: 12` (`crates/raw-frame-stream/src/config.rs:57`), бюджет `DEFAULT_SNAPSHOT_RING_BUDGET_BYTES = 12 * 25_165_824` (`config.rs:10`, это 12 кадров даже для RAW16 4096×3072);
  - пул: по умолчанию план `(viewfinder 4, pending_pairs 2, snapshot_ring 12, snapshot_capture_holds 2, lossless 0, slack 1)`, `reader_max_images() == 21`. Закреплено существующим тестом `default_pool_plan_sums_to_twenty_one_buffers_with_the_ring_of_decision_139` (`crates/raw-frame-stream/src/stream/tests/pool_and_flow.rs:13–27`), сумма считается в `PoolPlan::reader_max_images` (`crates/raw-frame-stream/src/pool.rs`).
- **Команда:** `cargo test -p gpu-vulkan --lib audit_snapshot_ring -- --nocapture`
- **Итог прогона:** `test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 302 filtered out`. 600 кадров:

| порядок выдачи свободного буфера | ёмкость 12 | ёмкость 13 | ёмкость 21 | ёмкость 24 |
|---|---|---|---|---|
| самый давно освобождённый (очередь) | 0 хитов / 600 промахов, 588 уничтожено | 0 / 600, 587 | 579 / 21, 0 | 579 / 21, 0 |
| самый недавно освобождённый (стек) | 0 / 600, 588 | 587 / 13, 0 | 587 / 13, 0 | 587 / 13, 0 |

- **Что именно показано:** на настоящем `HardwareBufferImportCache` с подставным бэкендом из существующих тестов при ёмкости 12 нет ни одного попадания. Каждый из 600 кадров импортируется заново, а 588 импортов уничтожаются вытеснением. Причина простая: буфер снова попадает к камере, только когда его вытолкнули из кольца на 12 кадров. Значит, между двумя его появлениями в рендере проходит минимум 12 других разных буферов, и LRU на 12 записей его уже выкинул. Попадания появляются только с ёмкости 13 и только при порядке «стек»: тогда камера крутит лишь 13 буферов. При порядке «очередь» нужна ёмкость, не меньше пула (21).
- **Текст теста** (дописывается в конец `crates/gpu-vulkan/src/hardware_buffer_cache/tests.rs`, использует его `cache_with_capacity`, `outcome_of`, `serial`, `IMAGE`):
```rust
#[derive(Debug, Clone, Copy)]
enum AuditFreeOrder { OldestFreed, NewestFreed }

/// Гоняет 600 кадров камеры через настоящий кэш; возвращает (хиты, промахи, уничтожено).
fn audit_run_camera_frames(capacity: usize, order: AuditFreeOrder) -> (u64, u64, u64) {
    const POOL: u64 = 21;
    const RING_HOLD: usize = 12;
    const FRAMES: u64 = 600;
    let (mut cache, _log) = cache_with_capacity(capacity);
    let mut free: std::collections::VecDeque<HardwareBufferId> = (1..=POOL).map(HardwareBufferId).collect();
    let mut ring: std::collections::VecDeque<HardwareBufferId> = std::collections::VecDeque::new();
    for frame in 1..=FRAMES {
        let buffer = match order {
            AuditFreeOrder::OldestFreed => free.pop_front(),
            AuditFreeOrder::NewestFreed => free.pop_back(),
        }.expect("пул не исчерпан");
        // Рендер берёт кадр: запрос в кэш.
        outcome_of(&mut cache, buffer, IMAGE, frame);
        cache.retire_completed(serial(frame.saturating_sub(2)));
        // Кадр в кольцо; вытесненный из кольца буфер снова свободен камере.
        ring.push_back(buffer);
        if ring.len() > RING_HOLD {
            free.push_back(ring.pop_front().expect("кольцо непусто"));
        }
    }
    let counters = cache.counters();
    (counters.hits, counters.misses, counters.destroyed)
}

// После исправления перевернуть: при ёмкости кэша по умолчанию хиты > 0 (почти все кадры — хиты).
#[test]
fn audit_snapshot_ring_defeats_import_cache_of_twelve() {
    for order in [AuditFreeOrder::OldestFreed, AuditFreeOrder::NewestFreed] {
        for capacity in [12, 13, 21, 24] {
            let (hits, misses, destroyed) = audit_run_camera_frames(capacity, order);
            println!("{order:?} ёмкость {capacity}: хиты {hits}, промахи {misses}, уничтожено {destroyed}");
        }
        // Дефект: ёмкость 12 (как DEFAULT_CAMERA_IMPORT_CACHE_CAPACITY) — ноль попаданий, все 600 — промахи.
        assert_eq!(audit_run_camera_frames(12, order).0, 0, "{order:?}");
        assert_eq!(audit_run_camera_frames(12, order).1, 600, "{order:?}");
        // Для сравнения: ёмкость 21 (= пул) попадает почти всегда.
        assert!(audit_run_camera_frames(21, order).0 >= 600 - 21, "{order:?}");
    }
}
```
- **Как превратить в регрессионный тест исправления:** брать ёмкость не литералом 12, а из того, что продукт реально подставит, например из плана пула (`reader_max_images()`) или исправленной константы. Утверждения `hits == 0` / `misses == 600` перевернуть на `hits >= 600 − POOL` при обоих порядках выдачи. Лучше всего связать тест с настоящим `PoolPlan` по умолчанию, чтобы рост пула без роста кэша ронял тест.
- **Оговорки:** это модель, а не прогон продукта. Упрощения: (1) каждый кадр камеры доходит до кэша рендера. Если рендер пропускает кадры (`LatestWins`), запросов в кэш меньше, но буферы между ними всё равно разные, и вывод не меняется. (2) Кроме кольца, буфер никто дольше не держит. Ячейки видоискателя, ожидание пары и удержания снимков только увеличивают расстояние до повторного использования, и промахов от этого не меньше. (3) `HardwareBufferId` одного и того же AHardwareBuffer стабилен между кадрами (так подразумевает кэш). Вывод «0 попаданий при 12» от порядка выдачи BufferQueue НЕ зависит: при обоих порядках расстояние повторного использования не меньше 13. От порядка зависит другое: какая ёмкость достаточна (13 при «стеке», 21 при «очереди»). Реальный порядок AImageReader/BufferQueue на телефоне не проверялся. Цену промаха (полный импорт + уничтожение каждый кадр) на телефоне тоже не замеряли.
