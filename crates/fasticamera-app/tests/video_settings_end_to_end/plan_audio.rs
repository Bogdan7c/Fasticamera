//! Звук: аудиосистема, формат, муксер, источник и DSP на странице настроек → то, что получают кодер, микрофон и
//! настоящий файл ролика.

use camera_screen::SettingsPage;
use camera_screen::settings_page::{SliderTarget, ToggleTarget};
use settings_contract::{SettingChange, SettingItem};
use shell_contract::audio_capture::{AudioCaptureBackendKind, AudioInputSource};
use shell_contract::video_recorder::VideoAudioTrackSpec;
use ui_kit::list::SwitchState;
use video_contract::{
    AacBitrateKbps, AudioChannelLayout, AudioFormatKind, AudioPipelineMode, AudioSourceKind, Mp4MuxerBackend,
    PcmBitDepth, WindFilterHpf,
};

use super::probe::probe_clip;
use super::stand::{Stand, StandConfig};

const PIPELINE_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoAudioPipeline);
const FORMAT_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoAudioFormat);
const MUXER_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoMp4Muxer);
const SOURCE_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoAudioSource);
const HPF_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoAudioWindHpf);
const CHANNELS_PAGE: SettingsPage = SettingsPage::Choice(SettingItem::VideoAudioChannels);

/// Частота дискретизации звука продукта.
const SAMPLE_RATE_HZ: u32 = 48_000;
/// Сколько PCM-чанков (по 20 мс) должно дойти до кодера, чтобы звуковой тракт вышел из стартового заглушения
/// (250 мс) и фильтры встали в установившийся режим.
const SETTLED_PCM_CHUNKS: u64 = 40;
/// Сколько кусков микрофона (по 20 мс) должно уйти в муксер `.mov`, чтобы звуковая дорожка не была пустой.
const MOV_SETTLED_CHUNKS: u64 = 25;
/// Допуск сравнения уровней звука (относительный).
const LEVEL_TOLERANCE: f64 = 0.05;
/// Частота «микрофона» для проверки ФВЧ ветра: заметно ниже срезов 80/120 Гц.
const WIND_TEST_TONE_HZ: f64 = 40.0;
/// Во сколько раз ФВЧ ветра 120 Гц обязан приглушить тон 40 Гц (громкость не больше доли от исходной).
const HPF_MAX_RESIDUAL: f64 = 0.5;
/// Усиление +6 дБ в линейной шкале (`10^(6/20)`).
const GAIN_PLUS_6_DB_LINEAR: f64 = 1.995_262_3;
/// Потолок лимитера (−1 dBFS) в линейной шкале.
const LIMITER_CEILING_LINEAR: f64 = 0.891_250_9;

fn aac_pipeline_spec(stand: &Stand) -> (u32, u16, u32) {
    let spec = stand.platform.opened_specs().last().cloned().expect("кодер открывался");
    match spec.audio {
        VideoAudioTrackSpec::AacExternalPcm {
            sample_rate_hz,
            channel_count,
            bitrate_bps,
        } => (sample_rate_hz, channel_count, bitrate_bps),
        other => panic!("ожидался внешний AAC от нашего тракта, получено {other:?}"),
    }
}

/// Ждёт, пока до кодера дойдёт достаточно звука для измерений.
fn wait_settled_pcm(stand: &mut Stand) {
    stand.pump_until("звук прошёл стартовое заглушение", |s| {
        s.platform.pcm_stats().chunks >= SETTLED_PCM_CHUNKS
    });
}

#[test]
fn audio_pipeline_choice_opens_the_matching_capture_backend_and_hides_dsp_rows_for_vendor() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // Умолчание — своя система: микрофон открыт как «сырой» вход под наш DSP, а ручки DSP на странице есть.
    stand.record_clip();
    let capture = stand.audio_capture.opened_specs();
    assert_eq!(
        capture.last().expect("микрофон открывался").backend,
        AudioCaptureBackendKind::OwnUnprocessed
    );
    assert!(stand.page_has_slider(SettingsPage::Video, SliderTarget::VideoAudioGainDb));

    // Вендорская система: микрофон открыт как CAMCORDER, наших ручек DSP на странице нет.
    stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, PIPELINE_PAGE);
        s.choose(
            PIPELINE_PAGE,
            SettingChange::VideoAudioPipeline(AudioPipelineMode::Vendor),
        );
        s.back();
        assert!(
            !s.page_has_slider(SettingsPage::Video, SliderTarget::VideoAudioGainDb),
            "у вендорской системы нет нашего усиления"
        );
    });
    assert_eq!(
        stand
            .audio_capture
            .opened_specs()
            .last()
            .expect("микрофон открывался")
            .backend,
        AudioCaptureBackendKind::VendorCamcorder
    );
}

