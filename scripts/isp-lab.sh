#!/usr/bin/env bash
# Запуск стенда алгоритмов (tools/isp-lab, план denoise) из любого каталога.
#
#   scripts/isp-lab.sh                       — окно, серию выбрать в списке
#   scripts/isp-lab.sh --open <каталог>      — сразу на серии
#   scripts/isp-lab.sh --help-args           — какие аргументы понимает стенд
#
# Стенд — отдельный cargo-проект вне workspace: `cargo run` из корня репозитория запускает программу workspace
# продукта (`raw-series-check`), а не стенд. Здесь путь к проекту стенда задан явно.
set -euo pipefail

# shellcheck source=lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

if [[ "${1:-}" == "--help-args" ]]; then
    echo "аргументы стенда: --open <каталог серии>, --series-root <каталог>, --settings-dir <каталог>," \
        "--warmup-frames <N>, --validation"
    exit 0
fi

exec cargo run --release --manifest-path "$FASTICAMERA_ROOT/tools/isp-lab/Cargo.toml" -- "$@"
