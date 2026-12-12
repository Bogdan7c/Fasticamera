package dev.fasticamera

import java.util.concurrent.atomic.AtomicLong

/**
 * Что писать в журнал «чёрный ящик» о пакетах файла. Решает Rust при открытии записи (`PacketJournaling`), Kotlin только
 * исполняет. Числа на шве JNI те же, что `PacketJournaling::WIRE_*` в `crates/shell-contract/src/video_recorder.rs`
 * (сверяет `scripts/tests/test_jni_signatures.py`).
 */
enum class PacketJournalLevel(val wireCode: Int) {
    /** Ни одного вызова ради журнала. */
    OFF(0),

    /** Запись `muxer_packet` на каждый пакет файла. */
    PACKETS(1),

    /** То же и времена пути пакета (`encoder_output`, `muxer_write`): включён слой «Speed & Encoder». */
    PACKETS_AND_TIMING(2),
    ;

    /** Нужно ли мерить и отдавать времена пути пакета. */
    val writesTiming: Boolean get() = this == PACKETS_AND_TIMING

    companion object {
        /** Уровень по коду от Rust; неизвестный код — `null` (владелец решает, что делать: журнал только наблюдает). */
        fun fromWireOrNull(code: Int): PacketJournalLevel? = entries.firstOrNull { it.wireCode == code }
    }
}

/**
 * Таблица кодов записи `encoder_output` между Kotlin и Rust. ЕДИНАЯ: те же числа в
 * `crates/fasticamera-app/src/video_recording/encoder_output_packets.rs` и `PacketJournalBackend::WIRE_*`
 * (`crates/shell-contract`). Менять только в обеих сторонах сразу; неизвестный код Rust не превращает в запись.
 */
object EncoderOutputWire {
    /** Системный `MediaMuxer` (`backend = system_mp4`). */
    const val BACKEND_SYSTEM_MP4 = 0

    /** Наш QuickTime-муксер (`backend = rust_mov`). */
    const val BACKEND_RUST_MOV = 1

    /** Наш ISOBMFF-муксер (`backend = rust_mp4`). */
    const val BACKEND_RUST_MP4 = 2

    /** Слив пишет пакет в файл сам (`write_mode = inline`). */
    const val WRITE_MODE_INLINE = 0

    /** Слив кладёт пакет в очередь, пишет отдельный поток (`write_mode = decoupled`). */
    const val WRITE_MODE_DECOUPLED = 1
}

/**
 * Куда уходят записи `encoder_output`. В продукте — нативный журнал ([NativeEncoderOutputSink]), в самопроверке на
 * обычной JVM — запоминающий приёмник. Только примитивы (пакетов ~60 в секунду, упаковка `Long` на каждый вызов
 * не нужна). «Нет значения» — [MuxerPacketWire.ABSENT_NS] / [MuxerPacketWire.ABSENT_COUNT].
 */
fun interface EncoderOutputSink {
    fun accept(
        backendCode: Int,
        writeModeCode: Int,
        rawPtsUs: Long,
        dequeuedNs: Long,
        dequeueWaitNs: Long,
        busyNs: Long,
        releaseNs: Long,
        handoffWaitNs: Long,
        queueDepth: Int,
    )
}

/**
 * Журнал выдачи пакетов кодера (запись `encoder_output`). Отдаёт запись приёмнику ТУТ ЖЕ, на потоке слива, после
 * `releaseOutputBuffer`; замков в сливе нет, поэтому вне замка автоматически. Выключенный журнал ничего не делает.
 *
 * Журнал только наблюдает: ошибка приёмника не прерывает слив, она считается ([deliveryFailureCount]) и попадает в
 * итоговую строку сессии. Без зависимостей от Android: ведёт себя одинаково на телефоне и в самопроверке.
 */
class EncoderOutputJournal private constructor(
    private val sink: EncoderOutputSink?,
    private val backendCode: Int,
    private val writeModeCode: Int,
) {
    private val deliveryFailures = AtomicLong(0L)

    /** Включён ли журнал: выключенный не делает ни одного вызова. */
    val isEnabled: Boolean get() = sink != null

    /** Сколько раз приёмник бросил исключение при отдаче (запись о пакете потеряна). */
    fun deliveryFailureCount(): Long = deliveryFailures.get()

    /** Отдаёт запись об одном выданном видеопакете. Параметры — по полям `encoder_output`, длительности в нс. */
    fun note(
        rawPtsUs: Long,
        dequeuedNs: Long,
        dequeueWaitNs: Long,
        busyNs: Long,
        releaseNs: Long,
        handoffWaitNs: Long,
        queueDepth: Int,
    ) {
        val activeSink = sink ?: return
        try {
            activeSink.accept(
                backendCode, writeModeCode, rawPtsUs, dequeuedNs, dequeueWaitNs, busyNs, releaseNs, handoffWaitNs, queueDepth,
            )
        } catch (_: Throwable) {
            deliveryFailures.incrementAndGet()
        }
    }

    companion object {
        /** Журнал выключен: ни одного вызова приёмника. */
        fun disabled(): EncoderOutputJournal = EncoderOutputJournal(null, EncoderOutputWire.BACKEND_SYSTEM_MP4, EncoderOutputWire.WRITE_MODE_INLINE)

        /** Журнал включён: записи уходят в [sink] с подписью пути записи [backendCode] и способа записи [writeModeCode]. */
        fun enabled(sink: EncoderOutputSink, backendCode: Int, writeModeCode: Int): EncoderOutputJournal =
            EncoderOutputJournal(sink, backendCode, writeModeCode)
    }
}
