package dev.fasticamera.probe.video

import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import org.json.JSONArray
import org.json.JSONObject
import java.nio.ByteBuffer
import java.nio.ByteOrder

/** Режим цветопередачи для разведки видеокодека (`CodecSurfaceScenario`). */
enum class CodecColorMode(val wireName: String, val tenBit: Boolean, val colorSpacePrefCode: Int) {
    SDR8("sdr8", tenBit = false, colorSpacePrefCode = 1),
    HLG10("hlg10", tenBit = true, colorSpacePrefCode = 3),
    PQ10("pq10", tenBit = true, colorSpacePrefCode = 2),
    ACESCCT10("acescct10", tenBit = true, colorSpacePrefCode = 4),
    ;

    companion object {
        fun fromWire(raw: String): CodecColorMode = entries.firstOrNull { it.wireName == raw.lowercase() }
            ?: throw IllegalArgumentException("неизвестный color_mode '$raw' (${entries.joinToString("|") { it.wireName }})")
    }
}

/** Паттерн генерации кадров на стороне Vulkan. */
enum class CodecPattern(val wireName: String, val nativeCode: Int) {
    SOLID("solid", 0),
    STRESS("stress", 1),
    RAMP10("ramp10", 2),
    ;

    companion object {
        fun fromWire(raw: String): CodecPattern = entries.firstOrNull { it.wireName == raw.lowercase() }
            ?: throw IllegalArgumentException("неизвестный pattern '$raw' (${entries.joinToString("|") { it.wireName }})")
    }
}

/** Вариант цветовых тегов `MediaFormat` для проверки ACEScct LOG 10-bit. */
enum class AcEscctTagStrategy(val wireName: String) {
    UNSPECIFIED("unspecified"),
    BT2020_UNSPECIFIED("bt2020_unspecified"),
    OMIT("omit"),
    ;

    companion object {
        fun fromWire(raw: String): AcEscctTagStrategy = entries.firstOrNull { it.wireName == raw.lowercase() }
            ?: throw IllegalArgumentException("неизвестный color_tags '$raw'")
    }
}

/**
 * Чистые вспомогательные функции для `MediaFormat` / `KEY_HDR_STATIC_INFO` и анализа
 * возможностей `MediaCodecInfo` (можно тестировать на JVM).
 */
object CodecProbeSupport {
    const val CTA_861_3_TYPE_1_SIZE = 25

    /**
     * Формирует 25-байтный CTA-861.3 Static Metadata Descriptor Type 1 для HDR10 PQ (BT.2020 / D65).
     * Значения координат умножаются на 50 000, яркость max в 1 cd/m², min в 0.0001 cd/m².
     */
    fun buildBt2020HdrStaticInfo(
        maxLuminanceNits: Int = 1000,
        minLuminanceTenThousandths: Int = 50,
        maxCllNits: Int = 1000,
        maxFallNits: Int = 400,
    ): ByteArray {
        val buf = ByteBuffer.allocate(CTA_861_3_TYPE_1_SIZE).order(ByteOrder.LITTLE_ENDIAN)
        buf.put(0x00) // Descriptor ID: Static Metadata Type 1
        // BT.2020 primaries в порядке R, G, B (Android KEY_HDR_STATIC_INFO / ffprobe)
        buf.putShort(35400.toShort()) // Rx = 0.708
        buf.putShort(14600.toShort()) // Ry = 0.292
        buf.putShort(8500.toShort())  // Gx = 0.170
        buf.putShort(39850.toShort()) // Gy = 0.797
        buf.putShort(6550.toShort())  // Bx = 0.131
        buf.putShort(2300.toShort())  // By = 0.046
        // D65 white point
        buf.putShort(15635.toShort()) // Wx = 0.3127
        buf.putShort(16450.toShort()) // Wy = 0.3290
        buf.putShort(maxLuminanceNits.coerceIn(0, 65535).toShort())
        buf.putShort(minLuminanceTenThousandths.coerceIn(0, 65535).toShort())
        buf.putShort(maxCllNits.coerceIn(0, 65535).toShort())
        buf.putShort(maxFallNits.coerceIn(0, 65535).toShort())
        return buf.array()
    }

    fun mimeTypeForCodec(codecName: String): String = when {
        codecName.contains("avc", ignoreCase = true) -> MediaFormat.MIMETYPE_VIDEO_AVC
        else -> MediaFormat.MIMETYPE_VIDEO_HEVC
    }

    /** Собирает JSON с аппаратными границами кодера (`VideoCapabilities`, профили, битрейт, FPS). */
    fun inspectCodecCapabilities(codecName: String, mimeType: String): JSONObject {
        val list = MediaCodecList(MediaCodecList.ALL_CODECS)
        val info = list.codecInfos.firstOrNull { it.name == codecName }
            ?: return JSONObject().put("found", false).put("codec", codecName)
        val caps = try {
            info.getCapabilitiesForType(mimeType)
        } catch (err: IllegalArgumentException) {
            return JSONObject().put("found", true).put("mime_supported", false).put("error", err.message)
        }
        val video = caps.videoCapabilities
        val profiles = JSONArray()
        for (pl in caps.profileLevels) {
            profiles.put(JSONObject().put("profile", pl.profile).put("level", pl.level))
        }
        return JSONObject()
            .put("found", true)
            .put("mime_supported", true)
            .put("is_hardware_accelerated", info.isHardwareAccelerated)
            .put("is_software_only", info.isSoftwareOnly)
            .put("max_supported_instances", caps.maxSupportedInstances)
            .put("bitrate_range", video?.bitrateRange?.let { "${it.lower}..${it.upper}" } ?: JSONObject.NULL)
            .put("width_range", video?.supportedWidths?.let { "${it.lower}..${it.upper}" } ?: JSONObject.NULL)
            .put("height_range", video?.supportedHeights?.let { "${it.lower}..${it.upper}" } ?: JSONObject.NULL)
            .put("fps_range", video?.supportedFrameRates?.let { "${it.lower}..${it.upper}" } ?: JSONObject.NULL)
            .put(
                "4k_fps_range",
                try {
                    video?.getSupportedFrameRatesFor(3840, 2160)?.let { "${it.lower}..${it.upper}" }
                } catch (_: Exception) {
                    null
                } ?: JSONObject.NULL,
            )
            .put(
                "1080p_fps_range",
                try {
                    video?.getSupportedFrameRatesFor(1920, 1080)?.let { "${it.lower}..${it.upper}" }
                } catch (_: Exception) {
                    null
                } ?: JSONObject.NULL,
            )
            .put("hdr_editing_supported", caps.isFeatureSupported(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing))
            .put("profile_levels_count", caps.profileLevels.size)
            .put("profiles_sample", profiles)
    }
}
