#!/usr/bin/env bash
# Проверки репозитория Fasticamera (без телефона).
#
#   scripts/ci-checks.sh all          — все стадии (независимые идут параллельно), итоговая таблица
#   scripts/ci-checks.sh <стадия>...  — только перечисленные стадии
#
# Стадии: fmt, clippy-host, clippy-android, test, scripts-test, boundaries, module-size, isp-lab, desktop, apk.
# isp-lab — стенд алгоритмов на ПК (tools/isp-lab, вне workspace): формат, clippy и тесты, только для ПК.
# desktop — настольная сборка (tools/desktop, вне workspace): формат, clippy и тесты; оконные тесты идут во
#   вложенном kwin_wayland (пропуск: FASTICAMERA_SKIP_WINDOW_TESTS=1, без GPU: FASTICAMERA_SKIP_GPU_TESTS=1).
# Все выбранные стадии выполняются даже после провала одной — так за один прогон видно всё.
# Код выхода: 0 — все выбранные стадии прошли, 1 — хотя бы одна упала, 64 — неверный вызов.
set -uo pipefail

# shellcheck source=lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

readonly ALL_STAGES=(fmt clippy-host clippy-android test scripts-test boundaries module-size isp-lab desktop apk)
# Стадии, не трогающие корневой target/ и GPU ПК — идут фоном параллельно с основной дорожкой Cargo.
readonly WAVE1_STAGES=(fmt boundaries module-size scripts-test)
# Стадии, делящие корневой target/ (и/или GPU ПК в test) — идут строго последовательно.
readonly CARGO_LANE_STAGES=(clippy-host clippy-android test)
# Хвостовые тяжёлые стадии после освобождения GPU: isp-lab и desktop (свои target/ + GPU) и apk (корневой target/,
# без GPU ПК).
readonly TAIL_STAGES=(isp-lab desktop apk)

# Предупреждения clippy (в т.ч. unwrap_used/expect_used/panic из workspace.lints) — ошибки.
readonly CLIPPY_ARGUMENTS=(--workspace --all-targets --all-features --locked -- -D warnings)

# Считает умеренный бюджет потоков (~75% доступных ядер), чтобы CI грузил CPU эффективно, но не вешал систему.
# Уважается явный FASTICAMERA_CI_JOBS (или аргумент $1 для юнит-тестов).
compute_ci_jobs() {
    if [[ -n "${FASTICAMERA_CI_JOBS:-}" && "${FASTICAMERA_CI_JOBS}" =~ ^[1-9][0-9]*$ ]]; then
        printf '%s\n' "$FASTICAMERA_CI_JOBS"
        return 0
    fi
    local cores="${1:-}"
    if [[ -z "$cores" ]]; then
        cores="$(nproc 2>/dev/null || printf '1')"
    fi
    if [[ ! "$cores" =~ ^[1-9][0-9]*$ ]]; then
        printf '1\n'
        return 0
    fi
    if (( cores <= 2 )); then
        printf '%s\n' "$cores"
    elif (( cores <= 4 )); then
        printf '%s\n' "$((cores - 1))"
    else
        printf '%s\n' "$((cores * 3 / 4))"
    fi
}

stage_contains() {
    local needle="$1"
    shift
    local candidate
    for candidate in "$@"; do
        [[ "$candidate" == "$needle" ]] && return 0
    done
    return 1
}

now_seconds() {
    # В локалях с десятичной запятой $EPOCHREALTIME тоже использует запятую — приводим к точке.
    printf '%s\n' "${EPOCHREALTIME/,/.}"
}

elapsed_seconds() {
    LC_ALL=C awk -v start="$1" -v end="$2" 'BEGIN { printf "%.2f", end - start }'
}

stage_fmt() {
    cargo fmt --all --check
}

stage_clippy_host() {
    cargo clippy "${CLIPPY_ARGUMENTS[@]}"
}

stage_clippy_android() {
    cargo clippy --target aarch64-linux-android "${CLIPPY_ARGUMENTS[@]}"
}

