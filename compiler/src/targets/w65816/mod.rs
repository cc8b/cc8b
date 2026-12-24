//! Native W65C816 instruction selection with near pointers and explicit far data.
//!
//! Share the frontend, static frames, register allocation and outlining
//! with the 6502. Select the final widths only once those passes are done.
//! Every label, call and return sees M=X=1. PBR, DBR and D are zero.
//! E must be clear before the first call. Entry remains the loader's job.
pub(in crate::targets) mod far;
mod scale;
mod width;

use super::mos6502::backend::{self, EmitOptions, MosCpu, Placement};
use crate::c99::ir::Program;
use crate::machine::StateSet as S;
use crate::profile::Profile;
use std::collections::HashMap;
use std::fmt::Write;

pub fn emit_65816_with_profile(
    program: &Program,
    options: EmitOptions,
    profile: &Profile,
    flat: bool,
    optimize: bool,
) -> Result<String, String> {
    let placement = if flat {
        Placement::default()
    } else {
        Placement::external()
    };
    let layout = backend::emit_layout(program, options, profile, placement, MosCpu::W65C816)?;
    Ok(select_image(program, layout, optimize))
}

/// Report direct-page pressure from the selected layout only. Native width
/// selection changes the instructions, but leaves the frame overlay intact.
pub fn emit_flat_with_diagnostics(
    program: &Program,
    options: EmitOptions,
    profile: &Profile,
    optimize: bool,
) -> Result<backend::FlatOutput, String> {
    emit_placed(program, options, profile, optimize, Placement::default())
}

/// Select near code within the declared window of direct page zero.
pub fn emit_placed(
    program: &Program,
    options: EmitOptions,
    profile: &Profile,
    optimize: bool,
    placement: Placement,
) -> Result<backend::FlatOutput, String> {
    let layout = backend::emit_layout(program, options, profile, placement, MosCpu::W65C816)?;
    Ok(backend::FlatOutput {
        frame_spill: layout.frame_spill,
        assembly: select_image(program, layout, optimize),
    })
}

fn select_image(program: &Program, layout: backend::Layout, optimize: bool) -> String {
    let backend::Layout {
        text: image, calls, ..
    } = layout;
    if !optimize {
        return image;
    }
    let mut out = String::with_capacity(image.len());
    let offsets = frame_offsets(&image);
    let references = scale::references(&image);
    let mut block = Vec::new();
    let mut code = false;
    let mut live = S::ALL;
    let mut private_storage = false;
    for line in image.lines() {
        let text = line.trim();
        // A shared suffix can be both a call target and the continuation
        // of the preceding function. Only an actual RTS obeys that function's
        // return ABI. Preserve all state on fallthrough into the next fragment.
        if text.starts_with(".segment ") || (text.ends_with(':') && text.starts_with("__eb_")) {
            select(
                &mut out,
                &block,
                (live, S::ALL),
                &calls,
                &offsets,
                private_storage,
                &references,
            );
            block.clear();
            if text.starts_with(".segment ") {
                code = text == ".segment \"CODE\"";
            }
            let name = text
                .strip_prefix("__eb_fn_")
                .and_then(|s| s.strip_suffix(':'));
            let function = name.and_then(|n| program.functions.iter().find(|f| f.name == n));
            live = function.map_or(S::ALL, |f| calls.return_live(program, f));
            // Frame slots can be reused across lifetimes. Reject a whole
            // routine if a local or temporary escapes or has a volatile alias.
            private_storage = function.is_some_and(|f| {
                !f.locals.iter().any(|l| l.volatile)
                    && crate::c99::verify::escaped_values(f).is_empty()
                    && backend::exposed_locals(f).is_empty()
            });
        }
        if code {
            block.push(line.to_owned());
        } else {
            writeln!(out, "{line}").unwrap();
        }
    }
    select(
        &mut out,
        &block,
        (live, S::ALL),
        &calls,
        &offsets,
        private_storage,
        &references,
    );
    out
}

