package dev.fasticamera

import java.util.Locale

/**
 * Закрепление тумблера «RAW Scene» на один запуск (intent-параметр `raw_scene`, sim-04).
 *
 * Чистая логика без Android: значение разбирается здесь, а не в [NativeConfig], чтобы его проверяла самопроверка
 * (`scripts/kotlin-self-check.sh`). Rust получает уже нормализованное слово (`on` или `off`) в поле
 * `app_config.launch_pins.raw_scene` и принимает только эти два варианта.
 */
object RawSceneLaunchPin {
    /**
     * Приводит значение параметра к виду, который понимает Rust: пробелы по краям и регистр не важны.
     * Любое другое значение — громкое исключение при запуске: молча проигнорированный флаг приёмки дал бы
     * не ту запись (видео вместо сцены), а заметили бы это только по файлам.
     */
    fun normalize(rawValue: String): String =
        when (val value = rawValue.trim().lowercase(Locale.ROOT)) {
            "on", "off" -> value
            else -> throw IllegalArgumentException(
                "intent-параметр raw_scene = \"$rawValue\": допустимо только on или off",
            )
        }
}
