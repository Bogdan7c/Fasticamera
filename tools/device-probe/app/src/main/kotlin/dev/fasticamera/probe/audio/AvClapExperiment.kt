package dev.fasticamera.probe.audio

import android.content.Context
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.CaptureResult
import android.hardware.camera2.TotalCaptureResult
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.AudioFormat
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import android.media.MediaRecorder
import android.os.Handler
import android.util.Range
import android.view.Surface
import dev.fasticamera.probe.NativeBridge
import dev.fasticamera.probe.NativeJson
import dev.fasticamera.probe.camera.CameraSessionRunner
import org.json.JSONObject
import java.io.BufferedWriter
import java.io.File
import java.io.FileWriter
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * Эксперимент 4 (A/V-синхрон хлопками):
 * снимает 60 fps видео 1280×720 напрямую через `MediaCodec` (`c2.qti.avc.encoder`) в `video.mp4`
 * с записью точного `SENSOR_TIMESTAMP` (CLOCK_BOOTTIME) каждого кадра в `frames.jsonl`,
 * и параллельно пишет 48 кГц PCM выбранным аудиобэкендом (`camcorder`, `audiorecord_unprocessed`,
 * `aaudio_unprocessed`) с фиксацией `CLOCK_BOOTTIME` якоря в `audio_anchor.json`.
 */
