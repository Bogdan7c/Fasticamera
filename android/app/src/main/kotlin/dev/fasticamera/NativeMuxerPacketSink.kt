package dev.fasticamera

/**
 * Продуктовый приёмник журнала пакетов: отдаёт запись нативной части (`NativeBridge.journalMuxerPacket`).
 * Отдельный файл, чтобы [MuxerPacketJournal] не тянул `NativeBridge` (его `init` грузит библиотеку) и
 * проверялся на обычной JVM. Вызывается только вне замка записи ([MuxerPacketJournal.deliverNoted]).
 */
object NativeMuxerPacketSink : MuxerPacketSink {
    override fun accept(
        trackCode: Int,
        rawPtsUs: Long,
        filePtsUs: Long,
        sizeBytes: Int,
        keyFrame: Boolean,
        outcomeCode: Int,
        forcedStepUs: Long,
        lockWaitNs: Long,
        writeStartNs: Long,
        writeNs: Long,
        bufferedBeforeStart: Boolean,
    ) {
        NativeBridge.journalMuxerPacket(
            trackCode,
            rawPtsUs,
            filePtsUs,
            sizeBytes,
            keyFrame,
            outcomeCode,
            forcedStepUs,
            lockWaitNs,
            writeStartNs,
            writeNs,
            bufferedBeforeStart,
        )
    }
}
