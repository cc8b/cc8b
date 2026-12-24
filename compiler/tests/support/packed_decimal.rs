// Independent reference for the decimal adjustment table below:
// Sean Young, The Undocumented Z80 Documented v0.6, section 4.7, printed page 16
// (table credited to Stefano Donati/Ramsoft):
// https://sam.speccy.cz/asm/undoc_z80_documented.pdf
// These nine correction rows and separate carry rule deliberately do not use
// the implementation's two correction predicates. Only ADD/ADC (N=0) is used.
pub fn decimal_adjust(before: u8, carry: bool, half: bool) -> (u8, bool) {
    const ROWS: [[u8; 7]; 9] = [
        [0, 0, 9, 0, 0, 9, 0x00],
        [0, 0, 9, 1, 0, 9, 0x06],
        [0, 0, 8, 2, 10, 15, 0x06],
        [0, 10, 15, 0, 0, 9, 0x60],
        [1, 0, 15, 0, 0, 9, 0x60],
        [1, 0, 15, 1, 0, 9, 0x66],
        [1, 0, 15, 2, 10, 15, 0x66],
        [0, 9, 15, 2, 10, 15, 0x66],
        [0, 10, 15, 1, 0, 9, 0x66],
    ];
    let high = before / 16;
    let low = before % 16;
    let matching: Vec<_> = ROWS
        .iter()
        .filter(|row| {
            u8::from(carry) == row[0]
                && high >= row[1]
                && high <= row[2]
                && (row[3] == 2 || u8::from(half) == row[3])
                && low >= row[4]
                && low <= row[5]
        })
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "DAA table: {before:02x}, C={carry}, H={half}"
    );
    let after_carry = carry || if low <= 9 { high >= 10 } else { high >= 9 };
    (before.wrapping_add(matching[0][6]), after_carry)
}
pub fn raw_add(width: u8, left: u32, right: u32) -> u32 {
    let mut carry = false;
    let mut result = 0;
    for byte in 0..width {
        let a = (left >> (byte * 8)) as u8;
        let b = (right >> (byte * 8)) as u8;
        let binary = u16::from(a) + u16::from(b) + u16::from(carry);
        let raw = binary as u8;
        // Binary ADD/ADC half-carry from the bit-four transition, independently
        // of both the production nibble sum and the DAA correction table.
        let half = (a ^ b ^ raw) & 0x10 != 0;
        let (adjusted, outgoing) = decimal_adjust(raw, binary >= 256, half);
        result |= u32::from(adjusted) << (byte * 8);
        carry = outgoing;
    }
    result
}
