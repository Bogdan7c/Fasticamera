//! Параметры потока кадров (секция конфига `camera.raw_stream`).

use serde::Deserialize;

use crate::viewfinder_pacing::{JitterBufferConfig, ViewfinderPacing};

/// Бюджет кольца по умолчанию: 12 кадров RAW16 4096×3072 (12 × 25 165 824 байт) — самый тяжёлый
/// формат. Так потолок числа кадров (`snapshot_ring_max_frames = 12`, решение 139) решает для
/// любого формата, а бюджет остаётся предохранителем при смене разрешения.
pub const DEFAULT_SNAPSHOT_RING_BUDGET_BYTES: u64 = 12 * 25_165_824;

/// Параметры лизинга. Значения по умолчанию обоснованы в отчёте сессии 05.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RawFrameStreamConfig {
    /// Сколько кадр ждёт результат запроса с той же меткой, прежде чем уйти с пометкой
    /// «метаданных нет» (решение 42).
    pub pairing_timeout_ms: u32,
    /// Сколько кадров одновременно ждут пару. Каждый держит буфер камеры — входит в план пула.
    /// Если пришёл ещё один, старейший уходит без метаданных (`PairingTimedOut`) досрочно.
    pub max_pending_frames: u32,
    /// Сколько результатов ждут свой кадр (результат может прийти раньше буфера).
    pub max_buffered_results: u32,
    /// Сколько кадров видоискателя держит поток рендера: показанный сейчас + только что взятый.
    pub viewfinder_render_holds: u32,
    /// Бюджет памяти кольца снимков `KeepLast(N)`, байты. 0 — кольцо выключено (решение 41).
    /// По умолчанию — [`DEFAULT_SNAPSHOT_RING_BUDGET_BYTES`] (решение 139).
    pub snapshot_ring_budget_bytes: u64,
    /// Потолок числа кадров кольца, даже если бюджет позволяет больше. По умолчанию 12
    /// (≈ 200 мс при 60 к/с, решение 139).
    pub snapshot_ring_max_frames: u32,
    /// Сколько долей кадров одновременно держат снимки сверх кольца: доля держит буфер камеры,
    /// пока GPU не скопирует кадр, и переживает вытеснение из кольца. В `maxImages` входит
    /// только при включённом кольце.
    pub snapshot_capture_holds: u32,
    /// Запас буферов сверх расчёта (колбэк reader-а держит кадр, пока раздаёт его).
    pub pool_slack: u32,
    /// Политика видоискателя на старте (решение 53: буфер с запасом). На ходу меняется
    /// `RawFrameStream::set_viewfinder_pacing` (A/B на телефоне).
    pub viewfinder_pacing: ViewfinderPacing,
    /// Параметры буфера видоискателя. План пула всегда учитывает его ячейки, даже при
    /// `LatestWins`: переключение на ходу не должно исчерпать `maxImages` reader-а.
    pub viewfinder_jitter_buffer: JitterBufferConfig,
    /// Сколько тёплых (standby) эпох может жить одновременно, кроме показываемой (сессия 13b).
    /// 0 — тёплые запрещены. Каждая держит целый reader с полным планом пула, поэтому предел мал.
    pub max_standby_streams: u32,
    /// Запас кадров в пуле под `look-ahead` кольцевую очередь видеостабилизации (`0..=8`, сессия `video 07`).
    pub video_look_ahead_frames: u32,
    /// Кадры, которые взведённый видеопуть держит до сигнала GPU сверх ячеек видоискателя (`0..=8`). По умолчанию 0:
    /// видоискатель без записи не платит памятью. Запись задаёт значение при взводе (`set_video_pool_demand`).
    pub video_in_flight_frames: u32,
    /// Глубина очереди кадров видеопути (`EveryFrame`), в кадрах: сколько кадров камеры могут ждать, пока поток рендера
    /// занят. Значение покрывает измеренные задержки круга потока (p95 около 30 мс, редкие 55–75 мс на показ картинки
    /// экрана) с запасом: 6 кадров при 60 к/с — 100 мс. Не путать с `viewfinder_jitter_buffer.max_queued`: это глубина
    /// фото-буфера, она не меняется. Действует, только когда запись заказала глубокую очередь
    /// ([`VideoQueueDemand::VideoDepth`], `set_video_pool_demand`) — тогда пул растёт на разницу.
    pub video_queue_depth_frames: u32,
    /// Заказана ли глубокая очередь (состояние взвода, а не параметр конфига JSON).
    #[serde(skip)]
    pub video_queue_demand: VideoQueueDemand,
}

