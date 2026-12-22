#!/usr/bin/env bash
# Запуск настольной сборки (tools/desktop, план flight-recorder, сессия sim-07) из любого каталога.
#
#   scripts/desktop.sh                              — приложение в двух окнах Wayland (экран телефона и панель)
#   scripts/desktop.sh --headless                   — без окна: агент смотрит и нажимает через сокет
#   scripts/desktop.sh ctl snapshot [ФАЙЛ.png]      — снимок экрана запущенной сборки (последний запуск)
#   scripts/desktop.sh ctl tap 339 2268             — нажатие в точку экрана телефона (пиксели 1080x2412)
#   scripts/desktop.sh ctl background               — приложение в фон: экран уходит с окна (только в режиме окна)
#   scripts/desktop.sh ctl foreground               — вернуть приложение: на окне снова поднимается экран
#   scripts/desktop.sh ctl quit                     — закончить запущенную сборку
#
# Камера симулятора (играет записанную сцену; без этих аргументов камеры нет, сцену можно выбрать в панели):
#   scripts/desktop.sh --scene ПАПКА_СЦЕНЫ          — открыть записанную сцену
#   scripts/desktop.sh --device virtual-device.json  — сцены по камерам из файла (сохраняется кнопкой в панели)
#   scripts/desktop.sh --scenes-root ПАПКА           — где лежат сцены (умолчание — tools/desktop/config/tool.json)
#   scripts/desktop.sh --scene ПАПКА --repeat off    — не повторять: замереть на последнем кадре
#   scripts/desktop.sh ctl scene list                — список сцен
#   scripts/desktop.sh ctl scene open 20261220T204443Z — открыть сцену по имени или пути
#   scripts/desktop.sh ctl playback                  — где сейчас воспроизведение
#   scripts/desktop.sh ctl notices                   — чего сцена не исполнила и что несравнимо
#   scripts/desktop.sh ctl restart                   — играть сцену сначала
#   scripts/desktop.sh ctl repeat on                 — повторять сцену (выбор запоминается)
#   scripts/desktop.sh --scene ПАПКА --speed 0.25    — темп сцены: во сколько раз быстрее жизни или max (предельный)
#   scripts/desktop.sh ctl pause | resume            — стоп-кадр (приложение живёт) и продолжить
#   scripts/desktop.sh ctl step 5                    — сдвинуть стоп-кадр на 5 кадров (без числа — на один)
#   scripts/desktop.sh ctl speed 4 | speed max       — темп на ходу
#   scripts/desktop.sh ctl freeze | unfreeze         — остановить часы совсем / пустить дальше
#   scripts/desktop.sh ctl step-exact                — на стоящих часах подать ровно один кадр
#   scripts/desktop.sh --help-args                  — какие аргументы понимает инструмент
#
# Инструмент — отдельный cargo-проект вне workspace: `cargo run` из корня репозитория запускает программу workspace
# продукта, а не его. Здесь путь к проекту задан явно.
set -euo pipefail

# shellcheck source=lib/common.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/common.sh"

if [[ "${1:-}" == "--help-args" ]]; then
    echo "аргументы: [--headless] [--data-dir <каталог>] [--config <файл>] [--screen-profile <файл>]" \
        "[--scene <каталог> | --device <файл>] [--scenes-root <папка>] [--repeat on|off] [--speed X|max];" \
        "подкоманда: ctl [--socket <путь>] [--data-dir <каталог>] <команда агента | window-size | background | foreground>; полная справка: --help"
    exit 0
fi

exec cargo run --release --manifest-path "$FASTICAMERA_ROOT/tools/desktop/Cargo.toml" -- "$@"
