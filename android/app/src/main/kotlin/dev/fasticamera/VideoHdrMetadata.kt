package dev.fasticamera

import android.media.MediaCodecInfo
import android.media.MediaFormat
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Конфигурация цветовых метаданных видеокодера (`MediaFormat`) для 4 профилей сессии 03:
 * * `0` (`SDR8`) — 8-бит `BT.709`, `SDR`;
 * * `1` (`HLG10`) — 10-бит `HEVCProfileMain10`, `BT.2020`, `COLOR_TRANSFER_HLG`;
 * * `2` (`PQ10`) — 10-бит `HEVCProfileMain10HDR10`, `BT.2020`, `COLOR_TRANSFER_ST2084`, `KEY_HDR_STATIC_INFO` (CTA-861.3);
 * * `3` (`ACESCCT10`) — 10-бит `HEVCProfileMain10`, без навязанных HDR-тегов (`omit`, итоги разведки 00).
 */
internal object VideoHdrMetadata {
    const val COLOR_MODE_SDR8 = 0
    const val COLOR_MODE_HLG10 = 1
    const val COLOR_MODE_PQ10 = 2
    const val COLOR_MODE_ACESCCT10 = 3

    // ITU-R BT.2020 (0.00002 единицы = * 50000): R=(0.708, 0.292), G=(0.170, 0.797), B=(0.131, 0.046), D65=(0.3127, 0.3290).
    private const val BT2020_RX = 35_400
    private const val BT2020_RY = 14_600
    private const val BT2020_GX = 8_500
    private const val BT2020_GY = 39_850
    private const val BT2020_BX = 6_550
    private const val BT2020_BY = 2_300
    private const val D65_WX = 15_635
    private const val D65_WY = 16_450

    // Минимальная яркость 0.0050 нита в десятитысячных (`50 * 0.0001`).
    private const val DEFAULT_MIN_LUMINANCE_10K = 50
    private const val DEFAULT_MAX_FALL_NITS = 400

    /**
     * Заполняет профиль кодека, цветовые теги и `KEY_HDR_STATIC_INFO` на `MediaFormat`.
     */
    fun applyVideoColorFormat(
        format: MediaFormat,
        useHevc: Boolean,
        colorModeCode: Int,
        hdrPeakNits: Int,
    ) {
        if (!useHevc) {
            format.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.AVCProfileHigh)
            format.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
            format.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
            format.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            return
        }

        when (colorModeCode) {
            COLOR_MODE_HLG10 -> {
                format.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
                format.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                format.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_HLG)
                format.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                format.setFeatureEnabled(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing, true)
            }
            COLOR_MODE_PQ10 -> {
                val peak = hdrPeakNits.coerceIn(100, 10_000)
                format.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10HDR10)
                format.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT2020)
                format.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_ST2084)
                format.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                format.setByteBuffer(MediaFormat.KEY_HDR_STATIC_INFO, buildCta8613Type1StaticInfo(peak))
                format.setFeatureEnabled(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing, true)
            }
            COLOR_MODE_ACESCCT10 -> {
                // Итог разведки 00 (`021525-50fa2f`): задаём `HEVCProfileMain10` и убираем BT.2020/ST2084/HLG,
                // чтобы не навязывать ложный тег HDR-передачи при сохранении полной 10-битной рампы.
                format.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain10)
                format.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
                format.setFeatureEnabled(MediaCodecInfo.CodecCapabilities.FEATURE_HdrEditing, true)
            }
            else -> {
                format.setInteger(MediaFormat.KEY_PROFILE, MediaCodecInfo.CodecProfileLevel.HEVCProfileMain)
                format.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709)
                format.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO)
                format.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED)
            }
        }
    }

    /**
     * 25-байтный блок CTA-861.3 Type 1 (`HDR Static Info`) в порядке координат **R, G, B** (итог разведки 00).
     */
    fun buildCta8613Type1StaticInfo(peakNits: Int): ByteBuffer {
        val clampedPeak = peakNits.coerceIn(100, 10_000)
        val maxFall = DEFAULT_MAX_FALL_NITS.coerceAtMost(clampedPeak)
        val buf = ByteBuffer.allocate(25).order(ByteOrder.LITTLE_ENDIAN)
        buf.put(0.toByte())
        buf.putShort(BT2020_RX.toShort())
        buf.putShort(BT2020_RY.toShort())
        buf.putShort(BT2020_GX.toShort())
        buf.putShort(BT2020_GY.toShort())
        buf.putShort(BT2020_BX.toShort())
        buf.putShort(BT2020_BY.toShort())
        buf.putShort(D65_WX.toShort())
        buf.putShort(D65_WY.toShort())
        buf.putShort(clampedPeak.toShort())
        buf.putShort(DEFAULT_MIN_LUMINANCE_10K.toShort())
        buf.putShort(clampedPeak.toShort())
        buf.putShort(maxFall.toShort())
        buf.flip()
        return buf
    }
}
