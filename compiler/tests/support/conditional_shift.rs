//! In-place, unsigned shifting through either edge bit. This test checks
//! nontrivial masks in both arms and a whole-word right-to-left carry.
use super::*;

#[test]
fn variable_masks_require_a_live_proof_of_every_table_index() {
    let source = r#"
        #include <stdint.h>
        uint8_t flag(uint8_t i) {
            uint8_t n = i & 7u;
            /*@ prove(n < 8u); @*/
            /*@ assert(n < 8u); @*/
            return (uint8_t)(1u << n);
        }
        uint8_t toggle(uint8_t x, uint8_t i) {
            return x ^ (uint8_t)(16u << (i & 3u));
        }
        uint8_t test(uint8_t x, uint8_t i) {
            return x & (uint8_t)(1u << (i & 7u));
        }
    "#;
    let plain = source
        .replace("/*@ prove(n < 8u); @*/", "")
        .replace("/*@ assert(n < 8u); @*/", "");
    let invalid = source.replace("i & 7u", "i & 15u");
    assert!(c99::compile(&invalid, &[], &[], true).is_err());
    let p = c99::compile(source, &[], &[], true).unwrap();
    let q = c99::compile(&plain, &[], &[], true).unwrap();
    let mut fast = Native::new(&p, "");
    // Both contracts are redundant here. No check or trap survives.
    assert_eq!(fast.assembly, Native::new(&q, "").assembly);
    assert_eq!(fast.assembly.matches("__eb_bit_masks:").count(), 1);
    assert!(
        fast.assembly.contains("and __eb_bit_masks+0,y"),
        "{}",
        fast.assembly
    );
    assert!(
        fast.assembly.contains("eor __eb_bit_masks+4,y"),
        "{}",
        fast.assembly
    );
    let unbounded = r#"
        #include <stdint.h>
        uint8_t variable(uint8_t i) { return (uint8_t)(1u << (i & 15u)); }
        uint8_t past(uint8_t i) { return (uint8_t)(16u << (i & 7u)); }
        uint8_t stale(uint8_t i, uint8_t j) {
            if (i > 7u) return 0;
            i = j & 15u;
            return (uint8_t)(1u << i);
        }
        uint8_t several(uint8_t i) { return (uint8_t)(3u << (i & 7u)); }
    "#;
    let mut safe = Native::new(&c99::compile(unbounded, &[], &[], true).unwrap(), "");
    assert!(
        !safe.assembly.contains("__eb_bit_masks"),
        "{}",
        safe.assembly
    );
    for i in 0u32..=255 {
        let bit = 1 << (i & 7);
        let low = (1 << (i & 15)) & 255;
        assert_eq!(fast.call("flag", "flag", &[i]), bit);
        assert_eq!(safe.call("variable", "variable", &[i]), low);
        assert_eq!(safe.call("past", "past", &[i]), (16 * bit) & 255);
        assert_eq!(safe.call("several", "several", &[i]), (3 * bit) & 255);
        assert_eq!(safe.call("stale", "stale", &[1, i]), low);
        for x in 0u32..=255 {
            assert_eq!(fast.call("test", "test", &[x, i]), x & bit);
            assert_eq!(fast.call("toggle", "toggle", &[x, i]), x ^ (16 << (i & 3)));
        }
    }
}

#[test]
fn shift_through_a_join_returns_both_the_remainder_and_the_quotient() {
    let source = r#"
        #include <stdint.h>
        uint16_t split(uint8_t hi, uint8_t lo) {
            uint8_t n = 8;
            if (hi >= 173u) hi -= 173u;
            do {
                uint8_t high_bit = hi >> 7;
                hi = (hi << 1) | (lo >> 7);
                lo <<= 1;
                if (high_bit || hi >= 173u) {
                    hi -= 173u;
                    ++lo;
                }
            } while (--n);
            return ((uint16_t)hi << 8) | lo;
        }
    "#;
    let p = c99::compile(source, &[], &["split".into()], true).unwrap();
    let mut n = Native::new(&p, "");
    assert!(n.assembly.contains("rol a"), "{}", n.assembly);
    for word in 0u32..=65535 {
        let expected = ((word % 173) << 8) | ((word / 173) & 255);
        assert_eq!(
            n.call("split", "split", &[word >> 8, word & 255]),
            expected,
            "word {word}"
        );
    }
}

