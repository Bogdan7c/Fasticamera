package dev.fasticamera

/*
 * Самопроверка пути пакета кодера в журнал «чёрный ящик» (слой «Speed & Encoder»): записи `encoder_output` (слив кодера)
 * и числа записи в файл (`muxer_write`) на НАСТОЯЩИХ классах (`VideoDrainTelemetry`, `MuxerWriteTelemetry`,
 * `MuxerPacketJournal`, `EncoderOutputJournal`, `PacketJournalSetup`, `DecoupledPacketWriter`, `putAndMeasureWaitNs`)
 * без Android и без JUnit (`scripts/kotlin-self-check.sh`).
 *
 * Честная граница: `ProductVideoSession` и `MovVideoEncoderSession` на обычной JVM не запустить (MediaCodec, MediaMuxer).
 * Поэтому порядок вызовов сессии (замок -> замок получен -> запись -> заметка -> выход из замка -> отдача; слив:
 * выдача -> передача записи -> освобождение) воспроизведён тонкой оболочкой `MiniPath`, а подключение внутри самих
 * сессий проверяется сборкой и телефоном. Каждая проверка сверяет числа в записях, а не факт вызова.
 */

import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

private var failures = 0
private var checks = 0

private fun check(condition: Boolean, message: String) {
    checks += 1
    if (!condition) {
        failures += 1
        println("FAIL: $message")
    }
}

private fun <T> checkEq(expected: T, actual: T, message: String) = check(expected == actual, "$message: ожидалось $expected, получено $actual")

/** Часы, которыми управляет проверка: BOOTTIME = монотонные + фиксированный сдвиг. Потокобезопасны (запись идёт с другого потока). */
private class FakeClocks(private val bootOffsetNs: Long = 5_000_000_000_000L) : PacketClocks {
    private val mono = AtomicLong(1_000_000L)

    fun advance(deltaNs: Long) {
        mono.addAndGet(deltaNs)
    }

    override fun monotonicNs(): Long = mono.get()

    override fun boottimeNs(): Long = mono.get() + bootOffsetNs
}

/** Настоящие часы (для проверок с потоком записи и реальным ожиданием). */
private object RealClocks : PacketClocks {
    override fun monotonicNs(): Long = System.nanoTime()

    override fun boottimeNs(): Long = System.nanoTime() + 5_000_000_000_000L
}

private class PacketRow(
    val trackCode: Int,
    val rawPtsUs: Long,
    val outcomeCode: Int,
    val lockWaitNs: Long,
    val writeStartNs: Long,
    val writeNs: Long,
    val bufferedBeforeStart: Boolean,
)

private class OutputRow(
    val backendCode: Int,
    val writeModeCode: Int,
    val rawPtsUs: Long,
    val dequeuedNs: Long,
    val dequeueWaitNs: Long,
    val busyNs: Long,
    val releaseNs: Long,
    val handoffWaitNs: Long,
    val queueDepth: Int,
)

/** Приёмники-запоминалки обоих журналов. */
private class Recorded {
    val packets = java.util.Collections.synchronizedList(ArrayList<PacketRow>())
    val outputs = java.util.Collections.synchronizedList(ArrayList<OutputRow>())

    val packetSink = MuxerPacketSink { trackCode, rawPtsUs, _, _, _, outcomeCode, _, lockWaitNs, writeStartNs, writeNs, buffered ->
        packets.add(PacketRow(trackCode, rawPtsUs, outcomeCode, lockWaitNs, writeStartNs, writeNs, buffered))
    }
    val outputSink = EncoderOutputSink { backend, mode, pts, dequeued, dequeueWait, busy, release, handoff, depth ->
        outputs.add(OutputRow(backend, mode, pts, dequeued, dequeueWait, busy, release, handoff, depth))
    }

    fun videoPackets() = packets.filter { it.trackCode == MuxerPacketWire.TRACK_VIDEO }
    fun audioPackets() = packets.filter { it.trackCode == MuxerPacketWire.TRACK_AUDIO }
}

