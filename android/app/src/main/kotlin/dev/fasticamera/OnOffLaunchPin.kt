package dev.fasticamera

import java.util.Locale

/**
 * Разбор intent-параметров запуска вида `on` / `off`: закреп тумблера «RAW Scene» (`raw_scene`, sim-04), закреп
 * раздачи сцен по сети (`share_scenes`, sim-04b) и закреп паузы камеры на время раздачи (`pause_preview`, FR106). Один
 * разбор на все такие параметры: правило «пробелы и регистр не важны, всё остальное — громкая ошибка» не должно
 * расходиться между ними.
 *
 * Чистая логика без Android: значение разбирается здесь, а не в [NativeConfig], чтобы его проверяла самопроверка
 * (`scripts/kotlin-self-check.sh`). Rust получает уже нормализованное слово (`on` или `off`) и принимает только эти
 * два варианта.
 */
object OnOffLaunchPin {
    /**
     * Приводит значение параметра [parameter] к виду, который понимает Rust: пробелы по краям и регистр не важны.
     * Любое другое значение — громкое исключение с именем параметра при запуске: молча проигнорированный флаг
     * приёмки дал бы не ту запись (видео вместо сцены) или недоступную раздачу, а заметили бы это только по итогу.
     */
    fun normalize(parameter: String, rawValue: String): String =
        when (val value = rawValue.trim().lowercase(Locale.ROOT)) {
            "on", "off" -> value
            else -> throw IllegalArgumentException(
                "intent-параметр $parameter = \"$rawValue\": допустимо только on или off",
            )
        }
}
