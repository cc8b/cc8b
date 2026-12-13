//! Check closed-world result liveness and partial evaluation at call sites.
//! The same guarded helper can have both constant and dynamic callers.
use eightbit_c::c99::{self, ir::*};

fn function<'a>(p: &'a Program, name: &str) -> &'a Function {
    p.functions.iter().find(|f| f.name == name).unwrap()
}

fn calls(f: &Function) -> Vec<(&str, bool)> {
    f.instructions
        .iter()
        .filter_map(|i| match i {
            Inst::Call { function, dst, .. } => Some((function.as_str(), dst.is_some())),
            _ => None,
        })
        .collect()
}

#[test]
fn inline_only_resolved_paths_and_keep_exported_helpers_callable() {
    let source = r#"
#include <stdint.h>
volatile uint8_t out[32];
void send(uint16_t cell, uint8_t v) {
    if (cell >= 0x100u && cell < 0x120u) out[cell - 0x100u] = v;
}
uint8_t read(uint16_t cell) {
    if (cell >= 0x100u && cell < 0x120u) return out[cell - 0x100u];
    return 0u;
}
uint8_t tick(uint16_t cell, uint8_t v) {
    send(0x100u, v);
    send(0x11fu, v);
    send(0x120u, out[0]);
    send(cell, v);
    return (uint8_t)(read(0xffu) + read(0x101u) + read(cell));
}
"#;
    let p = c99::compile(source, &[], &[], true).unwrap();
    let f = function(&p, "tick");
    assert_eq!(calls(f), [("send", false), ("read", true)]);
    // Even on the rejected path the argument expression reads a device.
    assert_eq!(
        f.instructions
            .iter()
            .filter(|i| matches!(i, Inst::Load { volatile: true, .. }))
            .count(),
        2
    );
    assert_eq!(
        f.instructions
            .iter()
            .filter(|i| matches!(i, Inst::Store { volatile: true, .. }))
            .count(),
        2
    );
    assert_eq!(function(&p, "read").return_type, Some(ValueType::BYTE));
}

#[test]
fn discarded_results_propagate_through_wrappers_but_keep_observable_effects() {
    let source = r#"
#include <stdint.h>
volatile uint8_t port;
static uint16_t read(uint8_t x) {
    if (x) port = 3u;
    return (uint16_t)(port * x);
}
static uint16_t relay(uint8_t x) { return read(x); }
void tick(uint8_t x) { (void)relay(x); }
"#;
    let p = c99::compile(source, &[], &["tick".into()], true).unwrap();
    for name in ["read", "relay"] {
        let f = function(&p, name);
        assert_eq!(f.return_type, None);
        assert!(!f.instructions.iter().any(|i| matches!(
            i,
            Inst::WideningMul { .. }
                | Inst::Binary {
                    op: Binary::Mul,
                    ..
                }
                | Inst::Return(Some(_))
                | Inst::Call { dst: Some(_), .. }
        )));
    }
    let read = function(&p, "read");
    assert!(read
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Load { volatile: true, .. })));
    assert!(read
        .instructions
        .iter()
        .any(|i| matches!(i, Inst::Store { volatile: true, .. })));
    let all = c99::compile_with_roots(source, &[], Some(&[]), true).unwrap();
    assert_eq!(function(&all, "relay").return_type, Some(ValueType::WORD));
    assert_eq!(function(&all, "read").return_type, Some(ValueType::WORD));
}

#[test]
fn mixed_calls_keep_the_result_for_live_consumers() {
    let source = r#"
#include <stdint.h>
volatile uint8_t port;
static uint8_t sample(uint8_t x) {
    if (x) port = x;
    return port;
}
uint8_t tick(uint8_t x) { (void)sample(x); return sample(x); }
"#;
    let p = c99::compile(source, &[], &["tick".into()], true).unwrap();
    assert_eq!(
        calls(function(&p, "tick")),
        [("sample", false), ("sample", true)]
    );
    assert_eq!(function(&p, "sample").return_type, Some(ValueType::BYTE));
}

#[test]
fn retain_guards_when_a_parameter_can_change_or_be_observed() {
    for body in [
        "void send(volatile uint8_t x) { if (x) out = x; }",
        "void send(uint8_t x) { x = out; if (x) out = x; }",
        "void send(uint8_t x) { uint8_t *p = &x; *p = out; if (x) out = x; }",
        "void send(uint8_t x) { if (out) out = x; }",
    ] {
        let source = format!(
            "#include <stdint.h>\nvolatile uint8_t out; {body}\nvoid tick(void) {{send(1u);}}"
        );
        let p = c99::compile(&source, &[], &["tick".into()], true).unwrap();
        assert_eq!(calls(function(&p, "tick")), [("send", false)], "{body}");
    }
}

#[test]
fn branch_selected_arguments_are_not_single_constants() {
    let source = r#"
#include <stdint.h>
volatile uint8_t port;
static void send(uint16_t cell) { if (cell < 256u) port = 7u; }
void tick(uint8_t flag, uint16_t other) {
    send(flag ? 1u : 256u);
    send(flag ? other : 1u);
    send(1u);
}
"#;
    let p = c99::compile(source, &[], &["tick".into()], true).unwrap();
    let tick = function(&p, "tick");
    // Each conditional writes one temporary along two incoming edges.
    // Only the last call may become an unconditional device write.
    assert_eq!(calls(tick), [("send", false), ("send", false)]);
    assert_eq!(
        tick.instructions
            .iter()
            .filter(|i| matches!(i, Inst::Store { volatile: true, .. }))
            .count(),
        1
    );
}

#[test]
fn published_function_addresses_preserve_results_without_a_direct_consumer() {
    let source = r#"
#include <stdint.h>
volatile uint8_t port;
static uint16_t sample(uint8_t x) {
    if (x) port = x;
    return (uint16_t)(0x8100u | port);
}
void tick(uint8_t x) { (void)sample(x); }
"#;
    // Model a platform entry that publishes either the routine address or
    // the address of a callback table. The C subset has no indirect calls.
    for symbol in ["sample", "callbacks"] {
        let mut p = c99::compile(source, &[], &["tick".into()], false).unwrap();
        if symbol == "callbacks" {
            p.objects.push(Object {
                placement: ObjectPlacement::Default,
                name: symbol.into(),
                data: vec![0; 2],
                relocations: vec![Relocation {
                    offset: 0,
                    symbol: "sample".into(),
                    addend: 0,
                }],
                read_only: true,
                alignment: 1,
            });
        }
        p.roots.push("publish".into());
        p.functions.push(Function {
            name: "publish".into(),
            params: vec![],
            locals: vec![],
            return_type: Some(ValueType::WORD),
            values: vec![ValueType::WORD],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Global(symbol.into()),
                },
                Inst::Return(Some(0)),
            ],
        });
        c99::opt::optimize(&mut p).unwrap();
        assert_eq!(calls(function(&p, "tick")), [("sample", false)]);
        assert_eq!(
            function(&p, "sample").return_type,
            Some(ValueType::WORD),
            "{symbol}"
        );
    }
}
