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
    ContainerSinkError, ContainerTrackKind, EncodedPacket, MovAudioTrackConfig, MovMuxerConfig, MovMuxerError,
    MovVideoTrackConfig, QuickTimeMovMuxer, VideoContainerSink, build_aac_lc_audio_specific_config,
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
                    container: ContainerFormat::Mov,
                    video: MovVideoTrackConfig {
                        codec: case.codec,
                        width: 128,
                        height: 96,
                        fps: 30,
                        orientation_hint_degrees: case.orientation,
                        color: case.color,
                        hdr_peak_nits: 1000,
                    },
                    audio: Some(MovAudioTrackConfig::lpcm(sample_rate, case.channels, case.bits)),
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
            container: ContainerFormat::Mov,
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
    let ckpt = muxer.flush_checkpoint().expect("checkpoint");
    assert_eq!(ckpt.fragments_flushed, 2);
    assert!(ckpt.bytes_written > 0);
    assert!(!ckpt.segment_limit_reached);
    muxer.abort();
    assert!(matches!(
        VideoContainerSink::finalize(&mut muxer),
        Err(ContainerSinkError::AlreadyFinalized)
    ));
}

/// Генерирует реальные raw AAC-LC Access Units (без 7/9-байтного ADTS заголовка) через `ffmpeg`.
fn generate_synthetic_aac_lc_packets(sample_rate: u32, channels: u8, total_frames: usize) -> Vec<Vec<u8>> {
    let pcm_path = temp_file_path("aac_src", "pcm");
    let adts_path = temp_file_path("aac_src", "aac");
    let _cleanup = TempCleanup(vec![pcm_path.clone(), adts_path.clone()]);

    let pcm = make_pcm_sine(sample_rate, channels, PcmBitDepth::Bits16, total_frames);
    std::fs::write(&pcm_path, pcm).expect("write pcm");

    let rate_str = sample_rate.to_string();
    let ch_str = channels.to_string();
    let out = Command::new("/usr/bin/ffmpeg")
        .args([
            "-v",
            "error",
            "-y",
            "-f",
            "s16le",
            "-ar",
            &rate_str,
            "-ac",
            &ch_str,
            "-i",
            pcm_path.to_string_lossy().as_ref(),
            "-c:a",
            "aac",
            "-b:a",
            "160k",
            "-f",
            "adts",
            adts_path.to_string_lossy().as_ref(),
        ])
        .output()
        .expect("ffmpeg adts encode");
    assert!(
        out.status.success(),
        "ffmpeg aac encode failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let adts = std::fs::read(&adts_path).expect("read adts");
    let mut packets = Vec::new();
    let mut offset = 0usize;
    while offset + 7 <= adts.len() {
        assert_eq!(adts[offset], 0xFF, "ADTS syncword byte 0");
        assert_eq!(adts[offset + 1] & 0xF0, 0xF0, "ADTS syncword byte 1");
        let hdr_len = if (adts[offset + 1] & 0x01) == 1 { 7 } else { 9 };
        let frame_len = (usize::from(adts[offset + 3] & 0x03) << 11)
            | (usize::from(adts[offset + 4]) << 3)
            | (usize::from(adts[offset + 5] >> 5));
        assert!(frame_len > hdr_len && offset + frame_len <= adts.len());
        packets.push(adts[offset + hdr_len..offset + frame_len].to_vec());
        offset += frame_len;
    }
    assert!(!packets.is_empty(), "AAC packets must not be empty");
    packets
}

#[test]
fn mov_and_mp4_muxer_produces_valid_aac_lc_with_esds_and_elst() {
    let (h264_csd, h264_frames) = generate_synthetic_annex_b(VideoCodec::H264, false);
    let (hevc10_csd, hevc10_frames) = generate_synthetic_annex_b(VideoCodec::Hevc, true);

    struct AacCase<'a> {
        name: &'static str,
        ext: &'static str,
        container: ContainerFormat,
        codec: VideoCodec,
        color: VideoColorProfile,
        orientation: u16,
        channels: u8,
        bitrate_bps: u32,
        priming_samples: u32,
        csd: &'a [u8],
        frames: &'a [Vec<u8>],
        expected_format_substr: &'static str,
        expected_transfer: Option<&'static str>,
    }

    let cases = [
        AacCase {
            name: "mp4_hevc_hlg_aac_stereo_priming",
            ext: "mp4",
            container: ContainerFormat::Mp4,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Hdr10Hlg,
            orientation: 90,
            channels: 2,
            bitrate_bps: 192_000,
            priming_samples: 1024,
            csd: &hevc10_csd,
            frames: &hevc10_frames,
            expected_format_substr: "mp4",
            expected_transfer: Some("arib-std-b67"),
        },
        AacCase {
            name: "mov_h264_sdr_aac_mono_no_priming",
            ext: "mov",
            container: ContainerFormat::Mov,
            codec: VideoCodec::H264,
            color: VideoColorProfile::Sdr8Rec709,
            orientation: 0,
            channels: 1,
            bitrate_bps: 128_000,
            priming_samples: 0,
            csd: &h264_csd,
            frames: &h264_frames,
            expected_format_substr: "mov",
            expected_transfer: Some("bt709"),
        },
    ];

    for case in cases {
        let out_path = temp_file_path(case.name, case.ext);
        let _cleanup = TempCleanup(vec![out_path.clone()]);
        let sample_rate = 48_000;
        let aac_packets = generate_synthetic_aac_lc_packets(sample_rate, case.channels, 12_288);
        let asc = build_aac_lc_audio_specific_config(sample_rate, case.channels).expect("asc");

        {
            let file = BufWriter::new(File::create(&out_path).expect("create container"));
            let mut muxer = QuickTimeMovMuxer::create(
                file,
                MovMuxerConfig {
                    container: case.container,
                    video: MovVideoTrackConfig {
                        codec: case.codec,
                        width: 128,
                        height: 96,
                        fps: 30,
                        orientation_hint_degrees: case.orientation,
                        color: case.color,
                        hdr_peak_nits: 1000,
                    },
                    audio: Some(MovAudioTrackConfig::aac_lc(
                        sample_rate,
                        case.channels,
                        case.bitrate_bps,
                        case.priming_samples,
                    )),
                    segment_policy: SegmentPolicy::SingleFile,
                },
            )
            .expect("muxer create");
            muxer.set_video_codec_config(case.csd);
            muxer.set_audio_codec_config(&asc);

            let v_track = muxer.add_track(ContainerTrackKind::Video).expect("v track");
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
            for (idx, pkt) in aac_packets.iter().enumerate() {
                let pts_us = ((idx as i64) * 1024 * 1_000_000) / i64::from(sample_rate);
                muxer.write_audio_aac_packet(pts_us, 1024, pkt).expect("aac write");
            }
            let total_size = VideoContainerSink::finalize(&mut muxer).expect("finalize");
            assert!(total_size > 1000);
        }

        let probe = run_ffprobe_json(&out_path);
        let format_name = probe["format"]["format_name"].as_str().expect("format_name");
        assert!(
            format_name.contains(case.expected_format_substr),
            "{}: format_name={format_name}",
            case.name
        );

        let streams = probe["streams"].as_array().expect("streams");
        assert_eq!(streams.len(), 2, "{}: 2 streams expected", case.name);
        let v_stream = streams.iter().find(|s| s["codec_type"] == "video").expect("video");
        let a_stream = streams.iter().find(|s| s["codec_type"] == "audio").expect("audio");
        assert_eq!(a_stream["codec_name"], "aac", "{}", case.name);
        assert_eq!(a_stream["sample_rate"], "48000", "{}", case.name);
        assert_eq!(a_stream["channels"], case.channels, "{}", case.name);
        assert_eq!(
            v_stream["color_transfer"].as_str(),
            case.expected_transfer,
            "{}: color_transfer",
            case.name
        );
        if case.orientation == 90 {
            let rot = v_stream["side_data_list"][0]["rotation"].as_i64().unwrap_or(0);
            assert_eq!(rot, -90, "{}: rotation={rot}", case.name);
        }
        if case.priming_samples > 0 {
            let trimmed_samples = (aac_packets.len() as f64) * 1024.0 - f64::from(case.priming_samples);
            let expected_dur_s = trimmed_samples / f64::from(sample_rate);
            let actual_dur_s: f64 = a_stream["duration"]
                .as_str()
                .expect("audio duration")
                .parse()
                .expect("parse dur");
            assert!(
                (actual_dur_s - expected_dur_s).abs() < 0.025,
                "{}: actual_dur={actual_dur_s}s expected_dur={expected_dur_s}s",
                case.name
            );
        }

        // Проверяем реальное декодирование обоих потоков + уровень громкости синусоиды 440 Гц.
        let vol = Command::new("/usr/bin/ffmpeg")
            .args([
                "-v",
                "info",
                "-i",
                out_path.to_string_lossy().as_ref(),
                "-af",
                "volumedetect",
                "-f",
                "null",
                "-",
            ])
            .output()
            .expect("ffmpeg volumedetect");
        assert!(
            vol.status.success(),
            "{}: ffmpeg decode failed: {}",
            case.name,
            String::from_utf8_lossy(&vol.stderr)
        );
        let stderr_text = String::from_utf8_lossy(&vol.stderr);
        assert!(
            stderr_text.contains("mean_volume:"),
            "{}: missing mean_volume in {stderr_text}",
            case.name
        );
    }
}

