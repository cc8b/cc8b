//! End-to-end tests with small synthetic DOS programs. No retail game needed.
use std::{
    fs,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "dos asm {} {}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn run(&self, tool: &str, args: &[&str], success: bool) -> String {
        let out = Command::new(tool)
            .args(args)
            .current_dir(&self.0)
            .output()
            .unwrap();
        let msg = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.success(), success, "{args:?} {msg}");
        msg.to_string()
    }
    fn round_trip(&self, filename: &str, source: &[u8], opts: &[&str]) -> String {
        fs::write(self.0.join(filename), source).unwrap();
        let mut args = vec!["--target", "i386", filename, "-o", "test.asm"];
        args.extend_from_slice(opts);
        self.run(DA, &args, true);
        let listing = fs::read_to_string(self.0.join("test.asm")).unwrap();
        // Strip all byte columns to ensure the assembler really encodes operands.
        let plain = listing
            .lines()
            .map(|s| {
                if s.starts_with("; CPU:") || s.starts_with("; Format:") {
                    s
                } else {
                    s.split(';').next().unwrap()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        fs::write(self.0.join("test.asm"), plain).unwrap();
        self.run(AS, &["test.asm", "-o", "rebuilt.bin"], true);
        assert_eq!(
            fs::read(self.0.join("rebuilt.bin")).unwrap(),
            source,
            "{listing}"
        );
        listing
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
const AS: &str = env!("CARGO_BIN_EXE_as8b");
const DA: &str = env!("CARGO_BIN_EXE_da8b");

#[test]
fn real_mode_labels_and_overrides() {
    let dir = Folder::new();
    let code = [
        0xe8, 3, 0, 0x75, 0xfb, 0xc3, 0x66, 0x8b, 7, 0x67, 0x8b, 7, 0xc3, 0x66,
    ];
    for raw in [false, true] {
        let mut opts = vec!["--origin", "0x11200", "--label", "0x11206=read"];
        if raw {
            opts.push("--raw");
        }
        let s = dir.round_trip("tiny.com", &code, &opts);
        assert!(s.contains("mov eax, [bx]") && s.contains("mov ax, [edi]"));
        assert_eq!(s.contains("read_011206"), !raw);
        assert!(s.contains("db $66"));
    }
}

fn put(data: &mut [u8], offset: usize, value: u16) {
    data[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn mz() -> Vec<u8> {
    let mut data = vec![0; 128];
    data[..2].copy_from_slice(b"MZ");
    for (i, w) in [(2, 128), (4, 1), (6, 1), (8, 2), (24, 28), (28, 3)] {
        put(&mut data, i, w)
    }
    // load starts at 32. Jump to segment 1 plus 2 and keep the original pair.
    data[32..38].copy_from_slice(&[0x9a, 2, 0, 1, 0, 0xc3]);
    data[50..52].copy_from_slice(&[0x40, 0xcb]);
    data
}
#[test]
fn mz_preserves_headers_far_references_and_tail() {
    let dir = Folder::new();
    let mut data = mz();
    data.extend([0x90, 0x90, 0xc3]);
    let s = dir.round_trip("tiny.exe", &data, &[]);
    assert!(
        s.contains("; Format: mz") && s.contains("$0001:$0002") && s.contains("inc ax"),
        "{s}"
    );
    assert!(s.contains("sub_000032") && !s.contains("nop"));
    assert!(dir
        .run(DA, &["--target", "386", "--origin", "0", "tiny.exe"], false)
        .contains("origin"));
    assert!(!dir
        .run(DA, &["--target", "386", "--all-exports", "tiny.exe"], false)
        .is_empty());
    for (i, n) in [(2, 500), (4, 0), (8, 0), (20, 97), (24, 31), (28, 95)] {
        let mut bad = mz();
        put(&mut bad, i, n);
        fs::write(dir.0.join("bad.exe"), bad).unwrap();
        dir.run(DA, &["--target", "386", "bad.exe"], false);
    }
}
#[test]
fn overlay_gate_and_fixups_use_distinct_file_offsets() {
    let dir = Folder::new();
    let mut data = mz();
    // The resident call goes through paragraph 2, slot 32 to overlay offset 0.
    put(&mut data, 33, 32);
    put(&mut data, 35, 2);
    data.resize(156, 0);
    data[128..132].copy_from_slice(b"FBOV");
    for (i, n) in [
        (132, 12),
        (136, 112),
        (140, 2),
        (112, 2),
        (114, 37),
        (116, 3),
        (120, 1),
        (64, 0x3fcd),
        (72, 10),
        (74, 2),
        (76, 1),
        (96, 0x3fcd),
        (154, 3),
    ] {
        put(&mut data, i, n)
    }
    // An overlay far call uses descriptor index 1 (table offset 8) to call resident code.
    data[144..150].copy_from_slice(&[0x9a, 2, 0, 8, 0, 0xcb]);
    for option in [&[][..], &["--all-exports"][..]] {
        let s = dir.round_trip("game.exe", &data, option);
        assert!(
            s.contains("sub_000090") && s.contains("sub_000032") && s.contains("inc ax"),
            "{s}"
        );
        assert!(!s.contains("int $3f"));
    }
    for (i, n) in [
        (132, 200),
        (136, 124),
        (74, 1),
        (98, 12),
        (154, 9),
        (147, 7),
    ] {
        let mut bad = data.clone();
        put(&mut bad, i, n);
        fs::write(dir.0.join("bad.exe"), bad).unwrap();
        dir.run(DA, &["--target", "386", "bad.exe"], false);
    }
}

#[test]
fn dos_pointer_table_uses_offset_then_segment() {
    let dir = Folder::new();
    let source = "; CPU: 386\norg 0\nret\ndd $00010001, $00000012\ndd 0, 0\ninc ax\nretf\n";
    fs::write(dir.0.join("pointers.asm"), source).unwrap();
    dir.run(AS, &["pointers.asm", "-o", "image.bin"], true);
    let image = fs::read(dir.0.join("image.bin")).unwrap();
    assert_eq!(&image[1..9], &[1, 0, 1, 0, 0x12, 0, 0, 0]);
    let s = dir.round_trip("image.bin", &image, &["--table", "1:2"]);
    assert!(s.contains("sub_000011") && s.contains("sub_000012"), "{s}");
    for hint in ["--table", "--rel-table", "--data"] {
        let msg = dir.run(
            DA,
            &[
                "--target",
                "386",
                "image.bin",
                hint,
                "1:18446744073709551615",
            ],
            false,
        );
        assert!(!msg.contains("panicked"), "{msg}");
    }
}
