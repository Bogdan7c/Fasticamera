package dev.fasticamera

/*
 * Самопроверка журнала пакетов системного MP4 (`MuxerPacketJournal`, `FilePtsMapper`) без Android и без JUnit
 * (`scripts/kotlin-self-check.sh`). Каждая проверка сверяет результат — какие записи, в каком порядке и с какими
 * числами дошли до приёмника, на каком потоке и под каким замком, — а не факт вызова.
 *
 * Честная граница: `ProductVideoSession` на обычной JVM не запустить (MediaMuxer, MediaCodec). Поэтому здесь
 * собран тот же порядок действий из настоящих классов (`MiniMuxerSession`: замок → метка → запись в муксер →
 * заметка → выход из замка → отдача), а подключение внутри самой сессии проверяется на телефоне.
 */

import com.sun.management.ThreadMXBean
import java.lang.management.ManagementFactory
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

private var failures = 0
private var checks = 0

private fun check(condition: Boolean, message: String) {
    checks += 1
    if (!condition) {
        failures += 1
        println("FAIL: $message")
    }
}

private fun <T> checkEq(expected: T, actual: T, message: String) =
    check(expected == actual, "$message: ожидалось $expected, получено $actual")

/** Одна отданная приёмнику запись. */
private data class Delivered(
    val trackCode: Int,
    val rawPtsUs: Long,
    val filePtsUs: Long,
    val sizeBytes: Int,
    val keyFrame: Boolean,
    val outcomeCode: Int,
    val forcedStepUs: Long,
    val lockWaitNs: Long,
    val writeStartNs: Long,
    val writeNs: Long,
    val bufferedBeforeStart: Boolean,
    val threadName: String,
    val heldLockDuringDelivery: Boolean,
)

/** Приёмник-запоминалка: помнит записи, поток и то, держал ли поток замок записи в момент отдачи. */
private class RecordingSink(private val lockToWatch: Any) : MuxerPacketSink {
    val delivered = java.util.Collections.synchronizedList(ArrayList<Delivered>())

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
        delivered.add(
            Delivered(
                trackCode, rawPtsUs, filePtsUs, sizeBytes, keyFrame, outcomeCode, forcedStepUs,
                lockWaitNs, writeStartNs, writeNs, bufferedBeforeStart,
                Thread.currentThread().name, Thread.holdsLock(lockToWatch),
            ),
        )
    }
}

/**
 * Копия порядка действий `ProductVideoSession.handleEncodedSample` + `writeSampleLocked` на настоящих классах:
 * под замком метка и «запись в муксер» (счётчик), заметка в журнал; отдача — после выхода из замка.
 */
private class MiniMuxerSession(
    val journal: MuxerPacketJournal,
    private val originUs: Long,
    val muxerLock: Any,
) {
    private val mapper = FilePtsMapper()
    private var lastVideoFilePts: Long? = null
    private var lastAudioFilePts: Long? = null
    var writtenToMuxer = 0
        private set

    fun handle(isVideo: Boolean, rawPtsUs: Long, size: Int, keyFrame: Boolean) {
        try {
            synchronized(muxerLock) { writeLocked(isVideo, rawPtsUs, size, keyFrame) }
        } finally {
            journal.deliverNoted()
        }
    }

    /** Несколько пакетов за один заход под замком: так выглядит сброс накопленного при старте муксера. */
    fun handleBatch(packets: List<Triple<Boolean, Long, Int>>) {
        try {
            synchronized(muxerLock) {
                for ((isVideo, rawPtsUs, size) in packets) writeLocked(isVideo, rawPtsUs, size, keyFrame = false)
            }
        } finally {
            journal.deliverNoted()
        }
    }

    private fun writeLocked(isVideo: Boolean, rawPtsUs: Long, size: Int, keyFrame: Boolean) {
        val trackCode = if (isVideo) MuxerPacketWire.TRACK_VIDEO else MuxerPacketWire.TRACK_AUDIO
        mapper.map(rawPtsUs, originUs, if (isVideo) lastVideoFilePts else lastAudioFilePts)
        if (mapper.isDroppedNegative) {
            journal.noteDroppedNegativePtsLocked(trackCode, rawPtsUs, size, keyFrame)
            return
        }
        writtenToMuxer += 1
        if (isVideo) lastVideoFilePts = mapper.filePtsUs else lastAudioFilePts = mapper.filePtsUs
        journal.noteWrittenLocked(trackCode, rawPtsUs, mapper.filePtsUs, mapper.forcedStepUs, size, keyFrame)
    }
}

