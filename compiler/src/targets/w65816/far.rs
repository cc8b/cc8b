//! Native 24-bit data operands. The code bank, DBR and the width of
//! ordinary pointers stay unchanged, even across a volatile access.
use super::{byte, frame_byte, parts, Offsets};
use std::borrow::Cow;

/// Use a long absolute operand when the whole address is constant. Otherwise
/// snapshot a little-endian pointer in the existing four-byte ALU scratch
/// area. The access follows immediately, before any helper can reuse it.
pub(in crate::targets) fn operand(
    [lo, hi, bank]: [String; 3],
    mut emit: impl FnMut(&str, &str),
) -> String {
    if let (Some(lo), Some(hi), Some(bank)) = (byte(&lo), byte(&hi), byte(&bank)) {
        return format!("f:${bank:02x}{hi:02x}{lo:02x}");
    }
    for (source, scratch) in [(lo, "__eb_a"), (hi, "__eb_a+1"), (bank, "__eb_a+2")] {
        emit("lda", &source);
        emit("sta", scratch);
    }
    "[__eb_a]".into()
}

/// Keep the last address across adjacent reads. Compare physical frame
/// offsets so two spellings of the same byte cannot hide an overwrite.
/// The next LDA replaces A, N and Z even if we omit the entire setup.
pub(super) fn reuse_pointer<'a>(lines: &'a [String], offsets: &Offsets<'_>) -> Cow<'a, [String]> {
    if !lines.iter().any(|line| line.contains("[__eb_a]")) {
        return Cow::Borrowed(lines);
    }
    #[derive(Clone, Copy, PartialEq)]
    enum Source {
        Constant(u8),
        Frame(i64),
    }
    let origin = |s: &str| {
        byte(s).map(Source::Constant).or_else(|| {
            frame_byte(s, offsets)
                .filter(|&x| x >= 0)
                .map(Source::Frame)
        })
    };
    let ops: Vec<_> = lines.iter().map(|line| parts(line)).collect();
    let mut saved = [None; 3];
    let mut start = 0;
    let mut out = Vec::new();
    let mut i = 0;
    while i < ops.len() {
        if let [("lda", lo), ("sta", "__eb_a"), ("lda", hi), ("sta", "__eb_a+1"), ("lda", bank), ("sta", "__eb_a+2"), ("lda", _), ..] =
            &ops[i..]
        {
            for (slot, src) in saved.iter_mut().zip([lo, hi, bank]) {
                let source = origin(src);
                if source.is_some() && *slot == source {
                    out.extend_from_slice(&lines[start..i]);
                    start = i + 2;
                }
                *slot = source;
                i += 2;
            }
            continue;
        }
        match ops[i] {
            ("lda", "[__eb_a]") => {}
            ("lda", src) if origin(src).is_some() => {}
            ("sta", dst) if matches!(origin(dst), Some(Source::Frame(_))) => {
                for slot in &mut saved {
                    if *slot == origin(dst) {
                        *slot = None;
                    }
                }
            }
            // Calls, branches, labels, scratch updates and unproven writes
            // all end the straight-line proof. No far store can be skipped.
            _ => saved = [None; 3],
        }
        i += 1;
    }
    if start == 0 {
        Cow::Borrowed(lines)
    } else {
        out.extend_from_slice(&lines[start..]);
        Cow::Owned(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::mos6502::backend::long_access_bytes;
    use crate::targets::w65816::{frame_offsets, image_stats_65816};

    #[test]
    fn sizes_include_the_bank_and_indirect_is_one_operand_byte() {
        let code =
            ".segment \"CODE\"\nlda f:$ffffff\nsta f:$100000\nlda [__eb_a]\nsta [__eb_a]\nrts";
        assert_eq!(image_stats_65816(code), Some((13, 13, 5)));
        for bad in ["f:$abc", "f:$0000000", "f:$zzzzzz", "[other]", "[__eb_a],y"] {
            assert_eq!(long_access_bytes(bad), None);
        }
    }

    #[test]
    fn only_rebuild_the_bytes_that_can_change_between_reads() {
        const POINTER: &str = "lda p\nsta __eb_a\nlda p+1\nsta __eb_a+1\nlda #$40\nsta __eb_a+2\n";
        let offsets = frame_offsets("p = __eb_frames + 4\nalias = __eb_frames + 5");
        let repeat = |between: &str| {
            let code = format!("{POINTER}lda [__eb_a]\n{between}{POINTER}lda [__eb_a]");
            let lines = code.lines().map(str::to_owned).collect::<Vec<_>>();
            reuse_pointer(&lines, &offsets).join("\n")
        };
        let kept = repeat("sta __eb_frames+9\n");
        assert_eq!(kept.matches("lda [__eb_a]").count(), 2);
        assert_eq!(kept.matches("sta __eb_a").count(), 3);
        let changed = repeat("sta alias\n");
        assert_eq!(changed.matches("sta __eb_a+1").count(), 2);
        assert_eq!(changed.matches("sta __eb_a").count(), 4);
        for barrier in [
            "jsr f",
            "join:",
            "inc p",
            "sta [__eb_a]",
            "sta $d000",
            "stx __eb_a",
        ] {
            let rebuilt = repeat(&format!("{barrier}\n"));
            assert_eq!(rebuilt.matches("sta __eb_a").count(), 6, "{barrier}");
        }
    }
}
