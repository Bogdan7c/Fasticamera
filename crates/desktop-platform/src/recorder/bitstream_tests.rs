//! Нарезка потока: границы кадров, наборы параметров и независимость от того, какими кусками пришли байты.

use shell_contract::video_recorder::VideoCodecKind;

use super::{AccessUnit, AccessUnitSplitter};

/// NAL HEVC: два байта заголовка и тело.
fn hevc(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut nal = vec![kind << 1, 1];
    nal.extend_from_slice(body);
    nal
}

/// NAL H.264: один байт заголовка и тело.
fn h264(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut nal = vec![0x60 | kind];
    nal.extend_from_slice(body);
    nal
}

/// Поток из NAL с длинными стартовыми кодами.
fn stream(nals: &[Vec<u8>]) -> Vec<u8> {
    nals.iter().flat_map(|nal| [&[0, 0, 0, 1][..], nal].concat()).collect()
}

fn split(codec: VideoCodecKind, bytes: &[u8], chunk: usize) -> Vec<AccessUnit> {
    let mut splitter = AccessUnitSplitter::new(codec);
    let mut units = Vec::new();
    for part in bytes.chunks(chunk) {
        splitter.push(part, &mut units);
    }
    splitter.finish(&mut units);
    units
}

#[test]
fn hevc_frames_are_cut_at_delimiters_and_parameter_sets_leave_the_payload() {
    let (vps, sps, pps) = (hevc(32, &[5]), hevc(33, &[6]), hevc(34, &[7]));
    let (aud, idr, trail) = (hevc(35, &[0x50]), hevc(19, &[0x80, 9, 9]), hevc(1, &[0x80, 8]));
    let bytes = stream(&[
        aud.clone(),
        vps.clone(),
        sps.clone(),
        pps.clone(),
        idr.clone(),
        aud.clone(),
        trail.clone(),
        aud,
        trail.clone(),
    ]);

    // Куски по одному, по три и целиком дают один и тот же результат: граница может пройти внутри стартового кода.
    for chunk in [1, 3, bytes.len()] {
        let units = split(VideoCodecKind::Hevc, &bytes, chunk);
        assert_eq!(units.len(), 3, "кусками по {chunk}");
        assert_eq!(
            units[0].parameter_sets,
            stream(&[vps.clone(), sps.clone(), pps.clone()])
        );
        assert_eq!(units[0].payload, stream(std::slice::from_ref(&idr)));
        assert!(units[0].is_keyframe);
        assert_eq!(units[1].payload, stream(std::slice::from_ref(&trail)));
        assert!(units[1].parameter_sets.is_empty() && !units[1].is_keyframe);
        assert_eq!(units[2], units[1]);
    }
}

#[test]
fn a_stream_without_delimiters_is_cut_at_the_first_slice_of_the_next_picture() {
    let sei = hevc(39, &[1, 2]);
    let first = hevc(19, &[0x80, 1]);
    // Второй слайс той же картинки: бит первого слайса не стоит.
    let second_slice = hevc(19, &[0x00, 2]);
    let next = hevc(1, &[0x80, 3]);
    let bytes = stream(&[first.clone(), second_slice.clone(), sei.clone(), next.clone()]);
    let units = split(VideoCodecKind::Hevc, &bytes, 2);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].payload, stream(&[first, second_slice]));
    assert_eq!(
        units[1].payload,
        stream(&[sei, next]),
        "SEI перед картинкой — часть её кадра"
    );
}

#[test]
fn h264_frames_keep_sei_and_lose_parameter_sets_and_delimiters() {
    let (aud, sps, pps) = (h264(9, &[0xF0]), h264(7, &[1]), h264(8, &[2]));
    let (sei, idr, non_idr) = (h264(6, &[3]), h264(5, &[0x88]), h264(1, &[0x9A]));
    let bytes = stream(&[
        aud.clone(),
        sps.clone(),
        pps.clone(),
        sei.clone(),
        idr.clone(),
        aud,
        non_idr.clone(),
    ]);
    let units = split(VideoCodecKind::H264, &bytes, 4);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].parameter_sets, stream(&[sps, pps]));
    assert_eq!(units[0].payload, stream(&[sei, idr]));
    assert!(units[0].is_keyframe && !units[1].is_keyframe);
    assert_eq!(units[1].payload, stream(&[non_idr]));
}

#[test]
fn zeros_before_the_next_start_code_do_not_stick_to_the_frame() {
    let slice = hevc(1, &[0x80, 4]);
    let mut bytes = stream(std::slice::from_ref(&slice));
    bytes.extend_from_slice(&[0, 0, 0]);
    bytes.extend(stream(std::slice::from_ref(&slice)));
    let units = split(VideoCodecKind::Hevc, &bytes, 1);
    assert_eq!(units.len(), 2);
    assert_eq!(units[0].payload, stream(std::slice::from_ref(&slice)));
}
