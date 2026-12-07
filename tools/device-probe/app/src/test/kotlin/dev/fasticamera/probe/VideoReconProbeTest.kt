package dev.fasticamera.probe

import dev.fasticamera.probe.camera.StreamExperimentConfig
import dev.fasticamera.probe.camera.ois.OisMotionExperiment
import dev.fasticamera.probe.camera.ois.OisRequestMode
import dev.fasticamera.probe.scenario.ScenarioArgs
import dev.fasticamera.probe.video.AcEscctTagStrategy
import dev.fasticamera.probe.video.CodecColorMode
import dev.fasticamera.probe.video.CodecPattern
import dev.fasticamera.probe.video.CodecProbeSupport
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder

class VideoReconProbeTest {

    @Test
    fun hdrStaticInfoMatchesCta861Type1() {
        val bytes = CodecProbeSupport.buildBt2020HdrStaticInfo(
            maxLuminanceNits = 1200,
            minLuminanceTenThousandths = 50,
            maxCllNits = 1100,
            maxFallNits = 350,
        )
        assertEquals(CodecProbeSupport.CTA_861_3_TYPE_1_SIZE, bytes.size)
        val bb = ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
        assertEquals(0, bb.get().toInt())
        // Red (0.708, 0.292), Green (0.170, 0.797), Blue (0.131, 0.046)
        assertEquals(35400, bb.short.toInt() and 0xFFFF)
        assertEquals(14600, bb.short.toInt() and 0xFFFF)
        assertEquals(8500, bb.short.toInt() and 0xFFFF)
        assertEquals(39850, bb.short.toInt() and 0xFFFF)
        assertEquals(6550, bb.short.toInt() and 0xFFFF)
        assertEquals(2300, bb.short.toInt() and 0xFFFF)
        // White D65 (0.3127, 0.3290)
        assertEquals(15635, bb.short.toInt() and 0xFFFF)
        assertEquals(16450, bb.short.toInt() and 0xFFFF)
        assertEquals(1200, bb.short.toInt() and 0xFFFF)
        assertEquals(50, bb.short.toInt() and 0xFFFF)
        assertEquals(1100, bb.short.toInt() and 0xFFFF)
        assertEquals(350, bb.short.toInt() and 0xFFFF)
    }

    @Test
    fun streamConfigParsesFpsRange() {
        assertEquals(60 to 60, StreamExperimentConfig.parseFpsRange("60"))
        assertEquals(30 to 120, StreamExperimentConfig.parseFpsRange("30-120"))
        val args = ScenarioArgs(
            mapOf(
                "ae_fps" to "60-120",
                "ois_mode" to "0",
                "companion_targeted" to "0",
            ),
        )
        assertEquals(60 to 120, StreamExperimentConfig.parseFpsRange(args.requireString("ae_fps")))
        assertEquals(0, args.intOrNull("ois_mode"))
        assertFalse(args.int("companion_targeted", 1) != 0)
    }

    @Test(expected = IllegalArgumentException::class)
    fun streamConfigRejectsInvertedFpsRange() {
        StreamExperimentConfig.parseFpsRange("120-60")
    }

    @Test
    fun enumsDecodeWireNamesAndCenteredCropIsEven() {
        assertEquals(CodecColorMode.PQ10, CodecColorMode.fromWire("pq10"))
        assertEquals(CodecColorMode.ACESCCT10, CodecColorMode.fromWire("acescct10"))
        assertEquals(CodecPattern.RAMP10, CodecPattern.fromWire("ramp10"))
        assertEquals(AcEscctTagStrategy.BT2020_UNSPECIFIED, AcEscctTagStrategy.fromWire("bt2020_unspecified"))
        assertEquals(OisRequestMode.OFF, OisRequestMode.fromWire("off"))

        val crop = OisMotionExperiment.centeredCrop(4096, 2304, 1024)
        assertEquals(1024, crop.width)
        assertEquals(1024, crop.height)
        assertTrue(crop.left % 2 == 0 && crop.top % 2 == 0)
        assertEquals(1536, crop.left)
        assertEquals(640, crop.top)
    }
}