/**
 * Оболочка, повторяющая порядок действий `ProductVideoSession` на настоящих классах. [writeCostNs] и [lockCostNs] —
 * сколько времени «стоят» запись и ожидание замка (часы сдвигаются на эти числа).
 */
private class MiniPath(
    level: PacketJournalLevel,
    private val clocks: PacketClocks,
    private val advance: (Long) -> Unit,
    decoupled: Boolean,
    backendCode: Int = EncoderOutputWire.BACKEND_SYSTEM_MP4,
    slotCount: Int = DecoupledPacketWriter.DEFAULT_SLOT_COUNT,
    private val writeCostNs: (Int) -> Long = { 100_000L + 7_321L * it },
    private val lockCostNs: (Int) -> Long = { 913L * it },
    private val sleepPerWriteMs: Long = 0L,
    private val startMuxerAtPacket: Int = 0,
) {
    val recorded = Recorded()
    val timing = EncoderDrainTiming()
    private val setup = PacketJournalSetup.forLevel(
        level,
        recorded.packetSink,
        recorded.outputSink,
        backendCode,
        if (decoupled) EncoderOutputWire.WRITE_MODE_DECOUPLED else EncoderOutputWire.WRITE_MODE_INLINE,
    )
    val setupForChecks = setup
    private val muxerTelemetry = MuxerWriteTelemetry(timing, setup.packets, clocks, setup.timingEnabled)
    val drain = VideoDrainTelemetry(timing, setup.encoderOutput, clocks)
    private val muxerLock = Object()
    private var muxerStarted = startMuxerAtPacket == 0
    private val pending = ArrayList<Triple<Boolean, Long, Int>>()
    private var packetIndex = 0

    val writer: DecoupledPacketWriter? = if (decoupled) {
        DecoupledPacketWriter(
            sink = { pts, _, _, _ ->
                handle(isVideo = true, rawPtsUs = pts, index = packetIndexOf(pts))
            },
            onFailure = { throw it },
            slotCount = slotCount,
        )
    } else {
        null
    }

    private fun packetIndexOf(pts: Long): Int = (pts / 1000L).toInt()

    /** Копия `handleEncodedSample` + `writeSampleLocked`: замок, замер, заметка под замком, отдача после него. */
    fun handle(isVideo: Boolean, rawPtsUs: Long, index: Int) {
        val lockRequestedAtNs = muxerTelemetry.now()
        advance(lockCostNs(index))
        try {
            synchronized(muxerLock) {
                val lockWaitNs = muxerTelemetry.lockAcquiredLocked(isVideo, lockRequestedAtNs)
                if (!muxerStarted) {
                    pending.add(Triple(isVideo, rawPtsUs, index))
                    if (index >= startMuxerAtPacket) startMuxerLocked()
                    return@synchronized
                }
                write(isVideo, rawPtsUs, index, lockWaitNs, buffered = false)
            }
        } finally {
            setup.packets.deliverNoted()
        }
    }

    private fun startMuxerLocked() {
        muxerStarted = true
        for ((isVideo, pts, index) in pending) {
            // Ожидание замка у буферизованного пакета было раньше: у записи оно «нет».
            write(isVideo, pts, index, MuxerPacketWire.ABSENT_NS, buffered = true)
        }
        pending.clear()
    }

    private fun write(isVideo: Boolean, rawPtsUs: Long, index: Int, lockWaitNs: Long, buffered: Boolean) {
        val writeStartNs = muxerTelemetry.now()
        // Медленное хранилище: настоящее ожидание внутри замеряемой записи.
        if (sleepPerWriteMs > 0L) Thread.sleep(sleepPerWriteMs)
        advance(writeCostNs(index))
        muxerTelemetry.writtenLocked(
            isVideo = isVideo,
            writeStartNs = writeStartNs,
            trackCode = if (isVideo) MuxerPacketWire.TRACK_VIDEO else MuxerPacketWire.TRACK_AUDIO,
            rawPtsUs = rawPtsUs,
            filePtsUs = rawPtsUs,
            forcedStepUs = MuxerPacketWire.NO_FORCED_STEP_US,
            sizeBytes = 1000,
            keyFrame = false,
            lockWaitNs = lockWaitNs,
            bufferedBeforeStart = buffered,
        )
        packetIndex += 1
    }

    /** Копия одной итерации `runVideoDrain` для настоящего видеопакета (метка = `index * 1000` мкс). */
    fun drainPacket(index: Int, dequeueGapNs: Long = 1_000_000L, releaseCostNs: Long = 50_000L) {
        val pts = index * 1000L
        advance(dequeueGapNs)
        drain.dequeued(isSample = true, presentationTimeUs = pts)
        val w = writer
        if (w == null) {
            handle(isVideo = true, rawPtsUs = pts, index = index)
        } else {
            val bytes = java.nio.ByteBuffer.wrap(ByteArray(1000))
            val waited = w.submit(bytes, 1000, pts, 0)
            drain.handoffCompleted(waited, w)
        }
        drain.releaseStarting()
        advance(releaseCostNs)
        drain.released()
    }

    fun finish() {
        writer?.finishAndAwait()
        setup.packets.deliverNoted()
    }
}

