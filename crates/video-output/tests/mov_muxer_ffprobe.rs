//! Проверка QuickTime `.mov` муксера (`QuickTimeMovMuxer`) через настоящие `ffprobe` и `ffmpeg`:
//! H.264/HEVC, LPCM 16/24-bit 48 кГц, поворот `-90°`, `colr` SDR/HLG/PQ/LOG и точность до 1 семпла.

#![allow(clippy::expect_used)]

use std::f64::consts::PI;
use std::fs::File;
use std::io::BufWriter;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use video_contract::{ContainerFormat, PcmBitDepth, SegmentPolicy, VideoCodec, VideoColorProfile};
use video_output::{
    ContainerSinkError, ContainerTrackKind, EncodedPacket, MovAudioTrackConfig, MovMuxerConfig, MovVideoTrackConfig,
    QuickTimeMovMuxer, VideoContainerSink,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_file_path(prefix: &str, ext: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "fasticamera_mov_test_{prefix}_{}_{id}.{ext}",
        std::process::id()
    ))
}

struct TempCleanup(Vec<PathBuf>);
impl Drop for TempCleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Генерирует синтетический Annex-B видеопоток через `ffmpeg` (8-бит H.264 или 8/10-бит HEVC).
fn generate_synthetic_annex_b(codec: VideoCodec, ten_bit: bool) -> (Vec<u8>, Vec<Vec<u8>>) {
    let ext = match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "h265",
    };
    let raw_path = temp_file_path("gen", ext);
    let _guard = TempCleanup(vec![raw_path.clone()]);

    let encoder = match codec {
        VideoCodec::H264 => "libx264",
        VideoCodec::Hevc => "libx265",
    };
    let pix_fmt = if ten_bit { "yuv420p10le" } else { "yuv420p" };

    let mut args = vec![
        "-y",
        "-f",
        "lavfi",
        "-i",
        "testsrc=size=128x96:rate=30:duration=0.2",
        "-frames:v",
        "6",
        "-pix_fmt",
        pix_fmt,
        "-c:v",
        encoder,
        "-g",
        "3",
    ];
    if matches!(codec, VideoCodec::Hevc) {
        args.extend(["-x265-params", "repeat-headers=1:log-level=none"]);
    }
    let out_str = raw_path.to_string_lossy().into_owned();
    args.push(&out_str);

    let output = Command::new("/usr/bin/ffmpeg")
        .args(&args)
        .output()
        .expect("ffmpeg должен быть доступен в /usr/bin/ffmpeg");
    assert!(
        output.status.success(),
        "ffmpeg генерация видео не удалась: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let bitstream = std::fs::read(&raw_path).expect("чтение Annex-B файла");

    // Разбиваем по Access Units: каждый IDR/non-IDR frame (в HEVC + заголовки перед IDR)
    // простейшим способом: находим границы по стартовым кодам перед AUD/VPS/IDR/Trail.
    let frames = split_access_units(codec, &bitstream);
    assert!(
        frames.len() >= 2,
        "ожидалось несколько видеокадров, получено {}",
        frames.len()
    );
    (bitstream, frames)
}

fn split_access_units(codec: VideoCodec, data: &[u8]) -> Vec<Vec<u8>> {
    let mut start_offsets = Vec::new();
    let mut i = 0;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && (data[i + 2] == 1 || (data[i + 2] == 0 && data[i + 3] == 1)) {
            let sc_len = if data[i + 2] == 1 { 3 } else { 4 };
            start_offsets.push((i, sc_len));
            i += sc_len;
        } else {
            i += 1;
        }
    }

    let mut aus: Vec<Vec<u8>> = Vec::new();
    let mut current: Vec<u8> = Vec::new();
    for idx in 0..start_offsets.len() {
        let (start, sc_len) = start_offsets[idx];
        let end = start_offsets.get(idx + 1).map_or(data.len(), |&(s, _)| s);
        let nalu = &data[start + sc_len..end];
        let Some(&hdr) = nalu.first() else { continue };
        let is_vcl = match codec {
            VideoCodec::H264 => matches!(hdr & 0x1F, 1 | 5),
            VideoCodec::Hevc => {
                let nal_type = (hdr >> 1) & 0x3F;
                nal_type < 32
            }
        };
        current.extend_from_slice(&data[start..end]);
        if is_vcl {
            aus.push(std::mem::take(&mut current));
        }
    }
    aus
}