/// Какую очередь видоискателя заказывает взведённый видеопуть.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoQueueDemand {
    /// Глубина фото-буфера (`viewfinder_jitter_buffer.max_queued`): видеопуть не взведён.
    #[default]
    PhotoDepth,
    /// Глубина видеопути (`video_queue_depth_frames`): пул растёт на разницу с фото-буфером.
    VideoDepth,
}

impl Default for RawFrameStreamConfig {
    fn default() -> Self {
        Self {
            pairing_timeout_ms: 50,
            max_pending_frames: 2,
            max_buffered_results: 8,
            viewfinder_render_holds: 2,
            snapshot_ring_budget_bytes: DEFAULT_SNAPSHOT_RING_BUDGET_BYTES,
            snapshot_ring_max_frames: 12,
            // Целевой кадр + 4 кадра разбега шумодава по кольцу (освобождаются по одному после GPU fence) + запас на перекрытие.
            snapshot_capture_holds: 6,
            pool_slack: 1,
            viewfinder_pacing: ViewfinderPacing::default(),
            viewfinder_jitter_buffer: JitterBufferConfig::default(),
            max_standby_streams: 1,
            video_look_ahead_frames: 0,
            video_in_flight_frames: 0,
            video_queue_depth_frames: 6,
            video_queue_demand: VideoQueueDemand::PhotoDepth,
        }
    }
}

/// Недопустимые параметры потока.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RawFrameStreamConfigError {
    #[error("camera.raw_stream.{field} = {value}: допустимо {min}..={max}")]
    OutOfRange {
        field: &'static str,
        value: u64,
        min: u64,
        max: u64,
    },
    #[error(
        "camera.raw_stream.viewfinder_jitter_buffer: max_queued ({max_queued}) должен быть не меньше \
         reserve + 1 ({reserve} + 1), иначе буфер никогда не заполнится"
    )]
    JitterQueueTooShallow { reserve: u32, max_queued: u32 },
}

/// Наибольшая глубина look-ahead видеостабилизации в кадрах, которую пул умеет удержать: бюджет 200 мс при 60 к/с.
/// Это потолок допустимого значения, а не размер пула: пул растёт на глубину взведённой спецификации.
pub const MAX_VIDEO_LOOK_AHEAD_FRAMES: u32 = 12;

/// Границы параметров. Вынесены в константы, чтобы тесты и сообщения об ошибках не расходились.
mod bounds {
    use std::ops::RangeInclusive;

    /// Меньше 1 мс пару не поймать (колбэки кадра и результата идут разными потоками),
    /// больше секунды видоискатель отстаёт заметно.
    pub(super) const PAIRING_TIMEOUT_MS: RangeInclusive<u64> = 1..=1000;
    /// Хотя бы один кадр должен уметь ждать пару; больше 8 — перерасход буферов камеры.
    pub(super) const MAX_PENDING_FRAMES: RangeInclusive<u64> = 1..=8;
    pub(super) const MAX_BUFFERED_RESULTS: RangeInclusive<u64> = 1..=64;
    /// Рендер держит минимум один кадр; больше четырёх не бывает при двойной-тройной буферизации.
    pub(super) const VIEWFINDER_RENDER_HOLDS: RangeInclusive<u64> = 1..=4;
    /// Потолок кольца: 64 кадра 4096x3072 RAW10 уже около 1 ГиБ.
    pub(super) const SNAPSHOT_RING_MAX_FRAMES: RangeInclusive<u64> = 0..=64;
    /// Каждая доля — буфер камеры; больше двенадцати одновременно удерживаемых — уже перерасход памяти.
    pub(super) const SNAPSHOT_CAPTURE_HOLDS: RangeInclusive<u64> = 0..=12;
    pub(super) const POOL_SLACK: RangeInclusive<u64> = 0..=4;
    /// Запас больше 4 кадров — больше 66 мс задержки при 60 Гц: это уже не сглаживание дрожания.
    /// Тёплых больше четырёх — это уже второй показываемый поток по памяти (каждый reader ≈ 15 буферов).
    pub(super) const MAX_STANDBY_STREAMS: RangeInclusive<u64> = 0..=4;
    pub(super) const JITTER_RESERVE: RangeInclusive<u64> = 0..=4;
    /// Каждая ячейка — буфер камеры (RAW10 12 Мп ≈ 15 МиБ); больше 8 — перерасход памяти.
    pub(super) const JITTER_MAX_QUEUED: RangeInclusive<u64> = 1..=8;
    /// Буфер look-ahead видеостабилизации (`0..=`[`super::MAX_VIDEO_LOOK_AHEAD_FRAMES`] кадров): 200 мс бюджета при
    /// 60 кадрах/с. Пул растёт только на глубину ВЗВЕДЁННОЙ спецификации (`VideoPoolDemand`), а не на потолок.
    pub(super) const VIDEO_LOOK_AHEAD_FRAMES: RangeInclusive<u64> = 0..=super::MAX_VIDEO_LOOK_AHEAD_FRAMES as u64;
    /// Кадры в полёте у взведённого видеопути: слоты шагов (3) + запас; больше 8 — перерасход памяти.
    pub(super) const VIDEO_IN_FLIGHT_FRAMES: RangeInclusive<u64> = 0..=8;
    /// Очередь видеопути: каждая ячейка — буфер камеры; больше двенадцати (200 мс при 60 к/с) — перерасход памяти.
    pub(super) const VIDEO_QUEUE_DEPTH_FRAMES: RangeInclusive<u64> = 1..=12;
}