private fun sumUsOf(valuesNs: List<Long>): Long = valuesNs.sumOf { it / 1_000L }

fun main() {
    inlineEveryPacketHasOneOutputAndOneWriteAndTheSumsMatchTheOldDiagnostics()
    decoupledQueueDepthAndHandoffWaitAreRealUnderSlowWriting()
    levelPacketsMakesNoTimingCalls()
    levelOffMakesNoCalls()
    packetsBufferedBeforeTheMuxerStartAreMarkedAndTheLockWaitGapIsExplicit()
    audioPacketsGiveMuxerWriteButNoEncoderOutput()
    configAndEndOfStreamBuffersAreNotJournaledButAdvanceTheWaitClock()
    anchorGivesAbsoluteTimeFromMonotonicDuration()
    outputJournalCountsSinkFailuresAndDisabledNeverCallsTheSink()
    writerReportsQueueDepthRightAfterSubmit()
    queueDepthIsReadOnlyWhenTheTimingJournalIsOn()
    movStyleHandoffMeasuresTheWaitForQueueSpace()
    println("checks=$checks failures=$failures")
    if (failures > 0) System.exit(1)
}

private fun inlineEveryPacketHasOneOutputAndOneWriteAndTheSumsMatchTheOldDiagnostics() {
    val clocks = FakeClocks()
    val path = MiniPath(PacketJournalLevel.PACKETS_AND_TIMING, clocks, clocks::advance, decoupled = false)
    val count = 50
    for (i in 0 until count) path.drainPacket(i)
    path.finish()

    val outputs = path.recorded.outputs
    val writes = path.recorded.videoPackets()
    checkEq(count, outputs.size, "inline: по одному encoder_output на пакет")
    checkEq(count, writes.size, "inline: по одному muxer_write на пакет")
    checkEq((0 until count).map { it * 1000L }, outputs.map { it.rawPtsUs }, "inline: метки encoder_output по порядку")
    checkEq(outputs.map { it.rawPtsUs }, writes.map { it.rawPtsUs }, "inline: тот же raw_pts_us у encoder_output и muxer_write")
    check(outputs.all { it.writeModeCode == EncoderOutputWire.WRITE_MODE_INLINE }, "inline: код способа записи")
    check(outputs.all { it.backendCode == EncoderOutputWire.BACKEND_SYSTEM_MP4 }, "inline: код пути записи")
    check(outputs.all { it.handoffWaitNs == MuxerPacketWire.ABSENT_NS && it.queueDepth == MuxerPacketWire.ABSENT_COUNT }, "inline: очереди записи нет")
    checkEq(MuxerPacketWire.ABSENT_NS, outputs[0].dequeueWaitNs, "у первого пакета ожидания выдачи нет")
    check(outputs.drop(1).all { it.dequeueWaitNs == 1_000_000L }, "у остальных ожидание — зазор между выдачами (1 мс)")

    // E21: сумма `ns / 1000` по журналу равна сумме мкс прежней гистограммы ТОЧНО.
    checkEq(path.timing.video.writeUs.sumUs, sumUsOf(writes.map { it.writeNs }), "E21: Σ write_ns/1000 = writeUs.sumUs")
    checkEq(path.timing.video.lockWaitUs.sumUs, sumUsOf(writes.map { it.lockWaitNs }), "E21: Σ lock_wait_ns/1000 = lockWaitUs.sumUs")
    checkEq(path.timing.busyUs.sumUs, sumUsOf(outputs.map { it.busyNs }), "E21: Σ busy_ns/1000 = busyUs.sumUs")
    checkEq(path.timing.releaseUs.sumUs, sumUsOf(outputs.map { it.releaseNs }), "E21: Σ release_ns/1000 = releaseUs.sumUs")
    checkEq(path.timing.dequeueWaitUs.sumUs, sumUsOf(outputs.drop(1).map { it.dequeueWaitNs }), "E21: Σ dequeue_wait_ns/1000 = dequeueWaitUs.sumUs")
    checkEq(count.toLong(), path.timing.video.writeUs.count, "в гистограмме столько же записей, сколько в журнале")

    // Числа внутри записи согласованы: запись лежит внутри «занятости» слива (inline пишет на потоке слива).
    for (i in 0 until count) {
        val out = outputs[i]
        val write = writes[i]
        check(write.writeNs == 100_000L + 7_321L * i, "write_ns пакета $i — стоимость записи")
        check(write.lockWaitNs == 913L * i, "lock_wait_ns пакета $i — стоимость ожидания замка")
        check(write.writeStartNs >= out.dequeuedNs, "запись пакета $i начата не раньше выдачи")
        check(write.writeStartNs + write.writeNs <= out.dequeuedNs + out.busyNs, "inline: запись пакета $i целиком внутри busy_ns")
        check(!write.bufferedBeforeStart, "пакет $i записан сразу")
    }
}

