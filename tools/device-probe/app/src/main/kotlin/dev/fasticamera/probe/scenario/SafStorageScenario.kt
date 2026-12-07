package dev.fasticamera.probe.scenario

import android.content.Context
import android.content.Intent
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.ImageReader
import android.media.MediaCodec
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.media.MediaMuxer
import android.net.Uri
import android.provider.DocumentsContract
import android.system.Os
import dev.fasticamera.probe.NativeBridge
import dev.fasticamera.probe.NativeJson
import dev.fasticamera.probe.camera.CameraSessionRunner
import dev.fasticamera.probe.camera.VendorKeyValue
import dev.fasticamera.probe.camera.dual.LegRecorder
import dev.fasticamera.probe.camera.shading.ShadingMode
import org.json.JSONArray
import org.json.JSONObject
import java.io.FileOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/**
 * Эксперимент 6 (VD15): прямая запись на внешний USB OTG накопитель через SAF (`ACTION_OPEN_DOCUMENT_TREE`
 * и `ParcelFileDescriptor` без промежуточного копирования во внутреннюю память).
 */
class SafStorageScenario : ProbeScenario {

    override fun run(context: ScenarioContext) {
        val args = context.args
        when (val action = args.string("action") ?: "status") {
            "pick" -> runPick(context)
            "status" -> context.log.result("saf_status", inspectSavedTree(context.appContext))
            "bench" -> runBench(context)
            else -> throw IllegalArgumentException("неизвестный action '$action' (pick|status|bench)")
        }
    }