impl RawFrameStreamConfig {
    /// Проверяет границы каждого параметра. Бюджет кольца ограничений не имеет:
    /// любое значение осмысленно (0 выключает кольцо).
    pub fn validate(&self) -> Result<(), RawFrameStreamConfigError> {
        check_range(
            "pairing_timeout_ms",
            self.pairing_timeout_ms,
            &bounds::PAIRING_TIMEOUT_MS,
        )?;
        check_range(
            "max_pending_frames",
            self.max_pending_frames,
            &bounds::MAX_PENDING_FRAMES,
        )?;
        check_range(
            "max_buffered_results",
            self.max_buffered_results,
            &bounds::MAX_BUFFERED_RESULTS,
        )?;
        check_range(
            "viewfinder_render_holds",
            self.viewfinder_render_holds,
            &bounds::VIEWFINDER_RENDER_HOLDS,
        )?;
        check_range(
            "snapshot_ring_max_frames",
            self.snapshot_ring_max_frames,
            &bounds::SNAPSHOT_RING_MAX_FRAMES,
        )?;
        check_range(
            "snapshot_capture_holds",
            self.snapshot_capture_holds,
            &bounds::SNAPSHOT_CAPTURE_HOLDS,
        )?;
        check_range("pool_slack", self.pool_slack, &bounds::POOL_SLACK)?;
        check_range(
            "max_standby_streams",
            self.max_standby_streams,
            &bounds::MAX_STANDBY_STREAMS,
        )?;
        check_range(
            "video_look_ahead_frames",
            self.video_look_ahead_frames,
            &bounds::VIDEO_LOOK_AHEAD_FRAMES,
        )?;
        check_range(
            "video_in_flight_frames",
            self.video_in_flight_frames,
            &bounds::VIDEO_IN_FLIGHT_FRAMES,
        )?;
        check_range(
            "video_queue_depth_frames",
            self.video_queue_depth_frames,
            &bounds::VIDEO_QUEUE_DEPTH_FRAMES,
        )?;
        self.validate_jitter_buffer()
    }

    /// Проверяет число кадров в полёте видеопути (`0..=8`).
    pub fn check_video_in_flight_frames(frames: u32) -> Result<(), RawFrameStreamConfigError> {
        check_range("video_in_flight_frames", frames, &bounds::VIDEO_IN_FLIGHT_FRAMES)
    }

    /// Проверяет число кадров look-ahead для видеостабилизации (`0..=8`).
    pub fn check_video_look_ahead_frames(frames: u32) -> Result<(), RawFrameStreamConfigError> {
        check_range("video_look_ahead_frames", frames, &bounds::VIDEO_LOOK_AHEAD_FRAMES)
    }