private fun decoupledQueueDepthAndHandoffWaitAreRealUnderSlowWriting() {
    val count = 40
    val slots = 4
    val path = MiniPath(
        PacketJournalLevel.PACKETS_AND_TIMING, RealClocks, advance = {}, decoupled = true,
        backendCode = EncoderOutputWire.BACKEND_RUST_MOV, slotCount = slots, sleepPerWriteMs = 2L,
        writeCostNs = { 0L }, lockCostNs = { 0L },
    )
    for (i in 0 until count) path.drainPacket(i, dequeueGapNs = 0L, releaseCostNs = 0L)
    path.finish()

    val outputs = path.recorded.outputs
    val writes = path.recorded.videoPackets()
    checkEq(count, outputs.size, "decoupled: по одному encoder_output на пакет")
    checkEq(count, writes.size, "decoupled: по одному muxer_write на пакет")
    checkEq(outputs.map { it.rawPtsUs }.sorted(), writes.map { it.rawPtsUs }.sorted(), "decoupled: те же метки у encoder_output и muxer_write")
    check(outputs.all { it.writeModeCode == EncoderOutputWire.WRITE_MODE_DECOUPLED }, "decoupled: код способа записи")
    check(outputs.all { it.backendCode == EncoderOutputWire.BACKEND_RUST_MOV }, "код пути записи уходит в запись как есть")
    check(outputs.all { it.handoffWaitNs >= 0L && it.queueDepth >= 0 }, "decoupled: поля очереди есть у каждого пакета")
    check(outputs.all { it.queueDepth <= slots }, "глубина не больше числа буферов ($slots)")
    check(outputs.maxOf { it.queueDepth } >= 2, "при медленной записи очередь копится: максимум глубины ${outputs.maxOf { it.queueDepth }}")
    val waited = outputs.filter { it.handoffWaitNs > 0L }
    check(waited.isNotEmpty(), "при очереди из $slots буферов и медленной записи слив ждёт место")
    check(waited.sumOf { it.handoffWaitNs } >= 5_000_000L, "суммарное ожидание места правдоподобно (мс): ${waited.sumOf { it.handoffWaitNs }} нс")
    // E21: ожидания >0 в гистограмме столько же, сколько в журнале, и суммы мкс совпадают.
    checkEq(waited.size.toLong(), path.timing.handoffWaitUs.count, "E21: число ожиданий места")
    checkEq(path.timing.handoffWaitUs.sumUs, sumUsOf(outputs.map { it.handoffWaitNs }), "E21: Σ handoff_wait_ns/1000 = handoffWaitUs.sumUs")
    checkEq(path.timing.video.writeUs.sumUs, sumUsOf(writes.map { it.writeNs }), "E21: Σ write_ns/1000 = writeUs.sumUs (decoupled)")
    checkEq(path.timing.video.lockWaitUs.sumUs, sumUsOf(writes.map { it.lockWaitNs }), "E21: Σ lock_wait_ns/1000 = lockWaitUs.sumUs (decoupled)")
    // Запись с потока записи начата не раньше, чем кодер выдал этот пакет (одна ось BOOTTIME).
    val dequeuedByPts = outputs.associate { it.rawPtsUs to it.dequeuedNs }
    check(writes.all { it.writeStartNs >= dequeuedByPts.getValue(it.rawPtsUs) }, "запись пакета начата не раньше его выдачи")
    check(writes.all { it.writeNs >= 1_500_000L }, "запись заняла около 2 мс (искусственная задержка)")
}