# 1) Проверяем сборку всего workspace без dev-фич (`cargo check --lib --bins`), как в release APK.
# 2) Запускаем один полный прогон `--all-features` (через cargo-nextest + `cargo test --doc` для compile_fail-доктестов;
#    при отсутствии nextest — fallback на `cargo test`).
# 3) Прогоняем `fasticamera-app --lib` без фич: это единственный крейт, где есть ветки `#[cfg(not(feature = ...))]`
#    (после ухода сборки `rec` — только `debug-scenarios`: в release таких сценариев физически нет).
stage_test() {
    local jobs="${CI_JOBS:-$(compute_ci_jobs)}"
    cargo check --workspace --lib --bins --locked || return $?
    if [[ "${FASTICAMERA_NO_NEXTEST:-0}" != "1" ]] && command -v cargo-nextest >/dev/null 2>&1; then
        cargo nextest run --profile ci --no-pager --hide-progress-bar --test-threads "$jobs" --workspace --all-features --locked &&
            cargo test --doc --workspace --all-features --locked &&
            cargo nextest run --profile ci --no-pager --hide-progress-bar --test-threads "$jobs" -p fasticamera-app --lib --locked
    else
        cargo test --workspace --all-features --locked -- --test-threads="$jobs" &&
            cargo test -p fasticamera-app --lib --locked -- --test-threads="$jobs"
    fi
}

