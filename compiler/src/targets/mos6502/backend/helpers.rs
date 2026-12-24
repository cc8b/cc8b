//! Shared native operations, emitted only when selected by a function.
use std::collections::BTreeSet;
use std::fmt::Write;

fn line(out: &mut String, op: &str, operand: impl AsRef<str>) {
    writeln!(out, "    {op} {}", operand.as_ref()).unwrap();
}
fn label(out: &mut String, name: &str) {
    writeln!(out, "{name}:").unwrap();
}
fn negate(out: &mut String, name: &str, size: usize) {
    line(out, "sec", "");
    for b in 0..size {
        line(out, "lda", "#0");
        line(out, "sbc", format!("{name}+{b}"));
        line(out, "sta", format!("{name}+{b}"));
    }
}
pub(super) fn emit(
    out: &mut String,
    needed: &BTreeSet<String>,
    cpu: super::MosCpu,
    index_copies: bool,
    speed: bool,
) {
    let mut needed = needed.clone();
    for size in [1, 2, 4] {
        if needed.contains(&format!("sdiv{size}")) {
            needed.insert(format!("div{size}"));
        }
    }
    if needed.contains("fill") {
        match cpu {
            super::MosCpu::Nmos6502 => fill(out, speed),
            super::MosCpu::W65C816 => fill_near(out),
        }
    }
    if needed.contains("copy") {
        copy(out, false);
    }
    if needed.contains("copy_small") {
        copy_small(out, index_copies && cpu == super::MosCpu::Nmos6502);
    }
    if needed.contains("zero") {
        copy(out, true);
    }
    if needed.contains("bcd_start") || needed.contains("bcd_increment") {
        bcd_add_byte(out, needed.contains("bcd_increment"));
    }
    for size in [1, 2, 4] {
        if needed.contains(&format!("mul{size}")) {
            multiply(out, size);
        }
        if needed.contains(&format!("div{size}")) {
            divide(out, size);
        }
        if needed.contains(&format!("sdiv{size}")) {
            signed_divide(out, size);
        }
    }
    if needed.contains("bit_masks") {
        out.push_str(".segment \"RODATA\"\n__eb_bit_masks:\n    .byte 1,2,4,8,16,32,64,128\n.segment \"CODE\"\n");
    }
    if needed.contains("square8") {
        out.push_str(".segment \"RODATA\"\n");
        for (name, shift) in [("__eb_square_lo", 0), ("__eb_square_hi", 8)] {
            label(out, name);
            for base in (0u16..128).step_by(16) {
                let bytes = (base..base + 16)
                    .map(|x| format!("${:02x}", ((x * x) >> shift) & 255))
                    .collect::<Vec<_>>();
                line(out, ".byte", bytes.join(","));
            }
        }
        out.push_str(".segment \"CODE\"\n");
    }
}

/// Private binary-mode byte kernel: A + X + C -> adjusted A, decimal C.
/// The increment and low-byte entries fall through to the carry entry.
/// The half carry is reconstructed from the operand/result XOR. Both decimal
/// corrections test the original sum, so malformed digits match Z80 DAA too.
/// Keep the high correction in X. CPX restores decimal carry after the
/// low adjustment without pushing flags or changing decimal mode.
pub(super) fn bcd_add_byte(out: &mut String, increment: bool) {
    if increment {
        label(out, "__eb_bcd_increment");
        line(out, "ldx", "#1");
    }
    label(out, "__eb_bcd_start");
    line(out, "clc", "");
    label(out, "__eb_bcd_add_byte");
    line(out, "stx", "__eb_b");
    line(out, "sta", "__eb_tmp");
    bcd_adjust(out, "__eb_bcd", "__eb_tmp", "__eb_b");
    line(out, "cpx", "#$60");
    line(out, "rts", "");
}

// A holds the left operand. Preserve carry-in until ADC. The caller
// needs CPX only when another digit pair consumes the decimal carry.
pub(super) fn bcd_adjust(out: &mut String, prefix: &str, left: &str, right: &str) {
    let half = format!("{prefix}_half");
    let digit = format!("{prefix}_digit");
    let result = format!("{prefix}_result");
    line(out, "adc", right);
    line(out, "sta", "__eb_sign");
    line(out, "ldx", "#$60");
    line(out, "bcs", &half);
    line(out, "cmp", "#$9a");
    line(out, "bcs", &half);
    line(out, "ldx", "#0");
    label(out, &half);
    line(out, "eor", left);
    line(out, "eor", right);
    line(out, "and", "#$10");
    // A half carry contributes the marker $10, which passes the same
    // comparison as any low digit above nine.
    line(out, "bne", &digit);
    line(out, "lda", "__eb_sign");
    line(out, "and", "#$0f");
    label(out, &digit);
    line(out, "cmp", "#10");
    line(out, "txa", "");
    line(out, "bcc", &result);
    // X is zero or $60. With carry set the correction grows by six
    // and cannot overflow. Both paths reach the final ADC with C clear.
    line(out, "adc", "#5");
    label(out, &result);
    line(out, "adc", "__eb_sign");
}
/// Keep the fill byte in A. X counts the first partial page, then
/// complete pages. Y=0 after rounding up denotes 256 nonempty pages.
/// Increment the near pointer directly so $ffff wraps to bank zero.
fn fill_near(out: &mut String) {
    label(out, "__eb_fill");
    line(out, "ldy", "__eb_len+1");
    line(out, "ldx", "__eb_len");
    line(out, "bne", "__eb_fill_partial");
    line(out, "cpy", "#0");
    line(out, "beq", "__eb_fill_done");
    line(out, "jmp", "__eb_fill_byte");
    label(out, "__eb_fill_partial");
    line(out, "iny", "");
    label(out, "__eb_fill_byte");
    line(out, "sta", "(__eb_dst)");
    line(out, "inc", "__eb_dst");
    line(out, "bne", "__eb_fill_next");
    line(out, "inc", "__eb_dst+1");
    label(out, "__eb_fill_next");
    line(out, "dex", "");
    line(out, "bne", "__eb_fill_byte");
    line(out, "dey", "");
    line(out, "bne", "__eb_fill_byte");
    label(out, "__eb_fill_done");
    line(out, "rts", "");
}

