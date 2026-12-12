package dev.fasticamera

import java.util.concurrent.atomic.AtomicLong

/**
 * Куда уходят записи журнала «чёрный ящик» о пакетах файла. В продукте — нативный журнал ([NativeMuxerPacketSink]),
 * в самопроверке на обычной JVM — запоминающий приёмник.
 *
 * Только примитивы: у функционального типа `(Int, Long, ...) -> Unit` каждый `Long` упаковывался бы в объект на
 * каждом вызове, а пакетов видео ~60 в секунду.
 */
fun interface MuxerPacketSink {
    /**
     * Одна запись о пакете. Коды — из [MuxerPacketWire]; [filePtsUs] и [forcedStepUs] смысл имеют только при исходе
     * «записан» (иначе равны нулю).
     *
     * Времена записи в файл (слой «Speed & Encoder», уровень журнала `PACKETS_AND_TIMING`): [lockWaitNs] — ожидание
     * замка муксера; [writeStartNs] — BOOTTIME начала записи; [writeNs] — её длительность;
     * [bufferedBeforeStart] — пакет ждал старта муксера в буфере. Не мерялось (уровень ниже, пакет не записан) —
     * [MuxerPacketWire.ABSENT_NS] (у [lockWaitNs] он же и у буферизованного пакета).
     */
    fun accept(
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
    )
}

/**
 * Таблица кодов между Kotlin и Rust. ЕДИНАЯ: те же числа записаны в
 * `crates/fasticamera-app/src/video_recording/system_mp4_packets.rs` (там они переводятся в перечисления журнала).
 * Менять числа можно только в обеих сторонах сразу; неизвестный код Rust не превращает в запись, а считает.
 */
object MuxerPacketWire {
    /** Дорожка видео (`track = video` в журнале). */
    const val TRACK_VIDEO = 0

    /** Дорожка звука (`track = audio`). */
    const val TRACK_AUDIO = 1

    /** Пакет записан в контейнер (`outcome = written`). */
    const val OUTCOME_WRITTEN = 0

    /** Пакет отброшен: метка оказалась раньше начала файла (`outcome = dropped_negative_pts`). */
    const val OUTCOME_DROPPED_NEGATIVE_PTS = 1

    /** Метка в файле у отброшенного пакета не существует; Rust её не читает (в журнале поле не пишется). */
    const val FILE_PTS_NOT_APPLICABLE_US = 0L

    /** «Метка не сдвигалась»: у записанного пакета, чья метка выросла сама. Сдвиг всегда не меньше одной мкс. */
    const val NO_FORCED_STEP_US = 0L

    /**
     * «Длительности или момента нет» (зеркало `ABSENT_NS` в `video_recording/journal_wire.rs`). Нуль — настоящее
     * значение (ожидания не было), поэтому «нет» — отрицательное число.
     */
    const val ABSENT_NS = -1L

    /** «Числа нет» у счётчика (зеркало `ABSENT_COUNT` в Rust): так же, как [ABSENT_NS], не ноль. */
    const val ABSENT_COUNT = -1
}

/**
 * Журнал пакетов системного MP4 (путь `MediaMuxer`): запоминает числа пакета ПОД замком записи и отдаёт их в [sink]
 * ПОСЛЕ выхода из замка, тем же потоком.
 *
 * Зачем так. Замок записи общий для видео, звука и потока развязки; всё, что в нём делается, может задержать
 * кодер. Поэтому под замком — только запись нескольких чисел в готовые массивы потока ([noteWrittenLocked],
 * [noteDroppedNegativePtsLocked]), без объектов, без вызовов наружу. Нативный вызов журнала делает
 * [deliverNoted] уже вне замка.
 *
 * Буфер у каждого потока свой (`ThreadLocal`): поток, записавший пакеты, сам их и отдаёт, поэтому между потоками
 * ничего не делится и замков в журнале нет. Это же охватывает пачку из сброса при старте муксера: её пишет тот
 * поток, который последним получил недостающую дорожку (видео или звук), он её и отдаёт. Порядок строк журнала между
 * потоками вокруг старта муксера не строгий; связь с файлом держит `file_pts_us`, а не порядок строк.
 *
 * Память. Буфер потока создаётся при первой записи потока и растёт только вдвое, когда пачка не помещается
 * (пачка сброса не больше числа накопленных до старта пакетов, а они сами хранятся в памяти целиком). В
 * установившемся режиме (по пакету за вызов) выделений нет.
 *
 * Журнал только наблюдает: ошибка приёмника не прерывает запись файла, она считается ([deliveryFailureCount]) и
 * попадает в итоговую строку сессии.
 *
 * Без зависимостей от Android: ведёт себя одинаково на телефоне и в самопроверке `scripts/kotlin-self-check.sh`.
 */
