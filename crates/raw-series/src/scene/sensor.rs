//! Датчики сцены: виды, описание из платформы, показание и имена файлов.
//!
//! Все датчики пишутся ОДНИМ механизмом (FR89): показание — время и несколько чисел `f32`, а что за числа,
//! говорит описание датчика. Поэтому гироскоп, гравитация, акселерометр, необработанные датчики и датчики
//! производителя (свет, мерцание) различаются видом ([`SensorKind`]), а не отдельным кодом.
//!
//! Описание хранится как отдала платформа (E87): сцену читают на другой машине и через годы, и по нему должно
//! быть понятно, что за датчик и с какой точностью он снимал.

use std::fmt;

use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use shell_contract::clock::BoottimeNanos;

use super::files::{ACCEL_FILE_NAME, ACCEL_UNCAL_FILE_NAME, GRAVITY_FILE_NAME, GYRO_FILE_NAME, GYRO_UNCAL_FILE_NAME};

/// Сколько чисел может быть в одном показании датчика производителя.
pub const MAX_SENSOR_VALUES: usize = 16;
/// Сколько символов в имени датчика производителя в имени файла: хватает на «android-sensor-light».
const MAX_SLUG_CHARS: usize = 48;
/// Начало имени файла датчика производителя.
pub(super) const VENDOR_FILE_PREFIX: &str = "sensor-";
/// Хвост имени любого файла датчика.
pub(super) const SENSOR_FILE_SUFFIX: &str = ".jsonl";

/// Вид датчика. Известные виды пишутся в файл с постоянным именем и числом значений; `Vendor` — всё остальное.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SensorKind {
    /// Угловая скорость, рад/с: x, y, z.
    Gyroscope,
    /// Направление «вниз» без движения руки, м/с²: x, y, z.
    Gravity,
    /// Ускорение, м/с²: x, y, z.
    Accelerometer,
    /// Угловая скорость без поправки на смещение нуля и оценка этого смещения: x, y, z, смещение x, y, z.
    GyroscopeUncalibrated,
    /// Ускорение без поправки на смещение нуля и оценка смещения: x, y, z, смещение x, y, z.
    AccelerometerUncalibrated,
    /// Датчик производителя (свет, цвет, мерцание): число значений называет его описание.
    Vendor,
}

impl SensorKind {
    /// Все известные виды в порядке, в котором читатель оборванной сцены ищет их файлы.
    pub(super) const KNOWN: [Self; 5] = [
        Self::Gyroscope,
        Self::Gravity,
        Self::Accelerometer,
        Self::GyroscopeUncalibrated,
        Self::AccelerometerUncalibrated,
    ];

    /// Сколько чисел в показании; `None` — у датчика производителя их число своё.
    pub fn fixed_value_count(self) -> Option<u8> {
        match self {
            Self::Gyroscope | Self::Gravity | Self::Accelerometer => Some(3),
            Self::GyroscopeUncalibrated | Self::AccelerometerUncalibrated => Some(6),
            Self::Vendor => None,
        }
    }

    /// Постоянное имя файла известного вида; `None` — у датчика производителя имя зависит от его типа.
    pub(super) fn fixed_file_name(self) -> Option<&'static str> {
        match self {
            Self::Gyroscope => Some(GYRO_FILE_NAME),
            Self::Gravity => Some(GRAVITY_FILE_NAME),
            Self::Accelerometer => Some(ACCEL_FILE_NAME),
            Self::GyroscopeUncalibrated => Some(GYRO_UNCAL_FILE_NAME),
            Self::AccelerometerUncalibrated => Some(ACCEL_UNCAL_FILE_NAME),
            Self::Vendor => None,
        }
    }

    /// Вид файла по имени; `None` — это не файл датчика. Так читатель сцены без итога находит датчики.
    pub(super) fn of_file_name(name: &str) -> Option<Self> {
        let known = Self::KNOWN
            .into_iter()
            .find(|kind| kind.fixed_file_name() == Some(name));
        known.or_else(|| {
            let slug = name
                .strip_prefix(VENDOR_FILE_PREFIX)?
                .strip_suffix(SENSOR_FILE_SUFFIX)?;
            (!slug.is_empty()).then_some(Self::Vendor)
        })
    }
}

