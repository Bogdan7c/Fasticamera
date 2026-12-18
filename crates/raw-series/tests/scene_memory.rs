//! Память чтения сцены не растёт с её длиной, а числа с плавающей точкой датчиков проходят круг записи
//! без потери ни одного бита.
//!
//! Этот файл — отдельный бинарь теста: в нём стоит счётчик выделений памяти (`#[global_allocator]`). Счёт
//! ведётся по потокам, поэтому тесты могут идти параллельно, а чужие выделения в замер не попадают. Читатель
//! не запускает потоков, так что вся его память записывается на поток теста.

#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

mod common;
mod damage_support;
mod scene_support;

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::path::Path;

use damage_support::*;
use raw_series::scene::synthetic::{SyntheticAct, SyntheticFrameLayout, SyntheticScenePlan};
use raw_series::scene::{
    AudioLine, FrameQuery, JournalAtClosing, SceneClosing, SceneEnding, SceneItem, SceneLimits, SceneReader,
    SceneStream, SceneWriter, SensorKind, SensorLine, verify_scene,
};
use raw_series::{FrameIndex, GyroPolicy};
use scene_support::sensors::{TestSensor, gravity_as_samples, gyro_as_samples};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravitySample, GravityVector};
use shell_contract::motion::{AngularVelocity, GyroSample};

// --- Счётчик памяти ----------------------------------------------------------------------------------

thread_local! {
    // Инициализатор уже `const`; clippy 1.97 ложно ругается только для aarch64-linux-android (тот же приём —
    // `fasticamera-app/src/panic_report.rs`). `expect` сам станет ошибкой, когда это починят.
    /// Сколько байт сейчас занято выделениями этого потока.
    #[cfg_attr(
        target_os = "android",
        expect(
            clippy::missing_const_for_thread_local,
            reason = "ложное срабатывание: инициализатор уже const"
        )
    )]
    static LIVE_BYTES: Cell<isize> = const { Cell::new(0) };
    /// Наибольшее такое число с начала замера.
    #[cfg_attr(
        target_os = "android",
        expect(
            clippy::missing_const_for_thread_local,
            reason = "ложное срабатывание: инициализатор уже const"
        )
    )]
    static PEAK_BYTES: Cell<isize> = const { Cell::new(0) };
}

fn account(delta: isize) {
    LIVE_BYTES.with(|live| {
        let now = live.get() + delta;
        live.set(now);
        PEAK_BYTES.with(|peak| peak.set(peak.get().max(now)));
    });
}

struct CountingAllocator;

// SAFETY: все вызовы пересылаются системному распределителю как есть; счёт только читает размеры из `Layout`
// и не трогает выделенную память.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: условия `layout` те же, что у вызывающего.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            account(layout.size() as isize);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: условия `layout` те же, что у вызывающего.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            account(layout.size() as isize);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        account(-(layout.size() as isize));
        // SAFETY: указатель и `layout` получены от этого же распределителя.
        unsafe { System.dealloc(pointer, layout) };
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: указатель и `layout` получены от этого же распределителя, `new_size` не нуль.
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if !moved.is_null() {
            account(new_size as isize - layout.size() as isize);
        }
        moved
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Выполняет работу и возвращает результат и ПИК занятой памяти над уровнем, с которого работа началась.
fn measure_peak<Output>(work: impl FnOnce() -> Output) -> (Output, usize) {
    let baseline = LIVE_BYTES.with(Cell::get);
    PEAK_BYTES.with(|peak| peak.set(baseline));
    let output = work();
    let peak = PEAK_BYTES.with(Cell::get) - baseline;
    (output, usize::try_from(peak).unwrap_or(0))
}

// --- Сцены двух длин ----------------------------------------------------------------------------------