/** Сессия + приёмник, следящий за её замком: так видно, держал ли поток замок в момент отдачи. */
private class Observed(initialLaneCapacity: Int = MuxerPacketJournal.DEFAULT_LANE_CAPACITY, originUs: Long = 0L) {
    val lock = Object()
    val sink = RecordingSink(lock)
    val journal = MuxerPacketJournal.enabled(sink, initialLaneCapacity)
    val session = MiniMuxerSession(journal, originUs, lock)
}

fun main(args: Array<String>) {
    mapperDecisions()
    ordinaryStreamDeliversEveryPacketWithFileNumbers()
    droppedAndForcedAreReported()
    batchBeyondInitialCapacityLosesNothingAndKeepsOrder()
    audioAndVideoFromTwoThreadsStayOnTheirOwnThreads()
    decoupledWriterThreadDeliversOutsideTheLock()
    disabledJournalDoesNothingAtAll()
    steadyStateDoesNotAllocatePerPacket()
    failingSinkNeverBreaksTheRecording()
    println("checks=$checks failures=$failures")
    if (failures > 0) System.exit(1)
}

private fun mapperDecisions() {
    val mapper = FilePtsMapper()
    // Первый пакет: метка = сырая − начало, сдвига нет.
    mapper.map(rawPtsUs = 1_000_500, originUs = 1_000_000, previousFilePtsUs = null)
    check(!mapper.isDroppedNegative, "первый пакет не отброшен")
    checkEq(500L, mapper.filePtsUs, "первый пакет: метка в файле")
    checkEq(0L, mapper.forcedStepUs, "первый пакет: без сдвига")
    // Рост: сдвига нет.
    mapper.map(1_016_500, 1_000_000, 500L)
    checkEq(16_500L, mapper.filePtsUs, "рост: метка как есть")
    checkEq(0L, mapper.forcedStepUs, "рост: без сдвига")
    // Равная метка: прошлая + 1, сдвиг ровно 1 мкс.
    mapper.map(1_000_500, 1_000_000, 500L)
    checkEq(501L, mapper.filePtsUs, "равная метка: прошлая + 1")
    checkEq(1L, mapper.forcedStepUs, "равная метка: сдвиг 1 мкс")
    // Метка меньше прошлой: сдвиг на разницу + 1.
    mapper.map(1_000_100, 1_000_000, 500L)
    checkEq(501L, mapper.filePtsUs, "меньшая метка: прошлая + 1")
    checkEq(401L, mapper.forcedStepUs, "меньшая метка: сдвиг = 501 − 100")
    // Раньше начала файла: отброшен, независимо от прошлой метки.
    mapper.map(999_999, 1_000_000, 500L)
    check(mapper.isDroppedNegative, "метка раньше начала: отброшен")
    mapper.map(999_999, 1_000_000, null)
    check(mapper.isDroppedNegative, "метка раньше начала без прошлой: отброшен")
    // Ровно начало файла — не отрицательная метка.
    mapper.map(1_000_000, 1_000_000, null)
    check(!mapper.isDroppedNegative, "метка ровно в начале не отбрасывается")
    checkEq(0L, mapper.filePtsUs, "метка ровно в начале = 0")
    // Результат прошлого вызова не «залипает» в следующем.
    mapper.map(1_020_000, 1_000_000, 0L)
    check(!mapper.isDroppedNegative, "после отброса флаг сброшен")
}