/// Режим отчёта датчика: как платформа выдаёт его показания.
///
/// Свой тип формата, а не тип платформы: сцену читают на другой машине, и слова формата не должны зависеть от
/// того, как называется перечисление в приложении. «Иной» несёт число платформы как есть.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SensorReporting {
    /// Показания идут с заданной частотой.
    Continuous,
    /// Показание только при изменении значения (датчики света).
    OnChange,
    /// Одно показание, затем датчик выключается.
    OneShot,
    /// Событие по особому условию (шаг, значимое движение).
    SpecialTrigger,
    /// Платформа назвала режим, которого формат не знает, или вернула ошибку.
    Other { code: i32 },
}

/// Описание датчика, как его отдала платформа.
///
/// Необязательные поля — то, чего платформа не сообщила: в файле `null`, а не выдуманное число (ноль, `-1` — тоже
/// настоящие значения, их платформа отдаёт, и они хранятся как есть). Так NDK не отдаёт версию и предел измерения (они
/// есть только в Java API).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SensorDescriptor {
    pub kind: SensorKind,
    /// Имя датчика (`Sensor.getName`).
    pub name: String,
    /// Производитель (`Sensor.getVendor`).
    pub vendor: String,
    /// Числовой тип платформы (`Sensor.getType`).
    pub platform_type: i32,
    /// Строковый тип платформы (`Sensor.getStringType`): по нему назван файл датчика производителя.
    pub platform_string_type: String,
    /// Версия датчика (`Sensor.getVersion`); `None` — платформа не сообщила.
    pub version: Option<i32>,
    /// Шаг значений датчика, в единицах значений; `None` — не сообщён: у гироскопа и гравитации приложения шаг
    /// не спрашивали (вектор идёт через общие кольца приложения), а выдуманный ноль был бы ложью.
    pub resolution: Option<f32>,
    /// Предел измерения, в единицах значений; `None` — платформа не сообщила.
    pub max_range: Option<f32>,
    /// Самый короткий период между показаниями, мкс, как сообщила платформа (`ASensor_getMinDelay`); 0 — датчик
    /// событийный; `None` — не сообщён: у гироскопа и гравитации приложения его не спрашивали (вектор идёт через
    /// общие кольца приложения), а ноль значил бы «событийный» — это была бы ложь (E103).
    pub min_delay_us: Option<i32>,
    /// Частота, которую у платформы просили; `None` — не просили, платформа выбрала сама.
    pub requested_rate_hz: Option<f32>,
    /// Сколько чисел в показании.
    pub value_count: u8,
    /// Режим отчёта; `None` — платформа не сообщила.
    pub reporting_mode: Option<SensorReporting>,
    /// Будящий ли датчик (будит процессор, когда он спит); `None` — платформа не сообщила. У одного строкового
    /// типа бывает и будящий, и обычный датчик.
    pub is_wake_up: Option<bool>,
    /// Сколько показаний помещается в аппаратную очередь датчика, как отдала платформа (`-1` у неё — «недопустимо»,
    /// и так оно и хранится: описание не чинится). `None` — платформу не спрашивали.
    pub fifo_max_events: Option<i32>,
    /// Сколько показаний аппаратной очереди зарезервировано за этим датчиком, как отдала платформа; `None` — не
    /// спрашивали.
    pub fifo_reserved_events: Option<i32>,
}

/// Описание датчика не годится для записи.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum InvalidSensorDescriptor {
    #[error("датчик «{name}»: у вида {kind:?} в показании {expected} чисел, а в описании {declared}")]
    ValueCountMismatch {
        name: String,
        kind: SensorKind,
        expected: u8,
        declared: u8,
    },
    #[error("датчик «{name}»: чисел в показании {declared}, допустимо от 1 до {MAX_SENSOR_VALUES}")]
    ValueCountOutOfRange { name: String, declared: u8 },
    #[error("датчик «{name}»: поле «{field}» — не число")]
    NotFinite { name: String, field: &'static str },
    #[error("датчик «{name}»: тип платформы «{string_type}» не даёт имени файла (нужны латинские буквы или цифры)")]
    NoSlug { name: String, string_type: String },
}