/// Кадров в файле: от этого зависит размер индекса, который читатель честно держит в памяти (один сегмент).
const FRAMES_PER_SEGMENT: u64 = 200;
const SHORT_STEPS: u32 = 800;
/// Длинная сцена во столько раз длиннее короткой.
const LENGTH_RATIO: u32 = 20;

/// Допуск роста пика, байт на лишний сегмент. На сегмент в памяти честно лежит строка оглавления: описание
/// сегмента, его кусок в тексте манифеста, запись таблицы потока. Измерено около 0,5 КиБ на сегмент; допуск
/// в четыре раза щедрее. Индекс одного сегмента (200 кадров с полным ответом камеры) — около 114 КиБ, то есть
/// «растёт по кадрам» этот допуск не проглотит: у нашей длинной сцены он составляет мегабайты.
const TABLE_ROW_BYTES_PER_EXTRA_SEGMENT: usize = 2 * 1024;
/// Постоянная добавка к допуску: буферы окон разной длины, округления распределителя.
const FIXED_SLACK_BYTES: usize = 64 * 1024;

fn scene_plan(label: &str, steps: u32) -> SyntheticScenePlan {
    let layout = SyntheticFrameLayout::SMALL;
    SyntheticScenePlan {
        limits: SceneLimits {
            scene_bytes: u64::MAX,
            segment_bytes: layout.frame_length() * FRAMES_PER_SEGMENT,
        },
        acts: vec![
            SyntheticAct::Frames(steps / 2),
            SyntheticAct::OpenSecondary,
            SyntheticAct::Frames(steps - steps / 2),
        ],
        with_audio: true,
        ..SyntheticScenePlan::plain(scene_id(label), 0)
    }
}

struct Peaks {
    short: usize,
    long: usize,
}

impl Peaks {
    /// Вырос ли пик с длиной сцены сверх допуска на строки оглавления.
    fn grew_with_length(&self, extra_segments: u64) -> bool {
        let allowed = self.short + FIXED_SLACK_BYTES + extra_segments as usize * TABLE_ROW_BYTES_PER_EXTRA_SEGMENT;
        self.long > allowed
    }
}

/// Операция чтения, память которой меряется.
struct ReadingOperation {
    name: &'static str,
    run: fn(&Path) -> u64,
    /// Растёт ли прочитанное с длиной сцены (проверка, что длинная сцена прочитана по-настоящему).
    work_scales_with_length: bool,
}

impl ReadingOperation {
    fn new(name: &'static str, run: fn(&Path) -> u64) -> Self {
        Self {
            name,
            run,
            work_scales_with_length: true,
        }
    }
}

/// Операции чтения. Каждая возвращает число прочитанного: его сверяют, чтобы работа не была пустой.
fn timeline_pass_with_bytes(path: &Path) -> u64 {
    let reader = SceneReader::open(path).expect("открыть");
    let mut buffer = vec![0u8; frame_record_bytes() as usize];
    let mut frames = 0;
    for item in reader.timeline() {
        if let SceneItem::Frame(frame) = item.expect("лента") {
            frame.bytes.read_into(&mut buffer).expect("байты кадра");
            frames += 1;
        }
    }
    frames
}

fn random_access(path: &Path) -> u64 {
    let mut reader = SceneReader::open(path).expect("открыть");
    let mut buffer = vec![0u8; frame_record_bytes() as usize];
    let mut reached = 0;
    for stream in [SceneStream::Main, SceneStream::Secondary] {
        let count = reader.frame_count(stream).expect("кадров");
        // Прыжки по всей сцене в обе стороны: каждый раз другой сегмент.
        for step in 0..64u64 {
            let index = (step * 37 % 64) * (count - 1) / 63;
            let frame = reader.frame(stream, FrameIndex(index)).expect("кадр по номеру");
            frame.bytes.read_into(&mut buffer).expect("байты кадра");
            let sequence = frame.passport.sequence;
            let timestamp = frame.passport.sensor_timestamp;
            for query in [
                FrameQuery::Sequence(sequence),
                FrameQuery::At(timestamp),
                FrameQuery::LatestAtOrBefore(timestamp),
            ] {
                assert_eq!(
                    reader.find_frame(stream, query).expect("поиск"),
                    Some(FrameIndex(index)),
                    "{stream} {index}"
                );
            }
            reached += 1;
        }
    }
    reached
}

