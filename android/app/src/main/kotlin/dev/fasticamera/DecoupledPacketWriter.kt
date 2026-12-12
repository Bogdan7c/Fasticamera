package dev.fasticamera

import java.nio.ByteBuffer
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit

/** Источник «сколько пакетов ждёт записи сейчас»: для журнала, который читает глубину только когда она нужна. */
fun interface QueueDepthProbe {
    fun queuedPacketCount(): Int
}

/** Куда писатель отдаёт сжатый пакет (в продукте — запись в `MediaMuxer` под общим замком со звуком). */
fun interface EncodedPacketSink {
    /** Записывает пакет: [bytes] действительны с нуля до [size]; буфер после возврата будет переиспользован. */
    fun write(presentationTimeUs: Long, flags: Int, bytes: ByteArray, size: Int)
}

/**
 * Развязка слива кодера и записи в муксер: поток слива копирует СЖАТЫЙ пакет в готовый буфер и сразу возвращает
 * буфер кодеру, а отдельный поток записывает пакеты в муксер по порядку. Медленная запись (ожидание замка со звуком,
 * залипание хранилища) тогда не держит буфер кодера. Копируется сжатый пакет (сотни килобайт), а не кадр, поэтому
 * правило «без копий кадра» не нарушено.
 *
 * Контракт:
 * * порядок: пакеты пишутся строго в порядке [submit]; один поток записи;
 * * ёмкость ограничена ([slotCount] буферов, создаются один раз и растут только вверх): очередь полна — [submit]
 *   ЖДЁТ место, пакет не теряется, время ожидания возвращается вызывающему для счётчика;
 * * ошибка записи: первая ошибка уходит в [onFailure] (в продукте — в тот же путь отказа, что у записи без развязки),
 *   дальше пакеты из очереди выбрасываются без записи, а следующий [submit] бросает [IllegalStateException];
 * * [finishAndAwait] дописывает всё, что в очереди, и ждёт конца потока записи — после него можно закрывать муксер;
 * * [abort] выбрасывает очередь и обрывает ожидания.
 *
 * Класс без зависимостей от Android: ведёт себя одинаково на телефоне и в юнит-тесте.
 */
class DecoupledPacketWriter(
    private val sink: EncodedPacketSink,
    private val onFailure: (Throwable) -> Unit,
    private val slotCount: Int = DEFAULT_SLOT_COUNT,
    initialSlotBytes: Int = DEFAULT_INITIAL_SLOT_BYTES,
    threadName: String = "fasticamera-video-mux",
    private val onThreadStart: () -> Unit = {},
) : QueueDepthProbe {
    /** Один переиспользуемый буфер пакета с его описанием. */
    private class Slot(initialBytes: Int) {
        var bytes = ByteArray(initialBytes)
        var size = 0
        var presentationTimeUs = 0L
        var flags = 0
    }

    private val freeSlots = ArrayBlockingQueue<Slot>(slotCount)
    private val filledSlots = ArrayBlockingQueue<Slot>(slotCount)

    @Volatile
    private var failure: Throwable? = null

    @Volatile
    private var closing = false

    @Volatile
    private var aborted = false

    private val writerThread = Thread(::runWriter, threadName)

    init {
        require(slotCount > 0) { "slotCount должно быть больше нуля, получено $slotCount" }
        repeat(slotCount) { freeSlots.add(Slot(initialSlotBytes)) }
        writerThread.start()
    }

    /**
     * Копирует [size] байт из [source] (с его текущей позиции) в свободный буфер и ставит пакет в очередь на запись.
     * Возвращает, сколько НАНОСЕКУНД пришлось ждать свободный буфер (`0` — очередь не была полна).
     * Бросает [IllegalStateException], если запись уже упала или писатель остановлен; [InterruptedException] — если
     * поток прервали (обрыв записи).
     */
    fun submit(source: ByteBuffer, size: Int, presentationTimeUs: Long, flags: Int): Long {
        var waitedNs = 0L
        var slot = freeSlots.poll()
        if (slot == null) {
            val waitStartNs = System.nanoTime()
            while (slot == null) {
                failIfUnusable()
                slot = freeSlots.poll(WAIT_STEP_MS, TimeUnit.MILLISECONDS)
            }
            waitedNs = System.nanoTime() - waitStartNs
        }
        failIfUnusable()
        if (slot.bytes.size < size) {
            // Растём только вверх и с запасом: ключевые кадры в разы больше обычных, но редки.
            slot.bytes = ByteArray(maxOf(size, slot.bytes.size * 2))
        }
        source.get(slot.bytes, 0, size)
        slot.size = size
        slot.presentationTimeUs = presentationTimeUs
        slot.flags = flags
        // Мест в `filledSlots` ровно столько же, сколько буферов всего: добавление не блокируется.
        check(filledSlots.offer(slot)) { "очередь записи переполнена при свободном буфере (нарушен счёт буферов)" }
        return waitedNs
    }

    /**
     * Сколько пакетов ждёт записи в очереди в этот момент (включая только что поставленный, если поток записи его ещё
     * не забрал). Для журнала «чёрный ящик»: показывает, копится ли очередь за медленной записью. Звать сразу после
     * [submit] и ТОЛЬКО когда глубина нужна: `size()` берёт тот же замок очереди, что и поток записи, поэтому ни
     * [submit], ни выключенный журнал это чтение не делают.
     */
    override fun queuedPacketCount(): Int = filledSlots.size

    /** Дописывает всё, что в очереди, и ждёт конца потока записи. Идемпотентна. */
    fun finishAndAwait() {
        closing = true
        writerThread.join()
    }

    /** Выбрасывает очередь без записи и ждёт конца потока записи (не дольше [ABORT_JOIN_MS]). */
    fun abort() {
        aborted = true
        closing = true
        writerThread.interrupt()
        writerThread.join(ABORT_JOIN_MS)
    }

    /** Первая ошибка записи или `null`. */
    fun failureOrNull(): Throwable? = failure

    private fun failIfUnusable() {
        val saved = failure
        if (saved != null) throw IllegalStateException("запись пакетов в муксер упала: ${saved.message}", saved)
        if (aborted) throw IllegalStateException("запись пакетов остановлена")
    }

    private fun runWriter() {
        onThreadStart()
        try {
            while (true) {
                val slot = filledSlots.poll(WAIT_STEP_MS, TimeUnit.MILLISECONDS)
                if (slot == null) {
                    // Очередь пуста: если закрытие объявлено и новых пакетов не будет — конец.
                    if (closing && filledSlots.isEmpty()) return
                    continue
                }
                writeOrDiscard(slot)
                freeSlots.put(slot)
            }
        } catch (_: InterruptedException) {
            // Нормальный выход при abort().
        }
    }

    private fun writeOrDiscard(slot: Slot) {
        if (failure != null || aborted) return
        try {
            sink.write(slot.presentationTimeUs, slot.flags, slot.bytes, slot.size)
        } catch (error: Throwable) {
            // Сначала запоминаем ошибку (её увидит submit), потом сообщаем владельцу сессии.
            failure = error
            onFailure(error)
        }
    }

    companion object {
        /** Сколько пакетов вмещает очередь: ~1 с при 60 к/с — запас на залипание хранилища. */
        const val DEFAULT_SLOT_COUNT = 64

        /** Начальный размер буфера пакета: типичный кадр 4K HEVC; ключевые кадры вырастят свой буфер сами. */
        const val DEFAULT_INITIAL_SLOT_BYTES = 128 * 1024

        private const val WAIT_STEP_MS = 5L
        private const val ABORT_JOIN_MS = 500L
    }
}