pub fn image_stats_65816(assembly: &str) -> Option<(usize, usize, usize)> {
    let mut wide = false;
    backend::measure(assembly, |line| {
        let (op, arg) = parts(line);
        match op {
            ".a16" | ".a8" => {
                wide = op == ".a16";
                Some(0)
            }
            "rep" | "sep" | "bra" => Some(2),
            "xba" if arg.is_empty() => Some(1),
            "inc" | "dec" if arg == "a" => Some(1),
            "stz" => backend::instruction_bytes(&format!("sta {arg}")),
            "lda" | "adc" | "sbc" | "eor" | "and" | "ora" if wide && arg.starts_with('#') => {
                Some(3)
            }
            _ => backend::instruction_bytes(line),
        }
    })
}

fn parts(s: &str) -> (&str, &str) {
    let s = s.split(';').next().unwrap_or("").trim();
    let (op, arg) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
    (op, arg.trim())
}

type Offsets<'a> = HashMap<&'a str, i64>;
fn frame_offsets(text: &str) -> Offsets<'_> {
    let mut offsets: Offsets<'_> = text
        .lines()
        .filter_map(|line| {
            let (name, offset) = line.trim().split_once(" = __eb_frames + ")?;
            Some((name, offset.parse().ok()?))
        })
        .collect();
    offsets.insert("__eb_frames", 0);
    offsets
}

fn frame_byte(arg: &str, offsets: &Offsets<'_>) -> Option<i64> {
    if arg.starts_with('(') {
        return None;
    }
    let (name, n) = backend::parse_operand(arg)?;
    // Model each two-byte pointer separately. Gaps in this coordinate
    // space prevent merging the end of one allocation with another.
    match name?.as_str() {
        "__eb_src" if (0..=1).contains(&n) => Some(-8 + n),
        "__eb_dst" if (0..=1).contains(&n) => Some(-4 + n),
        alias => offsets.get(alias)?.checked_add(n).filter(|&i| i >= 0),
    }
}

fn byte(arg: &str) -> Option<u8> {
    let (name, value) = backend::parse_operand(arg.strip_prefix('#')?)?;
    if name.is_some() {
        return None;
    }
    u8::try_from(value).ok()
}

type Op<'a> = (&'a str, &'a str);

/// Only shorten a jump if the original byte stream proves the displacement
/// fits. Unknown directives break the proof. Every other rewrite shrinks or
/// maintains the instruction span, even with direct-page operands.
fn short_jumps(lines: &[String]) -> Vec<bool> {
    let mut labels = HashMap::new();
    let mut positions = Vec::with_capacity(lines.len());
    let (mut section, mut pc) = (0, 0isize);
    for line in lines {
        let code = line.split(';').next().unwrap().trim();
        positions.push((section, pc));
        if let Some(label) = code.strip_suffix(':') {
            labels.insert(label, (section, pc));
        } else if !code.is_empty() {
            if let Some(width) = backend::instruction_bytes(code) {
                pc += width as isize;
            } else {
                section += 1;
            }
        }
    }
    lines
        .iter()
        .zip(positions)
        .map(|(line, (area, origin))| {
            let (op, arg) = parts(line);
            op == "jmp"
                && labels.get(arg).is_some_and(|&(target_area, target)| {
                    // A forward target moves back one byte with the shorter BRA.
                    let disp = target - origin - if target > origin { 3 } else { 2 };
                    area == target_area && i8::try_from(disp).is_ok()
                })
        })
        .collect()
}

/// STZ has the same direct-page and absolute forms as STA, including
/// indexing by X. Neither indirect, long nor Y-indexed stores qualify.
fn zero_destination(dst: &str) -> bool {
    let base = dst.strip_suffix(",x").unwrap_or(dst);
    !base.is_empty()
        && !base.starts_with('(')
        && matches!(backend::parse_operand(base), Some((symbol, offset))
            if symbol.is_some() || u16::try_from(offset).is_ok())
}

