package dev.fasticamera

/**
 * Продуктовый приёмник журнала выдачи пакетов: отдаёт запись нативной части (`NativeBridge.journalEncoderOutput`).
 * Отдельный файл, чтобы [EncoderOutputJournal] не тянул `NativeBridge` (его `init` грузит библиотеку) и проверялся на
 * обычной JVM. Вызывается только с потока слива, после `releaseOutputBuffer`, вне замков.
 */
object NativeEncoderOutputSink : EncoderOutputSink {
    override fun accept(
        backendCode: Int,
        writeModeCode: Int,
        rawPtsUs: Long,
        dequeuedNs: Long,
        dequeueWaitNs: Long,
        busyNs: Long,
        releaseNs: Long,
        handoffWaitNs: Long,
        queueDepth: Int,
    ) {
        NativeBridge.journalEncoderOutput(
            backendCode,
            writeModeCode,
            rawPtsUs,
            dequeuedNs,
            dequeueWaitNs,
            busyNs,
            releaseNs,
            handoffWaitNs,
            queueDepth,
        )
    }
}