impl SensorDescriptor {
    /// Проверяет описание до создания файла: число значений и числа без `NaN`.
    pub(super) fn validate(&self) -> Result<(), InvalidSensorDescriptor> {
        let name = || self.name.clone();
        match self.kind.fixed_value_count() {
            Some(expected) if expected != self.value_count => {
                return Err(InvalidSensorDescriptor::ValueCountMismatch {
                    name: name(),
                    kind: self.kind,
                    expected,
                    declared: self.value_count,
                });
            }
            None if self.value_count == 0 || usize::from(self.value_count) > MAX_SENSOR_VALUES => {
                return Err(InvalidSensorDescriptor::ValueCountOutOfRange {
                    name: name(),
                    declared: self.value_count,
                });
            }
            Some(_) | None => {}
        }
        let numbers = [
            ("resolution", self.resolution),
            ("max_range", self.max_range),
            ("requested_rate_hz", self.requested_rate_hz),
        ];
        for (field, value) in numbers {
            if value.is_some_and(|value| !value.is_finite()) {
                return Err(InvalidSensorDescriptor::NotFinite { name: name(), field });
            }
        }
        Ok(())
    }
}

/// Имя датчика в имени файла: строчные латинские буквы и цифры через дефис.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct SensorSlug(String);

impl SensorSlug {
    /// Делает имя из строкового типа платформы: `android.sensor.light` → `android-sensor-light`. `None` — в типе
    /// нет ни одной латинской буквы или цифры.
    pub(super) fn from_platform_type(string_type: &str) -> Option<Self> {
        let mut slug = String::new();
        for symbol in string_type.chars() {
            if symbol.is_ascii_alphanumeric() {
                slug.push(symbol.to_ascii_lowercase());
            } else if !slug.is_empty() && !slug.ends_with('-') {
                slug.push('-');
            }
        }
        slug.truncate(MAX_SLUG_CHARS);
        let slug = slug.trim_end_matches('-');
        (!slug.is_empty()).then(|| Self(slug.to_owned()))
    }

    /// Имя файла; `copy` — какой по счёту датчик с таким типом (со второго к имени добавляется номер).
    pub(super) fn file_name(&self, copy: usize) -> String {
        match copy {
            0 | 1 => format!("{VENDOR_FILE_PREFIX}{}{SENSOR_FILE_SUFFIX}", self.0),
            copy => format!("{VENDOR_FILE_PREFIX}{}-{copy}{SENSOR_FILE_SUFFIX}", self.0),
        }
    }
}

/// Номер датчика: порядок, в котором их открывали ([`super::SceneWriter::open_sensor`]). У читателя это номер в
/// списке [`super::SceneReader::sensors`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SensorStreamId(pub(super) u16);

impl SensorStreamId {
    pub(super) fn position(self) -> usize {
        usize::from(self.0)
    }
}

/// Показание содержит больше чисел, чем бывает у датчика.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("в показании {given} чисел, а больше {MAX_SENSOR_VALUES} не бывает")]
pub struct TooManySensorValues {
    pub given: usize,
}

/// Числа показания: массив на месте, без кучи (400 показаний в секунду не должны выделять память).
#[derive(Clone, Copy)]
pub struct SensorValues {
    count: u8,
    numbers: [f32; MAX_SENSOR_VALUES],
}

impl SensorValues {
    pub fn from_slice(values: &[f32]) -> Result<Self, TooManySensorValues> {
        if values.len() > MAX_SENSOR_VALUES {
            return Err(TooManySensorValues { given: values.len() });
        }
        let mut numbers = [0.0; MAX_SENSOR_VALUES];
        numbers[..values.len()].copy_from_slice(values);
        // Длина проверена выше и не больше 16: в `u8` она всегда помещается.
        Ok(Self {
            count: values.len() as u8,
            numbers,
        })
    }

    /// Три числа (x, y, z): обычные показания гироскопа, гравитации и акселерометра.
    pub fn triple(x: f32, y: f32, z: f32) -> Self {
        let mut numbers = [0.0; MAX_SENSOR_VALUES];
        numbers[..3].copy_from_slice(&[x, y, z]);
        Self { count: 3, numbers }
    }

    pub fn as_slice(&self) -> &[f32] {
        &self.numbers[..usize::from(self.count)]
    }
}

/// Сравнение числа за числом: показания равны, когда равны длина и каждое число.
impl PartialEq for SensorValues {
    fn eq(&self, other: &Self) -> bool {
        self.as_slice() == other.as_slice()
    }
}