fn sensors_and_audio(path: &Path) -> u64 {
    let reader = SceneReader::open(path).expect("открыть");
    let mut seen = 0u64;
    let mut last_gyro_time = reader.facts().started.boottime;
    for line in reader.gyro_lines() {
        if let SensorLine::Sample(sample) = line.expect("строка") {
            last_gyro_time = sample.time;
            seen += 1;
        }
    }
    seen += reader.gravity_lines().count() as u64;
    let audio = reader.audio().expect("в сцене есть звук");
    for line in audio.lines() {
        if let AudioLine::Block(block) = line.expect("строка звука") {
            assert_eq!(
                audio.read_block(&block).expect("байты блока").len() as u64,
                block.length
            );
            seen += 1;
        }
    }
    // Окна по секунде по всей сцене.
    let mut from = reader.facts().started.boottime.as_nanos();
    while from < last_gyro_time.as_nanos() {
        let to = from + 1_000_000_000;
        let window = reader
            .gyro_between(
                BoottimeNanos::from_nanos(from),
                BoottimeNanos::from_nanos(to),
                GyroPolicy::default(),
            )
            .expect("окно гироскопа");
        seen += window.samples.len() as u64;
        from = to;
    }
    seen
}

fn verification(path: &Path) -> u64 {
    let report = verify_scene(path).expect("проверка");
    report.streams.iter().map(|stream| stream.frames).sum()
}

/// Имитация ошибки: индекс всей сцены в памяти (все кадры ленты в одном `Vec`).
fn hold_the_whole_index(path: &Path) -> u64 {
    let reader = SceneReader::open(path).expect("открыть");
    let all: Vec<_> = reader
        .timeline()
        .map(|item| item.expect("лента"))
        .filter(|item| matches!(item, SceneItem::Frame(_)))
        .collect();
    all.len() as u64
}

#[test]
fn reading_memory_does_not_grow_with_the_length_of_the_scene() {
    let short = scene_from_plan("memory-short", &scene_plan("memory-short", SHORT_STEPS));
    let long = scene_from_plan("memory-long", &scene_plan("memory-long", SHORT_STEPS * LENGTH_RATIO));
    let segments_of = |path: &Path| {
        let reader = SceneReader::open(path).expect("открыть");
        reader.segments(SceneStream::Main).expect("сегменты").len() as u64
            + reader.segments(SceneStream::Secondary).expect("сегменты").len() as u64
    };
    let extra_segments = segments_of(&long.path) - segments_of(&short.path);
    assert!(
        extra_segments >= 100,
        "длинная сцена должна быть длиннее по сегментам, лишних: {extra_segments}"
    );

    let operations = [
        ReadingOperation::new("лента с чтением байт", timeline_pass_with_bytes),
        // Число прыжков у произвольного доступа постоянно: работа с длиной сцены не растёт.
        ReadingOperation {
            work_scales_with_length: false,
            ..ReadingOperation::new("произвольный доступ", random_access)
        },
        ReadingOperation::new("датчики, звук и окна гироскопа", sensors_and_audio),
        ReadingOperation::new("проверка сцены", verification),
    ];
    let mut failures = Vec::new();
    for ReadingOperation {
        name,
        run: operation,
        work_scales_with_length: work_scales,
    } in operations
    {
        let (short_work, short_peak) = measure_peak(|| operation(&short.path));
        let (long_work, long_peak) = measure_peak(|| operation(&long.path));
        eprintln!(
            "{name}: пик {short_peak} Б на короткой, {long_peak} Б на длинной; лишних сегментов {extra_segments}, \
             рост на сегмент {} Б (работы {short_work} и {long_work})",
            long_peak.saturating_sub(short_peak) / extra_segments as usize
        );
        if work_scales {
            assert!(
                long_work > short_work,
                "{name}: длинная сцена прочитана не полностью ({long_work} против {short_work})"
            );
        }
        let peaks = Peaks {
            short: short_peak,
            long: long_peak,
        };
        if peaks.grew_with_length(extra_segments) {
            failures.push(format!("{name}: пик вырос с {short_peak} до {long_peak} Б"));
        }
    }
    assert!(failures.is_empty(), "память чтения растёт с длиной сцены: {failures:?}");

    // Контроль самого допуска: тот же замер ловит читателя, который держит индекс всей сцены.
    let (_, short_peak) = measure_peak(|| hold_the_whole_index(&short.path));
    let (held, long_peak) = measure_peak(|| hold_the_whole_index(&long.path));
    eprintln!("индекс всей сцены в памяти: пик {short_peak} Б на короткой, {long_peak} Б на длинной");
    // Основная камера снимает всю сцену, вторая — вторую половину.
    let steps = u64::from(SHORT_STEPS * LENGTH_RATIO);
    assert_eq!(held, steps + steps / 2, "имитация прочитала не всю сцену");
    assert!(
        Peaks {
            short: short_peak,
            long: long_peak
        }
        .grew_with_length(extra_segments),
        "допуск не отличает «держать индекс всей сцены» от «постоянной памяти»: {short_peak} -> {long_peak}"
    );
}