    private fun runPick(context: ScenarioContext) {
        val picker = checkNotNull(context.pickDocumentTree) { "Activity не предоставила мост ACTION_OPEN_DOCUMENT_TREE" }
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).apply {
            addFlags(
                Intent.FLAG_GRANT_READ_URI_PERMISSION or
                    Intent.FLAG_GRANT_WRITE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION or
                    Intent.FLAG_GRANT_PREFIX_URI_PERMISSION,
            )
        }
        val uri = picker(intent)
        if (uri == null) {
            context.log.result("saf_pick", JSONObject().put("ok", false).put("reason", "cancelled_or_null"))
            return
        }
        val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION
        context.appContext.contentResolver.takePersistableUriPermission(uri, flags)
        prefs(context.appContext).edit().putString(KEY_TREE_URI, uri.toString()).commit()
        context.log.result(
            "saf_pick",
            JSONObject()
                .put("ok", true)
                .put("tree_uri", uri.toString())
                .put("status", inspectSavedTree(context.appContext)),
        )
    }

    private fun runBench(context: ScenarioContext) {
        val args = context.args
        val treeUriStr = prefs(context.appContext).getString(KEY_TREE_URI, null)
        if (treeUriStr.isNullOrBlank()) {
            context.log.result("saf_bench", JSONObject().put("ok", false).put("reason", "no_tree_uri"))
            return
        }
        val treeUri = Uri.parse(treeUriStr)
        val resolver = context.appContext.contentResolver
        val parentDocUri = DocumentsContract.buildDocumentUriUsingTree(
            treeUri,
            DocumentsContract.getTreeDocumentId(treeUri),
        )
        val sizeMb = args.int("size_mb", DEFAULT_SIZE_MB)
        val blockKb = args.int("block_kb", DEFAULT_BLOCK_KB)
        val muxSeconds = args.int("mux_seconds", DEFAULT_MUX_SECONDS)
        val bitrate = args.int("bitrate", DEFAULT_BITRATE)
        val withCamera = args.int("with_camera_4k60", 0) == 1
        val keep = args.int("keep", 0) == 1

        val seqReport = benchSequentialWrite(resolver, parentDocUri, context.runId, sizeMb, blockKb, keep)
        val muxReport = benchMediaMuxer(context, resolver, parentDocUri, muxSeconds, bitrate, withCamera, keep)
        context.log.result(
            "saf_bench",
            JSONObject()
                .put("tree_uri", treeUriStr)
                .put("sequential_write", seqReport)
                .put("media_muxer_4k60", muxReport),
        )
    }

    private fun benchSequentialWrite(
        resolver: android.content.ContentResolver,
        parentDocUri: Uri,
        runId: String,
        sizeMb: Int,
        blockKb: Int,
        keep: Boolean,
    ): JSONObject {
        val docUri = try {
            DocumentsContract.createDocument(resolver, parentDocUri, "application/octet-stream", "probe_seq_$runId.bin")
        } catch (err: Exception) {
            return JSONObject().put("ok", false).put("stage", "createDocument").put("error", err.message)
        } ?: return JSONObject().put("ok", false).put("stage", "createDocument_null")

        val blockBytes = blockKb * 1024
        val totalBytes = sizeMb.toLong() * 1024L * 1024L
        val blocks = (totalBytes / blockBytes).toInt().coerceAtLeast(1)
        val buffer = ByteBuffer.allocateDirect(blockBytes)
        for (i in 0 until blockBytes step 4) {
            buffer.putInt(i, i xor 0x5A5A5A5A)
        }
        val blockMs = ArrayList<Double>(blocks)
        var fsyncMs = 0.0
        var statFreeBytes: Long? = null
        var statTotalBytes: Long? = null
        var errorText: String? = null
        val wallStartNs = System.nanoTime()

        try {
            val pfd = resolver.openFileDescriptor(docUri, "rw")
                ?: return JSONObject().put("ok", false).put("stage", "openFileDescriptor_null")
            pfd.use { fdOwner ->
                runCatching {
                    val vfs = Os.fstatvfs(fdOwner.fileDescriptor)
                    statFreeBytes = vfs.f_bavail * vfs.f_frsize
                    statTotalBytes = vfs.f_blocks * vfs.f_frsize
                }
                FileOutputStream(fdOwner.fileDescriptor).channel.use { channel ->
                    repeat(blocks) {
                        buffer.clear()
                        val t0 = System.nanoTime()
                        while (buffer.hasRemaining()) {
                            channel.write(buffer)
                        }
                        blockMs += (System.nanoTime() - t0) / 1_000_000.0
                    }
                    val syncStart = System.nanoTime()
                    channel.force(true)
                    fsyncMs = (System.nanoTime() - syncStart) / 1_000_000.0
                }
            }
        } catch (err: Exception) {
            errorText = "${err.javaClass.simpleName}: ${err.message}"
        } finally {
            if (!keep) {
                runCatching { DocumentsContract.deleteDocument(resolver, docUri) }
            }
        }
        val wallMs = (System.nanoTime() - wallStartNs) / 1_000_000.0
        val sorted = blockMs.sorted()
        val mbPerSec = if (wallMs > 0 && errorText == null) (blocks.toDouble() * blockBytes / (1024.0 * 1024.0)) / (wallMs / 1000.0) else 0.0
        return JSONObject()
            .put("ok", errorText == null)
            .put("error", errorText ?: JSONObject.NULL)
            .put("size_mb", sizeMb)
            .put("block_kb", blockKb)
            .put("wall_ms", wallMs)
            .put("fsync_ms", fsyncMs)
            .put("throughput_mb_s", mbPerSec)
            .put("block_ms_p50", sorted.getOrNull(sorted.size / 2) ?: JSONObject.NULL)
            .put("block_ms_p95", sorted.getOrNull((sorted.size - 1) * 95 / 100) ?: JSONObject.NULL)
            .put("block_ms_max", sorted.lastOrNull() ?: JSONObject.NULL)
            .put("fs_free_bytes", statFreeBytes ?: JSONObject.NULL)
            .put("fs_total_bytes", statTotalBytes ?: JSONObject.NULL)
    }

    private fun benchMediaMuxer(
        context: ScenarioContext,
        resolver: android.content.ContentResolver,
        parentDocUri: Uri,
        seconds: Int,
        bitrate: Int,
        withCamera: Boolean,
        keep: Boolean,
    ): JSONObject {
        val docUri = try {
            DocumentsContract.createDocument(resolver, parentDocUri, "video/mp4", "probe_mux_${context.runId}.mp4")
        } catch (err: Exception) {
            return JSONObject().put("ok", false).put("stage", "createDocument").put("error", err.message)
        } ?: return JSONObject().put("ok", false).put("stage", "createDocument_null")

        val camHandle = if (withCamera) startBackgroundCamera(context) else null
        var camFrames: Int? = null
        var errorText: String? = null
        var fileBytes = 0L
        var encoderOutput: JSONObject? = null
        var vulkanOutput: JSONObject? = null
        val wallStartNs = System.nanoTime()
        try {
            val pfd = resolver.openFileDescriptor(docUri, "rw")
                ?: return JSONObject().put("ok", false).put("stage", "openFileDescriptor_null")
            pfd.use { fdOwner ->
                val muxer = MediaMuxer(fdOwner.fileDescriptor, MediaMuxer.OutputFormat.MUXER_OUTPUT_MPEG_4)
                val codec = MediaCodec.createByCodecName("c2.qti.hevc.encoder.hdr")
                val fmt = MediaFormat.createVideoFormat(MediaFormat.MIMETYPE_VIDEO_HEVC, 3840, 2160).apply {
                    setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatSurface)
                    setInteger(MediaFormat.KEY_BIT_RATE, bitrate)
                    setInteger(MediaFormat.KEY_FRAME_RATE, 60)
                    setInteger(MediaFormat.KEY_OPERATING_RATE, 60)
                    setInteger(MediaFormat.KEY_PRIORITY, 0)
                    setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 1)
                    setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
                    setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                    setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_HLG)
                    setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                }
                val exec = Executors.newSingleThreadExecutor()
                try {
                    codec.configure(fmt, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE)
                    val surface = codec.createInputSurface()
                    codec.start()
                    val drainFuture = exec.submit<JSONObject> {
                        val info = MediaCodec.BufferInfo()
                        var trackIdx = -1
                        var started = false
                        var frames = 0
                        var bytes = 0L
                        while (true) {
                            val idx = codec.dequeueOutputBuffer(info, 10_000L)
                            if (idx == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                                trackIdx = muxer.addTrack(codec.outputFormat)
                                muxer.start()
                                started = true
                                continue
                            }
                            if (idx < 0) continue
                            val isCfg = info.flags and MediaCodec.BUFFER_FLAG_CODEC_CONFIG != 0
                            if (!isCfg && info.size > 0 && started && trackIdx >= 0) {
                                val buf = codec.getOutputBuffer(idx)
                                if (buf != null) {
                                    buf.position(info.offset)
                                    buf.limit(info.offset + info.size)
                                    muxer.writeSampleData(trackIdx, buf, info)
                                    frames++
                                    bytes += info.size
                                }
                            }
                            codec.releaseOutputBuffer(idx, false)
                            if (info.flags and MediaCodec.BUFFER_FLAG_END_OF_STREAM != 0) break
                        }
                        if (started) muxer.stop()
                        JSONObject().put("encoded_frames", frames).put("encoded_bytes", bytes)
                    }
                    vulkanOutput = NativeJson.call {
                        NativeBridge.codecSurfaceRenderTestEx(surface, 3840, 2160, seconds * 60, 16_666_667L, true, 1, 3)
                    }
                    codec.signalEndOfInputStream()
                    encoderOutput = drainFuture.get(30, TimeUnit.SECONDS)
                    surface.release()
                } finally {
                    exec.shutdownNow()
                    runCatching { codec.stop() }
                    runCatching { codec.release() }
                    runCatching { muxer.release() }
                }
                fileBytes = runCatching { Os.fstat(fdOwner.fileDescriptor).st_size }.getOrDefault(0L)
            }
        } catch (err: Exception) {
            errorText = "${err.javaClass.simpleName}: ${err.message}"
        } finally {
            camFrames = camHandle?.closeAndGetFrames()
            if (!keep) {
                runCatching { DocumentsContract.deleteDocument(resolver, docUri) }
            }
        }
        val wallMs = (System.nanoTime() - wallStartNs) / 1_000_000.0
        return JSONObject()
            .put("ok", errorText == null)
            .put("error", errorText ?: JSONObject.NULL)
            .put("seconds", seconds)
            .put("bitrate_mbps", bitrate / 1_000_000.0)
            .put("with_camera_4k60", withCamera)
            .put("camera_frames", camFrames ?: JSONObject.NULL)
            .put("file_bytes", fileBytes)
            .put("wall_ms", wallMs)
            .put("encoder", encoderOutput ?: JSONObject.NULL)
            .put("vulkan", vulkanOutput ?: JSONObject.NULL)
    }

    private fun startBackgroundCamera(context: ScenarioContext): BackgroundCamHandle? {
        val mode = ShadingMode.MAIN_4_3
        val runner = context.newSessionRunner()
        val opened = runner.open(mode.cameraId, 5_000L)
        if (opened !is CameraSessionRunner.OpenOutcome.Opened) return null
        val reader = ImageReader.newInstance(mode.bufferWidth, mode.bufferHeight, mode.rawLeg().format.imageFormat, 6)
        val companion = LegRecorder(mode.companionLeg(), context.imageHandler, discardFrames = true)
        val frames = AtomicInteger(0)
        reader.setOnImageAvailableListener({ r -> r.acquireNextImage()?.use { frames.incrementAndGet() } }, context.imageHandler)
        val keys = VendorKeyValue.parseList(mode.vendorKeysSpec)
        val sessParams = opened.device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
            keys.forEach { it.applyTo(this) }
        }.build()
        val configured = runner.createSession(
            opened.device,
            listOf(OutputConfiguration(reader.surface), OutputConfiguration(companion.surface)),
            SessionConfiguration.SESSION_REGULAR,
            sessParams,
            5_000L,
        )
        if (configured !is CameraSessionRunner.SessionOutcome.Configured) {
            opened.device.close()
            reader.close()
            companion.close()
            return null
        }
        val req = opened.device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
            addTarget(reader.surface)
            keys.forEach { it.applyTo(this) }
        }.build()
        configured.session.setRepeatingRequest(req, object : CameraCaptureSession.CaptureCallback() {}, context.cameraHandler)
        return BackgroundCamHandle(opened.device, configured.session, reader, companion, frames)
    }

    private class BackgroundCamHandle(
        private val device: CameraDevice,
        private val session: CameraCaptureSession,
        private val reader: ImageReader,
        private val companion: LegRecorder,
        private val frames: AtomicInteger,
    ) {
        fun closeAndGetFrames(): Int {
            runCatching { session.stopRepeating() }
            runCatching { session.close() }
            runCatching { device.close() }
            runCatching { reader.close() }
            runCatching { companion.close() }
            return frames.get()
        }
    }

    private fun inspectSavedTree(context: Context): JSONObject {
        val persisted = JSONArray()
        for (p in context.contentResolver.persistedUriPermissions) {
            persisted.put(
                JSONObject()
                    .put("uri", p.uri.toString())
                    .put("read", p.isReadPermission)
                    .put("write", p.isWritePermission),
            )
        }
        val saved = prefs(context).getString(KEY_TREE_URI, null)
        var accessible = false
        var error: String? = null
        if (!saved.isNullOrBlank()) {
            try {
                val treeUri = Uri.parse(saved)
                val docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, DocumentsContract.getTreeDocumentId(treeUri))
                context.contentResolver.query(docUri, arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME), null, null, null)?.use { c ->
                    accessible = c.moveToFirst()
                }
            } catch (err: Exception) {
                error = "${err.javaClass.simpleName}: ${err.message}"
            }
        }
        return JSONObject()
            .put("saved_tree_uri", saved ?: JSONObject.NULL)
            .put("accessible", accessible)
            .put("error", error ?: JSONObject.NULL)
            .put("persisted_permissions", persisted)
    }

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private companion object {
        const val PREFS_NAME = "probe_saf"
        const val KEY_TREE_URI = "tree_uri"
        const val DEFAULT_SIZE_MB = 128
        const val DEFAULT_BLOCK_KB = 1024
        const val DEFAULT_MUX_SECONDS = 8
        const val DEFAULT_BITRATE = 100_000_000
    }
}