impl fmt::Debug for SensorValues {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_list().entries(self.as_slice()).finish()
    }
}

impl Serialize for SensorValues {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.as_slice())
    }
}

impl<'de> Deserialize<'de> for SensorValues {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ValuesVisitor;

        impl<'de> Visitor<'de> for ValuesVisitor {
            type Value = SensorValues;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "список из не более {MAX_SENSOR_VALUES} чисел")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut sequence: A) -> Result<Self::Value, A::Error> {
                let mut numbers = [0.0f32; MAX_SENSOR_VALUES];
                let mut count = 0usize;
                while let Some(number) = sequence.next_element::<f32>()? {
                    let slot = numbers
                        .get_mut(count)
                        .ok_or_else(|| serde::de::Error::custom(TooManySensorValues { given: count + 1 }))?;
                    *slot = number;
                    count += 1;
                }
                Ok(SensorValues {
                    // Не больше `MAX_SENSOR_VALUES`: цикл выше не пускает дальше.
                    count: count as u8,
                    numbers,
                })
            }
        }

        deserializer.deserialize_seq(ValuesVisitor)
    }
}

/// Одно показание датчика: когда снято и какие числа.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SensorSample {
    pub time: BoottimeNanos,
    pub values: SensorValues,
}

impl SensorSample {
    pub fn new(time: BoottimeNanos, values: &[f32]) -> Result<Self, TooManySensorValues> {
        Ok(Self {
            time,
            values: SensorValues::from_slice(values)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descriptor(kind: SensorKind, value_count: u8) -> SensorDescriptor {
        SensorDescriptor {
            kind,
            name: "тест".to_owned(),
            vendor: "тест".to_owned(),
            platform_type: 1,
            platform_string_type: "android.sensor.test".to_owned(),
            version: Some(1),
            resolution: Some(0.01),
            max_range: Some(100.0),
            min_delay_us: Some(2_500),
            requested_rate_hz: Some(400.0),
            value_count,
            reporting_mode: Some(SensorReporting::Continuous),
            is_wake_up: Some(false),
            fifo_max_events: Some(3_000),
            fifo_reserved_events: Some(0),
        }
    }

    #[test]
    fn slug_is_made_of_latin_letters_and_digits_only() {
        let slug = |text| SensorSlug::from_platform_type(text).map(|slug| slug.0);
        assert_eq!(slug("android.sensor.light"), Some("android-sensor-light".to_owned()));
        assert_eq!(slug("..Com.OPlus//Rear_ALS.."), Some("com-oplus-rear-als".to_owned()));
        assert_eq!(slug("свет"), None, "в кириллице нет букв для имени файла");
        assert_eq!(slug(""), None);
        let long = slug(&"a.".repeat(100)).expect("имя из длинного типа");
        assert!(long.len() <= MAX_SLUG_CHARS && !long.ends_with('-'), "{long}");
    }

    #[test]
    fn second_sensor_of_the_same_type_gets_a_numbered_file() {
        let slug = SensorSlug::from_platform_type("android.sensor.light").expect("имя");
        assert_eq!(slug.file_name(1), "sensor-android-sensor-light.jsonl");
        assert_eq!(slug.file_name(2), "sensor-android-sensor-light-2.jsonl");
    }

    #[test]
    fn file_names_map_back_to_kinds_and_foreign_names_do_not() {
        for kind in SensorKind::KNOWN {
            let name = kind.fixed_file_name().expect("имя известного вида");
            assert_eq!(SensorKind::of_file_name(name), Some(kind));
        }
        assert_eq!(SensorKind::of_file_name("sensor-light.jsonl"), Some(SensorKind::Vendor));
        for foreign in [
            "sensor-.jsonl",
            "audio.jsonl",
            "sensor-light.json",
            "main-0000.frames.jsonl",
        ] {
            assert_eq!(SensorKind::of_file_name(foreign), None, "«{foreign}»");
        }
    }

    #[test]
    fn descriptor_value_count_must_match_the_kind() {
        assert!(descriptor(SensorKind::Gyroscope, 3).validate().is_ok());
        assert!(descriptor(SensorKind::GyroscopeUncalibrated, 6).validate().is_ok());
        assert!(descriptor(SensorKind::Vendor, 16).validate().is_ok());
        for (kind, count) in [
            (SensorKind::Gyroscope, 6),
            (SensorKind::AccelerometerUncalibrated, 3),
            (SensorKind::Vendor, 0),
            (SensorKind::Vendor, 17),
        ] {
            assert!(descriptor(kind, count).validate().is_err(), "{kind:?} × {count}");
        }
    }

    #[test]
    fn descriptor_numbers_must_be_finite() {
        let mut broken = descriptor(SensorKind::Vendor, 2);
        broken.max_range = Some(f32::INFINITY);
        assert!(matches!(
            broken.validate(),
            Err(InvalidSensorDescriptor::NotFinite { field: "max_range", .. })
        ));
    }

    #[test]
    fn descriptor_with_nothing_reported_is_written_as_null_and_read_back_as_none() {
        let mut unreported = descriptor(SensorKind::Vendor, 4);
        unreported.version = None;
        unreported.max_range = None;
        unreported.reporting_mode = None;
        unreported.is_wake_up = None;
        unreported.fifo_max_events = None;
        unreported.fifo_reserved_events = None;
        assert!(unreported.validate().is_ok(), "«не сообщено» — годное описание");

        let json = serde_json::to_value(&unreported).expect("запись");
        for field in [
            "version",
            "max_range",
            "reporting_mode",
            "is_wake_up",
            "fifo_max_events",
            "fifo_reserved_events",
        ] {
            assert_eq!(json[field], serde_json::Value::Null, "{field}: в файле явное null");
        }
        let back: SensorDescriptor = serde_json::from_value(json).expect("чтение");
        assert_eq!(back, unreported);
    }

    #[test]
    fn descriptor_written_before_optional_fields_existed_still_reads_with_none() {
        let mut json = serde_json::to_value(descriptor(SensorKind::Gyroscope, 3)).expect("запись");
        let fields = json.as_object_mut().expect("объект");
        for field in [
            "reporting_mode",
            "is_wake_up",
            "fifo_max_events",
            "fifo_reserved_events",
        ] {
            fields.remove(field);
        }
        let back: SensorDescriptor = serde_json::from_value(json).expect("чтение без полей");
        assert_eq!(
            (back.reporting_mode, back.is_wake_up, back.fifo_max_events),
            (None, None, None)
        );
        assert_eq!(back.version, Some(1), "прежние поля на месте");
    }

    #[test]
    fn reporting_mode_words_are_stable_and_unknown_mode_keeps_the_platform_code() {
        let text = |mode| serde_json::to_string(&mode).expect("запись");
        assert_eq!(text(SensorReporting::OnChange), r#"{"kind":"on_change"}"#);
        assert_eq!(text(SensorReporting::Other { code: 7 }), r#"{"kind":"other","code":7}"#);
        let back: SensorReporting = serde_json::from_str(r#"{"kind":"other","code":7}"#).expect("чтение");
        assert_eq!(back, SensorReporting::Other { code: 7 });
    }

    #[test]
    fn values_round_trip_through_json_bit_for_bit() {
        let numbers = [
            0.0,
            -0.0,
            1.0e-45,
            f32::MIN_POSITIVE,
            f32::MAX,
            -f32::MAX,
            0.1,
            9.806_65,
            -123.456_79,
        ];
        let values = SensorValues::from_slice(&numbers).expect("девять чисел");
        let text = serde_json::to_string(&values).expect("запись");
        let back: SensorValues = serde_json::from_str(&text).expect("чтение");
        let bits = |values: &SensorValues| {
            values
                .as_slice()
                .iter()
                .map(|number| number.to_bits())
                .collect::<Vec<_>>()
        };
        assert_eq!(bits(&back), bits(&values), "{text}");
    }

    #[test]
    fn more_than_sixteen_values_do_not_fit_and_do_not_parse() {
        assert_eq!(
            SensorValues::from_slice(&[0.0; 17]).expect_err("17 чисел"),
            TooManySensorValues { given: 17 }
        );
        let seventeen = format!("[{}]", ["0.0"; 17].join(","));
        assert!(serde_json::from_str::<SensorValues>(&seventeen).is_err());
        assert_eq!(
            serde_json::from_str::<SensorValues>("[]")
                .expect("пустой список")
                .as_slice(),
            &[] as &[f32]
        );
    }
}
