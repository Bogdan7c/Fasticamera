package dev.fasticamera

/**
 * Часы пути пакета кодера. Интерфейс, а не прямой вызов `SystemClock`: `android.jar` на обычной JVM — заглушки,
 * и самопроверка (`scripts/kotlin-self-check.sh`) подставляет свои часы. В продукте — [SystemPacketClocks].
 *
 * Правило журнала: на ось журнала (абсолютные моменты) идёт ТОЛЬКО `CLOCK_BOOTTIME`; монотонные часы нужны для длительностей.
 */
interface PacketClocks {
    /** `System.nanoTime()`: монотонные часы, годятся только для разности двух чтений. */
    fun monotonicNs(): Long

    /** `SystemClock.elapsedRealtimeNanos()`: `CLOCK_BOOTTIME`, ось журнала. */
    fun boottimeNs(): Long
}

/**
 * Пара «BOOTTIME и монотонные часы в один и тот же момент»: по ней абсолютное время события получается из ОДНОГО
 * чтения монотонных часов (`boot + (mono − monoAnchor)`), без второго чтения BOOTTIME на каждый пакет.
 *
 * Расхождение двух часов за запись — только сон устройства (в записи его нет); при записи оно бы сдвинуло все моменты
 * одинаково, длительности остались бы верны.
 */
class BoottimeAnchor(clocks: PacketClocks) {
    private val monotonicAtAnchorNs = clocks.monotonicNs()
    private val boottimeAtAnchorNs = clocks.boottimeNs()

    /** BOOTTIME момента, у которого монотонные часы показывали [monotonicNs]. */
    fun boottimeAt(monotonicNs: Long): Long = boottimeAtAnchorNs + (monotonicNs - monotonicAtAnchorNs)
}
