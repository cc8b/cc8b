//! File-scope placement is independent of the C type and of host pointer size.
mod support;

use eightbit_c::c99::{self, ir::ObjectPlacement};
use eightbit_c::z80;
use std::{fs, path::Path, process::Command};

const SOURCE: &str = r#"
#include <cc8b.h>
#include <cc8b.h>
typedef struct { uint8_t x, y; } pair_t;
static CC8B_HOT uint8_t tick;
CC8B_ZP static volatile uint8_t phase = 0u, previous;
CC8B_BSS uint8_t data[512] = {0};
CC8B_ZP pair_t position = {0u, 0u};
uint8_t ordinary;

int main(void) {
    if (tick || phase || previous || data[511] || position.x || ordinary) return 1;
    tick = 3u;
    previous = tick;
    position.x = tick;
    phase = (uint8_t)(previous + position.x);
    data[511] = phase;
    ordinary = data[511];
    return ordinary != 6u;
}
"#;

#[test]
fn prefixes_survive_lowering_and_optimization_and_leave_z80_code_unchanged() {
    let plain = SOURCE
        .replace("CC8B_HOT", "")
        .replace("CC8B_ZP", "")
        .replace("CC8B_BSS", "");
    for optimize in [false, true] {
        let p = c99::compile(SOURCE, &[], &[], optimize).unwrap();
        for (name, size, placement) in [
            ("tick", 1, ObjectPlacement::ZeroPage),
            ("phase", 1, ObjectPlacement::ZeroPage),
            ("previous", 1, ObjectPlacement::ZeroPage),
            ("position", 2, ObjectPlacement::ZeroPage),
            ("data", 512, ObjectPlacement::Bss),
            ("ordinary", 1, ObjectPlacement::Default),
        ] {
            let obj = p.objects.iter().find(|o| o.name == name).unwrap();
            assert_eq!(obj.placement, placement, "{name}");
            assert_eq!(obj.data, vec![0; size]);
            assert!(!obj.read_only && obj.relocations.is_empty());
        }
        let baseline = c99::compile(&plain, &[], &[], optimize).unwrap();
        assert_eq!(
            z80::backend::emit(&p).unwrap(),
            z80::backend::emit(&baseline).unwrap()
        );
    }
}

#[test]
fn tentative_declarations_and_pointer_qualifiers_belong_to_the_object() {
    let source = r#"
        #include <cc8b.h>
        extern CC8B_ZP uint8_t count;
        uint8_t count = 0;
        extern uint8_t bytes[4];
        CC8B_BSS uint8_t bytes[4];
        CC8B_ZP const uint8_t *reader;
        CC8B_BSS uint16_t words[] = {0u, 1u - 1u};
    "#;
    let p = c99::compile(source, &[], &[], false).unwrap();
    let requests: Vec<_> = p
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o.placement))
        .collect();
    assert_eq!(
        requests,
        [
            ("count", ObjectPlacement::ZeroPage),
            ("bytes", ObjectPlacement::Bss),
            ("reader", ObjectPlacement::ZeroPage),
            ("words", ObjectPlacement::Bss)
        ]
    );
}

#[test]
fn invalid_storage_requests_fail_before_dead_object_elimination() {
    for declaration in [
        "CC8B_HOT uint8_t x = 1u;",
        "CC8B_ZP uint8_t x = 1u;",
        "CC8B_BSS uint16_t arr[3] = {0u, 0x100u};",
        "CC8B_ZP const uint8_t x = 0;",
        "CC8B_BSS const uint8_t x[4] = {0};",
        "CC8B_ZP uint8_t * const p = 0;",
        "uint8_t x; CC8B_BSS uint8_t *p = &x;",
        "CC8B_ZP uint8_t *p = 0x1234u;",
        "static CC8B_ZP CC8B_BSS uint8_t x;",
        "CC8B_ZP uint8_t x; CC8B_BSS uint8_t x;",
        "CC8B_ZP uint8_t x; uint8_t x = 9;",
        "typedef CC8B_ZP uint8_t byte;",
        "CC8B_BSS struct S { uint8_t field; };",
        "struct S { CC8B_ZP uint8_t field; };",
        "CC8B_BSS uint8_t f(void);",
        "void f(CC8B_ZP uint8_t x) {}",
        "void f(void) { CC8B_BSS uint8_t a; }",
        "void f(void) { static CC8B_ZP uint8_t a; }",
        "void f(void) { (void)sizeof(CC8B_ZP uint8_t); }",
    ] {
        let source = format!("#include <cc8b.h>\n{declaration}\nint main(void) {{ return 0; }}");
        let error = c99::compile(&source, &[], &[], true).unwrap_err();
        assert!(error.contains("CC8B_"), "{declaration}: {error}");
    }
}

#[test]
fn verifier_checks_placements_on_hand_built_ir_too() {
    let mut p = c99::compile(SOURCE, &[], &[], true).unwrap();
    let first = p.objects.iter_mut().find(|o| o.name == "tick").unwrap();
    first.data[0] = 1;
    assert!(c99::verify::verify(&p).unwrap_err().contains("CC8B_ZP"));
}

#[test]
fn standard_c_compilers_accept_the_same_source_and_zero_initialize_ram() {
    let directory = std::env::temp_dir().join(format!("cc8b-placement-{}", std::process::id()));
    fs::create_dir(&directory).unwrap();
    let source = directory.join("placement.c");
    fs::write(&source, SOURCE).unwrap();
    for compiler in support::host_compilers() {
        let exe = directory.join("placement");
        let output = Command::new(compiler)
            .args(["-std=c99", "-Wall", "-Wextra", "-Werror", "-pedantic", "-I"])
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("include"))
            .arg(&source)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{compiler}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(Command::new(exe).status().unwrap().success(), "{compiler}");
    }
    fs::remove_dir_all(directory).unwrap();
}