    /// Сколько ячеек очереди `EveryFrame` вмещает поток при действующем заказе: глубина видеопути, если запись её
    /// заказала, иначе глубина фото-буфера. Никогда не меньше глубины фото-буфера.
    pub fn every_frame_queue_cells(&self) -> u32 {
        let photo_depth = self.viewfinder_jitter_buffer.max_queued.max(1);
        match self.video_queue_demand {
            VideoQueueDemand::PhotoDepth => photo_depth,
            VideoQueueDemand::VideoDepth => self.video_queue_depth_frames.max(photo_depth),
        }
    }

    /// Сколько ячеек видоискателя входит в план пула: очередь буфера (или одна ячейка
    /// `LatestWins`, если очередь короче) + кадры у потока рендера. Считается по верхней границе
    /// обеих политик: политика переключается на ходу, а `maxImages` reader-а — на всю сессию.
    pub fn viewfinder_pool_cells(&self) -> u32 {
        self.viewfinder_jitter_buffer.max_queued.max(1) + self.viewfinder_render_holds
    }

    fn validate_jitter_buffer(&self) -> Result<(), RawFrameStreamConfigError> {
        let buffer = self.viewfinder_jitter_buffer;
        check_range(
            "viewfinder_jitter_buffer.reserve",
            buffer.reserve,
            &bounds::JITTER_RESERVE,
        )?;
        check_range(
            "viewfinder_jitter_buffer.max_queued",
            buffer.max_queued,
            &bounds::JITTER_MAX_QUEUED,
        )?;
        if buffer.max_queued < buffer.reserve + 1 {
            return Err(RawFrameStreamConfigError::JitterQueueTooShallow {
                reserve: buffer.reserve,
                max_queued: buffer.max_queued,
            });
        }
        Ok(())
    }
}

