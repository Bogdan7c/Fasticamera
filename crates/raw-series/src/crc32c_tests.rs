//! Тесты CRC32C: известные векторы, равенство путей, независимость от нарезки.

use super::*;

/// Детерминированный «случайный» поток байт (xorshift): воспроизводим без внешних крейтов.
fn pseudo_random_bytes(length: usize, mut seed: u64) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(length);
    for _ in 0..length {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        bytes.push((seed >> 24) as u8);
    }
    bytes
}

fn crc_on(backend: Crc32cBackend, bytes: &[u8]) -> u32 {
    let mut crc = Crc32c::with_backend(backend);
    crc.update(bytes);
    crc.finalize()
}

#[test]
fn rfc3720_vectors_match_on_every_backend() {
    // Векторы из RFC 3720, приложение B.4.
    let zeros = [0u8; 32];
    let ones = [0xFFu8; 32];
    let ascending: Vec<u8> = (0..32u8).collect();
    let descending: Vec<u8> = (0..32u8).rev().collect();
    for backend in [Crc32cBackend::Table, Crc32cBackend::Hardware] {
        assert_eq!(crc_on(backend, &zeros), 0x8A91_36AA, "{backend:?}: 32 нулей");
        assert_eq!(crc_on(backend, &ones), 0x62A8_AB43, "{backend:?}: 32 байта 0xFF");
        assert_eq!(crc_on(backend, &ascending), 0x46DD_794E, "{backend:?}: 0..31");
        assert_eq!(crc_on(backend, &descending), 0x113F_DB5C, "{backend:?}: 31..0");
        assert_eq!(
            crc_on(backend, b"123456789"),
            0xE306_9283,
            "{backend:?}: контрольная строка"
        );
        assert_eq!(crc_on(backend, b""), 0, "{backend:?}: пустой ввод");
    }
}

#[test]
fn hardware_and_table_agree_on_random_data_of_every_tail_length() {
    // Длины 0..40 покрывают все остатки от деления на 8 и переход через границу 8 байт.
    for length in 0..40 {
        let bytes = pseudo_random_bytes(length, 0x9E37_79B9_7F4A_7C15 + length as u64);
        assert_eq!(
            crc_on(Crc32cBackend::Hardware, &bytes),
            crc_on(Crc32cBackend::Table, &bytes),
            "длина {length}"
        );
    }
    let big = pseudo_random_bytes(1 << 20, 42);
    assert_eq!(
        crc_on(Crc32cBackend::Hardware, &big),
        crc_on(Crc32cBackend::Table, &big)
    );
}

#[test]
fn chunked_updates_equal_one_shot() {
    let bytes = pseudo_random_bytes(10_007, 7);
    let one_shot = crc32c(&bytes);
    let mut chunked = Crc32c::new();
    // Нарезка на куски разной длины, не кратной 8: проверяет, что хвост не теряется.
    for piece in bytes.chunks(333) {
        chunked.update(piece);
    }
    assert_eq!(chunked.finalize(), one_shot);
}

#[test]
fn a_single_flipped_bit_changes_the_checksum() {
    let mut bytes = pseudo_random_bytes(4096, 3);
    let before = crc32c(&bytes);
    bytes[2000] ^= 0x01;
    assert_ne!(crc32c(&bytes), before);
}

#[test]
fn fastest_backend_is_hardware_on_dev_and_phone_cpus() {
    // Если процессор умеет аппаратный путь, `new()` обязан его взять (иначе 15 МБ на кадр
    // считались бы побайтово). На процессоре без инструкции допустим запасной путь.
    let expected = Crc32c::fastest_backend();
    assert_eq!(Crc32c::new().backend(), expected);
    assert_eq!(
        Crc32c::with_backend(Crc32cBackend::Table).backend(),
        Crc32cBackend::Table
    );
}
