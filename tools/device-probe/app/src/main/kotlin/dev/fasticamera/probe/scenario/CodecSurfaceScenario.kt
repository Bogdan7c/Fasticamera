package dev.fasticamera.probe.scenario

import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import dev.fasticamera.probe.NativeBridge
import dev.fasticamera.probe.NativeJson
import dev.fasticamera.probe.camera.FrameTimingStats
import dev.fasticamera.probe.platform.ThermalSnapshot
import dev.fasticamera.probe.video.AcEscctTagStrategy
import dev.fasticamera.probe.video.CodecColorMode
import dev.fasticamera.probe.video.CodecPattern
import dev.fasticamera.probe.video.CodecProbeSupport
import org.json.JSONObject
import java.io.File
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * C8/V5/VD5/VD6/VD7/VD8: прямая подача кадров из Vulkan в входную Surface видеокодера
 * (HEVC SDR8/HLG10/PQ10/ACEScct10 и AVC SDR8) с проверкой потолков битрейта, 24/50/60 fps
 * и опциональным муксингом в MP4 для независимой проверки через `ffprobe`.
 */
class CodecSurfaceScenario : ProbeScenario {

    override fun run(context: ScenarioContext) {
        val args = context.args
        val codecName = args.string("codec") ?: DEFAULT_CODEC
        val mimeType = CodecProbeSupport.mimeTypeForCodec(codecName)
        val width = args.int("width", DEFAULT_WIDTH)
        val height = args.int("height", DEFAULT_HEIGHT)
        val fps = args.int("fps", DEFAULT_FPS)
        val frames = args.int("frames", DEFAULT_FRAMES)
        val bitrate = args.int("bitrate", DEFAULT_BITRATE)
        val operatingRate = args.int("operating_rate", fps)
        val priority = args.int("priority", 0)
        val iFrameInterval = args.int("i_frame_interval", 1)
        val colorMode = args.string("color_mode")?.let(CodecColorMode::fromWire)
            ?: if (args.string("ten_bit") == "0") CodecColorMode.SDR8 else CodecColorMode.HLG10
        val pattern = CodecPattern.fromWire(args.string("pattern") ?: CodecPattern.SOLID.wireName)
        val colorRange = if (args.string("color_range")?.lowercase() == "full") {
            MediaFormat.COLOR_RANGE_FULL
        } else {
            MediaFormat.COLOR_RANGE_LIMITED
        }
        val acescctTags = AcEscctTagStrategy.fromWire(args.string("color_tags") ?: AcEscctTagStrategy.UNSPECIFIED.wireName)
        val muxToMp4 = args.int("mux", 0) == 1

        context.log.result("codec_capabilities", CodecProbeSupport.inspectCodecCapabilities(codecName, mimeType))
        val format = encoderFormat(
            mimeType = mimeType,
            width = width,
            height = height,
            fps = fps,
            operatingRate = operatingRate,
            priority = priority,
            iFrameInterval = iFrameInterval,
            bitrate = bitrate,
            colorMode = colorMode,
            colorRange = colorRange,
            acescctTags = acescctTags,
        )
        context.log.event(
            "encoder_format",
            JSONObject()
                .put("codec", codecName)
                .put("mime", mimeType)
                .put("color_mode", colorMode.wireName)
                .put("pattern", pattern.wireName)
                .put("format", format.toString()),
        )

        val thermalBefore = ThermalSnapshot.capture(context.appContext)
        val muxFile = if (muxToMp4) {
            File(File(context.appContext.filesDir, "video_recon"), "${context.runId}_${codecName}_$colorMode.mp4").apply {
                parentFile?.mkdirs()
            }
        } else {
            null
        }
        val muxer = muxFile?.let { MediaMuxer(it.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4) }

        val codec = MediaCodec.createByCodecName(codecName)
        val drainExecutor = Executors.newSingleThreadExecutor()
        try {
            codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
            val surface = codec.createInputSurface()
            codec.start()
            val drain = drainExecutor.submit<JSONObject> { drainEncoder(codec, muxer) }
            val renderJson = NativeJson.call {
                NativeBridge.codecSurfaceRenderTestEx(
                    surface,
                    width,
                    height,
                    frames,
                    NANOS_PER_SECOND / fps,
                    colorMode.tenBit,
                    pattern.nativeCode,
                    colorMode.colorSpacePrefCode,
                )
            }
            context.log.result("vulkan_render", renderJson)
            codec.signalEndOfInputStream()
            val encoded = drain.get(DRAIN_TIMEOUT_S, TimeUnit.SECONDS)
            val thermalAfter = ThermalSnapshot.capture(context.appContext)
            encoded.put("output_format", codec.outputFormat.toString())
            encoded.put("requested_bitrate_mbps", bitrate / 1_000_000.0)
            encoded.put("thermal_before", thermalBefore)
            encoded.put("thermal_after", thermalAfter)
            encoded.put("muxed_file", muxFile?.let { "video_recon/${it.name}" } ?: JSONObject.NULL)
            encoded.put("muxed_bytes", muxFile?.length() ?: JSONObject.NULL)
            context.log.result("encoder_output", encoded)
            surface.release()
        } finally {
            drainExecutor.shutdownNow()
            runCatching { codec.stop() }
            runCatching { codec.release() }
            runCatching { muxer?.release() }
        }
    }

