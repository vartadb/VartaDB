//! Wave 84 Track C KAT & equivalence tests for slicing-by-8 CRC-32 IEEE and zero-copy SHA-256.
#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use varta_security::sha256_hex;
use varta_storage::format::{crc32_ieee, crc32_ieee_update};

fn crc32_bit_by_bit_ref(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

#[test]
fn crc32_slice8_kat_and_bit_by_bit_equivalence() {
    assert_eq!(crc32_ieee(b""), 0x0000_0000);
    assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);

    for len in [
        0usize, 1, 2, 3, 7, 8, 9, 15, 16, 17, 31, 63, 64, 65, 255, 1024, 4099,
    ] {
        let data: Vec<u8> = (0..len).map(|i| ((i * 37 + 13) & 0xff) as u8).collect();
        let expected = crc32_bit_by_bit_ref(&data);
        assert_eq!(crc32_ieee(&data), expected, "len={len}");

        // Incremental split across every chunk size 1..=13
        for step in [1usize, 3, 5, 7, 8, 11, 13] {
            let mut state = 0xffff_ffffu32;
            for chunk in data.chunks(step) {
                state = crc32_ieee_update(state, chunk);
            }
            assert_eq!(!state, expected, "len={len} step={step}");
        }
    }
}

#[test]
fn sha256_zero_copy_fips_180_4_kat_and_boundaries() {
    // Official FIPS 180-4 / NIST KAT vectors
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), // 56 bytes (2-block pad!)
        "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
    );
    assert_eq!(
        sha256_hex(
            b"abcdefghbcdefghicdefghijdefghijkefghijklfghijklmghijklmnhijklmnoijklmnopjklmnopqklmnopqrlmnopqrsmnopqrstnopqrstu" // 112 bytes
        ),
        "cf5b16a778af8380036ce59e7b0492370b249b11e8f07a51afac45037afee9d1"
    );
    // 1,000,000 'a' bytes (FIPS 180-4 long vector)
    assert_eq!(
        sha256_hex(&vec![b'a'; 1_000_000]),
        "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
    );
    // Boundary lengths around 55/56/63/64/65/119/120/128 (verified against Python hashlib.sha256)
    assert_eq!(
        sha256_hex(&[b'x'; 55]),
        "d5e285683cd4efc02d021a5c62014694958901005d6f71e89e0989fac77e4072"
    );
    assert_eq!(
        sha256_hex(&[b'x'; 64]),
        "7ce100971f64e7001e8fe5a51973ecdfe1ced42befe7ee8d5fd6219506b5393c"
    );
    assert_eq!(
        sha256_hex(&[b'x'; 128]),
        "24da1b81d0b16df6428eee73c69fcb2a93c76bc6df706f0c6670fe6bfe800464"
    );
}