stage_scripts_test() {
    local jobs="${CI_JOBS:-$(compute_ci_jobs)}"
    bash -n "$FASTICAMERA_ROOT"/scripts/*.sh "$FASTICAMERA_ROOT"/scripts/lib/*.sh &&
        python3 "$FASTICAMERA_ROOT/scripts/run-python-tests.py" --jobs "$jobs"
}

stage_boundaries() {
    python3 "$FASTICAMERA_ROOT/scripts/check-crate-boundaries.py"
}

stage_module_size() {
    python3 "$FASTICAMERA_ROOT/scripts/module-size-check.py"
}

# Стенд алгоритмов (план denoise, сессия 02): свой Cargo.lock вне workspace, поэтому стадии workspace его не видят.
# Только ПК: окно (eframe, winit) под Android не собирается и в APK не попадает (DN4). GPU-тесты идут на GPU ПК.
stage_isp_lab() {
    local manifest="$FASTICAMERA_ROOT/tools/isp-lab/Cargo.toml"
    cargo fmt --manifest-path "$manifest" --check &&
        cargo clippy --manifest-path "$manifest" --all-targets --locked -- -D warnings &&
        cargo test --manifest-path "$manifest" --locked
}

# Настольная сборка (план flight-recorder, сессия sim-07): свой Cargo.lock вне workspace (E155), оконные библиотеки в
# граф продукта не попадают. Только ПК. Тесты: без окна — на GPU ПК, окно — только во вложенном kwin_wayland.
stage_desktop() {
    local manifest="$FASTICAMERA_ROOT/tools/desktop/Cargo.toml"
    cargo fmt --manifest-path "$manifest" --check &&
        cargo clippy --manifest-path "$manifest" --all-targets --locked -- -D warnings &&
        cargo test --manifest-path "$manifest" --locked
}

# Debug-APK включает validation layer (решение 34): сначала убеждаемся, что он скачан и проверен.
stage_apk() {
    "$FASTICAMERA_ROOT/scripts/fetch-validation-layer.sh" || return $?
    (cd "$FASTICAMERA_ROOT/android" && ./gradlew --console=plain --quiet assembleDebug assembleRelease) || return $?
    check_phone_composition
}

# В сборке телефона нет пошагового режима (sim-10) и темпа по записи (sim-11). Эталон «метки вообще находятся» —
# тестовый бинарь настольной сборки: в нём есть и turns, и код рендера только для ПК, а собирается он здесь же, в
# корневом target/, и не зависит от параллельной стадии desktop.
# Библиотеки из target/ несут символы, APK — то, что реально уедет на телефон (там только строки).
check_phone_composition() {
    local reference artifact
    reference="$(cargo test -p desktop-platform --test desktop_app --no-run --locked --message-format=json |
        python3 -c 'import json, sys
for line in sys.stdin:
    message = json.loads(line)
    if message.get("reason") == "compiler-artifact" and message.get("executable"):
        print(message["executable"])')" || return $?
    for artifact in \
        target/aarch64-linux-android/android-debug/libfasticamera.so \
        target/aarch64-linux-android/release/libfasticamera.so \
        android/app/build/outputs/apk/debug/app-debug.apk \
        android/app/build/outputs/apk/release/app-release.apk; do
        python3 "$FASTICAMERA_ROOT/scripts/check-apk-composition.py" \
            "$FASTICAMERA_ROOT/$artifact" "$reference" || return $?
    done
}

run_stage_foreground() {
    local stage="$1"
    local function_name="stage_${stage//-/_}"
    log_step "стадия $stage"
    (cd "$FASTICAMERA_ROOT" && "$function_name" </dev/null)
}

run_stage_to_log() {
    local stage="$1"
    local log_dir="$2"
    local function_name="stage_${stage//-/_}"
    local started ended rc=0
    started="$(now_seconds)"
    if (cd "$FASTICAMERA_ROOT" && "$function_name" </dev/null) >"$log_dir/$stage.log" 2>&1; then
        rc=0
    else
        rc=$?
    fi
    ended="$(now_seconds)"
    printf '%s\n' "$rc" >"$log_dir/$stage.rc"
    elapsed_seconds "$started" "$ended" >"$log_dir/$stage.sec"
    return "$rc"
}

# Для стадий Cargo-дорожки выводим в терминал в реальном времени (пока Wave 1 молчит в свои логи),
# чтобы видеть прогресс длинных прогонов, не перемешивая вывод с фоновыми стадиями.
run_stage_live_recorded() {
    local stage="$1"
    local log_dir="$2"
    local function_name="stage_${stage//-/_}"
    local started ended rc=0
    log_step "стадия $stage"
    started="$(now_seconds)"
    if (cd "$FASTICAMERA_ROOT" && "$function_name" </dev/null); then
        rc=0
    else
        rc=$?
    fi
    ended="$(now_seconds)"
    printf '%s\n' "$rc" >"$log_dir/$stage.rc"
    elapsed_seconds "$started" "$ended" >"$log_dir/$stage.sec"
    return "$rc"
}

CI_LOG_DIR=""
CI_ACTIVE_PIDS=()

cleanup_ci_logs() {
    if [[ ${#CI_ACTIVE_PIDS[@]} -gt 0 ]]; then
        local pid
        for pid in "${CI_ACTIVE_PIDS[@]}"; do
            kill "$pid" 2>/dev/null || true
        done
    fi
    if [[ -n "${CI_LOG_DIR:-}" ]]; then
        rm -rf "$CI_LOG_DIR"
    fi
}

main() {
    if [[ $# -eq 0 ]]; then
        sed -n '2,11p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2
        return "$EXIT_USAGE"
    fi

    CI_JOBS="$(compute_ci_jobs)"
    export CI_JOBS
    export CARGO_BUILD_JOBS="${CARGO_BUILD_JOBS:-$CI_JOBS}"
    # Исключаем интерактивные пейджеры в любых дочерних командах.
    export PAGER=cat
    export GIT_PAGER=cat

    local selected_stages=()
    if [[ "$1" == "all" && $# -eq 1 ]]; then
        selected_stages=("${ALL_STAGES[@]}")
    else
        local stage
        for stage in "$@"; do
            if ! stage_contains "$stage" "${ALL_STAGES[@]}"; then
                log_error "неизвестная стадия '$stage'; есть: all ${ALL_STAGES[*]}"
                return "$EXIT_USAGE"
            fi
        done
        selected_stages=("$@")
    fi

    local total_started
    total_started="$(now_seconds)"
    local stage

    # Одиночная стадия — прямой вывод без буферизации логов.
    if [[ ${#selected_stages[@]} -eq 1 ]]; then
        stage="${selected_stages[0]}"
        local started rc=0 sec
        started="$(now_seconds)"
        if run_stage_foreground "$stage"; then
            rc=0
        else
            rc=1
        fi
        sec="$(elapsed_seconds "$started" "$(now_seconds)")"
        printf '\nИтог ci-checks:\n' >&2
        if [[ "$rc" -eq 0 ]]; then
            printf '  ok    %-14s %6ss\n' "$stage" "$sec" >&2
            return 0
        fi
        printf '  FAIL  %-14s %6ss\n' "$stage" "$sec" >&2
        log_error "упали стадии: $stage"
        return 1
    fi

    CI_LOG_DIR="$(mktemp -d)"
    CI_ACTIVE_PIDS=()
    trap cleanup_ci_logs EXIT INT TERM

    local wave1_selected=()
    local cargo_selected=()
    local tail_selected=()
    for stage in "${WAVE1_STAGES[@]}"; do
        stage_contains "$stage" "${selected_stages[@]}" && wave1_selected+=("$stage")
    done
    for stage in "${CARGO_LANE_STAGES[@]}"; do
        stage_contains "$stage" "${selected_stages[@]}" && cargo_selected+=("$stage")
    done
    for stage in "${TAIL_STAGES[@]}"; do
        stage_contains "$stage" "${selected_stages[@]}" && tail_selected+=("$stage")
    done

    if [[ ${#wave1_selected[@]} -gt 0 ]]; then
        log_step "фоновая волна: ${wave1_selected[*]} (потоков: $CI_JOBS)"
        for stage in "${wave1_selected[@]}"; do
            run_stage_to_log "$stage" "$CI_LOG_DIR" &
            CI_ACTIVE_PIDS+=("$!")
        done
    fi

    for stage in "${cargo_selected[@]}"; do
        run_stage_live_recorded "$stage" "$CI_LOG_DIR" || true
    done

    local tail_pids=()
    if [[ ${#tail_selected[@]} -gt 0 ]]; then
        log_step "хвостовая волна: ${tail_selected[*]}"
        for stage in "${tail_selected[@]}"; do
            run_stage_to_log "$stage" "$CI_LOG_DIR" &
            local pid=$!
            CI_ACTIVE_PIDS+=("$pid")
            tail_pids+=("$pid")
        done
        for pid in "${tail_pids[@]}"; do
            wait "$pid" || true
        done
    fi

    if [[ ${#CI_ACTIVE_PIDS[@]} -gt 0 ]]; then
        local pid
        for pid in "${CI_ACTIVE_PIDS[@]}"; do
            wait "$pid" || true
        done
        CI_ACTIVE_PIDS=()
    fi

    local failed_stages=()
    local summary_lines=()
    for stage in "${selected_stages[@]}"; do
        local rc sec
        rc="$(cat "$CI_LOG_DIR/$stage.rc" 2>/dev/null || printf '1')"
        sec="$(cat "$CI_LOG_DIR/$stage.sec" 2>/dev/null || printf '0.00')"
        if [[ "$rc" -eq 0 ]]; then
            summary_lines+=("$(printf '  ok    %-14s %6ss' "$stage" "$sec")")
        else
            summary_lines+=("$(printf '  FAIL  %-14s %6ss' "$stage" "$sec")")
            failed_stages+=("$stage")
            if [[ -s "$CI_LOG_DIR/$stage.log" ]]; then
                printf '\n=== лог упавшей стадии %s ===\n' "$stage" >&2
                cat "$CI_LOG_DIR/$stage.log" >&2
            fi
        fi
    done

    local total_sec
    total_sec="$(elapsed_seconds "$total_started" "$(now_seconds)")"
    printf '\nИтог ci-checks (потоков: %s, всего %ss):\n' "$CI_JOBS" "$total_sec" >&2
    printf '%s\n' "${summary_lines[@]}" >&2

    if [[ ${#failed_stages[@]} -gt 0 ]]; then
        log_error "упали стадии: ${failed_stages[*]}"
        return 1
    fi
    return 0
}

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
    main "$@"
fi