#[test]
fn aac_muxer_rejects_missing_config_mp4_lpcm_and_wrong_write_method() {
    let base_video = MovVideoTrackConfig {
        codec: VideoCodec::H264,
        width: 128,
        height: 96,
        fps: 30,
        orientation_hint_degrees: 0,
        color: VideoColorProfile::Sdr8Rec709,
        hdr_peak_nits: 1000,
    };

    // 1. `.mp4` не допускает несжатый LPCM.
    let mp4_lpcm_path = temp_file_path("reject_mp4_lpcm", "mp4");
    let _cleanup1 = TempCleanup(vec![mp4_lpcm_path.clone()]);
    let file1 = BufWriter::new(File::create(&mp4_lpcm_path).expect("create1"));
    let err = QuickTimeMovMuxer::create(
        file1,
        MovMuxerConfig {
            container: ContainerFormat::Mp4,
            video: base_video,
            audio: Some(MovAudioTrackConfig::lpcm(48_000, 2, PcmBitDepth::Bits16)),
            segment_policy: SegmentPolicy::SingleFile,
        },
    )
    .err()
    .expect("mp4 + lpcm must fail");
    assert!(matches!(err, MovMuxerError::Atoms(_)), "unexpected err: {err}");

    // 2. Отсутствующий `AudioSpecificConfig` отклоняется в finish() (после записи AAC-пакета).
    let (h264_csd, h264_frames) = generate_synthetic_annex_b(VideoCodec::H264, false);
    let no_asc_path = temp_file_path("reject_no_asc", "mp4");
    let _cleanup2 = TempCleanup(vec![no_asc_path.clone()]);
    let file2 = BufWriter::new(File::create(&no_asc_path).expect("create2"));
    let mut aac_muxer = QuickTimeMovMuxer::create(
        file2,
        MovMuxerConfig {
            container: ContainerFormat::Mp4,
            video: base_video,
            audio: Some(MovAudioTrackConfig::aac_lc(48_000, 2, 192_000, 1024)),
            segment_policy: SegmentPolicy::SingleFile,
        },
    )
    .expect("create2");
    aac_muxer.set_video_codec_config(&h264_csd);
    let v_track = aac_muxer.add_track(ContainerTrackKind::Video).expect("v track");
    let a_track = aac_muxer.add_track(ContainerTrackKind::Audio).expect("a track");
    aac_muxer
        .write_sample(&EncodedPacket {
            track: v_track,
            pts_us: 0,
            is_keyframe: true,
            payload: h264_frames[0].clone(),
        })
        .expect("v0");

    // Вызов PCM-метода и generic `write_sample` на AAC-дорожке должны быть отклонены.
    assert!(matches!(
        aac_muxer.write_audio_pcm_chunk(0, &[0_u8; 8]),
        Err(MovMuxerError::IncompatibleAudioMethod { .. })
    ));
    assert!(matches!(
        aac_muxer.write_sample(&EncodedPacket {
            track: a_track,
            pts_us: 0,
            is_keyframe: true,
            payload: vec![1, 2, 3, 4],
        }),
        Err(ContainerSinkError::IoFailed { .. })
    ));
    assert!(matches!(
        aac_muxer.write_audio_aac_packet(0, 0, &[1, 2]),
        Err(MovMuxerError::InvalidAacPacket { .. })
    ));
    assert!(matches!(
        aac_muxer.write_audio_aac_packet(0, 1024, &[]),
        Err(MovMuxerError::InvalidAacPacket { .. })
    ));

    // Записываем корректный пакет, но забываем `set_audio_codec_config` -> `finish()` обязан упасть.
    aac_muxer
        .write_audio_aac_packet(0, 1024, &[0x21, 0x10, 0x05])
        .expect("pkt");
    assert!(matches!(aac_muxer.finish(), Err(MovMuxerError::Atoms(_))));
}