#[test]
fn postincrement_reads_and_wide_loop_tests_keep_exact_bounds() {
    let source = r#"
        #include <stdint.h>
        uint8_t fold(const uint8_t *p, uint16_t count) {
            uint8_t value = 0x5a;
            while (count) { value ^= *p++; --count; }
            return value;
        }
        uint8_t device(volatile const uint8_t *p, uint16_t count) {
            uint8_t value = 0x5a;
            while (count) { value ^= *p++; --count; }
            return value;
        }
    "#;
    let p = c99::compile(source, &[], &["fold".into(), "device".into()], true).unwrap();
    let asm =
        c99::backend::emit_flat_with_profile(&p, Default::default(), &Default::default()).unwrap();
    let mut native = Native::link(&p, asm, "");
    assert!(native.assembly.contains("lda (__eb_frames+"));
    native.cpu.allow_user_memory(0xffe0, 32).unwrap();
    native.cpu.allow_user_memory(0, 32).unwrap();
    for (base, lengths) in [
        (
            BASE as u16 + 253,
            &[0u16, 1, 2, 3, 254, 255, 256, 257, 511, 512, 513][..],
        ),
        (0xfffdu16, &[0u16, 1, 2, 3, 4, 5, 28][..]),
    ] {
        for &length in lengths {
            let mut expected = 0x5au8;
            let reads = (0..length)
                .map(|i| {
                    let address = base.wrapping_add(i);
                    let value = (address as u8).wrapping_mul(43) ^ (i >> 8) as u8;
                    native.cpu.memory[usize::from(address)] = value;
                    expected ^= value;
                    MemoryAccess::Read { address, value }
                })
                .collect::<Vec<_>>();
            for name in ["fold", "device"] {
                native.cpu.trace_user_memory(true);
                assert_eq!(
                    native.call(name, name, &[base.into(), length.into()]),
                    u32::from(expected)
                );
                assert_eq!(
                    native.cpu.memory_accesses(),
                    reads,
                    "{name} {base} {length}"
                );
            }
        }
    }
}

#[test]
fn dynamic_cursor_and_count_keep_wrapping_endpoints_and_early_exits() {
    let source = r#"
        #include <stdint.h>
        uint8_t arena[512];
        uint8_t fold(uint8_t start, uint8_t length, uint8_t stop) {
            uint8_t sum = 0;
            if (start > 15u || length == 0u || length > 16u) return 0xeeu;
            uint8_t remaining = length;
            const uint8_t *p = &arena[241] + start;
            do {
                sum ^= *p;
                if (sum == stop) return sum;
                p += 16;
            } while (--remaining != 0u);
            return sum;
        }
    "#;
    let p = c99::compile(source, &[], &[], true).unwrap();
    let mut n = Native::new(&p, "");
    let base = usize::from(n.symbols["arena"]);
    let bytes: Vec<u8> = (0..512usize).map(|i| ((i * 37) ^ (i >> 2)) as u8).collect();
    n.cpu.memory[base..base + 512].copy_from_slice(&bytes);
    for start in 0..=17usize {
        for length in (0..=17usize).chain([254, 255]) {
            for stop in [0, 1, 42, 255, bytes[241 + start]] {
                let mut sum = 0xee;
                if start <= 15 && (1..=16).contains(&length) {
                    sum = 0;
                    for step in 0..length {
                        sum ^= bytes[241 + start + 16 * step];
                        if sum == stop {
                            break;
                        }
                    }
                }
                assert_eq!(
                    n.call("fold", "fold", &[start as u32, length as u32, stop.into()]),
                    u32::from(sum)
                );
            }
        }
    }
}

#[test]
fn ordinary_lane_updates_and_postfix_snapshots_use_the_original_byte() {
    let source = r#"
        #include <stdint.h>
        uint32_t bits;
        uint16_t cursor;
        uint32_t combine(uint32_t start, uint8_t a, uint8_t b) {
            bits = start;
            bits ^= (uint32_t)a << 16;
            bits |= (uint32_t)b << 8;
            bits += (uint32_t)b << 24;
            bits -= (uint32_t)a << 24;
            return bits;
        }
        uint16_t bump(uint16_t word) {
            cursor = word;
            return cursor++;
        }
    "#;
    let p = c99::compile(source, &[], &[], true).unwrap();
    let mut n = Native::new(&p, "");
    let slot = usize::from(n.symbols["cursor"]);
    for lo in 0..=u16::MAX {
        let input = u32::from(lo).wrapping_mul(0x6a7fda13);
        let a = u32::from(lo & 255);
        let b = u32::from(lo >> 8);
        let expected = ((input ^ a << 16) | b << 8)
            .wrapping_add(b << 24)
            .wrapping_sub(a << 24);
        assert_eq!(n.call("combine", "combine", &[input, a, b]), expected);
        assert_eq!(n.call("bump", "bump", &[lo.into()]), u32::from(lo));
        assert_eq!(
            n.cpu.memory[slot..slot + 2],
            lo.wrapping_add(1).to_le_bytes()
        );
    }
}