class AvClapExperiment(
    private val appContext: Context,
    private val runner: CameraSessionRunner,
    private val cameraHandler: Handler,
    private val runId: String,
) {
    fun run(backend: String, seconds: Int, channels: Int): JSONObject {
        val outDir = File(File(appContext.filesDir, "video_recon"), "${runId}_clap_$backend").apply { mkdirs() }
        val videoFile = File(outDir, "video.mp4")
        val pcmFile = File(outDir, "audio.pcm")
        val framesFile = File(outDir, "frames.jsonl")
        val sensorFramesFile = File(outDir, "sensor_frames.jsonl")
        val anchorFile = File(outDir, "audio_anchor.json")

        val codec = MediaCodec.createByCodecName("c2.qti.avc.encoder")
        val format = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_AVC, WIDTH, HEIGHT).apply {
            setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
            setInteger(MediaFormat.KEY_BIT_RATE, BITRATE_BPS)
            setInteger(MediaFormat.KEY_FRAME_RATE, FPS)
            setInteger(MediaFormat.KEY_OPERATING_RATE, FPS)
            setInteger(MediaFormat.KEY_PRIORITY, 0)
            setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
        }
        codec.configure(format, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
        val inputSurface = codec.createInputSurface()
        val muxer = MediaMuxer(videoFile.absolutePath, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
        codec.start()

        val framesWriter = BufferedWriter(FileWriter(framesFile))
        val sensorFramesWriter = BufferedWriter(FileWriter(sensorFramesFile))
        val sensorFrameCount = java.util.concurrent.atomic.AtomicInteger(0)
        val drainExec = Executors.newFixedThreadPool(2)
        val durationMs = seconds * 1_000

        val audioFuture = drainExec.submit<JSONObject> {
            when (backend) {
                "camcorder" -> AudioCapabilitiesProbe.probeAudioRecord(
                    MediaRecorder.AudioSource.CAMCORDER, SAMPLE_RATE, channels, AudioFormat.ENCODING_PCM_16BIT, durationMs, pcmFile,
                )
                "audiorecord_unprocessed" -> AudioCapabilitiesProbe.probeAudioRecord(
                    MediaRecorder.AudioSource.UNPROCESSED, SAMPLE_RATE, channels, AudioFormat.ENCODING_PCM_16BIT, durationMs, pcmFile,
                )
                "aaudio_unprocessed" -> NativeJson.call {
                    NativeBridge.aaudioProbe(
                        SAMPLE_RATE,
                        channels,
                        AudioCapabilitiesProbe.AAUDIO_FORMAT_PCM_I16,
                        AudioCapabilitiesProbe.AAUDIO_PRESET_UNPROCESSED,
                        AudioCapabilitiesProbe.AAUDIO_PERF_NONE,
                        0,
                        durationMs,
                        pcmFile.absolutePath,
                    )
                }
                else -> throw IllegalArgumentException("неизвестный backend '$backend'")
            }
        }

        val videoDrainFuture = drainExec.submit<Int> {
            val info = MediaCodec.BufferInfo()
            var trackIndex = -1
            var muxerStarted = false
            var writtenFrames = 0
            while (true) {
                val idx = codec.dequeueOutputBuffer(info, 10_000L)
                if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    trackIndex = muxer.addTrack(codec.outputFormat)
                    muxer.start()
                    muxerStarted = true
                    continue
                }
                if (idx < 0) continue
                val isConfig = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                if (!isConfig && info.size > 0 && muxerStarted && trackIndex >= 0) {
                    val outBuf = codec.getOutputBuffer(idx)
                    if (outBuf != null) {
                        outBuf.position(info.offset)
                        outBuf.limit(info.offset + info.size)
                        muxer.writeSampleData(trackIndex, outBuf, info)
                        framesWriter.write("{\"idx\":$writtenFrames,\"pts_us\":${info.presentationTimeUs}}\n")
                        writtenFrames++
                    }
                }
                codec.releaseOutputBuffer(idx, false)
                if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
            }
            if (muxerStarted) runCatching { muxer.stop() }
            writtenFrames
        }

        var device: CameraDevice? = null
        var session: CameraCaptureSession? = null
        var encodedFrames = 0
        try {
            val opened = runner.open("2", 5_000L)
            check(opened is CameraSessionRunner.OpenOutcome.Opened) { "open failed: ${opened.toJson()}" }
            device = opened.device
            val configured = runner.createSession(
                opened.device,
                listOf(OutputConfiguration(inputSurface)),
                SessionConfiguration.SESSION_REGULAR,
                null,
                5_000L,
            )
            check(configured is CameraSessionRunner.SessionOutcome.Configured) { "session failed: ${configured.toJson()}" }
            session = configured.session
            val req = opened.device.createCaptureRequest(CameraDevice.TEMPLATE_RECORD).apply {
                addTarget(inputSurface)
                set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, Range(FPS, FPS))
            }.build()
            configured.session.setRepeatingRequest(
                req,
                object : CameraCaptureSession.CaptureCallback() {
                    override fun onCaptureCompleted(s: CameraCaptureSession, r: CaptureRequest, res: TotalCaptureResult) {
                        val ts = res.get(CaptureResult.SENSOR_TIMESTAMP) ?: return
                        val idx = sensorFrameCount.getAndIncrement()
                        synchronized(sensorFramesWriter) {
                            sensorFramesWriter.write("{\"idx\":$idx,\"sensor_ts_ns\":$ts,\"frame_num\":${res.frameNumber}}\n")
                        }
                    }
                },
                cameraHandler,
            )
            Thread.sleep(durationMs.toLong())
        } finally {
            runCatching { session?.stopRepeating() }
            runCatching { session?.close() }
            runCatching { device?.close() }
            runCatching { codec.signalEndOfInputStream() }
            encodedFrames = runCatching { videoDrainFuture.get(10, TimeUnit.SECONDS) }.getOrDefault(0)
            runCatching { codec.stop() }
            runCatching { codec.release() }
            runCatching { inputSurface.release() }
            runCatching { muxer.release() }
            runCatching { framesWriter.close() }
            runCatching { sensorFramesWriter.close() }
        }

        val audioReport = audioFuture.get(15, TimeUnit.SECONDS)
        drainExec.shutdownNow()
        val anchorPayload = JSONObject()
            .put("backend", backend)
            .put("sample_rate", SAMPLE_RATE)
            .put("channels", channels)
            .put("encoded_video_frames", encodedFrames)
            .put("audio", audioReport)
        anchorFile.writeText(anchorPayload.toString(2))
        return JSONObject()
            .put("out_dir", "video_recon/${outDir.name}")
            .put("backend", backend)
            .put("encoded_video_frames", encodedFrames)
            .put("video_bytes", videoFile.length())
            .put("pcm_bytes", pcmFile.length())
            .put("audio", audioReport)
    }

    private companion object {
        const val WIDTH = 1280
        const val HEIGHT = 720
        const val FPS = 60
        const val BITRATE_BPS = 8_000_000
        const val SAMPLE_RATE = 48_000
    }
}
