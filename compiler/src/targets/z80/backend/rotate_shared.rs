//! Whole-program size alternative for a 32-bit rotate in memory. The
//! register-only outliner can share the middle eight bytes. Passing the
//! address instead also shares both loads and both stores, even across
//! different objects. Keep the direct code in profile-protected routines.
use std::fmt::Write;

// Preserve the source's four reads followed by four writes, low byte first.
// BC holds the low half while HL walks the object. RL C / RL B produces the
// same low result and outgoing carry as ADC HL,HL. The identical final RL D
// defines all eight flag bits, including the old top bit in carry. Nothing
// after it changes flags. Restore BC and return DE:HL and A just as inline.
// CALL and PUSH BC add four simultaneous stack bytes. The sequence costs
// 216 T-states including LD HL,address and CALL, versus 111 inline.
const HELPER: &str = "__eb_z80_rotate_left32_at:
    push bc
    ld c,(hl)
    inc hl
    ld b,(hl)
    inc hl
    ld e,(hl)
    inc hl
    ld d,(hl)
    ld a,d
    rlca
    rl c
    rl b
    rl e
    rl d
    dec hl
    dec hl
    dec hl
    ld (hl),c
    inc hl
    ld (hl),b
    inc hl
    ld (hl),e
    inc hl
    ld (hl),d
    ld l,c
    ld h,b
    pop bc
    ret
";

/// Match the complete direct-object form emitted by rotate fusion. No
/// interior labels, aliases, location-dependent expressions or other users.
fn address<'a>(lines: &[&'a str]) -> Option<&'a str> {
    let [lo, hi, "    ld a,d", "    rlca", "    adc hl,hl", "    rl e", "    rl d", write_lo, write_hi, ..] =
        lines
    else {
        return None;
    };
    let base = lo.strip_prefix("    ld hl,(")?.strip_suffix(')')?;
    let mut parts = base.strip_prefix("__eb_obj_")?.split('+');
    let name = parts.next()?;
    if name.is_empty()
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || !parts.all(|offset| offset.parse::<u16>().is_ok())
        || hi.strip_prefix("    ld de,(")?.strip_suffix("+2)")? != base
        || write_lo.strip_prefix("    ld (")?.strip_suffix("),hl")? != base
        || write_hi.strip_prefix("    ld (")?.strip_suffix("+2),de")? != base
    {
        return None;
    }
    Some(base)
}

pub(super) fn optimize(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (header, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let stack_line = header
        .lines()
        .find(|l| l.starts_with("__cc8b_stack_required equ "))?;
    let stack = stack_line.split_whitespace().last()?.parse::<u16>().ok()?;
    if stack > 252 || body.contains("__eb_z80_rotate_left32_at:") {
        return None;
    }
    let lines: Vec<_> = body.lines().collect();
    let mut out = String::with_capacity(body.len());
    let mut cold = false;
    let mut count = 0;
    let mut at = 0;
    while at < lines.len() {
        let line = lines[at];
        if let Some(name) = line
            .strip_prefix("__eb_fn_")
            .and_then(|s| s.strip_suffix(':'))
        {
            cold = !profile.protects(name);
        } else if line.starts_with("__eb_z80_") || line.starts_with("__eb_contract_fail:") {
            cold = false;
        }
        if cold {
            if let Some(addr) = address(&lines[at..]) {
                writeln!(out, "    ld hl,{addr}\n    call __eb_z80_rotate_left32_at").unwrap();
                count += 1;
                at += 9;
                continue;
            }
        }
        writeln!(out, "{line}").unwrap();
        at += 1;
    }
    // A 32-byte helper costs the entire saving of two 22 -> 6 byte sites.
    if count < 3 {
        return None;
    }
    let header = header.replacen(
        stack_line,
        &format!("__cc8b_stack_required equ {}", stack + 4),
        1,
    );
    Some(format!(
        "{header}__cc8b_code_start:\n{out}{HELPER}__cc8b_code_end:\n{tail}"
    ))
}