private fun levelPacketsMakesNoTimingCalls() {
    val clocks = FakeClocks()
    val path = MiniPath(PacketJournalLevel.PACKETS, clocks, clocks::advance, decoupled = false)
    repeat(10) { path.drainPacket(it) }
    path.finish()
    checkEq(0, path.recorded.outputs.size, "уровень PACKETS: ни одного вызова encoder_output")
    check(!path.setupForChecks.encoderOutput.isEnabled, "уровень PACKETS: журнал выдачи выключен")
    val writes = path.recorded.videoPackets()
    checkEq(10, writes.size, "уровень PACKETS: по одному вызову muxer_packet на пакет, как до слоя")
    check(
        writes.all { it.lockWaitNs == MuxerPacketWire.ABSENT_NS && it.writeStartNs == MuxerPacketWire.ABSENT_NS && it.writeNs == MuxerPacketWire.ABSENT_NS },
        "уровень PACKETS: времена в вызове «не мерялись»",
    )
    // Прежняя диагностика меряется всегда, от журнала не зависит (E10).
    checkEq(10L, path.timing.video.writeUs.count, "диагностика слива работает и без журнала времён")
}

private fun levelOffMakesNoCalls() {
    val clocks = FakeClocks()
    val path = MiniPath(PacketJournalLevel.OFF, clocks, clocks::advance, decoupled = false)
    repeat(10) { path.drainPacket(it) }
    path.finish()
    checkEq(0, path.recorded.outputs.size, "уровень OFF: encoder_output нет")
    checkEq(0, path.recorded.packets.size, "уровень OFF: muxer_packet нет")
    checkEq(10L, path.timing.video.writeUs.count, "диагностика слива работает и при выключенном журнале")
}

