package dev.fasticamera

import android.content.ContentValues
import android.content.Context
import android.media.AudioRecord
import android.media.AudioTimestamp
import android.media.MediaCodec
import android.media.MediaMuxer
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.SystemClock
import android.provider.MediaStore
import android.util.Log
import android.view.Surface
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference

private data class ProductBufferedSample(
    val isVideo: Boolean,
    val rawPtsUs: Long,
    val flags: Int,
    val bytes: ByteArray,
)

/**
 * Активная продуктовая сессия видеозаписи (`MediaCodec` + `MediaMuxer`) с поддержкой
 * `Pause/Resume`, публикации в `MediaStore`/`SAF` и заглушения стартового сигнала.
 */
class ProductVideoSession internal constructor(
    private val context: Context,
    private val safStorage: SafStorageBridge,
    private val pendingUri: Uri?,
    private val safDocUri: Uri?,
    private val pfd: ParcelFileDescriptor?,
    private val outputFile: File?,
    private val videoCodec: MediaCodec,
    private val inputSurface: Surface,
    private val audioRecord: AudioRecord?,
    private val audioCodec: MediaCodec?,
    private val audioSampleRate: Int,
    private val audioChannels: Int,
    private val initialMuteMs: Int,
    private val muxer: MediaMuxer,
    private val encoderExperiment: EncoderExperiment = EncoderExperiment(),
    /** Журналы пакетов «чёрного ящика» по уровню от Rust; по умолчанию выключены (ни одного вызова ради журнала). */
    private val journaling: PacketJournalSetup = PacketJournalSetup.disabled(),
) {
    private val packetJournal = journaling.packets
    private val audioEnabled = audioCodec != null
    private val stopRequested = AtomicBoolean(false)
    private val aborted = AtomicBoolean(false)
    private val paused = AtomicBoolean(false)
    private val audioEosSignaled = AtomicBoolean(false)
    private val audioInputLock = Object()
    private val totalPausedOffsetUs = AtomicLong(0L)
    private val runtimeFailure = AtomicReference<String?>(null)

    private val muxerLock = Object()
    private var videoTrackIndex = -1
    private var audioTrackIndex = -1
    private var muxerStarted = false
    private var originBoottimeUs: Long? = null
    private val pendingSamples = ArrayList<ProductBufferedSample>()

    /** Решение о метке пакета в файле (под `muxerLock`); результат читается сразу после [FilePtsMapper.map]. */
    private val filePtsMapper = FilePtsMapper()

    private var encodedVideoFrames = 0L
    private var encodedVideoBytes = 0L
    private var videoKeyFrames = 0L
    private var videoFirstPtsUs: Long? = null
    private var videoLastPtsUs: Long? = null
    private val videoRawPtsUs = ArrayList<Long>(2048)
    private var reachedVideoEos = false
    private val totalBytesWritten = AtomicLong(0L)

    private var encodedAudioFrames = 0L
    private var encodedAudioBytes = 0L
    private var audioFirstPtsUs: Long? = null
    private var audioLastPtsUs: Long? = null
    private var audioTimestampsAvailable = 0L
    private var audioTimestampsUnavailable = 0L

    /** Замер слива видеокодера (итог — одна строка журнала при остановке записи, см. [logEncoderDrainTiming]). */
    private val drainTiming = EncoderDrainTiming()

    /** Замеры записи в муксер и слива: одно число идёт и в [drainTiming], и в журнал «чёрного ящика» (E21). */
    private val muxerTelemetry = MuxerWriteTelemetry(drainTiming, packetJournal, SystemPacketClocks, journaling.timingEnabled)
    private val drainTelemetry = VideoDrainTelemetry(drainTiming, journaling.encoderOutput, SystemPacketClocks)

    /** Описание пакета для записи потоком развязки: им пользуется только поток записи, поэтому общий объект безопасен. */
    private val decoupledWriteInfo = MediaCodec.BufferInfo()

    /**
     * Писатель пакетов в муксер на отдельном потоке (`--encoder-muxer-write decoupled`); в режиме `inline` его нет, и
     * поток слива пишет сам. Создаётся ДО потока слива: тот использует его с первого пакета.
     */
    private val decoupledWriter: DecoupledPacketWriter? =
        if (encoderExperiment.muxerWriteMode == MuxerWriteMode.DECOUPLED) {
            DecoupledPacketWriter(
                sink = { presentationTimeUs, flags, bytes, size ->
                    decoupledWriteInfo.set(0, size, presentationTimeUs, flags)
                    handleEncodedSample(isVideo = true, buf = ByteBuffer.wrap(bytes, 0, size), info = decoupledWriteInfo)
                },
                // Ошибка записи идёт тем же путём, что при записи на потоке слива: сбой сессии и запрос остановки.
                onFailure = { error ->
                    if (!aborted.get()) {
                        recordFailure(classifyError(error), error)
                        stopRequested.set(true)
                    }
                },
                onThreadStart = { Process.setThreadPriority(Process.THREAD_PRIORITY_VIDEO) },
            )
        } else {
            null
        }

    private val videoThread = Thread(::runVideoDrain, "fasticamera-video-drain").apply { start() }
    private val audioInThread = if (audioRecord != null && audioCodec != null) {
        Thread(::runAudioCapture, "fasticamera-video-audio-in").apply { start() }
    } else null
    private val audioOutThread = if (audioEnabled) {
        Thread(::runAudioDrain, "fasticamera-video-audio-out").apply { start() }
    } else null

    fun inputSurface(): Surface = inputSurface

    /** Подаёт обработанный Rust `audio-engine` чанк PCM16 LE в кодер AAC-LC (`.mp4`). */
    fun queueAudioPcm(pcmBytes: ByteArray, length: Int, ptsUs: Long): Boolean {
        val codec = audioCodec ?: return false
        if (aborted.get() || stopRequested.get() || audioEosSignaled.get()) return false
        if (length <= 0 || length > pcmBytes.size) return true
        return try {
            synchronized(audioInputLock) {
                var offset = 0
                while (offset < length && !aborted.get() && !stopRequested.get()) {
                    val inIdx = codec.dequeueInputBuffer(50_000L)
                    if (inIdx < 0) continue
                    val inBuf = codec.getInputBuffer(inIdx) ?: break
                    inBuf.clear()
                    val step = minOf(inBuf.remaining(), length - offset)
                    inBuf.put(pcmBytes, offset, step)
                    val stepPtsUs = ptsUs + ((offset.toLong() / (2 * audioChannels)) * 1_000_000L / audioSampleRate)
                    codec.queueInputBuffer(inIdx, 0, step, stepPtsUs, 0)
                    offset += step
                }
            }
            true
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure(classifyError(error), error)
            false
        }
    }

    /** Закрывает вход AAC-кодера (для внешнего аудиопотока из Rust). */
    fun signalAudioEos() {
        val codec = audioCodec ?: return
        if (!audioEosSignaled.compareAndSet(false, true)) return
        try {
            synchronized(audioInputLock) {
                val eosIdx = codec.dequeueInputBuffer(50_000L)
                if (eosIdx >= 0) {
                    codec.queueInputBuffer(eosIdx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
                }
            }
        } catch (_: Throwable) {}
    }

    fun setPaused(isPaused: Boolean, pausedOffsetUs: Long) {
        totalPausedOffsetUs.set(pausedOffsetUs)
        paused.set(isPaused)
    }

    fun pollFailure(): String? = runtimeFailure.get()

    fun bytesWritten(): Long = totalBytesWritten.get()

    fun finish(timeoutMillis: Long): String {
        stopRequested.set(true)
        if (audioEnabled && audioInThread == null) {
            signalAudioEos()
        }
        try {
            videoCodec.signalEndOfInputStream()
        } catch (error: Throwable) {
            recordFailure("ENCODER_FAILED_MID_STREAM", error)
        }
        val deadlineMs = SystemClock.uptimeMillis() + timeoutMillis
        joinWithin(audioInThread, deadlineMs)
        joinWithin(audioOutThread, deadlineMs)
        joinWithin(videoThread, deadlineMs)
        releaseResources(stopMuxer = true)
        // Журнал замера слива пишем ДО проверки сбоя: именно на сбойной или потерявшей кадры записи он нужен.
        logEncoderDrainTiming()
        logPacketJournalFailures()

        val failure = runtimeFailure.get()
        if (failure != null) {
            cleanupFailedDraft()
            throw IllegalStateException(failure)
        }
        val finalSize = publishDraftAndMeasureSize()
        return statsJson(finalSize)
    }

    fun abort() {
        aborted.set(true)
        stopRequested.set(true)
        videoThread.interrupt()
        audioInThread?.interrupt()
        audioOutThread?.interrupt()
        val deadlineMs = SystemClock.uptimeMillis() + 500L
        joinWithin(audioInThread, deadlineMs)
        joinWithin(audioOutThread, deadlineMs)
        joinWithin(videoThread, deadlineMs)
        decoupledWriter?.abort()
        releaseResources(stopMuxer = false)
        cleanupFailedDraft()
    }

    /** Одна строка `ключ=значение` с замером слива видеокодера (читать: `adb logcat -d -s FastiEncoderDrain`). */
    private fun logEncoderDrainTiming() {
        val line = synchronized(muxerLock) { drainTiming.toLogLine(encoderExperiment.muxerWriteMode.label) }
        Log.i(LOG_TAG, line)
    }

    /** Сбои отдачи в журнал пакетов не прерывают запись, но не глотаются молча: одна строка в логе. */
    private fun logPacketJournalFailures() {
        val failures = packetJournal.deliveryFailureCount() + journaling.encoderOutput.deliveryFailureCount()
        if (failures > 0L) Log.w(LOG_TAG, "журнал пакетов: не отдано записей из-за ошибок приёмника: $failures")
    }

    private fun publishDraftAndMeasureSize(): Long {
        val uri = pendingUri
        if (uri != null) {
            val values = ContentValues().apply { put(MediaStore.Video.Media.IS_PENDING, 0) }
            context.contentResolver.update(uri, values, null, null)
            return try {
                context.contentResolver.openFileDescriptor(uri, "r")?.use { it.statSize.coerceAtLeast(0L) } ?: 0L
            } catch (_: Throwable) {
                0L
            }
        }
        val sUri = safDocUri
        if (sUri != null) {
            return safStorage.measureSafDocumentSize(sUri)
        }
        val file = outputFile
        return if (file != null && file.exists()) file.length() else 0L
    }

    private fun cleanupFailedDraft() {
        val uri = pendingUri
        if (uri != null) {
            try {
                context.contentResolver.delete(uri, null, null)
            } catch (_: Throwable) {}
        }
        safStorage.deleteSafDocumentQuietly(safDocUri)
        outputFile?.delete()
    }

    private fun joinWithin(thread: Thread?, deadlineMs: Long) {
        if (thread == null) return
        val remaining = (deadlineMs - SystemClock.uptimeMillis()).coerceAtLeast(1L)
        try {
            thread.join(remaining)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
    }

    private fun runVideoDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_VIDEO)
        val info = MediaCodec.BufferInfo()
        drainTelemetry.drainStarted()
        try {
            while (!aborted.get()) {
                val idx = videoCodec.dequeueOutputBuffer(info, DEQUEUE_TIMEOUT_US)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    synchronized(muxerLock) {
                        videoTrackIndex = muxer.addTrack(videoCodec.outputFormat)
                        tryStartMuxerLocked()
                    }
                    // Пачка из сброса при старте муксера уходит в журнал уже вне замка.
                    packetJournal.deliverNoted()
                    continue
                }
                if (idx < 0) {
                    if (stopRequested.get() && reachedVideoEos) break
                    continue
                }
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                // Замеряем только настоящие видеопакеты: конфигурация и конец потока слив не нагружают.
                val isSample = !isConfig && info.size > 0
                drainTelemetry.dequeued(isSample, info.presentationTimeUs)
                if (isSample) {
                    val buf = videoCodec.getOutputBuffer(idx)
                    if (buf != null) {
                        deliverVideoSample(buf, info)
                    }
                }
                drainTelemetry.releaseStarting()
                videoCodec.releaseOutputBuffer(idx, false)
                drainTelemetry.released()
                if (isEos) {
                    // Конец потока: дописываем очередь развязанной записи ДО отметки «EOS достигнут», иначе
                    // `finish()` закроет муксер раньше последних пакетов.
                    decoupledWriter?.finishAndAwait()
                    reachedVideoEos = true
                    break
                }
            }
        } catch (error: Throwable) {
            if (!aborted.get()) {
                recordFailure(classifyError(error), error)
                stopRequested.set(true)
            }
        } finally {
            // Выход без нормального конца потока (отмена, сбой): очередь выбрасываем, поток записи останавливаем.
            if (!reachedVideoEos) decoupledWriter?.abort()
        }
    }

    /**
     * Отдаёт видеопакет на запись: на потоке слива сразу в муксер (`inline`) или копией в очередь писателя
     * (`decoupled`; время ожидания места в полной очереди идёт в замер).
     */
    private fun deliverVideoSample(buf: ByteBuffer, info: MediaCodec.BufferInfo) {
        val writer = decoupledWriter
        if (writer == null) {
            handleEncodedSample(isVideo = true, buf = buf, info = info)
            return
        }
        buf.position(info.offset)
        buf.limit(info.offset + info.size)
        val waitedNs = writer.submit(buf, info.size, info.presentationTimeUs, info.flags)
        drainTelemetry.handoffCompleted(waitedNs, writer)
    }

    private fun runAudioCapture() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val rec = audioRecord ?: return
        val codec = audioCodec ?: return
        val bytesPerFrame = 2 * audioChannels
        val chunkBytes = 1024 * bytesPerFrame
        val pcm = ByteArray(chunkBytes)
        val ts = AudioTimestamp()
        var totalFramesRead = 0L
        var lastAnchorFrame: Long? = null
        var lastAnchorNs: Long? = null
        val muteUntilFrames = (audioSampleRate.toLong() * initialMuteMs.toLong()) / 1000L
        try {
            while (!stopRequested.get() && !aborted.get()) {
                val read = rec.read(pcm, 0, pcm.size)
                if (read <= 0) continue
                val chunkStartFrame = totalFramesRead
                totalFramesRead += read / bytesPerFrame

                // На паузе продолжаем вычитывать AudioRecord, чтобы не копился переполненный буфер HAL,
                // но не отдаём PCM кодеру.
                if (paused.get()) {
                    continue
                }

                // Глушим стартовое окно нулями, чтобы звук старта MediaActionSound не попал в файл.
                if (chunkStartFrame < muteUntilFrames) {
                    pcm.fill(0, 0, read)
                }

                val tsStatus = rec.getTimestamp(ts, AudioTimestamp.TIMEBASE_BOOTTIME)
                val chunkBoottimeNs = if (tsStatus == AudioRecord.SUCCESS && ts.nanoTime > 0) {
                    lastAnchorFrame = ts.framePosition
                    lastAnchorNs = ts.nanoTime
                    synchronized(muxerLock) { audioTimestampsAvailable += 1 }
                    ts.nanoTime + (chunkStartFrame - ts.framePosition) * 1_000_000_000L / audioSampleRate
                } else {
                    synchronized(muxerLock) { audioTimestampsUnavailable += 1 }
                    val af = lastAnchorFrame
                    val an = lastAnchorNs
                    if (af != null && an != null) {
                        an + (chunkStartFrame - af) * 1_000_000_000L / audioSampleRate
                    } else {
                        SystemClock.elapsedRealtimeNanos()
                    }
                }
                val adjustedPtsUs = (chunkBoottimeNs / 1_000L) - totalPausedOffsetUs.get()
                val inIdx = codec.dequeueInputBuffer(DEQUEUE_TIMEOUT_US)
                if (inIdx >= 0) {
                    val inBuf = codec.getInputBuffer(inIdx)
                    if (inBuf != null) {
                        inBuf.clear()
                        inBuf.put(pcm, 0, read)
                        codec.queueInputBuffer(inIdx, 0, read, adjustedPtsUs, 0)
                    }
                }
            }
            val eosIdx = codec.dequeueInputBuffer(50_000L)
            if (eosIdx >= 0) {
                codec.queueInputBuffer(eosIdx, 0, 0, 0L, MediaCodec.BUFFER_FLAG_END_OF_STREAM)
            }
        } catch (error: Throwable) {
            if (!aborted.get()) recordFailure(classifyError(error), error)
        }
    }

    private fun runAudioDrain() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO)
        val codec = audioCodec ?: return
        val info = MediaCodec.BufferInfo()
        val compensatedInfo = MediaCodec.BufferInfo()
        // FDK-AAC (`c2.android.aac.encoder`) добавляет ~1600 семплов (33.33 мс @ 48 кГц) стартового
        // заполнения в выходной поток без сдвига входных PTS: компенсируем его до муксинга.
        val aacPrimingUs = (AAC_ENCODER_PRIMING_SAMPLES * 1_000_000L) / audioSampleRate.coerceAtLeast(1)
        try {
            while (!aborted.get()) {
                val idx = codec.dequeueOutputBuffer(info, DEQUEUE_TIMEOUT_US)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    synchronized(muxerLock) {
                        audioTrackIndex = muxer.addTrack(codec.outputFormat)
                        tryStartMuxerLocked()
                    }
                    packetJournal.deliverNoted()
                    continue
                }
                if (idx < 0) continue
                val isConfig = (info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG) != 0
                val isEos = (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0
                if (!isConfig && info.size > 0) {
                    val buf = codec.getOutputBuffer(idx)
                    if (buf != null) {
                        compensatedInfo.set(info.offset, info.size, info.presentationTimeUs - aacPrimingUs, info.flags)
                        handleEncodedSample(isVideo = false, buf = buf, info = compensatedInfo)
                    }
                }
                codec.releaseOutputBuffer(idx, false)
                if (isEos) break
            }
        } catch (error: Throwable) {
            if (!aborted.get()) {
                recordFailure(classifyError(error), error)
                stopRequested.set(true)
            }
        }
    }

    private fun handleEncodedSample(isVideo: Boolean, buf: ByteBuffer, info: MediaCodec.BufferInfo) {
        buf.position(info.offset)
        buf.limit(info.offset + info.size)
        val lockRequestedAtNs = muxerTelemetry.now()
        try {
            synchronized(muxerLock) {
                // Ожидание общего замка со звуком (или с потоком записи): видно, мешает ли звук видео.
                val lockWaitNs = muxerTelemetry.lockAcquiredLocked(isVideo, lockRequestedAtNs)
                if (isVideo && originBoottimeUs == null) {
                    originBoottimeUs = info.presentationTimeUs
                }
                if (!muxerStarted || originBoottimeUs == null) {
                    if (isVideo) drainTiming.recordBufferedBeforeMuxerStart()
                    val copy = ByteArray(info.size)
                    buf.get(copy)
                    pendingSamples.add(ProductBufferedSample(isVideo, info.presentationTimeUs, info.flags, copy))
                    tryStartMuxerLocked()
                    return@synchronized
                }
                writeSampleLocked(isVideo, info.presentationTimeUs, info.flags, buf, info.size, lockWaitNs, bufferedBeforeStart = false)
            }
        } finally {
            // Журнал пакетов: всё, что записали под замком (в том числе пачка из сброса), уходит ПОСЛЕ выхода из него.
            packetJournal.deliverNoted()
        }
    }

    private fun tryStartMuxerLocked() {
        if (muxerStarted) return
        val ready = videoTrackIndex >= 0 && (!audioEnabled || audioTrackIndex >= 0) && originBoottimeUs != null
        if (!ready) return
        // Запуск муксера со сбросом накопленных пакетов: может выполнять и поток звука, и он держит замок всё это время.
        val startedAtNs = System.nanoTime()
        muxer.start()
        muxerStarted = true
        val flushedPackets = pendingSamples.size
        for (sample in pendingSamples) {
            val wrapped = ByteBuffer.wrap(sample.bytes)
            // Ожидание замка у такого пакета было раньше, при буферизации: у записи оно «нет».
            val noLockWait = MuxerPacketWire.ABSENT_NS
            writeSampleLocked(sample.isVideo, sample.rawPtsUs, sample.flags, wrapped, sample.bytes.size, noLockWait, bufferedBeforeStart = true)
        }
        pendingSamples.clear()
        drainTiming.recordMuxerStartFlush(flushedPackets, System.nanoTime() - startedAtNs)
    }

    private fun writeSampleLocked(
        isVideo: Boolean,
        rawPtsUs: Long,
        flags: Int,
        data: ByteBuffer,
        size: Int,
        lockWaitNs: Long,
        bufferedBeforeStart: Boolean,
    ) {
        val originUs = originBoottimeUs ?: return
        val trackCode = if (isVideo) MuxerPacketWire.TRACK_VIDEO else MuxerPacketWire.TRACK_AUDIO
        val keyFrame = (flags and MediaCodec.BUFFER_FLAG_KEY_FRAME) != 0
        filePtsMapper.map(rawPtsUs, originUs, if (isVideo) videoLastPtsUs else audioLastPtsUs)
        if (filePtsMapper.isDroppedNegative) {
            // Пакет раньше начала файла: в контейнер не идёт, но в журнал попадает (раньше исчезал молча).
            packetJournal.noteDroppedNegativePtsLocked(trackCode, rawPtsUs, size, keyFrame)
            return
        }
        val relativePtsUs = filePtsMapper.filePtsUs
        val outInfo = MediaCodec.BufferInfo().apply {
            set(0, size, relativePtsUs, flags)
        }
        val track = if (isVideo) videoTrackIndex else audioTrackIndex
        val writeStartNs = muxerTelemetry.now()
        muxer.writeSampleData(track, data, outInfo)
        // Только после успешной записи: пакет, на котором муксер упал, «записанным» не считается.
        muxerTelemetry.writtenLocked(
            isVideo = isVideo, writeStartNs = writeStartNs, trackCode = trackCode, rawPtsUs = rawPtsUs,
            filePtsUs = relativePtsUs, forcedStepUs = filePtsMapper.forcedStepUs, sizeBytes = size, keyFrame = keyFrame,
            lockWaitNs = lockWaitNs, bufferedBeforeStart = bufferedBeforeStart,
        )
        totalBytesWritten.addAndGet(size.toLong())
        if (isVideo) {
            encodedVideoFrames += 1
            encodedVideoBytes += size
            if (keyFrame) videoKeyFrames += 1
            if (videoFirstPtsUs == null) videoFirstPtsUs = relativePtsUs
            videoLastPtsUs = relativePtsUs
            videoRawPtsUs.add(rawPtsUs)
        } else {
            encodedAudioFrames += 1
            encodedAudioBytes += size
            if (audioFirstPtsUs == null) audioFirstPtsUs = relativePtsUs
            audioLastPtsUs = relativePtsUs
        }
    }

    private fun releaseResources(stopMuxer: Boolean) {
        try {
            audioRecord?.stop()
        } catch (_: Throwable) {}
        try {
            audioRecord?.release()
        } catch (_: Throwable) {}
        try {
            audioCodec?.stop()
        } catch (_: Throwable) {}
        try {
            audioCodec?.release()
        } catch (_: Throwable) {}
        try {
            videoCodec.stop()
        } catch (_: Throwable) {}
        try {
            videoCodec.release()
        } catch (_: Throwable) {}
        try {
            inputSurface.release()
        } catch (_: Throwable) {}
        synchronized(muxerLock) {
            if (stopMuxer && muxerStarted) {
                try {
                    muxer.stop()
                } catch (error: Throwable) {
                    recordFailure(classifyError(error), error)
                }
            }
            try {
                muxer.release()
            } catch (_: Throwable) {}
        }
        try {
            pfd?.close()
        } catch (_: Throwable) {}
    }

    private fun classifyError(error: Throwable): String {
        if (SafStorageBridge.isDisconnectIoError(error)) {
            return "USB_DISCONNECTED"
        }
        val msg = error.message ?: error.toString()
        return if (msg.contains("ENOSPC", ignoreCase = true) || msg.contains("No space", ignoreCase = true)) {
            "STORAGE_FULL"
        } else {
            "ENCODER_FAILED_MID_STREAM"
        }
    }

    private fun recordFailure(kind: String, error: Throwable) {
        runtimeFailure.compareAndSet(null, "$kind:${error.message ?: error}")
    }

    private fun statsJson(finalSize: Long): String = synchronized(muxerLock) {
        val rawPtsArray = JSONArray()
        for (pts in videoRawPtsUs) rawPtsArray.put(pts)
        JSONObject()
            .put("media_uri", (pendingUri ?: safDocUri)?.toString() ?: JSONObject.NULL)
            .put("file_path", outputFile?.absolutePath ?: JSONObject.NULL)
            .put("encoded_video_frames", encodedVideoFrames)
            .put("encoded_video_bytes", encodedVideoBytes)
            .put("video_key_frames", videoKeyFrames)
            .put("video_first_pts_us", videoFirstPtsUs ?: JSONObject.NULL)
            .put("video_last_pts_us", videoLastPtsUs ?: JSONObject.NULL)
            .put("video_raw_pts_us", rawPtsArray)
            .put("encoded_audio_frames", encodedAudioFrames)
            .put("encoded_audio_bytes", encodedAudioBytes)
            .put("audio_first_pts_us", audioFirstPtsUs ?: JSONObject.NULL)
            .put("audio_last_pts_us", audioLastPtsUs ?: JSONObject.NULL)
            .put("audio_timestamps_available", audioTimestampsAvailable)
            .put("audio_timestamps_unavailable", audioTimestampsUnavailable)
            .put("origin_boottime_ns", originBoottimeUs?.let { it * 1_000L } ?: JSONObject.NULL)
            .put("reached_eos", reachedVideoEos)
            .put("file_size_bytes", finalSize)
            .toString()
    }

    private companion object {
        /** Тег журнала: одну итоговую строку замера слива вытаскивают `adb logcat -d -s FastiEncoderDrain`. */
        private const val LOG_TAG = "FastiEncoderDrain"
        private const val DEQUEUE_TIMEOUT_US = 10_000L
        private const val AAC_ENCODER_PRIMING_SAMPLES = 1600L
    }
}
