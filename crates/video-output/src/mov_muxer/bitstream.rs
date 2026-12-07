//! Разбор Annex-B потоков H.264/HEVC и сборка `avcC` / `hvcC` для QuickTime `.mov`.

use thiserror::Error;

/// Ошибка разбора видеопотока при сборке `avcC`/`hvcC`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BitstreamError {
    /// В конфигурации кодека отсутствуют обязательные SPS/PPS (или VPS для HEVC).
    #[error("в конфигурации видеокодека не найдены обязательные заголовки (VPS/SPS/PPS)")]
    MissingParameterSets,
    /// Повреждённый SPS при разборе профиля/глубины битности.
    #[error("некорректный RBSP заголовка SPS: недостаточно бит")]
    MalformedSps,
}

/// Разделяет Annex-B буфер (`00 00 01` или `00 00 00 01`) на срезки отдельных NAL-юнитов без стартовых кодов.
pub fn split_annex_b_nalus(data: &[u8]) -> Vec<&[u8]> {
    let mut nalus = Vec::new();
    let mut i = 0;
    let mut nalu_start: Option<usize> = None;

    while i < data.len() {
        let start_code_len = if i + 3 <= data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            3
        } else if i + 4 <= data.len() && data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 0 && data[i + 3] == 1 {
            4
        } else {
            0
        };

        if start_code_len > 0 {
            if let Some(start) = nalu_start
                && start < i
            {
                nalus.push(&data[start..i]);
            }
            i += start_code_len;
            nalu_start = Some(i);
        } else {
            i += 1;
        }
    }

    if let Some(start) = nalu_start
        && start < data.len()
    {
        nalus.push(&data[start..]);
    }
    nalus
}

/// Проверяет, похоже ли содержимое на поток Annex-B со стартовыми кодами.
pub fn looks_like_annex_b(data: &[u8]) -> bool {
    (data.len() >= 3 && data[0] == 0 && data[1] == 0 && data[2] == 1)
        || (data.len() >= 4 && data[0] == 0 && data[1] == 0 && data[2] == 0 && data[3] == 1)
}

/// Преобразует кадр Annex-B в 4-байтовый length-prefixed формат (AVCC/HVCC) для `mdat`.
///
/// Параметрические наборы (SPS/PPS/VPS), если они дублируются внутри кадра, пропускаются
/// только тогда, когда наряду с ними есть VCL-слайсы и caller хочет чистый VCL; для
/// совместимости с `MediaCodec` оставляем не-параметрические NAL-ы или все NAL-ы,
/// а если вход уже length-prefixed, возвращаем как есть.
pub fn annex_b_to_length_prefixed(data: &[u8]) -> Vec<u8> {
    if !looks_like_annex_b(data) {
        return data.to_vec();
    }
    let nalus = split_annex_b_nalus(data);
    let total_len: usize = nalus.iter().map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(total_len);
    for nalu in nalus {
        let len = u32::try_from(nalu.len()).unwrap_or(0);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(nalu);
    }
    out
}

/// Убирает байты предотвращения эмуляции (`00 00 03` → `00 00`) из NAL RBSP.
fn strip_emulation_prevention(nalu: &[u8]) -> Vec<u8> {
    let mut rbsp = Vec::with_capacity(nalu.len());
    let mut i = 0;
    while i < nalu.len() {
        if i + 2 < nalu.len() && nalu[i] == 0 && nalu[i + 1] == 0 && nalu[i + 2] == 3 {
            rbsp.push(0);
            rbsp.push(0);
            i += 3;
        } else {
            rbsp.push(nalu[i]);
            i += 1;
        }
    }
    rbsp
}

/// Минимальный читатель бит и Exp-Golomb кодов для разбора заголовка SPS H.264/HEVC.
struct BitReader<'a> {
    bytes: &'a [u8],
    bit_pos: usize,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, bit_pos: 0 }
    }

    fn read_bit(&mut self) -> Result<u32, BitstreamError> {
        let byte_idx = self.bit_pos / 8;
        let bit_idx = 7 - (self.bit_pos % 8);
        let byte = *self.bytes.get(byte_idx).ok_or(BitstreamError::MalformedSps)?;
        self.bit_pos += 1;
        Ok(u32::from((byte >> bit_idx) & 1))
    }

    fn read_bits(&mut self, count: usize) -> Result<u32, BitstreamError> {
        let mut val = 0_u32;
        for _ in 0..count {
            val = (val << 1) | self.read_bit()?;
        }
        Ok(val)
    }

    fn skip_bits(&mut self, count: usize) -> Result<(), BitstreamError> {
        for _ in 0..count {
            let _ = self.read_bit()?;
        }
        Ok(())
    }

    fn read_ue(&mut self) -> Result<u32, BitstreamError> {
        let mut zeros = 0_usize;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return Err(BitstreamError::MalformedSps);
            }
        }
        if zeros == 0 {
            return Ok(0);
        }
        let rest = self.read_bits(zeros)?;
        Ok(((1_u32 << zeros) - 1) + rest)
    }
}

