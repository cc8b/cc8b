//! Compare packed byte updates with the unfused lowering, including malformed
//! decimal digits. Do not assume decimal inputs or a zero starting carry.
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;

use eightbit_c::{c99, z80};
use support::Native;

const SOURCE: &str = r#"
#include <cc8b.h>
uint8_t counters[8];
void advance(uint8_t select, uint16_t amount) {
    uint8_t *p = counters + ((select & 1u) * 4u);
    uint32_t n = (uint32_t)p[0] | ((uint32_t)p[1] << 8) | ((uint32_t)p[2] << 16);
    n = eb_bcd_add24(n, (uint32_t)amount);
    p[0] = (uint8_t)n;
    p[1] = (uint8_t)(n >> 8);
    p[2] = (uint8_t)(n >> 16);
}
"#;

fn compile(source: &str) -> c99::ir::Program {
    c99::compile(source, &[], &["advance".into()], true).unwrap()
}

#[test]
fn packed_updates_match_snapshots_for_both_destinations_and_full_digit_domain() {
    let p = compile(SOURCE);
    let mut reference = Native::program(
        &p,
        z80::backend::EmitOptions {
            copy_coalescing: false,
            ..Default::default()
        },
    );
    let mut optimized = Native::program(&p, Default::default());
    assert!(
        optimized.code < reference.code,
        "{} vs {}",
        optimized.code,
        reference.code
    );
    for select in [0, 1, 254, 255] {
        for value in 0..=u8::MAX {
            let initial = [value, 0x99, 0xfe, 0x57, 0x99, value, 0xff, 0xcc];
            for amount in [0, 1, 0x0099, 0x9999, 0xffff] {
                for machine in [&mut reference, &mut optimized] {
                    machine.region("counters", 8).copy_from_slice(&initial);
                    machine.call("advance", &[select, amount]);
                }
                assert_eq!(optimized.data("counters", 8), reference.data("counters", 8));
            }
        }
    }
}

#[test]
fn volatile_misaligned_escaping_and_unproved_updates_keep_the_snapshot() {
    for source in [
        SOURCE.replace("uint8_t *p", "volatile uint8_t *p"),
        SOURCE.replace("p[1] =", "p[0] ="),
        SOURCE.replace("p[2] <<", "p[3] <<"),
        SOURCE.replace("p[2] =", "counters[7] = (uint8_t)n; p[2] ="),
        SOURCE.replace("p[1] =", "counters[3] = p[2]; p[1] ="),
        SOURCE.replace("select & 1u", "select & 3u"),
    ] {
        let p = compile(&source);
        let code = z80::backend::emit(&p).unwrap();
        assert!(
            !code.contains("adc a,(hl)\n    daa\n    ld (hl),a"),
            "{source}\n{code}"
        );
    }
}
