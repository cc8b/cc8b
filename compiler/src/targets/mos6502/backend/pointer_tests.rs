use super::*;

#[test]
fn standard_scratch_layout_matches_the_linker_budget() {
    assert_eq!(Scratch::ALL.bytes(), ZeroPage::SCRATCH);
}

fn emitter_test(test: impl FnOnce(&mut Emitter<'_>)) {
    with_indirect_bytes(BTreeSet::new(), test);
}

fn with_indirect_bytes(indirect_bytes: BTreeSet<usize>, test: impl FnOnce(&mut Emitter<'_>)) {
    let program = Program::default();
    let function = Function {
        name: "pointers".into(),
        params: vec![0],
        return_type: None,
        locals: vec![Local {
            name: "p".into(),
            size: 2,
            alignment: 1,
            volatile: false,
        }],
        values: vec![ValueType::WORD; 4],
        instructions: vec![],
    };
    let frame = Frame {
        indirect_bytes,
        base: 16,
        size: 16,
        locals: vec![0],
        result: 2,
        values: vec![Some(4), Some(4), None, None],
        known: vec![
            None,
            None,
            Some(Known::Storage("pointers__local0".into())),
            Some(Known::Offset(0, 256)),
        ],
        ..Frame::default()
    };
    let mut helpers = BTreeSet::new();
    let mut emitter = Emitter {
        calls: &Default::default(),
        program: &program,
        function: &function,
        frame: &frame,
        text: String::new(),
        serial: 0,
        helpers: &mut helpers,
        pointers: [None, None],
        global_writes: &[],
        global_write: false,
        expansion_budget: 0,
    };
    test(&mut emitter);
}

#[test]
fn direct_pointer_needs_both_bytes_until_the_last_read() {
    // Value 0 and result 1 alias the same physical pair at 20..22. A
    // low-byte result store must not retarget the next indirect read.
    with_indirect_bytes(BTreeSet::from([16, 17, 20, 21]), |e| {
        assert_eq!(e.indirect_pointer(0, "__eb_src", Some(1)), "__eb_src");
        assert_eq!(e.indirect_pointer(2, "__eb_src", Some(1)), "__eb_frames+16");
        assert_eq!(e.indirect_pointer(0, "__eb_dst", None), "__eb_frames+20");
        assert_eq!(e.indirect_pointer(3, "__eb_src", None), "__eb_src");
    });
    for bytes in [BTreeSet::from([16]), BTreeSet::from([17])] {
        with_indirect_bytes(bytes, |e| {
            assert_eq!(e.indirect_pointer(2, "__eb_src", Some(1)), "__eb_src");
        });
    }
}

#[test]
fn pointer_facts_use_physical_bytes_and_cross_source_destination_roles() {
    emitter_test(|e| {
        assert_eq!(e.frame_byte("pointers__local0+1+0"), Some(17));
        assert_eq!(e.frame_byte("pointers__arg0+2-1"), Some(17));
        assert_eq!(e.frame_byte("pointers__result-1"), Some(17));
        assert_eq!(e.frame_byte("pointers__value1+1"), Some(21));
        assert_eq!(e.frame_byte("__eb_frames+21"), Some(21));
        assert_eq!(e.frame_byte("__eb_frames+20,y"), None);
        assert_eq!(e.memory_pointer(0, "__eb_src"), "__eb_src");
        let before = e.text.clone();
        // Both mutable IDs occupy the same allocation cell.
        assert_eq!(e.memory_pointer(1, "__eb_dst"), "__eb_src");
        assert_eq!(e.text, before);
        e.line("sta", "pointers__value1+1");
        assert_eq!(e.pointers, [None, None]);
        assert_eq!(e.memory_pointer(1, "__eb_dst"), "__eb_dst");
        e.line("sta", "__eb_frames+19");
        assert!(e.pointers[1].is_some(), "unrelated frame byte is harmless");
        e.line("sta", "__eb_frames+20");
        assert_eq!(e.pointers, [None, None]);
    });
}

#[test]
fn every_aliasing_write_and_control_edge_invalidates_pointer_facts() {
    for operation in [
        "sta", "stx", "sty", "inc", "dec", "asl", "lsr", "rol", "ror",
    ] {
        for address in [
            "__eb_frames+20",
            "pointers__value0+1",
            "(__eb_dst),y",
            "$5000",
            "__eb_frames+20,y",
            "__eb_src",
            "__eb_src+0+1",
            "__eb_src+2",
        ] {
            emitter_test(|e| {
                e.memory_pointer(0, "__eb_src");
                e.line(operation, address);
                assert_eq!(e.pointers[0], None, "{operation} {address}");
            });
        }
    }
    for operation in [
        "jmp", "jsr", "rts", "brk", "beq", "bne", "bcc", "bcs", "bmi", "bpl", "bvc", "bvs",
        "unknown",
    ] {
        emitter_test(|e| {
            e.memory_pointer(0, "__eb_src");
            e.memory_pointer(2, "__eb_dst");
            e.line(operation, "target");
            assert_eq!(e.pointers, [None, None], "{operation}");
        });
    }
    emitter_test(|e| {
        e.memory_pointer(2, "__eb_src");
        e.line("sta", "pointers__arg0+1");
        assert_eq!(e.pointers, [None, None]);
        e.memory_pointer(2, "__eb_src");
        e.label("loop");
        assert_eq!(e.pointers, [None, None]);
    });
}

#[test]
fn deferred_offset_keeps_addition_and_carry_effect() {
    emitter_test(|e| {
        e.memory_pointer(3, "__eb_src");
        e.memory_pointer(3, "__eb_src");
        assert_eq!(e.text.matches("    clc\n").count(), 2);
        assert_eq!(e.pointers, [None, None]);
        assert_eq!(scratch_byte("__eb_dst"), Some(("__eb_dst", 0)));
        assert_eq!(scratch_byte("__eb_dst+1+0"), Some(("__eb_dst", 1)));
        assert_eq!(scratch_byte("__eb_dst+2"), None);
        assert_eq!(scratch_byte("__eb_dst-1"), None);
    });
}

#[test]
fn proved_global_store_does_not_hide_frame_or_scratch_pointer_writes() {
    for alias in [
        "__eb_frames+20",
        "pointers__value0+1",
        "__eb_src",
        "__eb_src+1",
    ] {
        emitter_test(|e| {
            e.memory_pointer(0, "__eb_src");
            e.global_write = true;
            e.line("sta", "__eb_obj_data+3");
            assert!(e.pointers[0].is_some(), "bounded global write is disjoint");
            e.line("sta", alias);
            assert!(e.pointers[0].is_none(), "{alias}");
        });
    }
}

#[test]
fn absolute_indexing_requires_a_bounded_ordinary_byte_snapshot() {
    let source = r#"
#include <stdint.h>
uint8_t bytes[512];
uint8_t tiny[4];
volatile uint8_t device[256];
uint8_t good(uint8_t i) { return bytes[i]; }
void store(uint8_t i,uint8_t v) { bytes[i]=v; }
uint8_t masked(uint8_t i) { return tiny[i&3u]; }
uint8_t unbounded(uint8_t i) { return tiny[i]; }
uint8_t signed_index(int8_t i) { return bytes[(int16_t)i]; }
uint8_t volatile_index(uint8_t i) { return device[i]; }
uint8_t outside(uint8_t i) { return (bytes-1)[i]; }
uint8_t snapshot(uint8_t i) { uint8_t *p=&bytes[i]; ++i; return (uint8_t)(*p+i); }
"#;
    for optimized in [false, true] {
        let program = crate::c99::compile(source, &[], &[], optimized).unwrap();
        for function in &program.functions {
            let facts = known_values(function, &program);
            let indexed = facts
                .iter()
                .any(|fact| matches!(fact, Some(Known::Indexed(_, _, _))));
            match function.name.as_str() {
                "good" | "store" | "masked" => assert!(
                    indexed,
                    "{} {optimized}: {:?}",
                    function.name, function.instructions
                ),
                "unbounded" | "signed_index" | "volatile_index" | "outside" => {
                    assert!(!indexed, "{} {optimized}", function.name)
                }
                _ => {}
            }
        }
        let assembly = emit(&program).unwrap();
        assert!(assembly.contains("__eb_obj_bytes+0+0,y"));
        assert!(!assembly.contains("__eb_obj_device+0+0,y"));
    }
}
