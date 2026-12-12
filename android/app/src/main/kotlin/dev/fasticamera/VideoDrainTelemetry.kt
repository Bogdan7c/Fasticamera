package dev.fasticamera

/**
 * Замер ОДНОГО видеопакета на потоке слива кодера: сколько ждали пакет, сколько слив им занят, сколько длился
 * `releaseOutputBuffer`, ждал ли слив место в очереди записи. Одно измерение уходит в два места сразу:
 * * в прежнюю диагностику ([EncoderDrainTiming], строка лога при остановке) — длительность, делённая на 1000 (мкс);
 * * в журнал «чёрный ящик» (запись `encoder_output`) — те же наносекунды БЕЗ деления.
 * Второго чтения часов для журнала нет (E21): число в журнале — то самое, из которого получена гистограмма, поэтому
 * сумма `ns / 1000` по записям журнала равна `sumUs` гистограммы точно.
 *
 * Порядок вызовов на каждую итерацию слива (всё — с потока слива):
 * `drainStarted` один раз → на каждый выданный буфер `dequeued` → (для пакета: передача записи, при очереди —
 * `handoffCompleted`) → `releaseStarting` → `releaseOutputBuffer` → `released`.
 *
 * Не потокобезопасен: один поток слива. Без зависимостей от Android (часы подставляются): ведёт себя одинаково на
 * телефоне и в самопроверке. Состояние пакета держит в полях, на пакет ничего не выделяется.
 */
class VideoDrainTelemetry(
    private val timing: EncoderDrainTiming,
    private val output: EncoderOutputJournal,
    private val clocks: PacketClocks,
) {
    /** Когда слив начал ждать следующий буфер: копится через пустые таймауты до самого буфера. */
    private var waitStartNs = clocks.monotonicNs()

    // Состояние пакета между `dequeued` и `released`.
    private var currentIsSample = false
    private var currentPtsUs = 0L
    private var currentDequeuedAtNs = 0L
    private var currentDequeuedBoottimeNs = 0L
    private var currentDequeueWaitNs = MuxerPacketWire.ABSENT_NS
    private var currentHandoffWaitNs = MuxerPacketWire.ABSENT_NS
    private var currentQueueDepth = MuxerPacketWire.ABSENT_COUNT
    private var releaseStartNs = 0L

    /** Слив начал работу: с этого момента считается ожидание первого буфера. */
    fun drainStarted() {
        waitStartNs = clocks.monotonicNs()
    }

    /**
     * Кодер выдал буфер. [isSample] — настоящий видеопакет (не конфигурация и не конец потока): только такие мерятся.
     * Для пакета читает BOOTTIME-момент выдачи (то же чтение идёт и в замер задержки «метка кадра → выход»).
     */
    fun dequeued(isSample: Boolean, presentationTimeUs: Long) {
        val dequeuedAtNs = clocks.monotonicNs()
        currentIsSample = isSample
        if (!isSample) return
        val dequeuedBoottimeNs = clocks.boottimeNs()
        timing.recordPacketDequeued(waitStartNs, dequeuedAtNs, presentationTimeUs, dequeuedBoottimeNs / NANOS_PER_MICRO)
        currentPtsUs = presentationTimeUs
        currentDequeuedAtNs = dequeuedAtNs
        currentDequeuedBoottimeNs = dequeuedBoottimeNs
        // Первый пакет ждал старта съёмки, а не работу кодера: ожидания у него нет (так же, как в гистограмме).
        currentDequeueWaitNs = if (timing.packets == 1L) MuxerPacketWire.ABSENT_NS else nonNegative(dequeuedAtNs - waitStartNs)
        currentHandoffWaitNs = MuxerPacketWire.ABSENT_NS
        currentQueueDepth = MuxerPacketWire.ABSENT_COUNT
    }

    /** Сколько запросов глубины очереди записи выполнено (для самопроверки: ниже уровня «времена» должно быть ноль). */
    var queueDepthReads: Long = 0
        private set

    /** Сколько сбоев приёмника журнала `encoder_output` (запись о пакете потеряна). */
    fun journalDeliveryFailureCount(): Long = output.deliveryFailureCount()

    /**
     * Пакет поставлен в очередь развязанной записи: [waitedNs] — сколько слив ждал свободное место (`0` — не ждал);
     * [queue] — очередь записи, глубину которой читаем сразу после постановки. Глубина читается ТОЛЬКО при включённом
     * журнале выдачи (E13): чтение берёт замок очереди, который делит поток записи. Вызывается только при записи через очередь.
     */
    fun handoffCompleted(waitedNs: Long, queue: QueueDepthProbe) {
        if (!currentIsSample) return
        // В гистограмму идут только настоящие ожидания (как раньше), в журнал — и ноль: «не ждал» — это значение.
        if (waitedNs > 0L) timing.recordHandoffWait(waitedNs)
        currentHandoffWaitNs = nonNegative(waitedNs)
        if (output.isEnabled) {
            queueDepthReads += 1
            currentQueueDepth = queue.queuedPacketCount().coerceAtLeast(0)
        }
    }

    /** Прямо перед `releaseOutputBuffer`. */
    fun releaseStarting() {
        releaseStartNs = clocks.monotonicNs()
    }

    /** Сразу после `releaseOutputBuffer`: закрывает замер пакета и отдаёт запись в журнал. */
    fun released() {
        val releasedAtNs = clocks.monotonicNs()
        if (currentIsSample) {
            val releaseNs = nonNegative(releasedAtNs - releaseStartNs)
            val busyNs = nonNegative(releasedAtNs - currentDequeuedAtNs)
            timing.recordPacketReleased(releaseNs, busyNs)
            output.note(
                rawPtsUs = currentPtsUs,
                dequeuedNs = currentDequeuedBoottimeNs,
                dequeueWaitNs = currentDequeueWaitNs,
                busyNs = busyNs,
                releaseNs = releaseNs,
                handoffWaitNs = currentHandoffWaitNs,
                queueDepth = currentQueueDepth,
            )
        }
        waitStartNs = releasedAtNs
    }

    private fun nonNegative(durationNs: Long): Long = if (durationNs < 0L) 0L else durationNs

    private companion object {
        const val NANOS_PER_MICRO = 1_000L
    }
}