private fun ordinaryStreamDeliversEveryPacketWithFileNumbers() {
    val observed = Observed(originUs = 1_000_000)
    val session = observed.session
    // Видео и звук вперемешку, как идут на телефоне.
    session.handle(isVideo = true, rawPtsUs = 1_000_000, size = 5000, keyFrame = true)
    session.handle(isVideo = false, rawPtsUs = 1_000_020, size = 300, keyFrame = false)
    session.handle(isVideo = true, rawPtsUs = 1_016_667, size = 800, keyFrame = false)
    session.handle(isVideo = false, rawPtsUs = 1_021_353, size = 310, keyFrame = false)
    val expected = listOf(
        listOf(MuxerPacketWire.TRACK_VIDEO, 1_000_000L, 0L, 5000, true),
        listOf(MuxerPacketWire.TRACK_AUDIO, 1_000_020L, 20L, 300, false),
        listOf(MuxerPacketWire.TRACK_VIDEO, 1_016_667L, 16_667L, 800, false),
        listOf(MuxerPacketWire.TRACK_AUDIO, 1_021_353L, 21_353L, 310, false),
    )
    val delivered = observed.sink.delivered
    checkEq(expected, delivered.map { listOf(it.trackCode, it.rawPtsUs, it.filePtsUs, it.sizeBytes, it.keyFrame) }, "видео+звук: записи по порядку со всеми числами")
    check(delivered.all { it.outcomeCode == MuxerPacketWire.OUTCOME_WRITTEN }, "все исходы — записан")
    check(delivered.all { it.forcedStepUs == MuxerPacketWire.NO_FORCED_STEP_US }, "сдвигов не было")
    checkEq(4, session.writtenToMuxer, "в муксер ушло ровно столько же, сколько в журнале")
    check(delivered.none { it.heldLockDuringDelivery }, "приёмник вызван НЕ под замком записи")
    // Повторная отдача без новых пакетов ничего не дублирует.
    observed.journal.deliverNoted()
    checkEq(4, delivered.size, "повторная отдача пустого буфера записей не создаёт")
}

private fun droppedAndForcedAreReported() {
    val observed = Observed(originUs = 1_000_000)
    val session = observed.session
    session.handle(true, 999_000, 100, false) // раньше начала: отброшен
    session.handle(true, 1_005_000, 100, true) // первый записанный: 5000
    session.handle(true, 1_004_000, 120, false) // не растёт: 5001, сдвиг 1001
    session.handle(true, 1_005_001, 90, false) // 5001 ≤ 5001 → 5002, сдвиг 1
    val rows = observed.sink.delivered
    checkEq(4, rows.size, "отброшенный пакет тоже попал в журнал")
    checkEq(MuxerPacketWire.OUTCOME_DROPPED_NEGATIVE_PTS, rows[0].outcomeCode, "пакет 1: отброшен")
    checkEq(999_000L, rows[0].rawPtsUs, "пакет 1: сырая метка сохранена")
    checkEq(MuxerPacketWire.FILE_PTS_NOT_APPLICABLE_US, rows[0].filePtsUs, "пакет 1: метки в файле нет")
    checkEq(100, rows[0].sizeBytes, "пакет 1: размер")
    checkEq(MuxerPacketWire.OUTCOME_WRITTEN, rows[1].outcomeCode, "пакет 2: записан")
    checkEq(5_000L, rows[1].filePtsUs, "пакет 2: метка в файле")
    checkEq(0L, rows[1].forcedStepUs, "пакет 2: без сдвига")
    check(rows[1].keyFrame, "пакет 2: ключевой кадр")
    checkEq(5_001L, rows[2].filePtsUs, "пакет 3: метка в файле выросла на 1 от прошлой")
    checkEq(1_001L, rows[2].forcedStepUs, "пакет 3: сдвиг = 5001 − 4000")
    checkEq(5_002L, rows[3].filePtsUs, "пакет 4: метка в файле")
    checkEq(1L, rows[3].forcedStepUs, "пакет 4: сдвиг 1 мкс")
    checkEq(3, session.writtenToMuxer, "в муксер ушли только три записанных")
}