fn make_pcm_sine(sample_rate: u32, channels: u8, bits: PcmBitDepth, total_frames: usize) -> Vec<u8> {
    let bps = usize::from(bits.bits() / 8);
    let mut out = Vec::with_capacity(total_frames * usize::from(channels) * bps);
    for idx in 0..total_frames {
        let phase = 2.0 * PI * 440.0 * (idx as f64) / f64::from(sample_rate);
        let val = 0.5 * phase.sin();
        for _ in 0..channels {
            match bits {
                PcmBitDepth::Bits16 => {
                    let s = (val * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16;
                    out.extend_from_slice(&s.to_le_bytes());
                }
                PcmBitDepth::Bits24 => {
                    let s = (val * 8_388_608.0).round().clamp(-8_388_608.0, 8_388_607.0) as i32;
                    let b = s.to_le_bytes();
                    out.extend_from_slice(&b[..3]);
                }
            }
        }
    }
    out
}

fn run_ffprobe_json(mov_path: &PathBuf) -> serde_json::Value {
    let out = Command::new("/usr/bin/ffprobe")
        .args([
            "-v",
            "error",
            "-show_format",
            "-show_streams",
            "-show_frames",
            "-read_intervals",
            "%+#1",
            "-of",
            "json",
        ])
        .arg(mov_path)
        .output()
        .expect("ffprobe должен запуститься");
    assert!(
        out.status.success(),
        "ffprobe отверг {}: {}",
        mov_path.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("валидный JSON от ffprobe")
}

#[test]
fn mov_muxer_produces_valid_mov_across_codecs_colors_lpcm_and_rotation() {
    let (h264_csd, h264_frames) = generate_synthetic_annex_b(VideoCodec::H264, false);
    let (hevc_csd, hevc_frames) = generate_synthetic_annex_b(VideoCodec::Hevc, true);

    struct Case<'a> {
        name: &'a str,
        codec: VideoCodec,
        color: VideoColorProfile,
        bits: PcmBitDepth,
        channels: u8,
        orientation: u16,
        csd: &'a [u8],
        frames: &'a [Vec<u8>],
        expected_audio_codec: &'a str,
        expected_transfer: Option<&'a str>,
        expect_mdcv_clli: bool,
    }

    let cases = [
        Case {
            name: "sdr_h264_pcm16_rot90",
            codec: VideoCodec::H264,
            color: VideoColorProfile::Sdr8Rec709,
            bits: PcmBitDepth::Bits16,
            channels: 2,
            orientation: 90,
            csd: &h264_csd,
            frames: &h264_frames,
            expected_audio_codec: "pcm_s16le",
            expected_transfer: Some("bt709"),
            expect_mdcv_clli: false,
        },
        Case {
            name: "hlg10_hevc_pcm24_rot90",
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Hdr10Hlg,
            bits: PcmBitDepth::Bits24,
            channels: 2,
            orientation: 90,
            csd: &hevc_csd,
            frames: &hevc_frames,
            expected_audio_codec: "pcm_s24le",
            expected_transfer: Some("arib-std-b67"),
            expect_mdcv_clli: false,
        },
        Case {
            name: "pq10_hevc_pcm24_rot0",
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Hdr10Pq,
            bits: PcmBitDepth::Bits24,
            channels: 1,
            orientation: 0,
            csd: &hevc_csd,
            frames: &hevc_frames,
            expected_audio_codec: "pcm_s24le",
            expected_transfer: Some("smpte2084"),
            expect_mdcv_clli: true,
        },
        Case {
            name: "acescct10_hevc_pcm24_no_hdr_tags",
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::LogAcescct,
            bits: PcmBitDepth::Bits24,
            channels: 2,
            orientation: 90,
            csd: &hevc_csd,
            frames: &hevc_frames,
            expected_audio_codec: "pcm_s24le",
            expected_transfer: None,
            expect_mdcv_clli: false,
        },
    ];

    for case in cases {
        let mov_path = temp_file_path(case.name, "mov");
        let pcm_out_path = temp_file_path(case.name, "pcm");
        let _cleanup = TempCleanup(vec![mov_path.clone(), pcm_out_path.clone()]);

        let sample_rate = 48_000;
        let total_audio_frames = 9_600; // ровно 0.2 с = 200 мс
        let pcm_bytes = make_pcm_sine(sample_rate, case.channels, case.bits, total_audio_frames);

        {
            let file = BufWriter::new(File::create(&mov_path).expect("mov create"));
            let mut muxer = QuickTimeMovMuxer::create(
                file,
                MovMuxerConfig {
                    video: MovVideoTrackConfig {
                        codec: case.codec,
                        width: 128,
                        height: 96,
                        fps: 30,
                        orientation_hint_degrees: case.orientation,
                        color: case.color,
                        hdr_peak_nits: 1000,
                    },
                    audio: Some(MovAudioTrackConfig {
                        sample_rate_hz: sample_rate,
                        channel_count: case.channels,
                        bit_depth: case.bits,
                    }),
                    segment_policy: SegmentPolicy::SingleFile,
                },
            )
            .expect("muxer create");
            muxer.set_video_codec_config(case.csd);

            let v_track = muxer.add_track(ContainerTrackKind::Video).expect("v track");
            let a_track = muxer.add_track(ContainerTrackKind::Audio).expect("a track");

            for (idx, frame_bytes) in case.frames.iter().enumerate() {
                muxer
                    .write_sample(&EncodedPacket {
                        track: v_track,
                        pts_us: (idx as i64) * 33_333,
                        is_keyframe: idx == 0 || idx == 3,
                        payload: frame_bytes.clone(),
                    })
                    .expect("video write");
            }
            // Режем аудио на 4 чанка по 2400 кадров (50 мс каждый).
            let chunk_bytes = pcm_bytes.len() / 4;
            for c_idx in 0..4 {
                muxer
                    .write_sample(&EncodedPacket {
                        track: a_track,
                        pts_us: (c_idx as i64) * 50_000,
                        is_keyframe: true,
                        payload: pcm_bytes[c_idx * chunk_bytes..(c_idx + 1) * chunk_bytes].to_vec(),
                    })
                    .expect("audio write");
            }
            let total_size = VideoContainerSink::finalize(&mut muxer).expect("finalize");
            assert!(total_size > 1000);
        }

        let probe = run_ffprobe_json(&mov_path);
        let streams = probe["streams"].as_array().expect("streams array");
        assert_eq!(streams.len(), 2, "{}: должно быть 2 дорожки", case.name);

        let v_stream = streams.iter().find(|s| s["codec_type"] == "video").expect("video");
        let a_stream = streams.iter().find(|s| s["codec_type"] == "audio").expect("audio");
        assert_eq!(a_stream["codec_name"], case.expected_audio_codec, "{}", case.name);
        assert_eq!(a_stream["sample_rate"], "48000", "{}", case.name);
        assert_eq!(a_stream["channels"], case.channels, "{}", case.name);
        assert_eq!(
            v_stream["color_transfer"].as_str(),
            case.expected_transfer,
            "transfer mismatch for {}",
            case.name
        );

        if case.orientation == 90 {
            let side_data = v_stream["side_data_list"].as_array().expect("displaymatrix");
            let rot = side_data[0]["rotation"].as_i64().unwrap_or(0);
            assert_eq!(rot, -90, "{}: rotation={rot}", case.name);
        }

        if case.expect_mdcv_clli {
            let frame0 = &probe["frames"][0]["side_data_list"];
            let side_text = frame0.to_string();
            assert!(
                side_text.contains("Mastering display metadata"),
                "{}: mdcv missing",
                case.name
            );
            assert!(
                side_text.contains("Content light level metadata"),
                "{}: clli missing",
                case.name
            );
        }

        // Проверяем, что ffmpeg полностью декодирует видео и отдаёт ПОБИТОВО идентичный LPCM поток.
        let decode_fmt = match case.bits {
            PcmBitDepth::Bits16 => "s16le",
            PcmBitDepth::Bits24 => "s24le",
        };
        let dec = Command::new("/usr/bin/ffmpeg")
            .args([
                "-v",
                "error",
                "-y",
                "-i",
                mov_path.to_string_lossy().as_ref(),
                "-f",
                decode_fmt,
                "-acodec",
                case.expected_audio_codec,
                pcm_out_path.to_string_lossy().as_ref(),
            ])
            .output()
            .expect("ffmpeg decode");
        assert!(
            dec.status.success(),
            "ffmpeg decode error for {}: {}",
            case.name,
            String::from_utf8_lossy(&dec.stderr)
        );
        let decoded_pcm = std::fs::read(&pcm_out_path).expect("decoded pcm");
        assert_eq!(
            decoded_pcm.len(),
            pcm_bytes.len(),
            "{}: длина аудиосемплов должна совпадать до 1 семпла",
            case.name
        );
        assert_eq!(
            decoded_pcm, pcm_bytes,
            "{}: LPCM должен декодироваться без искажений",
            case.name
        );
    }
}

#[test]
fn mov_muxer_enforces_va7_monotonic_pts_and_finalize_invariants() {
    let mov_path = temp_file_path("va7_invariants", "mov");
    let _cleanup = TempCleanup(vec![mov_path.clone()]);
    let file = BufWriter::new(File::create(&mov_path).expect("create"));
    let mut muxer = QuickTimeMovMuxer::create(
        file,
        MovMuxerConfig {
            video: MovVideoTrackConfig {
                codec: VideoCodec::Hevc,
                width: 128,
                height: 96,
                fps: 30,
                orientation_hint_degrees: 0,
                color: VideoColorProfile::Sdr8Rec709,
                hdr_peak_nits: 1000,
            },
            audio: None,
            segment_policy: SegmentPolicy::SingleFile,
        },
    )
    .expect("muxer");

    assert_eq!(muxer.container_format(), ContainerFormat::Mov);
    let v_track = muxer.add_track(ContainerTrackKind::Video).expect("v track");
    muxer
        .write_sample(&EncodedPacket {
            track: v_track,
            pts_us: 100,
            is_keyframe: true,
            payload: vec![0, 0, 0, 1, 0x26, 0x01, 0xAA],
        })
        .expect("ok");

    let err = muxer
        .write_sample(&EncodedPacket {
            track: v_track,
            pts_us: 100,
            is_keyframe: false,
            payload: vec![0, 0, 0, 1, 0x02, 0x01, 0xBB],
        })
        .expect_err("non-monotonic PTS must fail");
    assert!(matches!(err, ContainerSinkError::NonMonotonicPts { .. }));

    assert_eq!(muxer.flush_fragment().expect("flush"), 1);
    muxer.abort();
    assert!(matches!(
        VideoContainerSink::finalize(&mut muxer),
        Err(ContainerSinkError::AlreadyFinalized)
    ));
}