private fun packetsBufferedBeforeTheMuxerStartAreMarkedAndTheLockWaitGapIsExplicit() {
    val clocks = FakeClocks()
    val buffered = 5
    val count = 12
    // Муксер стартует на пакете №4 (пятом по счёту): пакеты 0..4 копятся и пишутся при старте.
    val path = MiniPath(PacketJournalLevel.PACKETS_AND_TIMING, clocks, clocks::advance, decoupled = false, startMuxerAtPacket = buffered - 1)
    for (i in 0 until count) path.drainPacket(i)
    path.finish()
    val writes = path.recorded.videoPackets()
    checkEq(count, writes.size, "каждый пакет получил muxer_write")
    check(writes.take(buffered).all { it.bufferedBeforeStart }, "пакеты до старта муксера помечены buffered_before_start")
    check(writes.drop(buffered).none { it.bufferedBeforeStart }, "после старта пакеты пишутся сразу")
    check(writes.take(buffered).all { it.lockWaitNs == MuxerPacketWire.ABSENT_NS }, "у буферизованных ожидания замка в записи нет")
    check(writes.drop(buffered).all { it.lockWaitNs >= 0L }, "у остальных ожидание замка есть")
    // Известный разрыв: гистограмма ожидания замка считает и буферизованные пакеты, журнал их ожидание не несёт.
    checkEq(count.toLong(), path.timing.video.lockWaitUs.count, "гистограмма ожидания замка считает все пакеты")
    checkEq(
        path.timing.video.lockWaitUs.sumUs - sumUsOf(writes.drop(buffered).map { it.lockWaitNs }),
        (0 until buffered).sumOf { (913L * it) / 1_000L },
        "разрыв сумм = ожидание буферизованных пакетов (задокументированное расхождение)",
    )
    check(path.recorded.outputs.size == count, "encoder_output есть у всех пакетов независимо от старта муксера")
}

private fun audioPacketsGiveMuxerWriteButNoEncoderOutput() {
    val clocks = FakeClocks()
    val path = MiniPath(PacketJournalLevel.PACKETS_AND_TIMING, clocks, clocks::advance, decoupled = false)
    repeat(3) { path.drainPacket(it) }
    for (i in 0 until 4) path.handle(isVideo = false, rawPtsUs = 500L + i, index = i)
    path.finish()
    val audio = path.recorded.audioPackets()
    checkEq(4, audio.size, "звук: по muxer_write на пакет")
    checkEq(3, path.recorded.outputs.size, "звук в encoder_output не попадает")
    check(audio.all { it.writeNs >= 100_000L && it.writeStartNs > 0L }, "у звука есть длительность и момент записи")
    checkEq(path.timing.audio.writeUs.sumUs, sumUsOf(audio.map { it.writeNs }), "E21: Σ write_ns звука = audio.writeUs.sumUs")
    checkEq(path.timing.audio.lockWaitUs.sumUs, sumUsOf(audio.map { it.lockWaitNs }), "E21: Σ lock_wait_ns звука = audio.lockWaitUs.sumUs")
}

private fun configAndEndOfStreamBuffersAreNotJournaledButAdvanceTheWaitClock() {
    val clocks = FakeClocks()
    val recorded = Recorded()
    val timing = EncoderDrainTiming()
    val drain = VideoDrainTelemetry(timing, EncoderOutputJournal.enabled(recorded.outputSink, 0, 0), clocks)
    drain.drainStarted()
    // Первый пакет.
    clocks.advance(2_000_000L)
    drain.dequeued(true, 1000L)
    drain.releaseStarting()
    drain.released()
    // Буфер конфигурации: не пакет, но слив им занят и ожидание следующего считается от его освобождения.
    clocks.advance(700_000L)
    drain.dequeued(false, 0L)
    drain.releaseStarting()
    clocks.advance(300_000L)
    drain.released()
    clocks.advance(4_000_000L)
    drain.dequeued(true, 2000L)
    drain.releaseStarting()
    drain.released()
    checkEq(2, recorded.outputs.size, "конфигурация в encoder_output не попала")
    checkEq(4_000_000L, recorded.outputs[1].dequeueWaitNs, "ожидание считается от освобождения буфера конфигурации")
    checkEq(2L, timing.packets, "в гистограмме два пакета")
}