#[test]
fn discharged_range_checks_do_not_obscure_the_outgoing_bit() {
    let src = r#"
        #include <stdint.h>
        #include <eightbit_contracts.h>
        uint8_t step(uint8_t n) {
            uint8_t x = n;
            EIGHTBIT_ASSUME(x < 240u);
            EIGHTBIT_PROVE(x <= 239u);
            EIGHTBIT_ASSERT(x <= 239u);
            if (x & 128u) x = (uint8_t)((x << 1) | 5u);
            else x <<= 1;
            return x;
        }
    "#;
    let plain = src
        .lines()
        .filter(|s| !s.contains("EIGHTBIT_"))
        .collect::<Vec<_>>()
        .join("\n");
    let compile = |source: &str| c99::compile(source, &[], &["step".into()], true).unwrap();
    let p = compile(src);
    let q = compile(&plain);
    let mut m = Native::new(&p, "");
    assert_eq!(m.assembly, Native::new(&q, "").assembly);
    for i in 0..240u8 {
        let expected = (i << 1) | if i & 128 != 0 { 5 } else { 0 };
        assert_eq!(m.call("step", "step", &[i.into()]), u32::from(expected));
    }
}

#[test]
fn edge_predicates_cover_both_shift_directions_and_both_branch_orders() {
    let source = r#"
        #include <stdint.h>
        uint16_t lane;
        uint32_t block;
        uint16_t left_step(uint16_t v) {
            lane = v;
            if ((lane & 0x8000u) != 0u) lane = (lane << 1) ^ 0x51bdu;
            else lane <<= 1;
            if ((lane & 0x8000u) == 0u) lane = (lane << 1) | 0x80u;
            else lane <<= 1;
            if ((lane & 0x8000u) != 0u) lane <<= 1;
            else lane = (lane << 1) & 0xff37u;
            return lane;
        }
        uint32_t right_step(uint32_t v) {
            block = v;
            if ((block & 1ul) != 0ul) block >>= 1;
            else block = (block >> 1) ^ 0xb3009011ul;
            if ((block & 1ul) != 0ul) block = (block >> 1) | 0x4021ul;
            else block >>= 1;
            return block;
        }
    "#;
    let p = c99::compile(source, &[], &[], true).unwrap();
    let mut n = Native::new(&p, "");
    assert!(n.assembly.contains("rol __eb_obj_lane+1"), "{}", n.assembly);
    assert!(
        n.assembly.contains("ror __eb_obj_block+0"),
        "{}",
        n.assembly
    );
    for lo in 0..=u16::MAX {
        let mut v = lo;
        v = (v << 1) ^ if v & 0x8000 != 0 { 0x51bd } else { 0 };
        v = (v << 1) | if v & 0x8000 == 0 { 0x80 } else { 0 };
        v = (v << 1) & if v & 0x8000 == 0 { 0xff37 } else { 0xffff };
        assert_eq!(n.call("left_step", "left_step", &[lo.into()]), u32::from(v));
        let input = u32::from(lo).wrapping_mul(0xe412b86b);
        let mut w = input;
        w = (w >> 1) ^ if w & 1 == 0 { 0xb3009011 } else { 0 };
        w = (w >> 1) | if w & 1 != 0 { 0x4021 } else { 0 };
        assert_eq!(n.call("right_step", "right_step", &[input]), w);
    }
}

#[test]
fn scaled_fields_survive_disjoint_writes_and_the_final_unbounded_publication() {
    let source = r#"
        #include <stdint.h>
        typedef struct { uint8_t x,y,z,w,flags,pad; } cell;
        cell data[42];
        void visit(uint8_t *out, uint8_t i, uint8_t p) {
            if (i >= 42u) return;
            data[i].x = p;
            data[i].y = (uint8_t)(p + 1u);
            data[i].z = i;
            data[i].w = (uint8_t)(i ^ p);
            out[0] = data[i].y;
        }
        void replace(uint8_t *out, uint8_t i, uint8_t p) {
            if (i >= 42u) return;
            data[i].x = p;
            *out = i;
            data[i].y = data[i].x;
        }
    "#;
    let p = c99::compile(source, &[], &[], true).unwrap();
    let mut n = Native::new(&p, "");
    let start = usize::from(n.symbols["data"]);
    for i in 0..=255usize {
        let input = (i as u8).wrapping_add(167);
        let mut expected = vec![0xb4; 252];
        n.cpu.memory[start..start + 252].fill(0xb4);
        n.cpu.memory[BASE] = 0xa9;
        n.call("visit", "visit", &[BASE as u32, i as u32, u32::from(input)]);
        if i < 42 {
            expected[i * 6..i * 6 + 4].copy_from_slice(&[
                input,
                input.wrapping_add(1),
                i as u8,
                input ^ i as u8,
            ]);
        }
        assert_eq!(
            n.cpu.memory[BASE],
            if i < 42 { input.wrapping_add(1) } else { 0xa9 }
        );
        assert_eq!(&n.cpu.memory[start..start + 252], expected);
        n.call(
            "replace",
            "replace",
            &[(start + 6 * i) as u32, i as u32, u32::from(input)],
        );
        if i < 42 {
            expected[6 * i..6 * i + 2].fill(i as u8);
        }
        assert_eq!(&n.cpu.memory[start..start + 252], expected);
    }
}