/// A is the fill byte, dst/len are unsigned words. Full pages retain A and
/// use Y as their byte index; a partial final page uses X as its count. Unlike
/// decrementing a word for every byte, this pays pointer carry once per page.
fn fill(out: &mut String, speed: bool) {
    label(out, "__eb_fill");
    line(out, "ldy", "#0");
    line(out, "ldx", "__eb_len+1");
    line(out, "beq", "__eb_fill_tail");
    label(out, "__eb_fill_page");
    for _ in 0..if speed { 8 } else { 1 } {
        line(out, "sta", "(__eb_dst),y");
        line(out, "iny", "");
    }
    line(out, "bne", "__eb_fill_page");
    line(out, "inc", "__eb_dst+1");
    line(out, "dex", "");
    line(out, "bne", "__eb_fill_page");
    label(out, "__eb_fill_tail");
    line(out, "ldx", "__eb_len");
    line(out, "beq", "__eb_fill_done");
    label(out, "__eb_fill_byte");
    line(out, "sta", "(__eb_dst),y");
    line(out, "iny", "");
    line(out, "dex", "");
    line(out, "bne", "__eb_fill_byte");
    label(out, "__eb_fill_done");
    line(out, "rts", "");
}

/// Forward copy with a nonzero byte count in X. The pointers are caller
/// scratch. Only the unindexed path advances the two pointer words.
fn copy_small(out: &mut String, indexed: bool) {
    label(out, "__eb_copy_small");
    line(out, "ldy", "#0");
    if indexed {
        // Both pointers must stay in their starting pages through byte X-1.
        // A page-crossing indexed access can read the wrong page on the bus.
        // Compare each low byte to 255-(X-1), with equality allowed.
        line(out, "dex", "");
        line(out, "txa", "");
        line(out, "eor", "#$ff");
        line(out, "inx", "");
        for pointer in ["__eb_src", "__eb_dst"] {
            line(out, "cmp", pointer);
            line(out, "bcc", "__eb_copy_small_loop");
        }
        label(out, "__eb_copy_small_indexed");
        line(out, "lda", "(__eb_src),y");
        line(out, "sta", "(__eb_dst),y");
        line(out, "iny", "");
        line(out, "dex", "");
        line(out, "bne", "__eb_copy_small_indexed");
        line(out, "rts", "");
    }
    // A zero index preserves the bus addresses and near-pointer wrap at
    // page boundaries. The native 65816 uses this path for all alignments.
    label(out, "__eb_copy_small_loop");
    line(out, "lda", "(__eb_src),y");
    line(out, "sta", "(__eb_dst),y");
    line(out, "inc", "__eb_src");
    line(out, "bne", "__eb_copy_small_source");
    line(out, "inc", "__eb_src+1");
    label(out, "__eb_copy_small_source");
    line(out, "inc", "__eb_dst");
    line(out, "bne", "__eb_copy_small_destination");
    line(out, "inc", "__eb_dst+1");
    label(out, "__eb_copy_small_destination");
    line(out, "dex", "");
    line(out, "bne", "__eb_copy_small_loop");
    line(out, "rts", "");
}

fn copy(out: &mut String, zero: bool) {
    let name = if zero { "__eb_zero" } else { "__eb_copy" };
    label(out, name);
    line(out, "ldy", "#0");
    label(out, &format!("{name}_test"));
    line(out, "lda", "__eb_len");
    line(out, "ora", "__eb_len+1");
    line(out, "beq", format!("{name}_done"));
    line(out, "lda", if zero { "#0" } else { "(__eb_src),y" });
    line(out, "sta", "(__eb_dst),y");
    if !zero {
        line(out, "inc", "__eb_src");
        line(out, "bne", format!("{name}_source"));
        line(out, "inc", "__eb_src+1");
        label(out, &format!("{name}_source"));
    }
    line(out, "inc", "__eb_dst");
    line(out, "bne", format!("{name}_destination"));
    line(out, "inc", "__eb_dst+1");
    label(out, &format!("{name}_destination"));
    line(out, "lda", "__eb_len");
    line(out, "bne", format!("{name}_decrement"));
    line(out, "dec", "__eb_len+1");
    label(out, &format!("{name}_decrement"));
    line(out, "dec", "__eb_len");
    line(out, "jmp", format!("{name}_test"));
    label(out, &format!("{name}_done"));
    line(out, "rts", "");
}

