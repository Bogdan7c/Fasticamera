package dev.fasticamera

import android.annotation.SuppressLint
import android.content.ContentValues
import android.content.Context
import android.content.pm.PackageManager
import android.media.AudioFormat
import android.media.AudioRecord
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import android.media.MediaRecorder
import android.net.Uri
import android.os.ParcelFileDescriptor
import android.provider.MediaStore
import android.util.Log
import android.view.Surface
import java.io.File

/**
 * Продуктовый мост видеозаписи `MediaCodec` + `MediaMuxer` (`android-shell::android::video_recorder`).
 *
 * Поддерживает `HEVC` (`c2.qti.hevc.encoder` SDR8 / `c2.qti.hevc.encoder.hdr` HLG10, PQ10, ACEScct10) и `H.264`
 * (`c2.qti.avc.encoder` SDR8) для `720p/1080p/4K × 24/30/50/60`, `Pause / Resume` с единым
 * сдвигом `CLOCK_BOOTTIME` и запись в `MediaStore.Video.Media`, по прямому пути или на `SAF / USB OTG`.
 */
class VideoMediaCodecBridge(
    private val context: Context,
    private val safStorage: SafStorageBridge = SafStorageBridge(context),
) {

    /**
     * Уровень журнала пакетов по коду от Rust. Неизвестный код (рассинхрон версий) не должен ронять запись: журнал
     * только наблюдает, поэтому уровень «выключен» и строка в логе.
     */
    private fun packetJournalLevelOf(code: Int): PacketJournalLevel =
        PacketJournalLevel.fromWireOrNull(code) ?: run {
            Log.w(LOG_TAG, "неизвестный уровень журнала пакетов $code: журнал пакетов выключен")
            PacketJournalLevel.OFF
        }

    /** Замер слива для пути `.mov`/`.mp4` нашим муксером: только на уровне «пакеты и времена», иначе `null` (замера нет). */
    private fun movDrainTelemetry(packetJournalCode: Int, journalBackendCode: Int): VideoDrainTelemetry? {
        if (!packetJournalLevelOf(packetJournalCode).writesTiming) return null
        return VideoDrainTelemetry(
            EncoderDrainTiming(),
            EncoderOutputJournal.enabled(NativeEncoderOutputSink, journalBackendCode, EncoderOutputWire.WRITE_MODE_DECOUPLED),
            SystemPacketClocks,
        )
    }

    fun hasAudioPermission(): Boolean =
        context.checkSelfPermission(android.Manifest.permission.RECORD_AUDIO) ==
            PackageManager.PERMISSION_GRANTED

    private fun resolveOutputFile(filePath: String): File {
        val raw = File(filePath)
        if (raw.isAbsolute) return raw
        val base = context.getExternalFilesDir(null) ?: context.filesDir
        return File(base, filePath)
    }

    fun availableSpaceBytes(
        targetMode: Int,
        filePath: String,
        safTreeUri: String,
        safRemovableUsb: Boolean,
    ): Long = safStorage.querySpaceForTarget(targetMode, filePath, safTreeUri, safRemovableUsb, ::resolveOutputFile)

    fun openMov(
        targetMode: Int,
        displayName: String,
        relativePath: String,
        filePath: String,
        safTreeUri: String,
        safMimeType: String,
        safRemovableUsb: Boolean,
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        codecName: String,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
        enableAacAudio: Boolean,
        audioSampleRate: Int,
        audioChannels: Int,
        audioBitrateBps: Int,
        // Уровень журнала пакетов (`PacketJournalLevel.wireCode`) и чей это путь записи (`EncoderOutputWire.BACKEND_*`):
        // оба решает Rust, оба стоят перед хвостом переключателей кодера (порядок сторожит test_jni_signatures.py).
        packetJournalCode: Int,
        journalBackendCode: Int,
        maxBFrames: Int,
        operatingRateFps: Int,
    ): MovVideoEncoderSession = MovVideoEncoderSession.open(
        context = context,
        safStorage = safStorage,
        targetMode = targetMode,
        displayName = displayName,
        relativePath = relativePath,
        filePath = filePath,
        safTreeUri = safTreeUri,
        safMimeType = safMimeType,
        safRemovableUsb = safRemovableUsb,
        width = width,
        height = height,
        fps = fps,
        bitrateBps = bitrateBps,
        iFrameIntervalS = iFrameIntervalS,
        codecName = codecName,
        useHevc = useHevc,
        colorModeCode = colorModeCode,
        hdrPeakNits = hdrPeakNits,
        enableAacAudio = enableAacAudio,
        audioSampleRate = audioSampleRate,
        audioChannels = audioChannels,
        audioBitrateBps = audioBitrateBps,
        drainTelemetry = movDrainTelemetry(packetJournalCode, journalBackendCode),
        maxBFrames = maxBFrames,
        operatingRateFps = operatingRateFps,
    )

    fun open(
        targetMode: Int,
        displayName: String,
        relativePath: String,
        filePath: String,
        safTreeUri: String,
        safMimeType: String,
        safRemovableUsb: Boolean,
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        orientationHintDegrees: Int,
        codecName: String,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
        audioMode: Int,
        audioSampleRate: Int,
        audioChannels: Int,
        audioBitrateBps: Int,
        initialMuteMs: Int,
        // Уровень журнала пакетов «чёрный ящик» (`VideoRecorderSpec.packet_journal`, `PacketJournalLevel.wireCode`):
        // 0 выключен — ни одного нативного вызова. Стоит перед хвостом переключателей кодера: последним всегда идёт
        // `operatingRateFps` (сторожит test_jni_signatures.py).
        packetJournalCode: Int,
        maxBFrames: Int,
        muxerWriteCode: Int,
        operatingRateFps: Int,
    ): ProductVideoSession {
        // Переключатели замера кодера (по умолчанию — поведение приложения: B-кадры не заказываются, запись inline).
        val encoderExperiment = EncoderExperiment.fromWire(maxBFrames, muxerWriteCode)
        val availableBytes = availableSpaceBytes(targetMode, filePath, safTreeUri, safRemovableUsb)
        if (availableBytes < MIN_FREE_SPACE_BYTES) {
            throw StorageFullException("мало свободного места: ${availableBytes / (1024 * 1024)} МиБ")
        }
        val audioEnabled = audioMode != AUDIO_MODE_DISABLED
        val useInternalAudioRecord = audioMode == AUDIO_MODE_INTERNAL_RECORD
        if (useInternalAudioRecord && !hasAudioPermission()) {
            throw AudioPermissionMissingException("нет разрешения RECORD_AUDIO")
        }

        var videoCodec: MediaCodec? = null
        var audioCodec: MediaCodec? = null
        var audioRecord: AudioRecord? = null
        var muxer: MediaMuxer? = null
        var surface: Surface? = null
        var pendingUri: Uri? = null
        var safDocUri: Uri? = null
        var pfd: ParcelFileDescriptor? = null
        var outFile: File? = null

        try {
            val vCodec = MediaCodec.createByCodecName(codecName)
            videoCodec = vCodec
            val vFormat = buildVideoFormat(
                width,
                height,
                fps,
                bitrateBps,
                iFrameIntervalS,
                useHevc,
                colorModeCode,
                hdrPeakNits,
                operatingRateFps,
                encoderExperiment,
            )
            vCodec.configure(vFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val inputSurface = vCodec.createInputSurface()
            surface = inputSurface
            vCodec.start()

            if (audioEnabled) {
                val recordBufSize = maxOf(
                    AudioRecord.getMinBufferSize(
                        audioSampleRate,
                        if (audioChannels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO,
                        AudioFormat.ENCODING_PCM_16BIT,
                    ).coerceAtLeast(1) * 4,
                    MIN_AUDIO_BUFFER_BYTES,
                )
                if (useInternalAudioRecord) {
                    val channelMask = if (audioChannels <= 1) AudioFormat.CHANNEL_IN_MONO else AudioFormat.CHANNEL_IN_STEREO
                    val minBuf = AudioRecord.getMinBufferSize(audioSampleRate, channelMask, AudioFormat.ENCODING_PCM_16BIT)
                    if (minBuf <= 0) {
                        throw AudioInitException("AudioRecord.getMinBufferSize вернул $minBuf")
                    }
                    @SuppressLint("MissingPermission")
                    val rec = AudioRecord(
                        MediaRecorder.AudioSource.CAMCORDER,
                        audioSampleRate,
                        channelMask,
                        AudioFormat.ENCODING_PCM_16BIT,
                        recordBufSize,
                    )
                    if (rec.state != AudioRecord.STATE_INITIALIZED) {
                        rec.release()
                        throw AudioInitException("AudioRecord не инициализирован (state=${rec.state})")
                    }
                    audioRecord = rec
                }

                val aCodec = MediaCodec.createEncoderByType(MediaFormat.MIMETYPE_AUDIO_AAC)
                audioCodec = aCodec
                val aFormat = MediaFormat.createAudioFormat(MediaFormat.MIMETYPE_AUDIO_AAC, audioSampleRate, audioChannels).apply {
                    setInteger(MediaFormat.KEY_AAC_PROFILE, MediaCodecInfo.CodecProfileLevel.AACObjectLC)
                    setInteger(MediaFormat.KEY_BIT_RATE, audioBitrateBps)
                    setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, recordBufSize)
                }
                aCodec.configure(aFormat, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                aCodec.start()
                audioRecord?.startRecording()
            }

            val m = when (targetMode) {
                SafStorageBridge.TARGET_MODE_MEDIA_STORE -> {
                    val values = ContentValues().apply {
                        put(MediaStore.Video.Media.DISPLAY_NAME, displayName)
                        put(MediaStore.Video.Media.MIME_TYPE, safMimeType.ifBlank { "video/mp4" })
                        put(MediaStore.Video.Media.RELATIVE_PATH, relativePath)
                        put(MediaStore.Video.Media.DATE_TAKEN, System.currentTimeMillis())
                        put(MediaStore.Video.Media.IS_PENDING, 1)
                    }
                    val collection = MediaStore.Video.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY)
                    val inserted = context.contentResolver.insert(collection, values)
                        ?: throw IllegalStateException("MediaStore.insert(video) вернул null для $displayName")
                    pendingUri = inserted
                    val openedPfd = context.contentResolver.openFileDescriptor(inserted, "rw")
                        ?: throw IllegalStateException("openFileDescriptor(rw) вернул null для $inserted")
                    pfd = openedPfd
                    MediaMuxer(openedPfd.fileDescriptor, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
                }
                SafStorageBridge.TARGET_MODE_SAF_TREE -> {
                    val opened = safStorage.openSafDocumentForWrite(
                        safTreeUri,
                        displayName,
                        safMimeType.ifBlank { "video/mp4" },
                        safRemovableUsb,
                    )
                    safDocUri = opened.docUri
                    pfd = opened.pfd
                    MediaMuxer(opened.pfd.fileDescriptor, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
                }
                else -> {
                    val targetFile = resolveOutputFile(filePath)
                    targetFile.parentFile?.mkdirs()
                    outFile = targetFile
                    MediaMuxer(targetFile.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
                }
            }
            m.setOrientationHint(orientationHintDegrees)
            muxer = m

            return ProductVideoSession(
                context = context,
                safStorage = safStorage,
                pendingUri = pendingUri,
                safDocUri = safDocUri,
                pfd = pfd,
                outputFile = outFile,
                videoCodec = vCodec,
                inputSurface = inputSurface,
                audioRecord = audioRecord,
                audioCodec = audioCodec,
                audioSampleRate = audioSampleRate,
                audioChannels = audioChannels,
                initialMuteMs = initialMuteMs,
                muxer = m,
                encoderExperiment = encoderExperiment,
                journaling = PacketJournalSetup.forLevel(
                    level = packetJournalLevelOf(packetJournalCode),
                    packetSink = NativeMuxerPacketSink,
                    encoderOutputSink = NativeEncoderOutputSink,
                    backendCode = EncoderOutputWire.BACKEND_SYSTEM_MP4,
                    writeModeCode = when (encoderExperiment.muxerWriteMode) {
                        MuxerWriteMode.DECOUPLED -> EncoderOutputWire.WRITE_MODE_DECOUPLED
                        MuxerWriteMode.INLINE -> EncoderOutputWire.WRITE_MODE_INLINE
                    },
                ),
            )
        } catch (error: Throwable) {
            closeSuppressingInto(error) { audioRecord?.stop(); audioRecord?.release() }
            closeSuppressingInto(error) { audioCodec?.stop(); audioCodec?.release() }
            closeSuppressingInto(error) { videoCodec?.stop(); videoCodec?.release() }
            closeSuppressingInto(error) { surface?.release() }
            closeSuppressingInto(error) { muxer?.release() }
            closeSuppressingInto(error) { pfd?.close() }
            if (pendingUri != null) {
                closeSuppressingInto(error) { context.contentResolver.delete(pendingUri, null, null) }
            }
            safStorage.deleteSafDocumentQuietly(safDocUri)
            outFile?.delete()
            throw error
        }
    }

    private fun buildVideoFormat(
        width: Int,
        height: Int,
        fps: Int,
        bitrateBps: Int,
        iFrameIntervalS: Int,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
        operatingRateFps: Int,
        encoderExperiment: EncoderExperiment,
    ): MediaFormat {
        val mime = if (useHevc) MediaFormat.MIMETYPE_VIDEO_HEVC else MediaFormat.MIMETYPE_VIDEO_AVC
        return MediaFormat.createVideoFormat(mime, width, height).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, bitrateBps)
            setInteger(MediaFormat.KEY_FRAME_RATE, fps)
            // Рабочая частота — отдельное число от частоты файла: запас задаёт запуск (по умолчанию равна `fps`).
            setInteger(MediaFormat.KEY_OPERATING_RATE, operatingRateFps)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameIntervalS)
            VideoHdrMetadata.applyVideoColorFormat(this, useHevc, colorModeCode, hdrPeakNits)
            // Ключи, которые заказал запуск для замера (по умолчанию ничего не добавляется).
            encoderExperiment.applyTo(this)
        }
    }

    class StorageFullException(message: String) : RuntimeException(message)
    class AudioInitException(message: String) : RuntimeException(message)
    class AudioPermissionMissingException(message: String) : RuntimeException(message)

    companion object {
        // 1 ГиБ — жёсткий порог автостопа (решение A4), плюс проверка на входе.
        private const val LOG_TAG = "FastiVideoBridge"
        private const val MIN_FREE_SPACE_BYTES = 1_073_741_824L
        private const val MIN_AUDIO_BUFFER_BYTES = 32_768
        const val AUDIO_MODE_DISABLED = 0
        const val AUDIO_MODE_INTERNAL_RECORD = 1
        const val AUDIO_MODE_EXTERNAL_PCM = 2
    }
}
