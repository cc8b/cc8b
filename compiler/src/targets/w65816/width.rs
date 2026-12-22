//! Keep M clear across runs of word operations. Match the original byte
//! instructions as one unit so that a branch, label, call or observable
//! byte access always ends the run. Index registers stay eight bits wide.
use super::{byte, frame_byte, Offsets, Op, S};
use std::fmt::Write;

fn destination(lo: &str, hi: &str, offsets: &Offsets<'_>) -> Option<i64> {
    let start = frame_byte(lo, offsets)?;
    (frame_byte(hi, offsets)? == start.checked_add(1)?).then_some(start)
}

// The byte sequence writes the low result before reading either high
// operand. A word load must not fetch a different high byte from memory.
fn word(lo: &str, hi: &str, dst: Option<i64>, offsets: &Offsets<'_>) -> Option<String> {
    if let (Some(l), Some(h)) = (byte(lo), byte(hi)) {
        return Some(format!("#${:04x}", u16::from_le_bytes([l, h])));
    }
    let first = frame_byte(lo, offsets)?;
    let last = first.checked_add(1)?;
    (Some(last) != dst && frame_byte(hi, offsets)? == last).then(|| lo.to_owned())
}

fn carry<'a>(ops: &[Op<'a>]) -> Option<&'a str> {
    match ops.first() {
        Some((flag @ ("clc" | "sec"), "")) => Some(flag),
        _ => None,
    }
}

fn alu(op: &str) -> bool {
    matches!(op, "adc" | "sbc" | "and" | "eor" | "ora")
}

fn emit_alu(out: &mut String, flag: Option<&str>, op: &str, rhs: &str, after: S) {
    // INC and DEC leave carry and overflow unchanged. A following ADC
    // in a multiword chain still needs the carry from this calculation.
    if rhs == "#$0001" && !after.intersects(S::C | S::V) {
        match (flag, op) {
            (Some("clc"), "adc") => return out.push_str("    inc a\n"),
            (Some("sec"), "sbc") => return out.push_str("    dec a\n"),
            _ => {}
        }
    }
    if let Some(flag) = flag {
        writeln!(out, "    {flag}").unwrap();
    }
    writeln!(out, "    {op} {rhs}").unwrap();
}