/// Извлекает `AVCDecoderConfigurationRecord` (`avcC`) из Annex-B или уже готового `avcC`.
pub fn build_avcc_from_config(csd: &[u8]) -> Result<Vec<u8>, BitstreamError> {
    // Если caller уже передал готовый AVCDecoderConfigurationRecord (`version == 1`, не Annex-B).
    if !looks_like_annex_b(csd) && csd.len() >= 7 && csd[0] == 1 {
        return Ok(csd.to_vec());
    }

    let mut sps_list: Vec<&[u8]> = Vec::new();
    let mut pps_list: Vec<&[u8]> = Vec::new();
    for nalu in split_annex_b_nalus(csd) {
        if let Some(&hdr) = nalu.first() {
            match hdr & 0x1F {
                7 => sps_list.push(nalu),
                8 => pps_list.push(nalu),
                _ => {}
            }
        }
    }
    let Some(first_sps) = sps_list.first().copied() else {
        return Err(BitstreamError::MissingParameterSets);
    };
    if first_sps.len() < 4 || pps_list.is_empty() {
        return Err(BitstreamError::MissingParameterSets);
    }

    let profile_idc = first_sps[1];
    let profile_compat = first_sps[2];
    let level_idc = first_sps[3];

    let mut avcc = Vec::with_capacity(64);
    avcc.push(1);
    avcc.push(profile_idc);
    avcc.push(profile_compat);
    avcc.push(level_idc);
    avcc.push(0xFF); // 4-byte NALU lengths (reserved 6 bits = 1 + lengthSizeMinusOne = 3)
    avcc.push(0xE0 | ((sps_list.len().min(31)) as u8));
    for sps in sps_list.iter().take(31) {
        let len = u16::try_from(sps.len()).unwrap_or(u16::MAX);
        avcc.extend_from_slice(&len.to_be_bytes());
        avcc.extend_from_slice(&sps[..usize::from(len)]);
    }
    avcc.push((pps_list.len().min(255)) as u8);
    for pps in pps_list.iter().take(255) {
        let len = u16::try_from(pps.len()).unwrap_or(u16::MAX);
        avcc.extend_from_slice(&len.to_be_bytes());
        avcc.extend_from_slice(&pps[..usize::from(len)]);
    }

    // ISO/IEC 14496-15 §5.2.4.1.1: High-профили несут поля chroma_format и bit_depth.
    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134
    ) {
        let (chroma, bit_luma, bit_chroma) = parse_h264_sps_chroma_depths(first_sps).unwrap_or((1, 0, 0));
        avcc.push(0xFC | (chroma & 0x03));
        avcc.push(0xF8 | (bit_luma & 0x07));
        avcc.push(0xF8 | (bit_chroma & 0x07));
        avcc.push(0); // numOfSequenceParameterSetExt
    }

    Ok(avcc)
}

fn parse_h264_sps_chroma_depths(sps_nalu: &[u8]) -> Result<(u8, u8, u8), BitstreamError> {
    let rbsp = strip_emulation_prevention(sps_nalu);
    if rbsp.len() < 4 {
        return Err(BitstreamError::MalformedSps);
    }
    let mut r = BitReader::new(&rbsp[4..]);
    let _seq_param_set_id = r.read_ue()?;
    let chroma_format_idc = r.read_ue()?.min(3) as u8;
    if chroma_format_idc == 3 {
        r.skip_bits(1)?;
    }
    let bit_depth_luma_minus8 = r.read_ue()?.min(7) as u8;
    let bit_depth_chroma_minus8 = r.read_ue()?.min(7) as u8;
    Ok((chroma_format_idc, bit_depth_luma_minus8, bit_depth_chroma_minus8))
}

struct HevcSpsInfo {
    profile_space: u8,
    tier_flag: u8,
    profile_idc: u8,
    profile_compatibility_flags: u32,
    constraint_indicator_flags: [u8; 6],
    level_idc: u8,
    chroma_format_idc: u8,
    bit_depth_luma_minus8: u8,
    bit_depth_chroma_minus8: u8,
    num_temporal_layers: u8,
    temporal_id_nested: u8,
}

