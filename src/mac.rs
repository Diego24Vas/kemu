// The Python inventory derives the last three MAC octets from MD5(name).
// This digest is used only for compatibility with existing network identities.
pub fn address(name: &str) -> String {
    let mut data = name.as_bytes().to_vec();
    let bits = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend(bits.to_le_bytes());
    let mut state = [0x67452301u32, 0xefcdab89, 0x98badcfe, 0x10325476];
    let shifts = [
        [7, 12, 17, 22],
        [5, 9, 14, 20],
        [4, 11, 16, 23],
        [6, 10, 15, 21],
    ];
    for block in data.as_chunks::<64>().0 {
        let [mut a, mut b, mut c, mut d] = state;
        for i in 0..64 {
            let (f, g) = match i / 16 {
                0 => ((b & c) | (!b & d), i),
                1 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                2 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let word = u32::from_le_bytes(block[g * 4..g * 4 + 4].try_into().unwrap());
            let k = (((i + 1) as f64).sin().abs() * 4294967296.0) as u32;
            let next = b.wrapping_add(
                a.wrapping_add(f)
                    .wrapping_add(k)
                    .wrapping_add(word)
                    .rotate_left(shifts[i / 16][i % 4]),
            );
            (a, b, c, d) = (d, next, b, c);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let [a, b, c, _] = state[0].to_le_bytes();
    format!("52:54:00:{a:02x}:{b:02x}:{c:02x}")
}

#[test]
fn matches_legacy_digest() {
    assert_eq!(address("abc"), "52:54:00:90:01:50");
}
