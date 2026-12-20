package dev.fasticamera

/*
 * Самопроверка разбора параметров запуска `on|off` (`raw_scene` — закреп тумблера «RAW Scene», sim-04,
 * `share_scenes` — закреп раздачи сцен, sim-04b, и `pause_preview` — закреп паузы камеры на время раздачи, FR106) на НАСТОЯЩЕМ `OnOffLaunchPin` без Android и без JUnit
 * (`scripts/kotlin-self-check.sh`).
 *
 * Честная граница: сборку JSON в `NativeConfig.toJson` (`org.json`) на обычной JVM не запустить; форму JSON, которую она
 * даёт, принимает Rust (тесты секции `lan_share` и закрепа `raw_scene`), а подключение параметров проверяется сборкой и
 * телефоном.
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
    for (parameter in listOf("raw_scene", "share_scenes", "pause_preview")) {
        // Допустимые значения приводятся к слову, которое принимает Rust; регистр и пробелы по краям не важны.
        for ((given, expected) in listOf("on" to "on", "off" to "off", "ON" to "on", " Off " to "off", "\tOn\n" to "on")) {
            checkEq(expected, OnOffLaunchPin.normalize(parameter, given), "параметр $parameter, значение \"$given\"")
        }
        // Любое другое значение — громкое исключение с именем параметра и значением, а не молчаливое «выключено».
        for (bad in listOf("", " ", "true", "1", "yes", "onn", "of f")) {
            val failure = runCatching { OnOffLaunchPin.normalize(parameter, bad) }.exceptionOrNull()
            check(failure is IllegalArgumentException, "$parameter: значение \"$bad\" отвергнуто исключением, получено $failure")
            check(failure?.message?.contains(parameter) == true, "сообщение называет параметр $parameter для \"$bad\": ${failure?.message}")
            check(failure?.message?.contains("\"$bad\"") == true, "сообщение называет значение \"$bad\": ${failure?.message}")
        }
    }
    println("checks=$checks failures=$failures")
    if (failures > 0) System.exit(1)
}
