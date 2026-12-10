//! Зазоры между сэмплами файла: наши копии (дубль фронтальной камеры, заполнитель переворота) не стоят вплотную к
//! соседям. Тест идёт по пути, как у файла: метки кормления -> усечение до мкс (шкала кодера и контейнера) ->
//! кадровая сетка декодера (`ffmpeg -fps_mode passthrough`, выходная шкала `1/fps`). Две метки в одной ячейке
//! сетки — именно то `non monotonically increasing dts ... 70 >= 70`, которое поймал смоук на телефоне.

use super::*;

const FILE_FPS: i64 = 60;
const BASE: i64 = 1_000_000_000;
/// Номинальный интервал фронтальной камеры 30 к/с.
const FRONT_INTERVAL_NS: i64 = 33_333_333;
/// Реальная камера чуть медленнее номинала (29,94 к/с): фаза кадров относительно сетки файла «плывёт» по всем
/// положениям, а не стоит на центре ячейки (на ровных 33 333 333 нс слияние в ячейку случайно не проявляется).
const FRONT_DRIFTING_INTERVAL_NS: i64 = 33_400_000;

fn front(ts: i64) -> FeedFrame {
    FeedFrame {
        sensor_ts_ns: ts,
        facing: LensFacing::Front,
        stream: 2,
    }
}

fn back(ts: i64) -> FeedFrame {
    FeedFrame {
        sensor_ts_ns: ts,
        facing: LensFacing::Back,
        stream: 1,
    }
}

/// Один записанный сэмпл файла.
#[derive(Debug, Clone, Copy)]
struct Written {
    pts_ns: i64,
    copy: EncoderCopy,
}

/// Метка кодера в мкс: `MediaCodec` усекает наносекунды (так метка попадает в контейнер).
fn encoder_us(pts_ns: i64) -> i64 {
    pts_ns / 1_000
}

/// Ячейка кадровой сетки декодера (округление к ближайшему кадру файла) относительно первого сэмпла.
fn decoder_grid_cell(pts_us: i64, first_us: i64) -> i64 {
    ((pts_us - first_us) * FILE_FPS + 500_000).div_euclid(1_000_000)
}

/// Детерминированный джиттер сенсора в диапазоне `±amplitude_ns`: `splitmix64` от номера кадра (без `rand`, тест
/// воспроизводим; простая линейная последовательность дала бы всего два разных интервала).
fn jitter_ns(index: i64, amplitude_ns: i64) -> i64 {
    let mut mixed = (index as u64).wrapping_add(0x9E37_79B9_7F4A_7C15);
    mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    mixed ^= mixed >> 31;
    let span = (2 * amplitude_ns + 1) as u64;
    (mixed % span) as i64 - amplitude_ns
}

/// Ставит копии плана в порядке файла и возвращает записанные сэмплы.
fn write_all(feed: &mut EncoderFeed, frame: FeedFrame) -> Vec<Written> {
    let FeedDecision::Write(plan) = feed.plan(frame) else {
        return Vec::new();
    };
    let mut written = Vec::new();
    if let Some(duplicate) = plan.owed_duplicate_pts_ns {
        feed.commit(None, EncoderCopy::FrontDuplicate, duplicate, CopyOutcome::Queued, 0);
        written.push(Written {
            pts_ns: duplicate,
            copy: EncoderCopy::FrontDuplicate,
        });
    }
    feed.commit(
        Some(frame),
        EncoderCopy::Primary,
        plan.primary_pts_ns,
        CopyOutcome::Queued,
        0,
    );
    written.push(Written {
        pts_ns: plan.primary_pts_ns,
        copy: EncoderCopy::Primary,
    });
    written
}