#[test]
fn channels_and_source_reach_the_encoder_and_the_microphone() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    let mono = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, CHANNELS_PAGE);
        s.choose(
            CHANNELS_PAGE,
            SettingChange::VideoAudioChannels(AudioChannelLayout::Mono),
        );
        s.back();
        s.open_subpage(SettingsPage::Video, SOURCE_PAGE);
        s.choose(SOURCE_PAGE, SettingChange::VideoAudioSource(AudioSourceKind::UsbC));
    });
    let VideoAudioTrackSpec::AacExternalPcm { channel_count, .. } = mono.spec.audio else {
        panic!("ожидался внешний AAC, получено {:?}", mono.spec.audio);
    };
    assert_eq!(channel_count, 1, "моно в плане кодера");
    let opened = *stand.audio_capture.opened_specs().last().expect("микрофон открывался");
    assert_eq!(opened.channel_count, 1, "моно у микрофона");
    assert_eq!(
        opened.source,
        AudioInputSource::UsbC,
        "выбранный источник дошёл до микрофона"
    );
}

#[test]
fn aac_bitrate_and_system_versus_rust_mp4_muxer_reach_the_encoder_and_the_file() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    // Системный муксер: AAC кодирует платформа, поток PCM идёт во внешний кодер; битрейт — выбранный.
    stand.change_settings(|s| {
        s.open_subpage(SettingsPage::Video, SettingsPage::VideoAudioQuality);
        s.choose(
            SettingsPage::VideoAudioQuality,
            SettingChange::VideoAacBitrate(AacBitrateKbps::Kbps320),
        );
    });
    stand.record_clip();
    let (sample_rate, channels, bitrate) = aac_pipeline_spec(&stand);
    assert_eq!((sample_rate, channels, bitrate), (SAMPLE_RATE_HZ, 2, 320_000));

    // Свой Rust-муксер (VD22): другой вид звуковой дорожки и настоящий .mp4 с AAC на диске.
    let rust = stand.change_settings_and_record(|s| {
        s.open_subpage(SettingsPage::Video, MUXER_PAGE);
        s.choose(MUXER_PAGE, SettingChange::VideoMp4Muxer(Mp4MuxerBackend::RustIsomMuxer));
    });
    assert!(
        matches!(
            rust.spec.audio,
            VideoAudioTrackSpec::ExternalRustMp4Aac {
                sample_rate_hz: SAMPLE_RATE_HZ,
                channel_count: 2,
                bitrate_bps: 320_000,
            }
        ),
        "{:?}",
        rust.spec.audio
    );
    let file = rust.file.expect("Rust-муксер записал файл");
    let probed = probe_clip(&file);
    assert_eq!(probed.audio_codec.as_deref(), Some("aac"));
    assert_eq!(probed.video_codec, "hevc");
    assert!(
        ["isom", "mp42", "mp41"].contains(&probed.major_brand.as_str()),
        "контейнер .mp4, получено бренд {:?}",
        probed.major_brand
    );
    let _ = std::fs::remove_file(file);
}