private fun anchorGivesAbsoluteTimeFromMonotonicDuration() {
    val clocks = FakeClocks(bootOffsetNs = 777_000_000_000L)
    val anchor = BoottimeAnchor(clocks)
    val anchorMono = clocks.monotonicNs()
    checkEq(anchorMono + 777_000_000_000L, anchor.boottimeAt(anchorMono), "в момент якоря время = BOOTTIME якоря")
    clocks.advance(123_456_789L)
    checkEq(clocks.boottimeNs(), anchor.boottimeAt(clocks.monotonicNs()), "через 123 мс время совпадает с настоящим BOOTTIME")
}

private fun outputJournalCountsSinkFailuresAndDisabledNeverCallsTheSink() {
    var calls = 0
    val broken = EncoderOutputJournal.enabled(
        { _, _, _, _, _, _, _, _, _ ->
            calls += 1
            throw IllegalStateException("приёмник сломан")
        },
        0, 0,
    )
    repeat(3) { broken.note(1L, 2L, 3L, 4L, 5L, 6L, 7) }
    checkEq(3, calls, "приёмник вызван на каждый пакет")
    checkEq(3L, broken.deliveryFailureCount(), "сбои приёмника посчитаны, а не проглочены")

    val disabled = EncoderOutputJournal.disabled()
    disabled.note(1L, 2L, 3L, 4L, 5L, 6L, 7)
    check(!disabled.isEnabled, "выключенный журнал не включён")
    checkEq(0L, disabled.deliveryFailureCount(), "выключенный журнал ничего не вызывает")
    checkEq(PacketJournalLevel.PACKETS_AND_TIMING, PacketJournalLevel.fromWireOrNull(2), "код 2 — пакеты и времена")
    checkEq(PacketJournalLevel.OFF, PacketJournalLevel.fromWireOrNull(0), "код 0 — выключено")
    checkEq(null, PacketJournalLevel.fromWireOrNull(9), "неизвестный код — null, не угадывание")
}

private fun writerReportsQueueDepthRightAfterSubmit() {
    val release = CountDownLatch(1)
    val started = CountDownLatch(1)
    val writer = DecoupledPacketWriter(
        sink = { _, _, _, _ ->
            started.countDown()
            release.await(5, TimeUnit.SECONDS)
        },
        onFailure = { throw it },
        slotCount = 8,
    )
    fun bytes() = java.nio.ByteBuffer.wrap(ByteArray(10))
    writer.submit(bytes(), 10, 1L, 0)
    check(started.await(5, TimeUnit.SECONDS), "писатель взял первый пакет")
    writer.submit(bytes(), 10, 2L, 0)
    val afterSecond = writer.queuedPacketCount()
    writer.submit(bytes(), 10, 3L, 0)
    val afterThird = writer.queuedPacketCount()
    // Первый пакет в записи (из очереди ушёл), в очереди второй и третий.
    checkEq(1, afterSecond, "глубина после второго пакета: он один в очереди")
    checkEq(2, afterThird, "глубина после третьего пакета: два в очереди")
    release.countDown()
    writer.finishAndAwait()
}