private fun batchBeyondInitialCapacityLosesNothingAndKeepsOrder() {
    // Начальная ёмкость 4, пачка 37: буфер обязан вырасти, ничего не потеряв.
    val observed = Observed(initialLaneCapacity = 4)
    val batch = (0 until 37).map { index -> Triple(index % 3 != 0, 1_000L + index * 10L, 100 + index) }
    observed.session.handleBatch(batch)
    val rows = observed.sink.delivered
    checkEq(37, rows.size, "пачка сброса сверх ёмкости: все записи дошли")
    checkEq(batch.map { it.third }, rows.map { it.sizeBytes }, "пачка: порядок как при записи в муксер")
    checkEq(batch.map { it.first }, rows.map { it.trackCode == MuxerPacketWire.TRACK_VIDEO }, "пачка: дорожки видео и звука сохранены")
    check(rows.none { it.heldLockDuringDelivery }, "пачка: приёмник вне замка")
    check(observed.journal.laneCapacityOfCurrentThread() >= 37, "буфер вырос под пачку")
}

private fun audioAndVideoFromTwoThreadsStayOnTheirOwnThreads() {
    val observed = Observed()
    val startLatch = CountDownLatch(1)
    val perThread = 500
    fun producer(name: String, isVideo: Boolean) = Thread({
        startLatch.await()
        for (index in 0 until perThread) {
            // Метки растут внутри дорожки; размер кодирует номер пакета.
            observed.session.handle(isVideo, 1_000L + index * 20L, index, false)
        }
    }, name)
    val video = producer("video-thread", true)
    val audio = producer("audio-thread", false)
    video.start()
    audio.start()
    startLatch.countDown()
    video.join(10_000)
    audio.join(10_000)
    val rows = observed.sink.delivered
    checkEq(2 * perThread, rows.size, "два потока: ничего не потеряно и не задвоено")
    for ((name, track) in listOf("video-thread" to MuxerPacketWire.TRACK_VIDEO, "audio-thread" to MuxerPacketWire.TRACK_AUDIO)) {
        val mine = rows.filter { it.threadName == name }
        checkEq(perThread, mine.size, "$name отдал ровно свои пакеты")
        check(mine.all { it.trackCode == track }, "$name отдал только свою дорожку")
        checkEq((0 until perThread).toList(), mine.map { it.sizeBytes }, "$name: порядок внутри потока сохранён")
    }
    check(rows.none { it.heldLockDuringDelivery }, "два потока: приёмник всегда вне замка")
}

private fun decoupledWriterThreadDeliversOutsideTheLock() {
    val observed = Observed()
    val failure = java.util.concurrent.atomic.AtomicReference<Throwable?>(null)
    // Режим decoupled: пакет в очередь, а в «муксер» его пишет отдельный поток `fasticamera-video-mux`.
    val writer = DecoupledPacketWriter(
        sink = { presentationTimeUs, flags, _, size ->
            observed.session.handle(isVideo = true, rawPtsUs = presentationTimeUs, size = size, keyFrame = flags == 1)
        },
        onFailure = { failure.set(it) },
        threadName = "decoupled-writer-test",
    )
    val payload = java.nio.ByteBuffer.wrap(ByteArray(64))
    repeat(120) { index ->
        payload.position(0)
        writer.submit(payload, 10 + index % 7, 2_000L + index * 16L, if (index == 0) 1 else 0)
    }
    writer.finishAndAwait()
    val rows = observed.sink.delivered
    check(failure.get() == null, "писатель не упал: ${failure.get()}")
    checkEq(120, rows.size, "decoupled: каждый пакет записан и отдан")
    check(rows.all { it.threadName == "decoupled-writer-test" }, "decoupled: отдаёт поток записи")
    check(rows.none { it.heldLockDuringDelivery }, "decoupled: приёмник вне замка записи")
    checkEq((0 until 120).map { 2_000L + it * 16L }, rows.map { it.rawPtsUs }, "decoupled: порядок как при подаче")
    check(rows[0].keyFrame && !rows[1].keyFrame, "decoupled: признак ключевого кадра дошёл")
}

