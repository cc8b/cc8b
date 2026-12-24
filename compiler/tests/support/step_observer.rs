//! A live prefix result can use N/Z without another object read. A
//! postfix result and a volatile countdown must keep their own semantics.
pub const SOURCE: &str = r#"
#include <cc8b.h>
CC8B_HOT uint8_t cells[4];
volatile uint8_t device;
uint8_t expire(void) {
    if (--cells[1] == 0u) return 9u;
    return 3u;
}
uint8_t advance(void) {
    if (0u != ++cells[1]) return 3u;
    return 9u;
}
uint8_t test_device_step(void) {
    if (--device == 0u) return 9u;
    return 3u;
}
uint8_t test_old(void) {
    if (cells[1]-- == 0u) return 9u;
    return 3u;
}
"#;

pub const ENTRIES: [&str; 4] = ["expire", "advance", "test_device_step", "test_old"];

pub fn exercise(mut run: impl FnMut(&str, u8, bool) -> (u8, [u8; 4], u8)) {
    for name in ENTRIES {
        for before in 0..=u8::MAX {
            let after = if name == "advance" {
                before.wrapping_add(1)
            } else {
                before.wrapping_sub(1)
            };
            let tested = if name == "test_old" { before } else { after };
            let volatile = name == "test_device_step";
            let (value, cells, device) = run(name, before, volatile);
            assert_eq!(value, if tested == 0 { 9 } else { 3 }, "{name}({before})");
            assert_eq!(cells, [11, if volatile { before } else { after }, 22, 33]);
            assert_eq!(device, if volatile { after } else { before });
        }
    }
}