fn parse_hevc_sps(sps_nalu: &[u8]) -> Result<HevcSpsInfo, BitstreamError> {
    let rbsp = strip_emulation_prevention(sps_nalu);
    if rbsp.len() < 15 {
        return Err(BitstreamError::MalformedSps);
    }
    // Пропускаем 2-байтный заголовок NAL HEVC.
    let mut r = BitReader::new(&rbsp[2..]);
    let _vps_id = r.read_bits(4)?;
    let max_sub_layers_minus1 = r.read_bits(3)? as u8;
    let temporal_id_nesting_flag = r.read_bits(1)? as u8;

    let profile_space = r.read_bits(2)? as u8;
    let tier_flag = r.read_bits(1)? as u8;
    let profile_idc = r.read_bits(5)? as u8;
    let profile_compatibility_flags = r.read_bits(32)?;
    let mut constraint = [0_u8; 6];
    for byte in &mut constraint {
        *byte = r.read_bits(8)? as u8;
    }
    let level_idc = r.read_bits(8)? as u8;

    let mut sub_layer_profile_present = [false; 8];
    let mut sub_layer_level_present = [false; 8];
    let sub_layers = usize::from(max_sub_layers_minus1.min(7));
    for i in 0..sub_layers {
        sub_layer_profile_present[i] = r.read_bit()? != 0;
        sub_layer_level_present[i] = r.read_bit()? != 0;
    }
    if sub_layers > 0 {
        for _ in sub_layers..8 {
            r.skip_bits(2)?;
        }
    }
    for i in 0..sub_layers {
        if sub_layer_profile_present[i] {
            r.skip_bits(88)?;
        }
        if sub_layer_level_present[i] {
            r.skip_bits(8)?;
        }
    }

    let _sps_id = r.read_ue()?;
    let chroma_format_idc = r.read_ue()?.min(3) as u8;
    if chroma_format_idc == 3 {
        r.skip_bits(1)?;
    }
    let _width = r.read_ue()?;
    let _height = r.read_ue()?;
    let conformance_window = r.read_bit()? != 0;
    if conformance_window {
        for _ in 0..4 {
            let _ = r.read_ue()?;
        }
    }
    let bit_depth_luma_minus8 = r.read_ue()?.min(7) as u8;
    let bit_depth_chroma_minus8 = r.read_ue()?.min(7) as u8;

    Ok(HevcSpsInfo {
        profile_space,
        tier_flag,
        profile_idc,
        profile_compatibility_flags,
        constraint_indicator_flags: constraint,
        level_idc,
        chroma_format_idc,
        bit_depth_luma_minus8,
        bit_depth_chroma_minus8,
        num_temporal_layers: max_sub_layers_minus1.saturating_add(1).min(7),
        temporal_id_nested: temporal_id_nesting_flag,
    })
}

/// Извлекает `HEVCDecoderConfigurationRecord` (`hvcC`) из Annex-B или готового `hvcC`.
pub fn build_hvcc_from_config(csd: &[u8]) -> Result<Vec<u8>, BitstreamError> {
    if !looks_like_annex_b(csd) && csd.len() >= 23 && csd[0] == 1 {
        return Ok(csd.to_vec());
    }

    let mut vps_list: Vec<&[u8]> = Vec::new();
    let mut sps_list: Vec<&[u8]> = Vec::new();
    let mut pps_list: Vec<&[u8]> = Vec::new();
    for nalu in split_annex_b_nalus(csd) {
        if let Some(&hdr) = nalu.first() {
            match (hdr >> 1) & 0x3F {
                32 => vps_list.push(nalu),
                33 => sps_list.push(nalu),
                34 => pps_list.push(nalu),
                _ => {}
            }
        }
    }

    let Some(first_sps) = sps_list.first().copied() else {
        return Err(BitstreamError::MissingParameterSets);
    };
    if vps_list.is_empty() || pps_list.is_empty() {
        return Err(BitstreamError::MissingParameterSets);
    }

    let sps_info = parse_hevc_sps(first_sps)?;
    let mut hvcc = Vec::with_capacity(128);
    hvcc.push(1);
    hvcc.push(((sps_info.profile_space & 0x03) << 6) | ((sps_info.tier_flag & 1) << 5) | (sps_info.profile_idc & 0x1F));
    hvcc.extend_from_slice(&sps_info.profile_compatibility_flags.to_be_bytes());
    hvcc.extend_from_slice(&sps_info.constraint_indicator_flags);
    hvcc.push(sps_info.level_idc);
    hvcc.extend_from_slice(&0xF000_u16.to_be_bytes()); // min_spatial_segmentation_idc
    hvcc.push(0xFC); // parallelismType
    hvcc.push(0xFC | (sps_info.chroma_format_idc & 0x03));
    hvcc.push(0xF8 | (sps_info.bit_depth_luma_minus8 & 0x07));
    hvcc.push(0xF8 | (sps_info.bit_depth_chroma_minus8 & 0x07));
    hvcc.extend_from_slice(&0_u16.to_be_bytes()); // avgFrameRate = 0 (unspecified)
    hvcc.push(((sps_info.num_temporal_layers & 0x07) << 3) | ((sps_info.temporal_id_nested & 1) << 2) | 3);

    let arrays: [(u8, &[&[u8]]); 3] = [(32, &vps_list), (33, &sps_list), (34, &pps_list)];
    hvcc.push(arrays.len() as u8);
    for (nal_type, items) in arrays {
        hvcc.push(0x80 | (nal_type & 0x3F));
        let count = u16::try_from(items.len()).unwrap_or(u16::MAX);
        hvcc.extend_from_slice(&count.to_be_bytes());
        for &nalu in items {
            let len = u16::try_from(nalu.len()).unwrap_or(u16::MAX);
            hvcc.extend_from_slice(&len.to_be_bytes());
            hvcc.extend_from_slice(&nalu[..usize::from(len)]);
        }
    }
    Ok(hvcc)
}
