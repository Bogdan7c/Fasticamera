package dev.fasticamera

import android.content.Intent

/*
 * Самопроверка решения «повтор старого запуска» на НАСТОЯЩЕМ `LaunchReplayGuard` без Android и без JUnit
 * (`scripts/kotlin-self-check.sh`). Флаги Android — константы времени компиляции, поэтому на обычной JVM они доступны.
 *
 * Честная граница: подмену интента в `MainActivity.onCreate` проверяет телефон (`am start -f 0x00100000` со сценарием
 * не запускает сценарий).
 */

private var failures = 0
private var checks = 0

private fun check(condition: Boolean, message: String) {
    checks += 1
    if (!condition) {
        failures += 1
        println("FAIL: $message")
    }
}

fun main() {
    val fromHistory = Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY
    // Флаги, с которыми скрипт запускает сценарий (`am start -S -W` ставит NEW_TASK), — это свежий запуск.
    val freshScriptFlags = Intent.FLAG_ACTIVITY_NEW_TASK
    check(!LaunchReplayGuard.isReplayOfEarlierLaunch(0, restoredFromSavedState = false), "запуск без флагов — свежий")
    check(!LaunchReplayGuard.isReplayOfEarlierLaunch(freshScriptFlags, restoredFromSavedState = false), "запуск скриптом — свежий")
    // Открытие из недавних — повтор, какие бы ещё флаги ни стояли.
    check(LaunchReplayGuard.isReplayOfEarlierLaunch(fromHistory, restoredFromSavedState = false), "из недавних — повтор")
    check(
        LaunchReplayGuard.isReplayOfEarlierLaunch(fromHistory or freshScriptFlags, restoredFromSavedState = false),
        "из недавних с другими флагами — повтор",
    )
    // Восстановление из сохранённого состояния — повтор даже без флага истории.
    check(LaunchReplayGuard.isReplayOfEarlierLaunch(freshScriptFlags, restoredFromSavedState = true), "восстановление — повтор")
    // Соседние флаги не путаются с флагом истории.
    check(
        !LaunchReplayGuard.isReplayOfEarlierLaunch(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP, false),
        "другие флаги — не повтор",
    )
    println("checks=$checks failures=$failures")
    if (failures > 0) System.exit(1)
}