fn select(
    out: &mut String,
    lines: &[String],
    (returns, fallthrough): (S, S),
    calls: &backend::CallEffects,
    offsets: &Offsets<'_>,
    private_storage: bool,
    references: &HashMap<&str, usize>,
) {
    if lines.is_empty() {
        return;
    }
    let filtered;
    let lines = if private_storage {
        filtered = far::reuse_pointer(lines, offsets);
        filtered.as_ref()
    } else {
        lines
    };
    // Analyze the byte-width graph once. Each substitution preserves
    // all live state. A multiply may replace its entire private loop.
    let live = calls.live_after(lines, returns, fallthrough);
    let ops: Vec<_> = lines.iter().map(|line| parts(line)).collect();
    let short = short_jumps(lines);
    let binary = private_storage && !ops.iter().any(|(op, _)| matches!(*op, "sed" | "plp"));
    let mut i = 0;
    while i < ops.len() {
        let tail = &ops[i..];
        let dead = |len: usize, flags: S| !live[i + len - 1].intersects(flags);
        if binary {
            if let Some(consumed) = scale::select(out, tail, &live[i..], offsets, references) {
                i += consumed;
                continue;
            }
            let consumed = width::select(out, tail, &live[i..], offsets);
            if consumed != 0 {
                i += consumed;
                continue;
            }
        }
        // INC and DEC preserve C and V, unlike ADC and SBC. A carry
        // feeding another byte is live even if the final carry is dead.
        if let [(flag, ""), ("lda", src), (op, one), ..] = tail {
            if binary
                && matches!((*flag, *op), ("clc", "adc") | ("sec", "sbc"))
                && byte(one) == Some(1)
                && dead(3, S::C | S::V)
            {
                let change = if *op == "adc" { "inc" } else { "dec" };
                writeln!(out, "    lda {src}\n    {change} a").unwrap();
                i += 3;
                continue;
            }
        }
        // No label or intervening instruction may enter the run. STA
        // preserves A and the flags, so one check after the last store
        // covers the entire sequence, including a shared fallthrough.
        if let [("lda", zero), ("sta", _), ..] = tail {
            if byte(zero) == Some(0) {
                let stores = tail[1..]
                    .iter()
                    .take_while(|&&(op, dst)| op == "sta" && zero_destination(dst))
                    .count();
                if stores != 0 && dead(stores + 1, S::A | S::Z | S::N) {
                    for (_, dst) in &tail[1..=stores] {
                        writeln!(out, "    stz {dst}").unwrap();
                    }
                    i += stores + 1;
                    continue;
                }
            }
        }
        match tail {
            [("jmp", target), ..] if short[i] => {
                writeln!(out, "    bra {target}").unwrap();
                i += 1;
            }
            [("ldy", zero), (op, ptr), ..]
                if byte(zero) == Some(0)
                    && matches!(
                        *op,
                        "lda" | "sta" | "adc" | "sbc" | "and" | "ora" | "eor" | "cmp"
                    )
                    && ptr.starts_with('(')
                    && ptr.ends_with("),y")
                    && dead(
                        2,
                        if *op == "sta" {
                            S::Y | S::N | S::Z
                        } else {
                            S::Y
                        },
                    ) =>
            {
                writeln!(out, "    {op} {}", &ptr[..ptr.len() - 2]).unwrap();
                i += 2;
            }
            _ => {
                writeln!(out, "{}", lines[i]).unwrap();
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: &str = "left = __eb_frames + 0\nright = __eb_frames + 2\nout = __eb_frames + 4";
    const ADD: &str = "lda left\nadc right\nsta out\nlda left+1\nadc right+1\nsta out+1\n";

    fn rewrite(text: &str, returns: S, ordinary: bool) -> String {
        let mut output = String::new();
        let lines = text.lines().map(str::to_owned).collect::<Vec<_>>();
        select(
            &mut output,
            &lines,
            (returns, returns),
            &backend::CallEffects::default(),
            &frame_offsets(FRAME),
            ordinary,
            &scale::references(text),
        );
        output
    }

    #[test]
    fn pair_native_ops_across_an_unbroken_carry_chain() {
        let input = format!("clc\n{ADD}{ADD}rts");
        let text = rewrite(&input, S::D, true);
        assert_eq!(text.matches("rep #$20").count(), 1);
        assert_eq!(text.matches("sep #$20").count(), 1);
        assert_eq!(text.matches("adc right").count(), 2);
        assert!(text.ends_with(".a8\nrts\n"));
        let one = rewrite(
            &ADD.replace("right+1", "#18").replace("right", "#$34"),
            S::D,
            true,
        );
        assert!(one.contains("adc #$1234"));
    }

    #[test]
    fn share_width_across_carry_resets_and_consecutive_copies() {
        let copy = "lda left\nsta out\nlda left+1\nsta out+1\n";
        let sub = ADD.replace("adc", "sbc");
        let text = rewrite(&format!("{copy}clc\n{ADD}sec\n{sub}rts"), S::D, true);
        assert_eq!(text.matches("rep #$20").count(), 1);
        assert_eq!(text.matches("sep #$20").count(), 1);
        assert_eq!(text.matches("lda left").count(), 2);
        assert!(text.contains("clc\n    adc right"));
        assert!(text.contains("sec\n    sbc right"));
        assert_eq!(rewrite(copy, S::D, true), copy);

        // Moving one byte downward changes the original source's low
        // byte. The following add has to reload it.
        let overlap = "lda right\nsta left+1\nlda right+1\nsta right\n";
        let input = format!("{overlap}clc\n{}", ADD.replace("left", "right"));
        let result = rewrite(&input, S::D, true);
        assert_eq!(result.matches("lda right").count(), 2);
        for edge in ["join:", "jsr unknown", "sta $d000", "lda ($50),y", "nop"] {
            let text = rewrite(&format!("{ADD}{edge}\n{ADD}"), S::D, true);
            let before = text.split_once(edge).unwrap().0;
            assert_eq!(
                before.matches(".a16").count(),
                before.matches(".a8").count()
            );
        }
    }

    #[test]
    fn retain_the_temporary_in_a_only_for_dead_index_registers() {
        let input = "clc\nlda left\nadc right\ntax\nlda left+1\nadc right+1\ntay\n\
                     clc\ntxa\nadc #1\nsta out\ntya\nadc #0\nsta out+1\n";
        let result = rewrite(input, S::D, true);
        assert!(result.contains("adc right\n    inc a\n    sta out"));
        assert!(!result.contains("tax"));
        for flag in [S::A, S::X, S::Y, S::Z] {
            assert_eq!(rewrite(input, flag, true), input);
        }
        for flag in [S::C, S::V] {
            assert!(rewrite(input, flag, true).contains("adc #$0001"));
        }
        let swapped = input.replace("txa", "tya");
        assert_eq!(rewrite(&swapped, S::D, true), swapped);
    }

    #[test]
    fn keep_both_reads_through_a_volatile_cast_of_an_ordinary_parameter() {
        let source = "#include <stdint.h>\nuint16_t twice(uint16_t a) {\n\
                      return *(volatile uint16_t *)&a + *(volatile uint16_t *)&a; }";
        let program = crate::c99::compile(source, &[], &["twice".into()], true).unwrap();
        let asm = emit_65816_with_profile(
            &program,
            EmitOptions {
                register_allocation: false,
                ..Default::default()
            },
            &Profile::default(),
            true,
            true,
        )
        .unwrap();
        for byte in [0, 1] {
            assert_eq!(
                asm.matches(&format!("lda twice__local0+{byte}")).count(),
                2,
                "{asm}"
            );
        }
    }

    #[test]
    fn scaling_requires_a_private_loop_and_dead_counter_and_flags() {
        let input = "lda #20\nlsr a\nsta __eb_r\nlda #0\nldx #8\n\
                     f__internal1:\nbcc f__internal2\nclc\nadc right\nf__internal2:\n\
                     ror a\nror __eb_r\ndex\nbne f__internal1\nsta out+1\nlda __eb_r\nsta out\n";
        let native = rewrite(input, S::A, true);
        assert_eq!(native.matches("asl a").count(), 4);
        assert!(native.contains("adc out"));
        assert!(native.ends_with("sta __eb_r\n"));
        for live in [S::C, S::N, S::Z, S::V, S::X] {
            assert_eq!(rewrite(input, live, true), input);
        }
        for other in [
            format!("jmp f__internal1\n{input}"),
            format!("{input}.word f__internal2\n"),
            input.replace("right", "device"),
            input.replace("out+1", "left+1"),
            input.replace("#20", "#23"),
            input.replace("lsr a", "lsr right"),
            input.replace("#8", "#7"),
            input.replace("bcc f__internal2", "bcc f__internal1"),
        ] {
            assert!(!rewrite(&other, S::D, true).contains(".a16"), "{other}");
        }
    }

    #[test]
    fn no_fusion_across_aliases_observable_access_or_live_high_byte() {
        for input in [
            ADD.replace("out", "__eb_frames+1"),
            ADD.replace("out", "__eb_frames+3"),
            ADD.replace("right", "device"),
            ADD.replace("left+1", "__eb_frames")
                .replace("left", "__eb_dst+1"),
            ADD.replace("left+1", "__eb_dst")
                .replace("left", "__eb_src+1"),
            ADD.replace("left", "$c000"),
            ADD.replace("sta out\n", "sta out\njoin:\n"),
            format!("{ADD}jsr unknown"),
            format!("{ADD}beq outside"),
        ] {
            assert_eq!(rewrite(&input, S::D, true).trim(), input.trim(), "{input}");
        }
        for live in [S::A, S::Z] {
            assert_eq!(rewrite(ADD, live, true), ADD);
        }
        assert_eq!(rewrite(ADD, S::D, false), ADD);
    }

    #[test]
    fn preserve_carry_overflow_and_decimal_arithmetic() {
        for (flag, op, acc) in [("clc", "adc", "inc"), ("sec", "sbc", "dec")] {
            let input = format!("{flag}\nlda left\n{op} #$01\n");
            assert!(rewrite(&input, S::N | S::Z, true).contains(&format!("{acc} a")));
            for live in [S::C, S::V] {
                assert_eq!(rewrite(&input, live, true), input);
            }
            let decimal = format!("sed\n{input}cld\n");
            assert_eq!(rewrite(&decimal, S::A, true), decimal);
            let word = format!("{input}sta out\nlda left+1\n{op} #0\nsta out+1\n");
            let wide = rewrite(&word, S::D, true);
            assert!(wide.contains(&format!(".a16\n    lda left\n    {acc} a")));
            assert!(rewrite(&word, S::C, true).contains(&format!("{op} #$0001")));
        }
    }

    #[test]
    fn zero_store_and_unindexed_indirect_preserve_live_flags_and_registers() {
        let zero = "lda #0\nsta $d000\n";
        assert_eq!(rewrite(zero, S::D, true), "    stz $d000\n");
        for live in [S::A, S::Z, S::N] {
            assert_eq!(rewrite(zero, live, true), zero);
        }
        let store = "ldy #0\nsta (__eb_dst),y\n";
        assert_eq!(rewrite(store, S::A, true), "    sta (__eb_dst)\n");
        for live in [S::Y, S::Z, S::N] {
            assert_eq!(rewrite(store, live, true), store);
        }
        let read = "ldy #0\nlda (__eb_src),y\n";
        assert_eq!(rewrite(read, S::Z, true), "    lda (__eb_src)\n");
        assert_eq!(rewrite(read, S::Y, true), read);
    }

    #[test]
    fn zero_runs_require_encodable_destinations_and_dead_accumulator_flags() {
        let source = "lda #$00\nsta $70,x\nsta $d000\nsta cells+1,x\nsta $70,x\n";
        assert_eq!(
            rewrite(source, S::X | S::C | S::V, false),
            "    stz $70,x\n    stz $d000\n    stz cells+1,x\n    stz $70,x\n"
        );
        for live in [S::A, S::Z, S::N] {
            assert_eq!(rewrite(source, live, false), source);
        }
        for operand in [
            "dst,y",
            "(__eb_dst),y",
            "[__eb_a]",
            "f:$123456",
            "f:$123456,x",
            "$10000",
        ] {
            assert!(!zero_destination(operand), "{operand}");
            let mixed = format!("lda #0\nsta first\nsta {operand}\nsta last\n");
            assert_eq!(rewrite(&mixed, S::D, false), mixed);
        }
        for next in ["join:\nsta last", "bne join\njoin:\nlda other", "tax"] {
            let observed = format!("lda #0\nsta first\nsta second\n{next}\n");
            assert_eq!(rewrite(&observed, S::X, false), observed);
        }
    }

    #[test]
    fn zero_survives_fallthrough_into_a_shared_store() {
        let source = r#"
            #include <stdint.h>
            uint8_t left, right, shared, gate;
            void reset_left(void) { gate = 1; left = 0; shared = 0; }
            void reset_right(void) { right = 0; shared = 0; }
        "#;
        let roots = ["reset_left".into(), "reset_right".into()];
        let program = crate::c99::compile(source, &[], &roots, true).unwrap();
        for flat in [false, true] {
            let asm = emit_65816_with_profile(
                &program,
                EmitOptions {
                    outline: true,
                    ..Default::default()
                },
                &Profile::default(),
                flat,
                true,
            )
            .unwrap();
            let (_, entry) = asm.split_once("__eb_fn_reset_left:").unwrap();
            let (before, tail) = entry.split_once("__eb_suffix_").unwrap();
            assert!(tail.contains("sta __eb_obj_shared"), "{entry}");
            // STZ would leave A = 1 from the gate write for the shared STA.
            assert!(
                before.contains("lda #$00\n    sta __eb_obj_left"),
                "{entry}"
            );
        }
    }

    #[test]
    fn an_indirect_store_reuses_y_across_a_call_that_preserves_it() {
        let source = r#"
            #include <stdint.h>
            volatile uint8_t port;
            static void leaf(void) { port = (uint8_t)(port ^ 0x81u); }
            void entry(const uint8_t *src, uint8_t *dst) {
                if (*src) {
                    leaf();
                    *dst = 7u;
                }
            }
        "#;
        // Keep the call in the IR. The byte allocator removes the second
        // LDY since leaf leaves Y alone. The 816 must retain the first.
        let program = crate::c99::compile(source, &[], &["entry".into()], false).unwrap();
        for flat in [false, true] {
            let asm = emit_65816_with_profile(
                &program,
                EmitOptions::default(),
                &Profile::default(),
                flat,
                true,
            )
            .unwrap();
            let (_, entry) = asm.split_once("__eb_fn_entry:").unwrap();
            let (before, after) = entry.split_once("jsr __eb_fn_leaf").unwrap();
            assert!(after.contains("),y"), "{entry}");
            assert!(before.contains("ldy #0"), "{entry}");
            assert!(!after.contains("ldy"), "{entry}");
        }
    }

    #[test]
    fn shorten_jumps_only_inside_proven_signed_byte_range() {
        for (n, forward, backward) in [(126, true, true), (127, true, false), (128, false, false)] {
            let pad = "nop\n".repeat(n);
            let f = format!("jmp there\n{pad}there:\n");
            let b = format!("here:\n{pad}jmp here\n");
            assert_eq!(rewrite(&f, S::D, true).contains("bra there"), forward);
            assert_eq!(rewrite(&b, S::D, true).contains("bra here"), backward);
        }
        for other in [
            "jmp there\n.align 256\nthere:\n",
            "jmp elsewhere\n",
            "jmp (__eb_dst)\n",
        ] {
            assert_eq!(rewrite(other, S::D, true), other);
        }
    }

    #[test]
    fn shifted_byte_requires_a_private_word_and_dead_flags_and_scratch() {
        let input =
            "lda left+1\nlsr a\nsta __eb_tmp\nlda left\nror a\nlsr __eb_tmp\nror a\nsta out\nrts\n";
        let wide = rewrite(input, S::A, true);
        assert!(
            wide.contains(".a16\n    lda left\n    lsr a\n    lsr a\n    sep #$20\n.a8\nsta out")
        );
        assert_eq!(rewrite(input, S::A, false), input);
        for flag in [S::N, S::Z, S::C] {
            assert_eq!(rewrite(input, S::A | flag, true), input);
        }
        for rejected in [
            input.replace("left+1", "left+2"),
            input.replace("left", "device"),
            input.replace("ror a\nsta", "rol a\nsta"),
            input.replace("sta out", "lda __eb_tmp\nsta out"),
            input.replace("rts", "jsr consume\nrts"),
            input.replace("ror a\nlsr", "ror a\njoin:\nlsr"),
        ] {
            assert_eq!(rewrite(&rejected, S::A, true), rejected);
        }
        let left = "lda left\nasl a\nsta __eb_tmp\nlda left+1\nrol a\nasl __eb_tmp\nrol a\nrts\n";
        let wide = rewrite(left, S::A, true);
        assert!(wide.contains("    asl a\n    asl a\n    xba\n    sep #$20\n.a8\nrts"));
        let code = format!(".segment \"CODE\"\n{wide}");
        assert_eq!(image_stats_65816(&code), Some((11, 11, 7)));
    }

    #[test]
    fn count_wide_immediates_without_counting_assembler_directives() {
        let text = ".segment \"CODE\"\nrep #$20\n.a16\nlda #$1234\ninc a\nsep #$20\n.a8\nlda #1\nstz $40\nbra done\ndone:\nrts\n.segment \"RODATA\"\n.align 4\n.byte 42";
        assert_eq!(image_stats_65816(text), Some((15, 17, 8)));
    }
}