// --- Круг записи f32 ----------------------------------------------------------------------------------

/// Простой генератор псевдослучайных чисел (xorshift64*): без новых зависимостей, один зерно — один набор.
struct Xorshift(u64);

impl Xorshift {
    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Конечное f32: то из любых битов (любые порядки, в том числе денормализованные), то из рабочего
    /// диапазона датчика.
    fn next_finite_f32(&mut self) -> f32 {
        loop {
            let random = self.next_u64();
            let bits = if random & 1 == 0 {
                (random >> 32) as u32
            } else {
                let sign = ((random >> 1) & 1) as u32;
                let exponent = 100 + ((random >> 2) % 51) as u32;
                let mantissa = ((random >> 40) as u32) & 0x007F_FFFF;
                (sign << 31) | (exponent << 23) | mantissa
            };
            let value = f32::from_bits(bits);
            if value.is_finite() {
                return value;
            }
        }
    }
}

const ROUND_TRIP_SAMPLES: usize = 70_000;

#[test]
fn gyro_values_survive_the_write_read_circle_bit_for_bit() {
    let mut generator = Xorshift(0x9E37_79B9_7F4A_7C15);
    // Крайние значения идут первыми: нули обоих знаков, наименьшие числа, предел, «неудобные» дроби.
    let mut values: Vec<f32> = vec![
        0.0,
        -0.0,
        f32::MIN_POSITIVE,
        f32::from_bits(1),
        f32::from_bits(0x007F_FFFF),
        f32::MAX,
        f32::MIN,
        0.1,
        -1.0e-7,
        16_777_217.0,
        std::f32::consts::PI,
        1.0e-45,
    ];
    while values.len() < ROUND_TRIP_SAMPLES * 3 {
        values.push(generator.next_finite_f32());
    }
    let samples: Vec<GyroSample> = values
        .chunks_exact(3)
        .enumerate()
        .map(|(position, axes)| GyroSample {
            time: BoottimeNanos::from_nanos(1_000_000_000 + position as i64 * 2_500_000),
            velocity: AngularVelocity {
                x_rad_per_s: axes[0],
                y_rad_per_s: axes[1],
                z_rad_per_s: axes[2],
            },
        })
        .collect();

    // Гравитация — тем же набором чисел, прочитанным с конца: у неё свои поля, но тот же путь записи.
    let gravity: Vec<GravitySample> = values
        .rchunks_exact(3)
        .enumerate()
        .map(|(position, axes)| GravitySample {
            time: BoottimeNanos::from_nanos(1_000_000_000 + position as i64 * 20_000_000),
            vector: GravityVector {
                x: axes[0],
                y: axes[1],
                z: axes[2],
            },
        })
        .collect();

    let dir = common::TestDir::new("memory-f32");
    let path = dir.path().join("scene");
    let mut writer = SceneWriter::create(&path, scene_start("f32-circle", unlimited())).expect("создать");
    let mut gyro_sensor = TestSensor::open(&mut writer, SensorKind::Gyroscope);
    for batch in samples.chunks(1000) {
        gyro_sensor.append(&mut writer, &gyro_as_samples(batch));
    }
    let mut gravity_sensor = TestSensor::open(&mut writer, SensorKind::Gravity);
    for batch in gravity.chunks(1000) {
        gravity_sensor.append(&mut writer, &gravity_as_samples(batch));
    }
    let _ = writer
        .finish(SceneClosing {
            ending: SceneEnding::Stopped,
            end_facts: common::facts(),
            journal: JournalAtClosing::Missing {
                reason: "в этом тесте журнала нет".to_owned(),
            },
            reader_pool_exhaustions: 0,
        })
        .expect("закрыть");

    let bits_of = |sample: &GyroSample| {
        vec![
            sample.velocity.x_rad_per_s.to_bits(),
            sample.velocity.y_rad_per_s.to_bits(),
            sample.velocity.z_rad_per_s.to_bits(),
        ]
    };
    let reader = SceneReader::open(&path).expect("открыть");
    let mut compared = 0usize;
    for (line, expected) in reader.gyro_lines().zip(&samples) {
        let SensorLine::Sample(read) = line.expect("строка") else {
            panic!("потеря вместо показания")
        };
        assert_eq!(read.time, expected.time);
        let read_bits: Vec<u32> = read.values.as_slice().iter().map(|value| value.to_bits()).collect();
        assert_eq!(
            read_bits,
            bits_of(expected),
            "показание {compared}: {expected:?} стало {read:?}"
        );
        compared += 1;
    }
    assert_eq!(compared, samples.len(), "прочитано не всё");

    // Второй путь чтения — окно по времени — отдаёт те же биты.
    let first = samples[0].time;
    let last = samples[samples.len() - 1].time;
    let window = reader.gyro_between(first, last, GyroPolicy::default()).expect("окно");
    assert_eq!(window.samples.len(), samples.len());
    for (read, expected) in window.samples.iter().zip(&samples) {
        assert_eq!(bits_of(read), bits_of(expected));
    }

    // Гравитация проходит тот же круг: проходом по строкам и окном по времени.
    let gravity_bits = |sample: &GravitySample| {
        vec![
            sample.vector.x.to_bits(),
            sample.vector.y.to_bits(),
            sample.vector.z.to_bits(),
        ]
    };
    let mut compared_gravity = 0usize;
    for (line, expected) in reader.gravity_lines().zip(&gravity) {
        let SensorLine::Sample(read) = line.expect("строка") else {
            panic!("потеря вместо показания")
        };
        let read_bits: Vec<u32> = read.values.as_slice().iter().map(|value| value.to_bits()).collect();
        assert_eq!(
            read_bits,
            gravity_bits(expected),
            "показание гравитации {compared_gravity}"
        );
        compared_gravity += 1;
    }
    assert_eq!(compared_gravity, gravity.len());
    let window = reader
        .gravity_between(gravity[0].time, gravity[gravity.len() - 1].time)
        .expect("окно гравитации");
    assert_eq!(window.inside.len(), gravity.len());
    for (read, expected) in window.inside.iter().zip(&gravity) {
        assert_eq!(gravity_bits(read), gravity_bits(expected));
    }
}