/// Одно поле в границах или ошибка с именем поля.
fn check_range(
    field: &'static str,
    value: u32,
    allowed: &std::ops::RangeInclusive<u64>,
) -> Result<(), RawFrameStreamConfigError> {
    let value = u64::from(value);
    if allowed.contains(&value) {
        return Ok(());
    }
    Err(RawFrameStreamConfigError::OutOfRange {
        field,
        value,
        min: *allowed.start(),
        max: *allowed.end(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        assert_eq!(RawFrameStreamConfig::default().validate(), Ok(()));
    }

    #[test]
    fn every_bounded_field_rejects_values_outside_its_range_and_names_itself() {
        type Mutate = fn(&mut RawFrameStreamConfig);
        let cases: [(&str, Mutate, u64, u64); 16] = [
            ("pairing_timeout_ms", |c| c.pairing_timeout_ms = 0, 1, 1000),
            ("pairing_timeout_ms", |c| c.pairing_timeout_ms = 1001, 1, 1000),
            ("max_pending_frames", |c| c.max_pending_frames = 0, 1, 8),
            ("max_pending_frames", |c| c.max_pending_frames = 9, 1, 8),
            ("max_buffered_results", |c| c.max_buffered_results = 0, 1, 64),
            ("viewfinder_render_holds", |c| c.viewfinder_render_holds = 0, 1, 4),
            ("viewfinder_render_holds", |c| c.viewfinder_render_holds = 5, 1, 4),
            ("snapshot_ring_max_frames", |c| c.snapshot_ring_max_frames = 65, 0, 64),
            ("snapshot_capture_holds", |c| c.snapshot_capture_holds = 13, 0, 12),
            ("pool_slack", |c| c.pool_slack = 5, 0, 4),
            ("max_buffered_results", |c| c.max_buffered_results = 65, 1, 64),
            ("max_standby_streams", |c| c.max_standby_streams = 5, 0, 4),
            ("video_look_ahead_frames", |c| c.video_look_ahead_frames = 13, 0, 12),
            ("video_in_flight_frames", |c| c.video_in_flight_frames = 9, 0, 8),
            ("video_queue_depth_frames", |c| c.video_queue_depth_frames = 0, 1, 12),
            ("video_queue_depth_frames", |c| c.video_queue_depth_frames = 13, 1, 12),
        ];
        for (field, mutate, min, max) in cases {
            let mut config = RawFrameStreamConfig::default();
            mutate(&mut config);
            let error = config.validate().expect_err("значение вне границ должно отвергаться");
            let RawFrameStreamConfigError::OutOfRange {
                field: reported,
                min: reported_min,
                max: reported_max,
                ..
            } = error
            else {
                panic!("ожидалась ошибка границ, а не {error:?}");
            };
            assert_eq!((reported, reported_min, reported_max), (field, min, max));
        }
    }

    #[test]
    fn boundary_values_and_any_budget_are_accepted() {
        let config = RawFrameStreamConfig {
            pairing_timeout_ms: 1,
            max_pending_frames: 8,
            max_buffered_results: 64,
            viewfinder_render_holds: 1,
            snapshot_ring_budget_bytes: u64::MAX,
            snapshot_ring_max_frames: 0,
            snapshot_capture_holds: 0,
            pool_slack: 0,
            viewfinder_pacing: ViewfinderPacing::LatestWins,
            viewfinder_jitter_buffer: JitterBufferConfig {
                reserve: 0,
                max_queued: 1,
            },
            max_standby_streams: 0,
            video_look_ahead_frames: 8,
            video_in_flight_frames: 8,
            video_queue_depth_frames: 12,
            video_queue_demand: VideoQueueDemand::VideoDepth,
        };
        assert_eq!(config.validate(), Ok(()));
    }

    #[test]
    fn default_ring_is_twelve_frames_even_for_the_heaviest_raw16_format() {
        // Решение 139: 12 кадров ≈ 200 мс при 60 к/с; бюджет вмещает 12 кадров RAW16 4096×3072.
        let config = RawFrameStreamConfig::default();
        assert_eq!(config.snapshot_ring_max_frames, 12);
        assert_eq!(config.snapshot_ring_budget_bytes, 301_989_888);
        assert_eq!(config.snapshot_ring_budget_bytes / 25_165_824, 12);
        assert_eq!(config.snapshot_capture_holds, 6);
    }

    #[test]
    fn defaults_choose_the_jitter_buffer_with_one_reserve_frame() {
        let config = RawFrameStreamConfig::default();
        assert_eq!(config.viewfinder_pacing, ViewfinderPacing::JitterBuffer);
        assert_eq!(
            config.viewfinder_jitter_buffer,
            JitterBufferConfig {
                reserve: 1,
                max_queued: 2
            }
        );
        // Очередь 2 + рендер 2: ячейки считаются по верхней границе обеих политик.
        assert_eq!(config.viewfinder_pool_cells(), 4);
    }

    #[test]
    fn jitter_buffer_fields_are_bounded_and_the_queue_must_fit_the_reserve() {
        let with_buffer = |reserve, max_queued| RawFrameStreamConfig {
            viewfinder_jitter_buffer: JitterBufferConfig { reserve, max_queued },
            ..RawFrameStreamConfig::default()
        };
        assert!(matches!(
            with_buffer(5, 8).validate(),
            Err(RawFrameStreamConfigError::OutOfRange {
                field: "viewfinder_jitter_buffer.reserve",
                ..
            })
        ));
        assert!(matches!(
            with_buffer(1, 9).validate(),
            Err(RawFrameStreamConfigError::OutOfRange {
                field: "viewfinder_jitter_buffer.max_queued",
                ..
            })
        ));
        assert_eq!(
            with_buffer(2, 2).validate(),
            Err(RawFrameStreamConfigError::JitterQueueTooShallow {
                reserve: 2,
                max_queued: 2
            })
        );
        assert_eq!(with_buffer(2, 3).validate(), Ok(()));
    }

    #[test]
    fn pacing_is_read_by_name_and_unknown_buffer_keys_are_rejected() {
        let config: RawFrameStreamConfig = serde_json::from_str(
            r#"{"viewfinder_pacing": "latest_wins", "viewfinder_jitter_buffer": {"reserve": 2, "max_queued": 3}}"#,
        )
        .expect("json");
        assert_eq!(config.viewfinder_pacing, ViewfinderPacing::LatestWins);
        assert_eq!(config.viewfinder_jitter_buffer.max_queued, 3);
        // LatestWins с очередью 3: план пула всё равно держит 3 ячейки — на случай переключения.
        assert_eq!(config.viewfinder_pool_cells(), 3 + 2);
        assert!(serde_json::from_str::<RawFrameStreamConfig>(r#"{"viewfinder_jitter_buffer": {"depth": 1}}"#).is_err());
        assert!(serde_json::from_str::<RawFrameStreamConfig>(r#"{"viewfinder_pacing": "fifo"}"#).is_err());
    }
}
