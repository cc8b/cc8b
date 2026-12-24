//! The same cursor operations run on NMOS and native-mode processors.
//! Check the exact byte accessed, including page edges and pointer updates.

pub const ENTRIES: [&str; 6] = [
    "deposit", "sample", "previous", "consume", "observe", "replace",
];

pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_HOT uintptr_t cursor;
/* Byte 640 is a sentinel outside the contract. It cannot alias
 * the trap's own diagnostic storage. */
CC8B_BSS uint8_t buffer[641];

uint8_t deposit(uint8_t value) {
    uint16_t offset = (uint16_t)(cursor - (uintptr_t)buffer);
    /*@ assume(offset < 640u); @*/
    buffer[offset] = value;
    cursor += 16u;
    return value;
}

uint8_t sample(uint8_t mask) {
    uint16_t offset = (uint16_t)(cursor - (uintptr_t)buffer);
    /*@ assume(offset < 640u); @*/
    return (uint8_t)(buffer[offset] ^ mask);
}

uint8_t previous(uint8_t n) {
    uint16_t offset = (uint16_t)(cursor - (uintptr_t)(buffer + 7u));
    return (uint8_t)(buffer[offset] + n);
}

uint8_t consume(uint8_t add) {
    uint16_t offset = (uint16_t)(cursor - (uintptr_t)buffer);
    cursor += add;
    return ((volatile uint8_t *)buffer)[offset];
}

uint8_t observe(uint8_t mask) {
    uint16_t offset = (uint16_t)(cursor - (uintptr_t)buffer);
    return (uint8_t)(buffer[offset] ^ (uint8_t)offset ^ mask);
}

void replace(void) {
    *(uint16_t *)cursor = 0xa57eu;
}
"#;

pub struct Case<'a> {
    pub entry: &'static str,
    pub offset: u16,
    pub argument: u8,
    pub data: &'a [u8],
    pub access: (char, u16, u8),
    pub result: u8,
    pub next: u16,
}

pub fn exercise(mut run: impl FnMut(Case<'_>) -> u64) -> u64 {
    let data = std::array::from_fn::<_, 640, _>(|i| (i * 73 + i / 256) as u8);
    let mut clocks = 0;
    for (i, &byte) in data.iter().enumerate() {
        let offset = i as u16;
        let argument = byte ^ 0xad;
        let read = ('R', offset, byte);
        let mut check = |entry, access, result, next| {
            clocks += run(Case {
                entry,
                offset,
                argument,
                data: &data,
                access,
                result,
                next,
            });
        };
        check("deposit", ('W', offset, argument), argument, offset + 16);
        check("sample", read, byte ^ argument, offset);
        // A different bias, a write to the pointer and a second use of
        // the difference all prevent substituting the current pointer.
        if i >= 7 {
            let prev = data[i - 7];
            check(
                "previous",
                ('R', offset - 7, prev),
                prev.wrapping_add(argument),
                offset,
            );
        }
        check("consume", read, byte, offset + u16::from(argument));
        check("observe", read, byte ^ i as u8 ^ argument, offset);
    }
    clocks
}