fn multiply(out: &mut String, size: usize) {
    let name = format!("__eb_mul{size}");
    label(out, &name);
    line(out, "lda", "#0");
    for b in 0..size {
        line(out, "sta", format!("__eb_r+{b}"));
    }
    line(out, "ldx", format!("#{}", size * 8));
    label(out, &format!("{name}_loop"));
    line(out, "lsr", format!("__eb_b+{}", size - 1));
    for b in (0..size - 1).rev() {
        line(out, "ror", format!("__eb_b+{b}"));
    }
    line(out, "bcc", format!("{name}_skip"));
    line(out, "clc", "");
    for b in 0..size {
        line(out, "lda", format!("__eb_r+{b}"));
        line(out, "adc", format!("__eb_a+{b}"));
        line(out, "sta", format!("__eb_r+{b}"));
    }
    label(out, &format!("{name}_skip"));
    line(out, "asl", "__eb_a");
    for b in 1..size {
        line(out, "rol", format!("__eb_a+{b}"));
    }
    line(out, "dex", "");
    line(out, "bne", format!("{name}_loop"));
    line(out, "rts", "");
}
fn divide(out: &mut String, size: usize) {
    let name = format!("__eb_div{size}");
    label(out, &name);
    line(out, "lda", "#0");
    for b in 0..size {
        line(out, "sta", format!("__eb_r+{b}"));
    }
    line(out, "ldx", format!("#{}", size * 8));
    label(out, &format!("{name}_loop"));
    line(out, "asl", "__eb_a");
    for b in 1..size {
        line(out, "rol", format!("__eb_a+{b}"));
    }
    for b in 0..size {
        line(out, "rol", format!("__eb_r+{b}"));
    }
    // Carry preserves the extra remainder bit. A set bit guarantees R >= B,
    // even when the stored low bytes alone would compare below the divisor.
    line(out, "bcs", format!("{name}_subtract"));
    for b in (0..size).rev() {
        line(out, "lda", format!("__eb_r+{b}"));
        line(out, "cmp", format!("__eb_b+{b}"));
        line(out, "bcc", format!("{name}_skip"));
        line(out, "bne", format!("{name}_subtract"));
    }
    label(out, &format!("{name}_subtract"));
    line(out, "sec", "");
    for b in 0..size {
        line(out, "lda", format!("__eb_r+{b}"));
        line(out, "sbc", format!("__eb_b+{b}"));
        line(out, "sta", format!("__eb_r+{b}"));
    }
    line(out, "inc", "__eb_a");
    label(out, &format!("{name}_skip"));
    line(out, "dex", "");
    line(out, "bne", format!("{name}_loop"));
    line(out, "rts", "");
}
fn signed_divide(out: &mut String, size: usize) {
    let name = format!("__eb_sdiv{size}");
    label(out, &name);
    line(out, "lda", format!("__eb_a+{}", size - 1));
    line(out, "sta", "__eb_sign+1");
    line(out, "eor", format!("__eb_b+{}", size - 1));
    line(out, "sta", "__eb_sign");
    line(out, "lda", "__eb_sign+1");
    line(out, "bpl", format!("{name}_a"));
    negate(out, "__eb_a", size);
    label(out, &format!("{name}_a"));
    line(out, "lda", format!("__eb_b+{}", size - 1));
    line(out, "bpl", format!("{name}_b"));
    negate(out, "__eb_b", size);
    label(out, &format!("{name}_b"));
    line(out, "jsr", format!("__eb_div{size}"));
    line(out, "lda", "__eb_sign");
    line(out, "bpl", format!("{name}_q"));
    negate(out, "__eb_a", size);
    label(out, &format!("{name}_q"));
    line(out, "lda", "__eb_sign+1");
    line(out, "bpl", format!("{name}_r"));
    negate(out, "__eb_r", size);
    label(out, &format!("{name}_r"));
    line(out, "rts", "");
}

#[cfg(test)]
mod constant_copy_tests {
    use super::super::*;

    #[test]
    fn small_copy_route_requires_a_nonzero_byte_count_above_inline_width() {
        let program = Program::default();
        let function = Function {
            name: "copy_route".into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![],
            instructions: vec![],
        };
        let frame = Frame::default();
        for count in [0, 1, 8, 9, 12, 14, 16, 255, 256, 257, 65535] {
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
            emitter.copy_count(count);
            let small = (9..=255).contains(&count);
            assert_eq!(
                emitter.text.contains("jsr __eb_copy_small"),
                small,
                "count{count}"
            );
            assert_eq!(
                emitter.text.contains("sta __eb_len+1"),
                !small,
                "count{count}"
            );
            if small {
                assert_eq!(
                    emitter.text,
                    format!("    ldx #{count}\n    jsr __eb_copy_small\n")
                );
            }
        }
    }
}
