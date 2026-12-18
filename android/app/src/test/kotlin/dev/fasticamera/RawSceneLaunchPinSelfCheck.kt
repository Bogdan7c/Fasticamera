package dev.fasticamera

/*
 * Самопроверка разбора параметра запуска `raw_scene` (закреп тумблера «RAW Scene», sim-04) на НАСТОЯЩЕМ
 * `RawSceneLaunchPin` без Android и без JUnit (`scripts/kotlin-self-check.sh`).
 *
 * Честная граница: сборку JSON в `NativeConfig.toJson` (`org.json`) на обычной JVM не запустить; форму JSON, которую она
 * даёт, принимает Rust (тест `the_startup_hands_over_the_effective_debug_group_with_the_pinned_switch`), а подключение
 * параметра проверяется сборкой и телефоном.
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

private fun <T> checkEq(expected: T, actual: T, message: String) = check(expected == actual, "$message: ожидалось $expected, получено $actual")

fun main() {
    // Допустимые значения приводятся к слову, которое принимает Rust; регистр и пробелы по краям не важны.
    for ((given, expected) in listOf("on" to "on", "off" to "off", "ON" to "on", " Off " to "off", "\tOn\n" to "on")) {
        checkEq(expected, RawSceneLaunchPin.normalize(given), "значение \"$given\"")
    }
    // Любое другое значение — громкое исключение с именем параметра и значением, а не молчаливое «выключено».
    for (bad in listOf("", " ", "true", "1", "yes", "onn", "of f")) {
        val failure = runCatching { RawSceneLaunchPin.normalize(bad) }.exceptionOrNull()
        check(failure is IllegalArgumentException, "значение \"$bad\" отвергнуто исключением, получено $failure")
        check(failure?.message?.contains("raw_scene") == true, "сообщение называет параметр для \"$bad\": ${failure?.message}")
    }
    println("checks=$checks failures=$failures")
    if (failures > 0) System.exit(1)
}
