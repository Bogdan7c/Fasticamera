#!/usr/bin/env bash
# Тесты решателя совмещения шумодава на видеокарте телефона (Adreno): ответ шейдера против эталона на процессоре.
#
#   scripts/device-solver-check.sh
#
# Зачем отдельно от `cargo test`: на ПК другой драйвер, и ошибку компилятора шейдеров Adreno там не видно. Запускать
#   после каждой правки `crates/motion-vulkan/shaders/tile_solve_homography.comp`. Камера и приложение не нужны.
# Коды выхода: 0 — тесты прошли, 1 — тест упал, 2 — нет устройства, 4 — не собралось или не запустилось, 64 — неверный вызов.
set -euo pipefail

# shellcheck source=lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

# Модуль с тестами решателя (`crates/motion-vulkan/src/inline_solver_model_tests.rs`).
readonly TEST_FILTER="inline_solver_model_tests"
# Уровень API — minSdk приложения (`android/app/build.gradle.kts`).
readonly ANDROID_API_LEVEL=36

if [[ $# -gt 0 ]]; then
    sed -n '2,8p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
    [[ "$1" == "-h" || "$1" == "--help" ]] && exit "$EXIT_OK"
    exit "$EXIT_USAGE"
fi

serial="$(find_device_serial)" || exit "$EXIT_NO_DEVICE"

# `cargo ndk-test` собирает тест, кладёт его в /data/local/tmp телефона, запускает и убирает за собой. Телефон он берёт
# из ANDROID_SERIAL.
log_step "тесты решателя на $serial"
output="$(cd "$FASTICAMERA_ROOT" &&
    ANDROID_SERIAL="$serial" cargo ndk-test -t arm64-v8a --platform "$ANDROID_API_LEVEL" \
        --locked -p motion-vulkan --lib -- "$TEST_FILTER" --test-threads=1 2>&1)" && status=0 || status=$?
printf '%s\n' "$output"
if ! grep -q '^test result: ' <<<"$output"; then
    log_error "тест не собрался или не запустился"
    exit "$EXIT_BUILD_OR_INSTALL_FAILED"
fi
# «0 тестов прошло» — тоже успешный код: переименованный модуль не должен сойти за проверку.
if [[ "$status" -ne 0 ]] || ! grep -qE '^test result: ok\. [1-9][0-9]* passed' <<<"$output"; then
    log_error "решатель на видеокарте телефона не прошёл проверку"
    exit "$EXIT_SCENARIO_FAILED"
fi
