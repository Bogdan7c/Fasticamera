//! CRC32C (полином Кастаньоли, как в iSCSI/RFC 3720) — собственная реализация.
//!
//! Зачем свой модуль: для ядра не берём молодые непроверенные крейты (решение владельца), а
//! контрольная сумма кадра считается на каждом из ~60 кадров в секунду по 15 МБ — нужен
//! аппаратный путь, а не побайтовый цикл.
//!
//! Пути вычисления (все дают одинаковый результат — это проверяют тесты):
//! * aarch64 (телефон): инструкция `CRC32CX` через `std::arch::aarch64::__crc32cd`, выбирается в
//!   рантайме по `is_aarch64_feature_detected!("crc")`;
//! * x86_64 (ПК, стенд): `_mm_crc32_u64` из SSE4.2, выбирается по `is_x86_feature_detected!("sse4.2")`;
//! * запасной: таблица на 256 слов, побайтово — работает везде.
//!
//! Соглашение: начальное значение регистра `0xFFFF_FFFF`, итог инвертируется, биты отражены
//! (так же, как у `crc32c` в других программах: проверка «123456789» даёт `0xE3069283`).

/// Отражённый полином Кастаньоли (0x1EDC6F41, биты в обратном порядке).
const REFLECTED_POLYNOMIAL: u32 = 0x82F6_3B78;

/// Таблица для побайтового пути, строится на этапе компиляции: без неё запасной путь
/// пришлось бы считать по биту на байт.
const BYTE_TABLE: [u32; 256] = build_byte_table();

const fn build_byte_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut byte_value = 0usize;
    while byte_value < 256 {
        let mut register = byte_value as u32;
        let mut bit = 0;
        while bit < 8 {
            // Сдвиг вправо; если выпал единичный бит — «вычитаем» полином (xor).
            register = if register & 1 == 1 {
                (register >> 1) ^ REFLECTED_POLYNOMIAL
            } else {
                register >> 1
            };
            bit += 1;
        }
        table[byte_value] = register;
        byte_value += 1;
    }
    table
}

/// Какой путь вычисления использует этот процессор.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Crc32cBackend {
    /// Аппаратные инструкции процессора (aarch64 `CRC32C*` или x86_64 `SSE4.2`).
    Hardware,
    /// Таблица по байту: запасной путь.
    Table,
}

/// Накопитель CRC32C: можно подавать данные кусками, итог не зависит от нарезки.
#[derive(Debug, Clone, Copy)]
pub struct Crc32c {
    /// Регистр «в процессе»: до финальной инверсии.
    register: u32,
    backend: Crc32cBackend,
}

impl Default for Crc32c {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32c {
    /// Начало расчёта; путь выбирается по возможностям процессора.
    pub fn new() -> Self {
        Self::with_backend(Self::fastest_backend())
    }

    /// Начало расчёта на заданном пути. Для тестов (сверка путей) и бенчмарков; если
    /// запрошен `Hardware`, а процессор его не умеет, берётся `Table`.
    pub fn with_backend(requested: Crc32cBackend) -> Self {
        let backend = match requested {
            Crc32cBackend::Hardware if hardware_available() => Crc32cBackend::Hardware,
            Crc32cBackend::Hardware | Crc32cBackend::Table => Crc32cBackend::Table,
        };
        Self {
            register: u32::MAX,
            backend,
        }
    }

    /// Самый быстрый доступный на этом процессоре путь.
    pub fn fastest_backend() -> Crc32cBackend {
        if hardware_available() {
            Crc32cBackend::Hardware
        } else {
            Crc32cBackend::Table
        }
    }

    /// Какой путь реально выбран.
    pub fn backend(&self) -> Crc32cBackend {
        self.backend
    }

    /// Добавляет байты к расчёту.
    pub fn update(&mut self, bytes: &[u8]) {
        self.register = match self.backend {
            Crc32cBackend::Hardware => update_hardware(self.register, bytes),
            Crc32cBackend::Table => update_table(self.register, bytes),
        };
    }

    /// Итоговое значение (накопитель после этого можно продолжать: регистр не портится).
    pub fn finalize(&self) -> u32 {
        !self.register
    }
}

/// CRC32C целого куска байт за один вызов.
pub fn crc32c(bytes: &[u8]) -> u32 {
    let mut crc = Crc32c::new();
    crc.update(bytes);
    crc.finalize()
}

/// Запасной путь: по байту через таблицу.
fn update_table(mut register: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        let index = ((register ^ u32::from(byte)) & 0xFF) as usize;
        register = (register >> 8) ^ BYTE_TABLE[index];
    }
    register
}

#[cfg(target_arch = "aarch64")]
fn hardware_available() -> bool {
    std::arch::is_aarch64_feature_detected!("crc")
}

#[cfg(target_arch = "x86_64")]
fn hardware_available() -> bool {
    std::arch::is_x86_feature_detected!("sse4.2")
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn hardware_available() -> bool {
    false
}

/// Аппаратный путь; вызывается только если `hardware_available()` вернула истину
/// (так выбирает `with_backend`), иначе — таблица.
#[cfg(target_arch = "aarch64")]
fn update_hardware(register: u32, bytes: &[u8]) -> u32 {
    // SAFETY: функция вызывается только при `backend == Hardware`, а он выставляется
    // лишь после того, как `is_aarch64_feature_detected!("crc")` подтвердил инструкцию.
    unsafe { update_aarch64(register, bytes) }
}

#[cfg(target_arch = "x86_64")]
fn update_hardware(register: u32, bytes: &[u8]) -> u32 {
    // SAFETY: то же — `Hardware` выбирается только после проверки `sse4.2` в рантайме.
    unsafe { update_x86_64(register, bytes) }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
fn update_hardware(register: u32, bytes: &[u8]) -> u32 {
    update_table(register, bytes)
}

/// aarch64: по 8 байт инструкцией `CRC32CX`, хвост — по байту `CRC32CB`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "crc")]
unsafe fn update_aarch64(mut register: u32, bytes: &[u8]) -> u32 {
    use std::arch::aarch64::{__crc32cb, __crc32cd};
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word_bytes = [0u8; 8];
        word_bytes.copy_from_slice(chunk);
        // Загрузка little-endian: инструкция считает байты в порядке памяти.
        // Интринсики безопасны внутри функции с включённой фичей `crc` (target_feature 1.1).
        register = __crc32cd(register, u64::from_le_bytes(word_bytes));
    }
    for &byte in chunks.remainder() {
        register = __crc32cb(register, byte);
    }
    register
}

/// x86_64: по 8 байт `CRC32 r64, r/m64` (SSE4.2), хвост — по байту.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.2")]
unsafe fn update_x86_64(register: u32, bytes: &[u8]) -> u32 {
    use std::arch::x86_64::{_mm_crc32_u8, _mm_crc32_u64};
    // Инструкция принимает и отдаёт 64-битный регистр, значащие только младшие 32 бита.
    let mut wide_register = u64::from(register);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in &mut chunks {
        let mut word_bytes = [0u8; 8];
        word_bytes.copy_from_slice(chunk);
        // Интринсики безопасны внутри функции с включённой фичей `sse4.2` (target_feature 1.1).
        wide_register = _mm_crc32_u64(wide_register, u64::from_le_bytes(word_bytes));
    }
    let mut narrow_register = wide_register as u32;
    for &byte in chunks.remainder() {
        narrow_register = _mm_crc32_u8(narrow_register, byte);
    }
    narrow_register
}

#[cfg(test)]
#[path = "crc32c_tests.rs"]
mod tests;
