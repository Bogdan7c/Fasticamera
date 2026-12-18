package dev.fasticamera

import android.content.Intent

/**
 * Решение «этот запуск — повтор старого интента?» (`sim-04`).
 *
 * Android хранит у задачи интент, которым её открыли, и подаёт его снова:
 * - при открытии задачи из списка недавних (флаг [Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY]);
 * - при пересоздании активности из сохранённого состояния.
 *
 * Интент smoke-сценария несёт сценарий и закрепы запуска (`raw_scene`, `settings_memory`, план записи). Повтор
 * запустил бы сценарий второй раз без человека и без скрипта. 18.12.2026 так, судя по всему, и записалась лишняя
 * сцена на 18 ГБ: свежий процесс с интентом прогона, хотя скрипт его в это время не запускал. Поэтому параметры
 * запуска исполняются только при свежем запуске, а при повторе открывается обычная камера.
 */
object LaunchReplayGuard {
    /**
     * Повтор старого запуска: задачу открыли из недавних или активность восстановлена из сохранённого состояния.
     *
     * [intentFlags] — флаги пришедшего интента; [restoredFromSavedState] — у `onCreate` есть сохранённое состояние.
     */
    fun isReplayOfEarlierLaunch(intentFlags: Int, restoredFromSavedState: Boolean): Boolean =
        restoredFromSavedState || (intentFlags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
}
