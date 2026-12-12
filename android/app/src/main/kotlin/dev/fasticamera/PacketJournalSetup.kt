package dev.fasticamera

/**
 * Всё, чем сессия записи ведёт журнал «чёрный ящик» о пакетах, собранное по уровню от Rust ([PacketJournalLevel]).
 * Уровень решается при открытии записи и до её конца не меняется (E14), поэтому собирается один раз.
 *
 * * `OFF` — оба журнала выключены, ни одного нативного вызова ради журнала;
 * * `PACKETS` — только запись `muxer_packet` ([packets]); [encoderOutput] выключен и [timingEnabled] = `false`: на пакет
 *   ровно один нативный вызов, как до слоя «Speed & Encoder»;
 * * `PACKETS_AND_TIMING` — ещё и `encoder_output`, и времена в вызове `muxer_packet` (`muxer_write`).
 */
class PacketJournalSetup(
    val packets: MuxerPacketJournal,
    val encoderOutput: EncoderOutputJournal,
    val timingEnabled: Boolean,
) {
    companion object {
        /** Ничего не пишется. */
        fun disabled(): PacketJournalSetup =
            PacketJournalSetup(MuxerPacketJournal.disabled(), EncoderOutputJournal.disabled(), timingEnabled = false)

        /**
         * Сборка по уровню. [packetSink] и [encoderOutputSink] — приёмники (в продукте нативные); [backendCode] и
         * [writeModeCode] — подпись `encoder_output` ([EncoderOutputWire]).
         */
        fun forLevel(
            level: PacketJournalLevel,
            packetSink: MuxerPacketSink,
            encoderOutputSink: EncoderOutputSink,
            backendCode: Int,
            writeModeCode: Int,
        ): PacketJournalSetup = when (level) {
            PacketJournalLevel.OFF -> disabled()
            PacketJournalLevel.PACKETS ->
                PacketJournalSetup(MuxerPacketJournal.enabled(packetSink), EncoderOutputJournal.disabled(), timingEnabled = false)
            PacketJournalLevel.PACKETS_AND_TIMING ->
                PacketJournalSetup(
                    MuxerPacketJournal.enabled(packetSink),
                    EncoderOutputJournal.enabled(encoderOutputSink, backendCode, writeModeCode),
                    timingEnabled = true,
                )
        }
    }
}