private fun disabledJournalDoesNothingAtAll() {
    val journal = MuxerPacketJournal.disabled()
    val session = MiniMuxerSession(journal, originUs = 0, muxerLock = Object())
    repeat(1_000) { index ->
        // Пакет №7 — с отрицательной меткой: запись файла отбрасывает его так же, как с включённым журналом.
        session.handle(isVideo = index % 2 == 0, rawPtsUs = if (index == 7) -5L else 1_000L + index, size = 10, keyFrame = false)
    }
    check(!journal.isEnabled, "выключенный журнал сообщает, что выключен")
    checkEq(0, journal.laneCapacityOfCurrentThread(), "выключенный журнал не занимает память под буфер")
    checkEq(0L, journal.deliveryFailureCount(), "сбоев нет")
    checkEq(999, session.writtenToMuxer, "выключенный журнал не меняет решений записи")
    // Явные заметки в выключенный журнал тоже ничего не создают (памяти под буфер нет и после них).
    journal.noteWrittenLocked(MuxerPacketWire.TRACK_VIDEO, 1, 2, 0, 3, true)
    journal.noteDroppedNegativePtsLocked(MuxerPacketWire.TRACK_AUDIO, 1, 3, false)
    journal.deliverNoted()
    checkEq(0, journal.laneCapacityOfCurrentThread(), "после заметок выключенный журнал по-прежнему без буфера")
}

private fun steadyStateDoesNotAllocatePerPacket() {
    val bean = ManagementFactory.getThreadMXBean() as ThreadMXBean
    val threadId = Thread.currentThread().id
    var checksum = 0L
    var count = 0L
    val sink = MuxerPacketSink { trackCode, rawPtsUs, filePtsUs, sizeBytes, keyFrame, outcomeCode, forcedStepUs, _, _, _, _ ->
        checksum += trackCode + rawPtsUs + filePtsUs + sizeBytes + outcomeCode + forcedStepUs + if (keyFrame) 1 else 0
        count += 1
    }
    val journal = MuxerPacketJournal.enabled(sink)
    val lock = Object()
    val mapper = FilePtsMapper()
    fun onePacket(index: Long) {
        val rawPtsUs = 1_000_000L + index * 16_667L
        synchronized(lock) {
            // Прошлую метку не передаём (`null`): иначе упаковка `Long?` в самом тесте попала бы в замер выделений.
            mapper.map(rawPtsUs, 1_000_000L, null)
            journal.noteWrittenLocked(MuxerPacketWire.TRACK_VIDEO, rawPtsUs, mapper.filePtsUs, mapper.forcedStepUs, 4096, index % 30L == 0L)
        }
        journal.deliverNoted()
    }
    // Разогрев: JIT и первое выделение буфера потока.
    for (index in 0L until 20_000L) onePacket(index)
    val capacityAfterWarmUp = journal.laneCapacityOfCurrentThread()
    val before = bean.getThreadAllocatedBytes(threadId)
    val packets = 200_000L
    for (index in 20_000L until 20_000L + packets) onePacket(index)
    val allocated = bean.getThreadAllocatedBytes(threadId) - before
    // Допуск 64 КиБ на весь прогон (шум JVM): при хотя бы одном объекте на пакет набежало бы ≥ 3 МиБ.
    check(allocated <= 64 * 1024, "журнал не выделяет память на пакет: выделено $allocated байт на $packets пакетов")
    checkEq(capacityAfterWarmUp, journal.laneCapacityOfCurrentThread(), "ёмкость буфера не росла в установившемся режиме")
    checkEq(20_000L + packets, count, "все пакеты отданы")
    check(checksum > 0L, "приёмник получил числа")
}

private fun failingSinkNeverBreaksTheRecording() {
    var failuresToThrow = 2
    val received = ArrayList<Long>()
    val sink = MuxerPacketSink { _, rawPtsUs, _, _, _, _, _, _, _, _, _ ->
        if (failuresToThrow > 0) {
            failuresToThrow -= 1
            throw IllegalStateException("нативный журнал недоступен")
        }
        received.add(rawPtsUs)
    }
    val journal = MuxerPacketJournal.enabled(sink)
    val session = MiniMuxerSession(journal, originUs = 0, muxerLock = Object())
    var threw = false
    try {
        repeat(5) { index -> session.handle(true, 100L + index, 10, false) }
    } catch (_: Throwable) {
        threw = true
    }
    check(!threw, "сбой приёмника не прерывает запись")
    checkEq(5, session.writtenToMuxer, "в муксер ушли все пять пакетов")
    checkEq(2L, journal.deliveryFailureCount(), "два сбоя приёмника посчитаны")
    checkEq(listOf(102L, 103L, 104L), received, "после сбоя журнал продолжает отдавать записи")
}
