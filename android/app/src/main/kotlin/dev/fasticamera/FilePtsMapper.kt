package dev.fasticamera

/**
 * Решение о метке пакета в файле: вычитание начала, отброс пакета раньше начала, сдвиг на `+1 мкс`, если время не
 * растёт. Чистая арифметика без Android: те же правила, что раньше стояли внутри `ProductVideoSession`, вынесены,
 * чтобы журнал пакетов (`forced_step_us`, `dropped_negative_pts`) и самопроверка видели ровно то, что легло в файл.
 *
 * Результат лежит в полях и перезаписывается каждым вызовом [map]: на пакет не создаётся объектов. Экземпляр
 * используется только под замком записи сессии, поэтому потокобезопасность не нужна.
 */
class FilePtsMapper {
    /** Пакет раньше начала файла: в контейнер не пишется. Остальные поля в этом случае не определены. */
    var isDroppedNegative = false
        private set

    /** Метка, которая должна лечь в контейнер (после вычитания начала и `+1 мкс`). */
    var filePtsUs = 0L
        private set

    /** На сколько мкс метка сдвинута из-за не-роста (`0` — не сдвигалась). */
    var forcedStepUs = 0L
        private set

    /**
     * Считает метку пакета [rawPtsUs] при начале файла [originUs]; [previousFilePtsUs] — метка прошлого записанного
     * пакета той же дорожки (`null` — первый пакет). Рост строгий: равная или меньшая метка становится `прошлая + 1`.
     */
    fun map(rawPtsUs: Long, originUs: Long, previousFilePtsUs: Long?) {
        val relativePtsUs = rawPtsUs - originUs
        if (relativePtsUs < 0L) {
            isDroppedNegative = true
            filePtsUs = 0L
            forcedStepUs = 0L
            return
        }
        isDroppedNegative = false
        if (previousFilePtsUs != null && relativePtsUs <= previousFilePtsUs) {
            filePtsUs = previousFilePtsUs + 1L
            forcedStepUs = filePtsUs - relativePtsUs
        } else {
            filePtsUs = relativePtsUs
            forcedStepUs = 0L
        }
    }
}
