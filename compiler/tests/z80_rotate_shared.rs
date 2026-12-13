//! Execute the exact emitted shared body. Test it independently of the
//! profitability trial that chooses between complete linked images.
#[path = "../src/targets/z80/backend/rotate_shared.rs"]
mod rotate_shared;
#[path = "z80_support/mod.rs"]
mod z80_support;

use std::{fs, path::Path, process::Command};
use z80_support::Cpu;

mod profile {
    #[derive(Default)]
    pub struct Profile(pub Option<&'static str>);
    impl Profile {
        pub fn protects(&self, name: &str) -> bool {
            self.0 == Some(name)
        }
    }
}

fn site(name: &str, offset: usize) -> String {
    let p = format!("__eb_obj_table+{offset}");
    format!(
        "__eb_fn_{name}:
    ld hl,({p})
    ld de,({p}+2)
    ld a,d
    rlca
    adc hl,hl
    rl e
    rl d
    ld ({p}),hl
    ld ({p}+2),de
    ret
"
    )
}

fn image(stack: u16, body: &str) -> String {
    format!("__cc8b_stack_required equ {stack}\n__eb_obj_table equ 0x9000\n    org 0x4000\n__cc8b_code_start:\n{body}__cc8b_code_end:\n")
}

fn assemble(name: &str, code: &str) -> (Cpu, usize) {
    let d = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("z80-shared-rotate-{}-{name}", std::process::id()));
    fs::create_dir_all(&d).unwrap();
    let src = d.join("rotate.asm");
    let bin = d.join("rotate.bin");
    fs::write(&src, code).unwrap();
    let result = Command::new(std::env::var_os("CC8B_PASMO").unwrap_or_else(|| "pasmo".into()))
        .arg("--bin")
        .arg(&src)
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let bytes = fs::read(&bin).unwrap();
    fs::remove_dir_all(d).unwrap();
    let mut cpu = Cpu::new(&bytes, 0x4000);
    cpu.allow_memory(0x9000, 512);
    cpu.trace(0x9000, 512);
    (cpu, bytes.len())
}

#[test]
fn shared_rotation_preserves_all_registers_flags_and_cross_page_bus_order() {
    let body = site("first", 255) + &site("second", 0) + &site("third", 7);
    let raw = image(252, &body);
    let shared = rotate_shared::optimize(&raw, &Default::default()).unwrap();
    assert!(shared.contains("__cc8b_stack_required equ 256\n"));
    let (mut a, old_size) = assemble("raw", &raw);
    let (mut b, new_size) = assemble("shared", &shared);
    assert_eq!((old_size, new_size), (69, 53));
    // Cross every boundary between the four bytes with all bit patterns,
    // including every combination of incoming and outgoing carries.
    for pair in 0..=u16::MAX {
        let value = (u32::from(pair) << 16) | u32::from(pair.rotate_left(5) ^ 0xa55a);
        for cpu in [&mut a, &mut b] {
            cpu.memory[0x90ff..0x9103].copy_from_slice(&value.to_le_bytes());
            cpu.call(0x4000).unwrap();
            assert_eq!(
                &cpu.memory[0x90ff..0x9103],
                &value.rotate_left(1).to_le_bytes()
            );
            assert_eq!(cpu.f & 1, (value >> 31) as u8);
        }
        assert_eq!(
            (a.a, a.f, a.bc(), a.de(), a.hl(), a.ix, a.iy, a.sp),
            (b.a, b.f, b.bc(), b.de(), b.hl(), b.ix, b.iy, b.sp)
        );
        assert_eq!(a.accesses, b.accesses);
        assert_eq!(a.accesses.len(), 8);
        assert_eq!((a.cycles, b.cycles), (121, 226));
    }
}

#[test]
fn require_three_cold_complete_sites_and_room_for_return_and_saved_bc() {
    let profile = profile::Profile(Some("hot"));
    let optimize = |budget, body: &str| rotate_shared::optimize(&image(budget, body), &profile);
    let two = site("one", 0) + &site("two", 4) + &site("hot", 8);
    let all = two.clone() + &site("three", 12);
    assert!(optimize(16, &two).is_none());
    assert!(optimize(253, &all).is_none());
    let selected = optimize(252, &all).unwrap();
    assert_eq!(
        selected.matches("call __eb_z80_rotate_left32_at").count(),
        3
    );
    assert!(selected.contains(&site("hot", 8)));
    assert!(rotate_shared::optimize(&selected, &Default::default()).is_none());
    for (before, after) in [
        ("    rl e", "here:\n    rl e"),
        ("    rl d", "    rr d"),
        ("+12+2),de", "+12+1),de"),
        ("+12),hl", "+13),hl"),
        ("__eb_obj_table", "__eb_local_table"),
        ("+12", "+$"),
    ] {
        let invalid = two.clone() + &site("bad", 12).replace(before, after);
        assert!(optimize(16, &invalid).is_none(), "{invalid}");
    }
}