/// Проверяет весь файл: метки строго растут в мкс, а соседи любой копии лежат в других ячейках сетки декодера.
fn assert_copies_never_share_a_grid_cell(written: &[Written]) {
    let first_us = encoder_us(written[0].pts_ns);
    for pair in written.windows(2) {
        let (earlier, later) = (encoder_us(pair[0].pts_ns), encoder_us(pair[1].pts_ns));
        assert!(later > earlier, "метки кодера в мкс обязаны строго расти: {pair:?}");
        let involves_copy = pair.iter().any(|sample| sample.copy != EncoderCopy::Primary);
        if involves_copy {
            assert_ne!(
                decoder_grid_cell(earlier, first_us),
                decoder_grid_cell(later, first_us),
                "копия слилась с соседом в одну ячейку сетки декодера: {pair:?}"
            );
        }
    }
}

#[test]
fn jittered_front_30_in_a_60_file_never_puts_a_duplicate_next_to_a_neighbor() {
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let mut written = Vec::new();
    for index in 0..600 {
        let ts = BASE + index * FRONT_DRIFTING_INTERVAL_NS + jitter_ns(index, 2_000_000);
        written.extend(write_all(&mut feed, front(ts)));
    }
    assert_copies_never_share_a_grid_cell(&written);
    let counters = feed.counters();
    assert!(
        counters.front_doubled_frames > 0,
        "дубли по-прежнему пишутся там, где для них есть место"
    );
    assert!(
        counters.front_duplicate_collided > 0,
        "дубль, которому не нашлось места, считается, а не пропадает молча: {counters:?}"
    );
    assert_eq!(counters.non_monotonic.total(), 0, "живые кадры не теряются ради копий");
}

#[test]
fn nominal_front_30_keeps_every_duplicate_despite_the_gap_rule() {
    // Ровные 33 333 333 нс: зазор от дубля до следующего кадра на 1 нс короче периода файла (16 666 666 + 1) —
    // допуск на усечение до мкс не должен из-за этого убивать дубли у идеальной камеры.
    let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
    let mut written = Vec::new();
    for index in 0..100 {
        written.extend(write_all(&mut feed, front(BASE + index * FRONT_INTERVAL_NS)));
    }
    assert_eq!(feed.counters().front_duplicate_collided, 0);
    assert_eq!(feed.counters().front_doubled_frames, 99);
    assert_copies_never_share_a_grid_cell(&written);
}

#[test]
fn flip_filler_stops_one_file_period_before_the_first_live_frame_whatever_its_offset() {
    // Первый кадр новой камеры может прийти в любой точке сетки заполнителя: раньше последний слот ставился за
    // 1 нс до него (`bound - 1`) и сливался с ним в одну ячейку декодера.
    let period_ns = 1_000_000_000 / FILE_FPS;
    for offset_ns in (1..period_ns).step_by(250_001) {
        let mut feed = EncoderFeed::new(VideoFps::Fps60, RecordBoundary::from_nanos(BASE));
        let mut written = write_all(&mut feed, back(BASE));
        feed.note_stream_inactive(BASE);
        let first_live = front(BASE + 10 * period_ns + offset_ns);
        assert!(feed.announce_first_live_frame(first_live));
        let now = first_live.sensor_ts_ns + 1_000;
        for slot in feed.due_filler(now) {
            feed.commit(
                None,
                EncoderCopy::TransitionFiller,
                slot.pts_ns,
                CopyOutcome::Queued,
                now,
            );
            written.push(Written {
                pts_ns: slot.pts_ns,
                copy: EncoderCopy::TransitionFiller,
            });
        }
        written.extend(write_all(&mut feed, first_live));
        assert_eq!(
            written.last().map(|sample| sample.copy),
            Some(EncoderCopy::Primary),
            "первый живой кадр записан, а не отброшен охраной монотонности"
        );
        assert_copies_never_share_a_grid_cell(&written);
        let last_filler = written[written.len() - 2];
        assert!(
            first_live.sensor_ts_ns - last_filler.pts_ns >= period_ns - 1_000,
            "смещение {offset_ns}: заполнитель вплотную к кадру: {last_filler:?}"
        );
    }
}
