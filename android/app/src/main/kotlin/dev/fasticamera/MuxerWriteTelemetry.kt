package dev.fasticamera

/**
 * Замер записи пакета в `MediaMuxer` (видео и звук): ожидание общего замка и сама запись. Одно измерение идёт в прежнюю
 * диагностику ([EncoderDrainTiming], мкс) и в журнал пакетов ([MuxerPacketJournal], нс, запись `muxer_write`) — то же
 * число, без второго чтения часов (E21). Абсолютный момент начала записи — из BOOTTIME-якоря и монотонной длительности.
 *
 * Все методы с суффиксом `Locked` зовутся ПОД замком муксера (там же, где пишется [EncoderDrainTiming]); нативных
 * вызовов здесь нет — журнал копит числа и отдаёт их уже вне замка ([MuxerPacketJournal.deliverNoted]).
 *
 * [timingEnabled] — уровень журнала `PACKETS_AND_TIMING`: ниже него в журнал уходят «не мерялось», хотя прежняя
 * диагностика меряется всегда.
 */
class MuxerWriteTelemetry(
    private val timing: EncoderDrainTiming,
    private val journal: MuxerPacketJournal,
    private val clocks: PacketClocks,
    private val timingEnabled: Boolean,
) {
    private val anchor = BoottimeAnchor(clocks)

    /** Монотонные часы: момент, когда поток запросил замок муксера (до `synchronized`). */
    fun now(): Long = clocks.monotonicNs()

    /**
     * Замок получен: считает ожидание с момента [lockRequestedAtNs] и пишет его в диагностику. Возвращает нс ожидания
     * (для журнала пакета, который запишется под этим же замком).
     */
    fun lockAcquiredLocked(isVideo: Boolean, lockRequestedAtNs: Long): Long {
        val waitNs = nonNegative(clocks.monotonicNs() - lockRequestedAtNs)
        muxerTimingOf(isVideo).recordLockWait(waitNs / NANOS_PER_MICRO)
        return waitNs
    }

    /**
     * Пакет записан в контейнер: закрывает замер записи, начатой в [writeStartNs] (чтение [now] перед
     * `writeSampleData`), и запоминает пакет в журнале. [lockWaitNs] — ожидание замка этого пакета, либо
     * [MuxerPacketWire.ABSENT_NS], если пакет ждал старта муксера в буфере ([bufferedBeforeStart]).
     */
    fun writtenLocked(
        isVideo: Boolean,
        writeStartNs: Long,
        trackCode: Int,
        rawPtsUs: Long,
        filePtsUs: Long,
        forcedStepUs: Long,
        sizeBytes: Int,
        keyFrame: Boolean,
        lockWaitNs: Long,
        bufferedBeforeStart: Boolean,
    ) {
        val writeNs = nonNegative(clocks.monotonicNs() - writeStartNs)
        muxerTimingOf(isVideo).recordWrite(writeNs / NANOS_PER_MICRO)
        journal.noteWrittenLocked(
            trackCode = trackCode,
            rawPtsUs = rawPtsUs,
            filePtsUs = filePtsUs,
            forcedStepUs = forcedStepUs,
            sizeBytes = sizeBytes,
            keyFrame = keyFrame,
            lockWaitNs = if (timingEnabled) lockWaitNs else MuxerPacketWire.ABSENT_NS,
            writeStartNs = if (timingEnabled) anchor.boottimeAt(writeStartNs) else MuxerPacketWire.ABSENT_NS,
            writeNs = if (timingEnabled) writeNs else MuxerPacketWire.ABSENT_NS,
            bufferedBeforeStart = bufferedBeforeStart,
        )
    }

    private fun muxerTimingOf(isVideo: Boolean): MuxerAccessTiming = if (isVideo) timing.video else timing.audio

    private fun nonNegative(durationNs: Long): Long = if (durationNs < 0L) 0L else durationNs

    private companion object {
        const val NANOS_PER_MICRO = 1_000L
    }
}