    private fun encoderFormat(
        mimeType: String,
        width: Int,
        height: Int,
        fps: Int,
        operatingRate: Int,
        priority: Int,
        iFrameInterval: Int,
        bitrate: Int,
        colorMode: CodecColorMode,
        colorRange: Int,
        acescctTags: AcEscctTagStrategy,
    ): MediaFormat = MediaFormat.createVideoFormat(mimeType, width, height).apply {
        setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
        setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
        setInteger(MediaFormat.KEY_FRAME_RATE, fps)
        setInteger(MediaFormat.KEY_OPERATING_RATE, operatingRate)
        setInteger(MediaFormat.KEY_PRIORITY, priority)
        setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, iFrameInterval)
        if (mimeType == MediaFormat.MIMETYPE_VIDEO_AVC) {
            setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileHigh)
            setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
            setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
            setInteger(MediaFormat.KEY_COLOR_RANGE, colorRange)
            return@apply
        }
        when (colorMode) {
            CodecColorMode.SDR8 -> {
                setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
                setInteger(MediaFormat.KEY_COLOR_RANGE, colorRange)
            }
            CodecColorMode.HLG10 -> {
                setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_HLG)
                setInteger(MediaFormat.KEY_COLOR_RANGE, colorRange)
                setFeatureEnabled(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing, true)
            }
            CodecColorMode.PQ10 -> {
                setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
                setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_ST2084)
                setInteger(MediaFormat.KEY_COLOR_RANGE, colorRange)
                setByteBuffer(MediaFormat.KEY_HDR_STATIC_INFO, ByteBuffer.wrap(CodecProbeSupport.buildBt2020HdrStaticInfo()))
                setFeatureEnabled(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing, true)
            }
            CodecColorMode.ACESCCT10 -> {
                setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
                setInteger(MediaFormat.KEY_COLOR_RANGE, colorRange)
                when (acescctTags) {
                    AcEscctTagStrategy.UNSPECIFIED -> {
                        setInteger(MediaFormat.KEY_COLOR_STANDARD, 0)
                        setInteger(MediaFormat.KEY_COLOR_TRANSFER, 0)
                    }
                    AcEscctTagStrategy.BT2020_UNSPECIFIED -> {
                        setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                        setInteger(MediaFormat.KEY_COLOR_TRANSFER, 0)
                    }
                    AcEscctTagStrategy.OMIT -> Unit
                }
            }
        }
    }

    /** Вычитывает выход кодера до EOS (и пишет в [MediaMuxer], если включён `mux=1`). */
    private fun drainEncoder(codec: MediaCodec, muxer: MediaMuxer?): JSONObject {
        val info = MediaCodec.BufferInfo()
        val presentationTimesNs = ArrayList<Long>()
        var totalBytes = 0L
        var configFrames = 0
        var keyFrames = 0
        var trackIndex = -1
        var muxerStarted = false
        val startedNs = System.nanoTime()
        while (System.nanoTime() - startedNs < TimeUnit.SECONDS.toNanos(DRAIN_TIMEOUT_S)) {
            val index = codec.dequeueOutputBuffer(info, DEQUEUE_TIMEOUT_US)
            if (index == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                if (muxer != null && !muxerStarted) {
                    trackIndex = muxer.addTrack(codec.outputFormat)
                    muxer.start()
                    muxerStarted = true
                }
                continue
            }
            if (index < 0) continue
            val isConfig = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
            if (isConfig) {
                configFrames += 1
            } else if (info.size > 0) {
                presentationTimesNs += info.presentationTimeUs * NANOS_PER_MICRO
                totalBytes += info.size
                if (info.flags and MediaCodec.BUFFER_FLAG_KEY_FRAME != 0) keyFrames += 1
                if (muxer != null && muxerStarted && trackIndex >= 0) {
                    val outBuf = codec.getOutputBuffer(index)
                    if (outBuf != null) {
                        outBuf.position(info.offset)
                        outBuf.limit(info.offset + info.size)
                        muxer.writeSampleData(trackIndex, outBuf, info)
                    }
                }
            }
            codec.releaseOutputBuffer(index, false)
            if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) {
                if (muxerStarted) runCatching { muxer?.stop() }
                return encodedSummary(presentationTimesNs, totalBytes, configFrames, keyFrames, reachedEos = true)
            }
        }
        if (muxerStarted) runCatching { muxer?.stop() }
        return encodedSummary(presentationTimesNs, totalBytes, configFrames, keyFrames, reachedEos = false)
    }

    private fun encodedSummary(pts: List<Long>, bytes: Long, configFrames: Int, keyFrames: Int, reachedEos: Boolean): JSONObject {
        val timing = FrameTimingStats.compute(pts)
        val spanNs = if (pts.size >= 2) (pts.last() - pts.first()).coerceAtLeast(1L) else 0L
        val actualBitrateMbps = if (spanNs > 0) (bytes * 8.0) / (spanNs / 1e9) / 1_000_000.0 else 0.0
        return JSONObject()
            .put("encoded_frames", pts.size)
            .put("encoded_bytes", bytes)
            .put("actual_bitrate_mbps", actualBitrateMbps)
            .put("config_frames", configFrames)
            .put("key_frames", keyFrames)
            .put("reached_eos", reachedEos)
            .put("pts_timing", timing.toJson())
    }

    private companion object {
        const val DEFAULT_CODEC = "c2.qti.hevc.encoder.hdr"
        const val DEFAULT_WIDTH = 3840
        const val DEFAULT_HEIGHT = 2160
        const val DEFAULT_FPS = 60
        const val DEFAULT_FRAMES = 300
        const val DEFAULT_BITRATE = 100_000_000
        const val NANOS_PER_SECOND = 1_000_000_000L
        const val NANOS_PER_MICRO = 1_000L
        const val DEQUEUE_TIMEOUT_US = 10_000L
        const val DRAIN_TIMEOUT_S = 60L
    }
}