private fun movStyleHandoffMeasuresTheWaitForQueueSpace() {
    val queue = ArrayBlockingQueue<Int>(2)
    // Место есть: ожидания нет, часы не читаются.
    val unreadable = object : PacketClocks {
        override fun monotonicNs(): Long = throw AssertionError("часы читаются, хотя ждать не пришлось")
        override fun boottimeNs(): Long = throw AssertionError("BOOTTIME не нужен")
    }
    checkEq(0L, queue.putAndMeasureWaitNs(1, unreadable), "свободное место: ожидание 0")
    checkEq(0L, queue.putAndMeasureWaitNs(2, unreadable), "второй пакет: ожидание 0")

    // Очередь полна: потребитель освободит место через ~30 мс.
    val consumer = Thread {
        Thread.sleep(30)
        queue.take()
    }
    consumer.start()
    val waitedNs = queue.putAndMeasureWaitNs(3, RealClocks)
    consumer.join()
    check(waitedNs in 20_000_000L..2_000_000_000L, "ожидание места измерено (~30 мс): $waitedNs нс")
    checkEq(listOf(2, 3), queue.toList(), "пакет не потерян и порядок сохранён")

    // Сквозная проверка с VideoDrainTelemetry на пути `.mov`: backend rust_mov, decoupled, глубина как у `packetQueue.size`.
    val recorded = Recorded()
    val timing = EncoderDrainTiming()
    val telemetry = VideoDrainTelemetry(
        timing,
        EncoderOutputJournal.enabled(recorded.outputSink, EncoderOutputWire.BACKEND_RUST_MP4, EncoderOutputWire.WRITE_MODE_DECOUPLED),
        RealClocks,
    )
    val packets = ArrayBlockingQueue<Int>(2)
    val consumerThread = Thread {
        repeat(10) {
            Thread.sleep(3)
            packets.take()
        }
    }
    consumerThread.start()
    telemetry.drainStarted()
    for (i in 0 until 10) {
        telemetry.dequeued(true, i * 1000L)
        val waited = packets.putAndMeasureWaitNs(i, RealClocks)
        telemetry.handoffCompleted(waited, { packets.size })
        telemetry.releaseStarting()
        telemetry.released()
    }
    consumerThread.join()
    checkEq(10, recorded.outputs.size, "mov: по одному encoder_output на пакет")
    check(recorded.outputs.all { it.backendCode == EncoderOutputWire.BACKEND_RUST_MP4 }, "mov: подпись пути записи")
    check(recorded.outputs.all { it.writeModeCode == EncoderOutputWire.WRITE_MODE_DECOUPLED }, "mov: всегда decoupled")
    check(recorded.outputs.all { it.queueDepth in 0..2 }, "mov: глубина в пределах очереди")
    check(recorded.outputs.any { it.handoffWaitNs > 0L }, "mov: медленный потребитель заставил слив ждать")
    checkEq(timing.handoffWaitUs.sumUs, sumUsOf(recorded.outputs.map { it.handoffWaitNs }), "mov: E21 для ожидания места")
}

/** Приёмник глубины, считающий обращения: E13 — ниже уровня «времена» глубина очереди не читается ни разу. */
private fun queueDepthIsReadOnlyWhenTheTimingJournalIsOn() {
    class CountingProbe(private val depth: Int) : QueueDepthProbe {
        var reads = 0
        override fun queuedPacketCount(): Int {
            reads += 1
            return depth
        }
    }
    for (level in listOf(PacketJournalLevel.OFF, PacketJournalLevel.PACKETS)) {
        val recorded = Recorded()
        val setup = PacketJournalSetup.forLevel(level, recorded.packetSink, recorded.outputSink, 0, 1)
        val probe = CountingProbe(7)
        val drain = VideoDrainTelemetry(EncoderDrainTiming(), setup.encoderOutput, FakeClocks())
        repeat(10) {
            drain.dequeued(true, it * 1000L)
            drain.handoffCompleted(0L, probe)
            drain.releaseStarting()
            drain.released()
        }
        checkEq(0, probe.reads, "уровень $level: глубина очереди записи не читается ни разу")
        checkEq(0L, drain.queueDepthReads, "уровень $level: счётчик чтений глубины пуст")
        checkEq(0, recorded.outputs.size, "уровень $level: encoder_output нет")
    }
    val recorded = Recorded()
    val setup = PacketJournalSetup.forLevel(PacketJournalLevel.PACKETS_AND_TIMING, recorded.packetSink, recorded.outputSink, 0, 1)
    val probe = CountingProbe(7)
    val drain = VideoDrainTelemetry(EncoderDrainTiming(), setup.encoderOutput, FakeClocks())
    repeat(10) {
        drain.dequeued(true, it * 1000L)
        drain.handoffCompleted(0L, probe)
        drain.releaseStarting()
        drain.released()
    }
    checkEq(10, probe.reads, "уровень PACKETS_AND_TIMING: глубина читается на каждый пакет")
    check(recorded.outputs.all { it.queueDepth == 7 }, "прочитанная глубина уходит в запись")
}