class MuxerPacketJournal private constructor(
    private val sink: MuxerPacketSink?,
    private val initialLaneCapacity: Int,
) {
    /** Заранее выделенные массивы чисел пакетов одного потока: запись `i` лежит в одном индексе всех массивов. */
    private class Lane(capacity: Int) {
        var capacity = capacity
            private set
        var count = 0
        private var trackCodes = IntArray(capacity)
        private var rawPtsUs = LongArray(capacity)
        private var filePtsUs = LongArray(capacity)
        private var sizeBytes = IntArray(capacity)
        private var keyFrames = BooleanArray(capacity)
        private var outcomeCodes = IntArray(capacity)
        private var forcedStepsUs = LongArray(capacity)
        private var lockWaitsNs = LongArray(capacity)
        private var writeStartsNs = LongArray(capacity)
        private var writesNs = LongArray(capacity)
        private var bufferedBeforeStarts = BooleanArray(capacity)

        fun append(
            trackCode: Int,
            rawPts: Long,
            filePts: Long,
            size: Int,
            keyFrame: Boolean,
            outcomeCode: Int,
            forcedStep: Long,
            lockWaitNs: Long,
            writeStartNs: Long,
            writeNs: Long,
            bufferedBeforeStart: Boolean,
        ) {
            if (count == capacity) grow()
            trackCodes[count] = trackCode
            rawPtsUs[count] = rawPts
            filePtsUs[count] = filePts
            sizeBytes[count] = size
            keyFrames[count] = keyFrame
            outcomeCodes[count] = outcomeCode
            forcedStepsUs[count] = forcedStep
            lockWaitsNs[count] = lockWaitNs
            writeStartsNs[count] = writeStartNs
            writesNs[count] = writeNs
            bufferedBeforeStarts[count] = bufferedBeforeStart
            count += 1
        }

        /** Отдаёт все накопленные записи по порядку и очищает буфер; сбой приёмника считается, а не прерывает. */
        fun drainInto(sink: MuxerPacketSink, failures: AtomicLong) {
            val total = count
            // Очищаем ДО отдачи: приёмник, записавший сюда ещё пакет, не получит одну запись дважды.
            count = 0
            for (index in 0 until total) {
                try {
                    sink.accept(
                        trackCodes[index],
                        rawPtsUs[index],
                        filePtsUs[index],
                        sizeBytes[index],
                        keyFrames[index],
                        outcomeCodes[index],
                        forcedStepsUs[index],
                        lockWaitsNs[index],
                        writeStartsNs[index],
                        writesNs[index],
                        bufferedBeforeStarts[index],
                    )
                } catch (_: Throwable) {
                    failures.incrementAndGet()
                }
            }
        }

        private fun grow() {
            val newCapacity = capacity * 2
            trackCodes = trackCodes.copyOf(newCapacity)
            rawPtsUs = rawPtsUs.copyOf(newCapacity)
            filePtsUs = filePtsUs.copyOf(newCapacity)
            sizeBytes = sizeBytes.copyOf(newCapacity)
            keyFrames = keyFrames.copyOf(newCapacity)
            outcomeCodes = outcomeCodes.copyOf(newCapacity)
            forcedStepsUs = forcedStepsUs.copyOf(newCapacity)
            lockWaitsNs = lockWaitsNs.copyOf(newCapacity)
            writeStartsNs = writeStartsNs.copyOf(newCapacity)
            writesNs = writesNs.copyOf(newCapacity)
            bufferedBeforeStarts = bufferedBeforeStarts.copyOf(newCapacity)
            capacity = newCapacity
        }
    }

    /** Буфер текущего потока; `null` — поток ещё ничего не записывал (и память не занята). */
    private val lanes = ThreadLocal<Lane>()
    private val deliveryFailures = AtomicLong(0L)

    /** Включён ли журнал: выключенный не делает ничего ни под замком, ни после него. */
    val isEnabled: Boolean get() = sink != null

    /** Сколько раз приёмник бросил исключение при отдаче (запись о пакете в этом случае потеряна). */
    fun deliveryFailureCount(): Long = deliveryFailures.get()

    /** Ёмкость буфера текущего потока (0 — буфера нет): для самопроверки «выделений на пакет нет». */
    internal fun laneCapacityOfCurrentThread(): Int = lanes.get()?.capacity ?: 0

    /**
     * Запоминает пакет, УЖЕ записанный в контейнер. Вызывать под замком записи, сразу после успешной записи.
     * [forcedStepUs] — на сколько мкс метка сдвинута вперёд, чтобы время росло ([MuxerPacketWire.NO_FORCED_STEP_US]
     * — не сдвигалась). Времена записи — как у [MuxerPacketSink.accept]; по умолчанию «не мерялись».
     */
    fun noteWrittenLocked(
        trackCode: Int,
        rawPtsUs: Long,
        filePtsUs: Long,
        forcedStepUs: Long,
        sizeBytes: Int,
        keyFrame: Boolean,
        lockWaitNs: Long = MuxerPacketWire.ABSENT_NS,
        writeStartNs: Long = MuxerPacketWire.ABSENT_NS,
        writeNs: Long = MuxerPacketWire.ABSENT_NS,
        bufferedBeforeStart: Boolean = false,
    ) {
        if (sink == null) return
        laneOfCurrentThread().append(
            trackCode,
            rawPtsUs,
            filePtsUs,
            sizeBytes,
            keyFrame,
            MuxerPacketWire.OUTCOME_WRITTEN,
            forcedStepUs,
            lockWaitNs,
            writeStartNs,
            writeNs,
            bufferedBeforeStart,
        )
    }

    /** Запоминает пакет, отброшенный из-за отрицательной метки в файле. Вызывать под замком записи. */
    fun noteDroppedNegativePtsLocked(trackCode: Int, rawPtsUs: Long, sizeBytes: Int, keyFrame: Boolean) {
        if (sink == null) return
        laneOfCurrentThread().append(
            trackCode,
            rawPtsUs,
            MuxerPacketWire.FILE_PTS_NOT_APPLICABLE_US,
            sizeBytes,
            keyFrame,
            MuxerPacketWire.OUTCOME_DROPPED_NEGATIVE_PTS,
            MuxerPacketWire.NO_FORCED_STEP_US,
            // Пакет в файл не писался: записи `muxer_write` у него быть не может.
            MuxerPacketWire.ABSENT_NS,
            MuxerPacketWire.ABSENT_NS,
            MuxerPacketWire.ABSENT_NS,
            false,
        )
    }

    /**
     * Отдаёт запомненное ТЕКУЩИМ потоком в приёмник. Вызывать ТОЛЬКО вне замка записи (после выхода из
     * `synchronized`): приёмник идёт в нативный журнал, и под замком это недопустимо. Нечего отдавать — ничего не делает.
     */
    fun deliverNoted() {
        val activeSink = sink ?: return
        val lane = lanes.get() ?: return
        if (lane.count == 0) return
        lane.drainInto(activeSink, deliveryFailures)
    }

    private fun laneOfCurrentThread(): Lane {
        val existing = lanes.get()
        if (existing != null) return existing
        return Lane(initialLaneCapacity).also { lanes.set(it) }
    }

    companion object {
        /** Начальная ёмкость буфера потока: с запасом на пачку сброса при старте муксера (обычно десятки пакетов). */
        const val DEFAULT_LANE_CAPACITY = 1024

        /** Журнал выключен: ни одного вызова приёмника, ни одного буфера. */
        fun disabled(): MuxerPacketJournal = MuxerPacketJournal(null, DEFAULT_LANE_CAPACITY)

        /** Журнал включён: записи уходят в [sink] вне замка записи. */
        fun enabled(sink: MuxerPacketSink, initialLaneCapacity: Int = DEFAULT_LANE_CAPACITY): MuxerPacketJournal {
            require(initialLaneCapacity > 0) { "initialLaneCapacity должно быть больше нуля, получено $initialLaneCapacity" }
            return MuxerPacketJournal(sink, initialLaneCapacity)
        }
    }
}
