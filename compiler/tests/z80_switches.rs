//! Switch dispatch is checked against host C, independent tables, and hostile
//! mutable IR. Table storage counts toward ROM size in every comparison.
#[path = "z80_ir_support/mod.rs"]
mod support;
#[path = "z80_support/mod.rs"]
mod z80_support;
use eightbit_c::{c99, c99::ir::*, z80};
use std::fs;
use support::{hosts, IrBuilder, Native};
use z80_support::Access;

fn options(tables: bool) -> z80::backend::EmitOptions {
    z80::backend::EmitOptions {
        switch_tables: tables,
        indexed_trials: false,
        flag_reuse: false,
        ..Default::default()
    }
}
fn assembly(n: &Native) -> String {
    fs::read_to_string(n.dir.join("program.asm")).unwrap()
}
fn function_assembly(n: &Native, name: &str) -> String {
    let source = assembly(n);
    let body = source.split_once(&format!("__eb_fn_{name}:\n")).unwrap().1;
    body.lines()
        .take_while(|line| {
            !(line.starts_with("__eb_fn_")
                || line.starts_with("__eb_z80_")
                || line.starts_with("__cc8b_code_end:")
                || line.starts_with("__eb_contract_fail:"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}
fn function_body_size(n: &Native, name: &str) -> usize {
    let start = n.labels[&format!("__eb_fn_{name}")];
    let end = n
        .labels
        .iter()
        .filter(|(name, at)| {
            **at > start
                && (name.starts_with("__eb_fn_")
                    || name.starts_with("__eb_z80_")
                    || name.as_str() == "__cc8b_code_end"
                    || name.as_str() == "__eb_contract_fail")
        })
        .map(|(_, at)| *at)
        .min()
        .unwrap();
    usize::from(end - start)
}
fn total_rom(n: &Native) -> usize {
    fs::metadata(n.dir.join("program.bin")).unwrap().len() as usize
}
fn pair(source: &str, roots: &[&str], frontend: bool) -> (Native, Native) {
    let p = c99::compile(
        source,
        &[],
        &roots.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
        frontend,
    )
    .unwrap();
    let off = Native::program(&p, options(false));
    let on = Native::program(&p, options(true));
    fs::write(on.dir.join("source.c"), source).unwrap();
    fs::write(on.dir.join("program.ir"), format!("{p:#?}")).unwrap();
    assert!(
        total_rom(&on) <= total_rom(&off),
        "ROM grew {} -> {}",
        total_rom(&off),
        total_rom(&on)
    );
    assert!(on.bss <= off.bss, "BSS grew {} -> {}", off.bss, on.bss);
    (off, on)
}
fn value(key: u16) -> u16 {
    key.wrapping_mul(109)
        .wrapping_add((key & 3).wrapping_mul(0x1234))
        ^ 0xa55a
}
fn cases(range: std::ops::Range<u16>, expression: &str) -> String {
    range
        .map(|i| {
            format!(
                "case {i}u: return (uint16_t)({expression} {}u);\n",
                value(i)
            )
        })
        .collect()
}
fn source() -> String {
    format!(
        r#"
#include <cc8b.h>
uint8_t output[4];
volatile uint8_t port;
uint8_t calls;
uint16_t dense(uint8_t key,uint16_t seed) {{
 uint16_t live=(uint16_t)(seed^0x914bu);
 switch(key) {{ {} default:return (uint16_t)(live^key); }}
}}
uint16_t offset(uint8_t key,uint16_t seed) {{
 uint16_t result=seed;
 switch(key) {{
 case 73u: result=(uint16_t)(result+1u);
 case 74u: result=(uint16_t)(result+key);break;
 case 76u: case 77u: result^=0x1234u;break;
 case 78u: result=(uint16_t)(result<<1);break;
 case 79u: result=(uint16_t)(result>>1);break;
 case 80u: result=(uint16_t)(result+13u);break;
 case 81u: result^=key;break;
 case 82u: result=(uint16_t)(result-19u);break;
 case 83u: result=(uint16_t)(result|0x8100u);break;
 case 84u: result=(uint16_t)(result&0x55aau);break;
 default:result=(uint16_t)(result^0x3344u);break;
 }} return (uint16_t)(result+key);
}}
static uint8_t read_once(void) {{ ++calls;return port; }}
uint16_t effect(uint16_t seed) {{
 uint8_t key=read_once();
 switch(key) {{ {} default:return (uint16_t)(seed^key); }}
}}
uint16_t captured(uint16_t seed) {{
 uint8_t key=port;
 port=(uint8_t)seed;
 switch(key) {{ {} default:return (uint16_t)(seed^key); }}
}}
uint16_t repeat(uint8_t key,uint16_t seed) {{
 uint8_t i;uint16_t total=seed;
 for(i=0u;i<4u;++i) {{
  output[0]=key;
  total=(uint16_t)(total+dense((uint8_t)(key+i),total));
  switch((uint8_t)(key+i)) {{
  case 0u:total^=1u;break;case 1u:total^=3u;break;
  case 2u:total^=7u;break;case 3u:total^=15u;break;
  case 4u:total^=31u;break;case 5u:total^=63u;break;
  case 6u:total^=127u;break;case 7u:total^=255u;break;
  case 8u:total^=511u;break;case 9u:total^=1023u;break;
  case 10u:total^=2047u;break;case 11u:total^=4095u;break;
  default:total=(uint16_t)(total+key);break;
  }}
 }} return total;
}}
uint16_t signed_key(int8_t key) {{
 switch(key) {{
 case -4:return 11u;case -3:return 23u;case -2:return 37u;
 case -1:return 41u;case 0:return 53u;case 1:return 67u;
 case 2:return 79u;case 3:return 83u;case 4:return 97u;
 default:return (uint16_t)(int16_t)key;
 }}
}}
uint16_t word_key(uint16_t key) {{ switch(key) {{ {} default:return key; }} }}
"#,
        cases(0..32, "live +"),
        cases(16..32, "seed +"),
        cases(0..16, "seed +"),
        cases(0..32, "0u +")
    )
}

#[test]
fn all_byte_selectors_preserve_holes_fallthrough_live_values_calls_and_volatile_capture() {
    let source = source();
    let roots = [
        "dense",
        "offset",
        "effect",
        "captured",
        "repeat",
        "signed_key",
        "word_key",
    ];
    let seeds = [0u16, 1, 255, 256, 0x7fff, 0x8000, 0xabcd, 0xffff];
    let mut expected = vec![];
    for frontend in [false, true] {
        let (mut off, mut on) = pair(&source, &roots, frontend);
        // Some arms retain a live word more cheaply with the linear chain.
        // Per-function native selection must still keep other useful tables.
        assert!(
            assembly(&on).contains("jp (hl)"),
            "mixed corpus did not retain any profitable table"
        );
        assert!(!assembly(&off).contains("jp (hl)"));
        eprintln!(
            "switch C frontend{frontend}: ROM {} -> {}, CODE {} -> {}, BSS {} -> {}",
            total_rom(&off),
            total_rom(&on),
            off.code,
            on.code,
            off.bss,
            on.bss
        );
        let mut bytes = vec![];
        for key in 0..=255u32 {
            for seed in seeds {
                for name in ["dense", "offset", "repeat"] {
                    let a = off.call(name, &[key, u32::from(seed)]);
                    let b = on.call(name, &[key, u32::from(seed)]);
                    assert_eq!(a, b, "{name} {key} {seed}");
                    if name == "dense" {
                        let live = seed ^ 0x914b;
                        let want = if key < 32 {
                            live.wrapping_add(value(key as u16))
                        } else {
                            live ^ key as u16
                        };
                        assert_eq!(b, u32::from(want));
                    }
                    bytes.extend((b as u16).to_le_bytes());
                }
                for name in ["effect", "captured"] {
                    for n in [&mut off, &mut on] {
                        n.region("port", 1)[0] = key as u8;
                        n.region("calls", 1)[0] = 255;
                        let at = n.labels["port"];
                        n.cpu.clear_trace();
                        n.cpu.trace(at, 1);
                    }
                    let a = off.call(name, &[u32::from(seed)]);
                    let b = on.call(name, &[u32::from(seed)]);
                    assert_eq!(a, b, "{name} {key} {seed}");
                    assert_eq!(off.cpu.accesses, on.cpu.accesses);
                    let port = on.labels["port"];
                    let mut want = vec![Access::Read {
                        address: port,
                        value: key as u8,
                    }];
                    if name == "captured" {
                        want.push(Access::Write {
                            address: port,
                            value: seed as u8,
                        });
                    }
                    assert_eq!(on.cpu.accesses, want);
                    assert_eq!(
                        on.data("calls", 1)[0],
                        if name == "effect" { 0 } else { 255 }
                    );
                    bytes.extend((b as u16).to_le_bytes());
                    bytes.push(on.data("calls", 1)[0]);
                    bytes.push(on.data("port", 1)[0]);
                }
                let a = off.call("signed_key", &[key]);
                let b = on.call("signed_key", &[key]);
                assert_eq!(a, b);
                bytes.extend((b as u16).to_le_bytes());
            }
        }
        if !frontend {
            expected = bytes;
        } else {
            assert_eq!(bytes, expected);
        }
    }
    let driver = r#"
#include <stdio.h>
static void word(uint16_t v){putchar((uint8_t)v);putchar((uint8_t)(v>>8));}
int main(void){uint16_t k;uint8_t j;const uint16_t seeds[8]={0u,1u,255u,256u,0x7fffu,0x8000u,0xabcdu,0xffffu};
for(k=0u;k<256u;++k){for(j=0u;j<8u;++j){uint16_t s=seeds[j];word(dense((uint8_t)k,s));word(offset((uint8_t)k,s));word(repeat((uint8_t)k,s));
port=(uint8_t)k;calls=255u;word(effect(s));putchar(calls);putchar(port);
port=(uint8_t)k;calls=255u;word(captured(s));putchar(calls);putchar(port);
word(signed_key((int8_t)k));}}return ferror(stdout)!=0;}
"#;
    hosts(&format!("{source}\n{driver}"), &expected);
}

#[test]
fn word_selectors_keep_high_bytes_and_signed_selectors_keep_negative_values() {
    let source = source();
    for frontend in [false, true] {
        let (mut off, mut on) = pair(&source, &["word_key", "signed_key"], frontend);
        assert!(
            !function_assembly(&on, "word_key").contains("jp (hl)")
                && !function_assembly(&on, "signed_key").contains("jp (hl)"),
            "unproved non-byte selector used a byte table"
        );
        for key in 0..=65535u32 {
            let want = if key < 32 {
                u32::from(value(key as u16))
            } else {
                key
            };
            assert_eq!(off.call("word_key", &[key]), want);
            assert_eq!(on.call("word_key", &[key]), want);
        }
        for key in -128i16..128 {
            let want = match key {
                -4 => 11,
                -3 => 23,
                -2 => 37,
                -1 => 41,
                0 => 53,
                1 => 67,
                2 => 79,
                3 => 83,
                4 => 97,
                _ => key as u16,
            };
            assert_eq!(
                on.call("signed_key", &[u32::from(key as u8)]),
                u32::from(want)
            );
        }
    }
    let expected = (0..=65535u32)
        .flat_map(|key| {
            (if key < 32 {
                value(key as u16)
            } else {
                key as u16
            })
            .to_le_bytes()
        })
        .collect::<Vec<_>>();
    hosts(&format!("{source}\n#include <stdio.h>\nint main(void){{uint32_t k;for(k=0u;k<65536u;++k){{uint16_t v=word_key((uint16_t)k);putchar((uint8_t)v);putchar((uint8_t)(v>>8));}}return ferror(stdout)!=0;}}"), &expected);
}

#[test]
fn full_byte_table_and_page_crossing_handwritten_dispatch_keep_the_ninth_address_bit() {
    let source = format!(
        "#include <cc8b.h>\nuint16_t complete(uint8_t key){{switch(key){{{}default:return 0u;}}}}",
        cases(0..256, "0u +")
    );
    for frontend in [false, true] {
        let (mut off, mut on) = pair(&source, &["complete"], frontend);
        assert!(assembly(&on).contains("jp (hl)"));
        let arg = on.labels["complete__arg0"];
        let result = on.labels["complete__result"];
        let mut hand=format!("org 33001\nld a,({arg})\nld l,a\nld h,0\nadd hl,hl\nld de,targets\nadd hl,de\nld e,(hl)\ninc hl\nld d,(hl)\nex de,hl\njp (hl)\ntargets:\ndw ");
        hand.push_str(
            &(0..256)
                .map(|i| format!("case_{i}"))
                .collect::<Vec<_>>()
                .join(","),
        );
        for i in 0..256 {
            hand.push_str(&format!(
                "\ncase_{i}:\nld hl,{}\nld ({result}),hl\nret\n",
                value(i)
            ));
        }
        let hand_size = on.hand(&hand, 33001);
        assert_eq!(hand_size, 16 + 512 + 256 * 7);
        for key in 0..=255u32 {
            let want = u32::from(value(key as u16));
            assert_eq!(off.call("complete", &[key]), want);
            assert_eq!(on.call("complete", &[key]), want);
            on.args("complete", &[key]);
            on.cpu.call(33001).unwrap();
            assert_eq!(on.result("complete"), want);
        }
    }
    let expected = (0..256)
        .flat_map(|key| value(key).to_le_bytes())
        .collect::<Vec<_>>();
    hosts(&format!("{source}\n#include <stdio.h>\nint main(void){{uint16_t k;for(k=0u;k<256u;++k){{uint16_t v=complete((uint8_t)k);putchar((uint8_t)v);putchar((uint8_t)(v>>8));}}return ferror(stdout)!=0;}}"), &expected);
}

const LIVE_CONVERSION: u8 = 7;
const OTHER_SELECTOR: u8 = 8;
const CONVERTED_CASE: usize = 8;

/// A chain built independently of the frontend. Values are mutable snapshots,
/// and the default is observable, so a bad capture or lost CFG edge is visible.
fn hostile(mode: u8) -> Program {
    let mut b = IrBuilder::new(&[1, 1]);
    let input = b.address(Address::Local(0));
    let flag_address = b.address(Address::Local(1));
    let flag = b.load(ValueType::BYTE, flag_address);
    let byte = b.load(ValueType::BYTE, input);
    let selected = b.value(ValueType::WORD, |dst| Inst::Cast {
        dst,
        src: byte,
        boolean: false,
    });
    let live = b.binary(ValueType::BYTE, Binary::Xor, byte, flag);
    let store = b.global("g");
    let changed = b.constant(ValueType::BYTE, 99);
    if mode == 1 {
        b.instructions.push(Inst::Const {
            dst: byte,
            value: 99,
        });
    }
    if mode == 2 {
        let pointer = b.address(Address::Value(selected));
        b.store(pointer, changed);
    }
    if mode == 3 {
        b.store(store, changed);
    }
    if mode == 4 {
        b.instructions.push(Inst::Branch {
            condition: flag,
            yes: 203,
            no: 10,
        });
        b.instructions.push(Inst::Label(10));
    }
    let mut comparison = None;
    let mut converted = None;
    for key in 0..16usize {
        // A fresh projection inside the ladder may be eliminated only
        // if it converts the same capture and the comparison owns it.
        let selector = if key == CONVERTED_CASE && matches!(mode, LIVE_CONVERSION | OTHER_SELECTOR)
        {
            let src = if mode == OTHER_SELECTOR { flag } else { byte };
            let copy = b.value(ValueType::WORD, |dst| Inst::Cast {
                dst,
                src,
                boolean: false,
            });
            converted = Some(copy);
            copy
        } else {
            selected
        };
        let constant = b.constant(ValueType::WORD, key as u32);
        let condition = b.binary(ValueType::BYTE, Binary::Eq, selector, constant);
        if key == 0 {
            comparison = Some(condition);
        }
        b.instructions.push(Inst::Branch {
            condition,
            yes: 100 + key,
            no: 200 + key,
        });
        b.instructions.push(Inst::Label(200 + key));
        if mode == 5 && key == 0 {
            b.instructions.push(Inst::Const {
                dst: selected,
                value: 9,
            });
        }
    }
    b.instructions.push(Inst::Jump(300));
    for key in 0..16usize {
        b.instructions.push(Inst::Label(100 + key));
        let v = b.constant(ValueType::BYTE, (key * 7 + 3) as u32);
        let mut result = b.binary(ValueType::BYTE, Binary::Xor, v, live);
        if mode == 6 {
            result = b.binary(ValueType::BYTE, Binary::Add, result, comparison.unwrap());
        }
        if mode == LIVE_CONVERSION && key == CONVERTED_CASE {
            let low = b.value(ValueType::BYTE, |dst| Inst::Cast {
                dst,
                src: converted.unwrap(),
                boolean: false,
            });
            result = b.binary(ValueType::BYTE, Binary::Add, result, low);
        }
        b.instructions.push(Inst::Return(Some(result)));
    }
    b.instructions.push(Inst::Label(300));
    let v = b.constant(ValueType::BYTE, 199);
    let result = b.binary(ValueType::BYTE, Binary::Xor, v, live);
    b.program(result)
}

#[test]
fn mutable_escaped_captured_selectors_external_chain_entries_and_live_case_values() {
    for mode in 0..=OTHER_SELECTOR {
        let p = hostile(mode);
        c99::verify::verify(&p).unwrap();
        let mut off = Native::program(&p, options(false));
        let mut on = Native::program(&p, options(true));
        assert!(total_rom(&on) <= total_rom(&off));
        assert!(on.bss <= off.bss);
        if mode == 0 {
            assert!(
                assembly(&on).contains("jp (hl)"),
                "ordinary captured IR should use a table"
            );
        }
        if matches!(mode, 1 | 2 | 4 | 5 | 6 | LIVE_CONVERSION | OTHER_SELECTOR) {
            assert!(
                !assembly(&on).contains("jp (hl)"),
                "hostile mode {mode} unexpectedly transformed"
            );
        }
        for key in 0..=255u32 {
            for flag in [0u32, 1, CONVERTED_CASE as u32, 255] {
                let selected = if mode == 2 {
                    99
                } else if mode == 5 && key != 0 {
                    9
                } else {
                    key
                };
                let first = if mode == 4 && flag != 0 { 4 } else { 0 };
                let hit = (first..16u32).find(|&case| {
                    if mode == OTHER_SELECTOR && case == CONVERTED_CASE as u32 {
                        flag == case
                    } else {
                        selected == case
                    }
                });
                let base = hit.map_or(199, |case| case * 7 + 3);
                let mut want = (base ^ (key ^ flag)) as u8;
                if mode == 6 && hit.is_some() {
                    want = want.wrapping_add(u8::from(key == 0));
                }
                if mode == LIVE_CONVERSION && key == CONVERTED_CASE as u32 {
                    want = want.wrapping_add(key as u8);
                }
                assert_eq!(
                    off.call("probe", &[key, flag]),
                    u32::from(want),
                    "control mode{mode} key{key} flag{flag}"
                );
                assert_eq!(
                    on.call("probe", &[key, flag]),
                    u32::from(want),
                    "table mode{mode} key{key} flag{flag}"
                );
                if mode == 3 {
                    assert_eq!(on.data("g", 1), &[99]);
                }
            }
        }
    }
}

#[test]
fn dispatch_uses_the_live_promoted_selector_after_its_byte_ancestor_slot_is_reused() {
    let mut chosen = None;
    for count in 1..=12usize {
        let mut p = hostile(0);
        let f = &mut p.functions[0];
        let at = f
            .instructions
            .iter()
            .position(|i| matches!(i, Inst::Binary { op: Binary::Eq, .. }))
            .unwrap()
            - 1;
        let mut extra = vec![];
        let mut prefix = vec![];
        for i in 0..count {
            let constant = f.values.len();
            f.values.push(ValueType::BYTE);
            let dst = f.values.len();
            f.values.push(ValueType::BYTE);
            prefix.push(Inst::Const {
                dst: constant,
                value: (i as u32 + 1) * 17,
            });
            prefix.push(Inst::Binary {
                dst,
                op: Binary::Add,
                lhs: 2,
                rhs: constant,
            });
            extra.push(dst);
        }
        f.instructions.splice(at..at, prefix);
        let mut body = vec![];
        for inst in &f.instructions {
            if let Inst::Return(Some(value)) = inst {
                let mut value = *value;
                for &operand in &extra {
                    let dst = f.values.len();
                    f.values.push(ValueType::BYTE);
                    body.push(Inst::Binary {
                        dst,
                        op: Binary::Xor,
                        lhs: value,
                        rhs: operand,
                    });
                    value = dst;
                }
                body.push(Inst::Return(Some(value)));
            } else {
                body.push(inst.clone());
            }
        }
        f.instructions = body;
        let asm = z80::backend::emit_with_options(&p, options(true)).unwrap();
        let address = |id| -> Option<u16> {
            asm.lines().find_map(|line| {
                line.strip_prefix(&format!("__eb_value_probe_{id} equ "))
                    .map(|s| s.parse().unwrap())
            })
        };
        if extra.iter().any(|&id| address(id) == address(3)) {
            chosen = Some((p, count, extra));
            break;
        }
    }
    let (p, count, extra) =
        chosen.expect("fixture must actually overwrite the dead byte ancestor's physical slot");
    let mut off = Native::program(&p, options(false));
    let mut on = Native::program(&p, options(true));
    assert!(assembly(&on).contains("jp (hl)"));
    assert!(extra
        .iter()
        .any(|id| on.labels[&format!("__eb_value_probe_{id}")] == on.labels["__eb_value_probe_3"]));
    for key in 0..=255u32 {
        for flag in [0u32, 1, 127, 255] {
            let base = if key < 16 { key * 7 + 3 } else { 199 };
            let mut want = (base ^ key ^ flag) as u8;
            for i in 0..count {
                want ^= (flag as u8).wrapping_add((i as u8 + 1) * 17);
            }
            assert_eq!(off.call("probe", &[key, flag]), u32::from(want));
            assert_eq!(on.call("probe", &[key, flag]), u32::from(want));
        }
    }
}

#[test]
fn a_profitable_table_survives_beside_a_chain_with_a_live_word_in_hl() {
    // Exercise the direct zero test immediately before the default edge.
    let benefit = cases(1..32, "0u +") + &cases(0..1, "0u +");
    let pressure = cases(0..32, "live +");
    let source = format!(
        "#include <cc8b.h>\n\
         uint16_t benefit(uint8_t key){{switch(key){{{benefit}default:return 0x1357u;}}}}\n\
         uint16_t pressure(uint8_t key,uint16_t seed){{\
         uint16_t live=(uint16_t)(seed^0x914bu);\
         switch(key){{{pressure}default:return (uint16_t)(live^key);}}}}"
    );
    let (mut off, mut on) = pair(&source, &["benefit", "pressure"], true);
    assert!(function_assembly(&on, "benefit").contains("jp (hl)"));
    assert_eq!(
        function_assembly(&off, "pressure"),
        function_assembly(&on, "pressure"),
        "a larger pressure function should retain its original chain"
    );
    assert!(total_rom(&on) < total_rom(&off));
    // The short targets in benefit fit a byte-offset table. Count every
    // entry in CODE even though the assembler places it after both bodies.
    let table = on.labels["__eb_z80_switch_table_benefit_0"];
    assert_eq!(on.labels["__cc8b_code_end"] - table, 32);
    assert!(assembly(&on).contains("    db __eb_label_benefit_"));
    assert_eq!(
        on.code,
        function_body_size(&on, "benefit") + function_body_size(&on, "pressure") + 32
    );
    eprintln!(
        "mixed switch: ROM {}->{}, benefit {}->{}, pressure {}->{}",
        total_rom(&off),
        total_rom(&on),
        function_body_size(&off, "benefit"),
        function_body_size(&on, "benefit"),
        function_body_size(&off, "pressure"),
        function_body_size(&on, "pressure")
    );
    let mut expected = vec![];
    for key in 0..=255u32 {
        for seed in [0u16, 1, 0x1234, 0x8000, 0xffff] {
            let a = if key < 32 { value(key as u16) } else { 0x1357 };
            let live = seed ^ 0x914b;
            let b = if key < 32 {
                live.wrapping_add(value(key as u16))
            } else {
                live ^ key as u16
            };
            for n in [&mut off, &mut on] {
                assert_eq!(n.call("benefit", &[key]), u32::from(a));
                assert_eq!(n.call("pressure", &[key, u32::from(seed)]), u32::from(b));
            }
            expected.extend(a.to_le_bytes());
            expected.extend(b.to_le_bytes());
        }
    }
    hosts(&format!("{source}\n#include <stdio.h>\nstatic void w(uint16_t v){{putchar((uint8_t)v);putchar((uint8_t)(v>>8));}}\nint main(void){{uint16_t key;uint8_t i;const uint16_t seeds[5]={{0u,1u,0x1234u,0x8000u,0xffffu}};for(key=0u;key<256u;++key)for(i=0u;i<5u;++i){{w(benefit((uint8_t)key));w(pressure((uint8_t)key,seeds[i]));}}return ferror(stdout)!=0;}}"),&expected);
}