#[test]
fn wav_depth_choice_gives_a_real_mov_with_matching_pcm_audio_and_the_clip_is_stopped_and_saved() {
    let mut stand = Stand::start();
    stand.enter_video_mode();

    for (depth, codec, bits) in [
        (PcmBitDepth::Bits24, "pcm_s24le", 24),
        (PcmBitDepth::Bits16, "pcm_s16le", 16),
    ] {
        stand.change_settings(|s| {
            s.open_subpage(SettingsPage::Video, FORMAT_PAGE);
            s.choose(
                FORMAT_PAGE,
                SettingChange::VideoAudioFormatKind(AudioFormatKind::WavLpcm),
            );
            s.back();
            s.open_subpage(SettingsPage::Video, SettingsPage::VideoAudioQuality);
            s.choose(SettingsPage::VideoAudioQuality, SettingChange::VideoWavBitDepth(depth));
        });
        let chunks_before = stand.audio_capture.chunks_read();
        let clip = stand.start_clip();
        // Звук идёт прямо в муксер: ждём, пока микрофон отдал достаточно кусков, и только потом стопим ролик.
        stand.pump_until("звук дошёл до муксера", |s| {
            s.audio_capture.chunks_read() >= chunks_before + MOV_SETTLED_CHUNKS
        });
        stand.stop_clip();
        assert!(
            matches!(
                clip.spec.audio,
                VideoAudioTrackSpec::ExternalMovLpcm {
                    sample_rate_hz: SAMPLE_RATE_HZ,
                    channel_count: 2,
                    bits_per_sample,
                } if bits_per_sample == bits
            ),
            "{:?}",
            clip.spec.audio
        );
        let file = clip.file.expect("Rust-муксер записал .mov");
        let probed = probe_clip(&file);
        assert_eq!(probed.major_brand, "qt  ", "контейнер .mov");
        assert_eq!(probed.video_codec, "hevc");
        assert_eq!(probed.audio_codec.as_deref(), Some(codec));
        assert_eq!(probed.audio_channels, Some(2));
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn dsp_gain_limiter_and_wind_filter_shape_the_audio_the_encoder_receives() {
    // Базовый уровень: тон 0.25 без усиления доходит до кодера как есть.
    let mut stand = Stand::start();
    stand.enter_video_mode();
    stand.start_clip();
    wait_settled_pcm(&mut stand);
    let base = stand.platform.pcm_stats().peak;
    stand.stop_clip();
    assert!(
        (base - super::audio_fakes::TONE_AMPLITUDE).abs() < super::audio_fakes::TONE_AMPLITUDE * LEVEL_TOLERANCE,
        "без усиления пик должен остаться амплитудой тона: {base}"
    );

    // +6 дБ: пик вырос вдвое (в пределах допуска).
    stand.platform.reset_pcm_stats();
    stand.change_settings(|s| s.enter_number(SliderTarget::VideoAudioGainDb, "6"));
    stand.start_clip();
    wait_settled_pcm(&mut stand);
    let boosted = stand.platform.pcm_stats().peak;
    stand.stop_clip();
    assert!(
        (boosted / base - GAIN_PLUS_6_DB_LINEAR).abs() < GAIN_PLUS_6_DB_LINEAR * LEVEL_TOLERANCE,
        "+6 дБ: пик {boosted} против {base}"
    );

    // +24 дБ без лимитера: сигнал упирается в полную шкалу; с лимитером — под потолок.
    stand.platform.reset_pcm_stats();
    stand.change_settings(|s| {
        s.enter_number(SliderTarget::VideoAudioGainDb, "24");
        s.set_toggle(SettingsPage::Video, ToggleTarget::VideoAudioLimiter, SwitchState::Off);
    });
    stand.start_clip();
    wait_settled_pcm(&mut stand);
    let clipped = stand.platform.pcm_stats().peak;
    stand.stop_clip();
    assert!(
        clipped > LIMITER_CEILING_LINEAR,
        "без лимитера +24 дБ должны превысить потолок лимитера: {clipped}"
    );

    stand.platform.reset_pcm_stats();
    stand.change_settings(|s| s.set_toggle(SettingsPage::Video, ToggleTarget::VideoAudioLimiter, SwitchState::On));
    stand.start_clip();
    wait_settled_pcm(&mut stand);
    let limited = stand.platform.pcm_stats().peak;
    stand.stop_clip();
    assert!(
        limited <= LIMITER_CEILING_LINEAR + LEVEL_TOLERANCE / 10.0,
        "с лимитером пик не выше потолка: {limited}"
    );
}

#[test]
fn wind_filter_attenuates_low_frequency_noise_before_the_encoder() {
    let mut stand = Stand::start_with(StandConfig {
        tone_hz: WIND_TEST_TONE_HZ,
        ..StandConfig::default()
    });
    stand.enter_video_mode();

    stand.start_clip();
    wait_settled_pcm(&mut stand);
    let unfiltered = stand.platform.pcm_stats().last_chunk_rms;
    stand.stop_clip();
    assert!(unfiltered > 0.0, "тон 40 Гц без фильтра слышен");

    stand.platform.reset_pcm_stats();
    stand.change_settings(|s| {
        s.open_subpage(SettingsPage::Video, HPF_PAGE);
        s.choose(HPF_PAGE, SettingChange::VideoAudioWindHpf(WindFilterHpf::Hz120));
    });
    stand.start_clip();
    wait_settled_pcm(&mut stand);
    let filtered = stand.platform.pcm_stats().last_chunk_rms;
    stand.stop_clip();
    assert!(
        filtered < unfiltered * HPF_MAX_RESIDUAL,
        "ФВЧ 120 Гц должен приглушить тон 40 Гц: было {unfiltered}, стало {filtered}"
    );
}