// Register allocation can put a temporary word in X and Y. When the
// very next operation consumes both halves and neither register escapes,
// leave the intermediate in A and avoid the four byte transfers.
fn register_chain(ops: &[Op<'_>], live: &[S], offsets: &Offsets<'_>) -> Option<(String, usize)> {
    let flag = carry(ops);
    let skip = usize::from(flag.is_some());
    let [("lda", l), (op, r), (save_lo, ""), ("lda", h), (high_op, s), (save_hi, ""), rest @ ..] =
        &ops[skip..]
    else {
        return None;
    };
    let (low, high) = match (*save_lo, *save_hi) {
        ("tax", "tay") => ("txa", "tya"),
        ("tay", "tax") => ("tya", "txa"),
        _ => return None,
    };
    let next_flag = carry(rest);
    let extra = usize::from(next_flag.is_some());
    let [(get_lo, ""), (next, u), ("sta", dst), (get_hi, ""), (next_hi, v), ("sta", end), ..] =
        &rest[extra..]
    else {
        return None;
    };
    let n = skip + 12 + extra;
    if *get_lo != low
        || *get_hi != high
        || op != high_op
        || next != next_hi
        || !alu(op)
        || !alu(next)
        || live[n - 1].intersects(S::A | S::Z | S::X | S::Y)
    {
        return None;
    }
    let target = destination(dst, end, offsets)?;
    let lhs = word(l, h, None, offsets)?;
    let rhs = word(r, s, None, offsets)?;
    let last = word(u, v, Some(target), offsets)?;
    let mut body = format!("    lda {lhs}\n");
    emit_alu(&mut body, flag, op, &rhs, live[skip + 5]);
    emit_alu(&mut body, next_flag, next, &last, live[n - 1]);
    writeln!(body, "    sta {dst}").unwrap();
    Some((body, n))
}

/// A scratch write can disappear if it is overwritten, or the function
/// returns without a reader. Do not infer scratch liveness across calls,
/// control transfers, indirect loads or a shared suffix.
fn scratch_dead(ops: &[Op<'_>]) -> bool {
    for &(op, arg) in ops {
        match (op, arg) {
            ("rts", "") | ("sta" | "stx" | "sty", "__eb_tmp") => return true,
            ("sta" | "stx" | "sty", dst) if !dst.starts_with('(') => {}
            ("tax" | "tay" | "txa" | "tya" | "clc" | "sec", "") => {}
            _ => return false,
        }
    }
    false
}

/// The shared byte selector moves bits across a byte boundary via carry
/// or combines two nibbles. A native word shift reads the same two private
/// bytes. XBA selects the high byte after a left shift. A single rotate
/// already costs less than switching widths, so only match longer chains.
fn extract(ops: &[Op<'_>], live: &[S], offsets: &Offsets<'_>) -> Option<(String, usize)> {
    let (lo, hi, shift, count, n) = match ops {
        [("lda", hi), rest @ ..] if rest.starts_with(&[("asl", "a"); 4]) => {
            let [("sta", "__eb_tmp"), ("lda", lo), right @ ..] = &rest[4..] else {
                return None;
            };
            let after = right
                .strip_prefix(&[("lsr", "a"); 4])?
                .strip_prefix(&[("ora", "__eb_tmp")])?;
            (*lo, *hi, "lsr", 4, ops.len() - after.len())
        }
        [("lda", first), (shift, "a"), ("sta", "__eb_tmp"), ("lda", second), (rotate, "a"), rest @ ..] =>
        {
            let (lo, hi) = match (*shift, *rotate) {
                ("lsr", "ror") => (*second, *first),
                ("asl", "rol") => (*first, *second),
                _ => return None,
            };
            let pair = [(*shift, "__eb_tmp"), (*rotate, "a")];
            let steps = rest.chunks_exact(2).take_while(|&p| p == pair).count();
            if !(1..=2).contains(&steps) {
                return None;
            }
            (lo, hi, *shift, 1 + steps, 5 + 2 * steps)
        }
        _ => return None,
    };
    if live[n - 1].intersects(S::N | S::Z | S::C) || !scratch_dead(&ops[n..]) {
        return None;
    }
    let src = word(lo, hi, None, offsets)?;
    let mut body = format!("    lda {src}\n");
    for _ in 0..count {
        writeln!(body, "    {shift} a").unwrap();
    }
    if shift == "asl" {
        body.push_str("    xba\n");
    }
    Some((body, n))
}

/// Return the number of original lines consumed. Every accepted arithmetic
/// pair pays for REP/SEP by itself. A frame copy saves four bytes inside a
/// run, but by itself only breaks even in direct page and costs two clocks.
pub(super) fn select(out: &mut String, ops: &[Op<'_>], live: &[S], offsets: &Offsets<'_>) -> usize {
    let mut body = String::new();
    let mut used = 0;
    let mut previous = None;
    let mut copied = None;
    let mut lone_copy = false;
    while used < ops.len() {
        let tail = &ops[used..];
        if let Some((text, len)) = extract(tail, &live[used..], offsets) {
            body.push_str(&text);
            used += len;
            lone_copy = false;
            // The next instruction consumes the low byte with M set.
            break;
        }
        if let Some((text, len)) = register_chain(tail, &live[used..], offsets) {
            body.push_str(&text);
            used += len;
            previous = None;
            copied = None;
            lone_copy = false;
            continue;
        }
        let flag = carry(tail);
        let skip = usize::from(flag.is_some());
        let (l, h, dst, end, operation, size) = match &tail[skip..] {
            [("lda", l), (op, r), ("sta", dst), ("lda", h), (other, s), ("sta", end), ..]
                if op == other && alu(op) =>
            {
                (*l, *h, *dst, *end, Some((*op, *r, *s)), 6)
            }
            [("lda", l), ("sta", dst), ("lda", h), ("sta", end), ..] if !l.starts_with('#') => {
                (*l, *h, *dst, *end, None, 4)
            }
            _ => break,
        };
        let n = used + skip + size;
        // The top-byte sign and arithmetic C/V agree with the byte
        // sequence. A will hold the low byte and Z tests the entire word.
        if live[n - 1].intersects(S::A | S::Z) {
            break;
        }
        let Some(target) = destination(dst, end, offsets) else {
            break;
        };
        let Some(lhs) = word(l, h, Some(target), offsets) else {
            break;
        };
        let rhs = if let Some((op, r, s)) = operation {
            let Some(rhs) = word(r, s, Some(target), offsets) else {
                break;
            };
            if lhs.starts_with('#') && rhs.starts_with('#') {
                break;
            }
            Some((op, rhs))
        } else {
            None
        };
        let source = frame_byte(l, offsets);
        if source.is_none() || (previous != source && copied != source) {
            writeln!(body, "    lda {lhs}").unwrap();
        }
        if let Some((op, rhs)) = rhs {
            emit_alu(&mut body, flag, op, &rhs, live[n - 1]);
        } else if let Some(flag) = flag {
            writeln!(body, "    {flag}").unwrap();
        }
        writeln!(body, "    sta {dst}").unwrap();
        // STA leaves the result in A. A copy also preserves the original
        // source word unless the destination overwrote part of it.
        copied = source.filter(|at| operation.is_none() && at.abs_diff(target) >= 2);
        previous = Some(target);
        lone_copy = used == 0 && operation.is_none();
        used = n;
    }
    if used == 0 || lone_copy {
        return 0;
    }
    out.push_str("    rep #$20\n.a16\n");
    out.push_str(&body);
    out.push_str("    sep #$20\n.a8\n");
    used
}
