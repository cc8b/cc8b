//! Reuse flags already describing the current accumulator.
//!
//! `equivalent` names individual flag bits equal to a fresh OR A. It is not a
//! claim that the whole flag register is known. Full flag liveness, including
//! undocumented X/Y, proves each removal. In particular, removing a redundant
//! OR leaves the *actual prior* partial facts intact: a later OR may still be
//! required to clear carry or half carry.
use super::*;

const XY: u8 = 0x28;
const RESULT: u8 = S | Z | XY;

fn byte_alu(args: &[String]) -> bool {
    args.len() == 1 || args.len() == 2 && args[0] == "a"
}

fn next_equivalence(line: &Line, old: u8, slots: &Slots<'_>, options: &MachineOptions) -> u8 {
    let (op, args) = match line {
        Line::Other(_) => return old,
        Line::Label(_) | Line::IndirectJump(_) => return 0,
        Line::Op(op, args) => (op.as_str(), args),
    };
    if args.iter().any(|arg| indexed(arg)) && indexed_bytes(op, args).is_none() {
        return 0;
    }
    match op {
        "or" | "xor" if byte_alu(args) => return u8::MAX,
        "and" if byte_alu(args) => return !H,
        "add" | "adc" if byte_alu(args) => return RESULT | N,
        "sub" | "sbc" if byte_alu(args) => return RESULT,
        "inc" if args == &["a"] => return RESULT | N | (old & C),
        "dec" if args == &["a"] => return RESULT | (old & C),
        "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" if args == &["a"] => {
            return !C;
        }
        "ld" if args.iter().any(|s| matches!(s.as_str(), "i" | "r")) => return 0,
        "call" | "jp" | "jr" | "djnz" | "ret" | "halt" => return 0,
        // Only documented effects from this whitelist may preserve facts.
        // Unknown instructions do not inherit the generic liveness fallback,
        // which deliberately describes reads rather than actual clobbers.
        "ld" | "push" | "pop" | "inc" | "dec" | "add" | "adc" | "sbc" | "sub" | "and" | "or"
        | "xor" | "cp" | "cpl" | "daa" | "neg" | "rlca" | "rrca" | "rla" | "rra" | "rl" | "rr"
        | "rlc" | "rrc" | "sla" | "sra" | "srl" | "bit" | "set" | "res" | "scf" | "ccf"
        | "ldir" | "lddr" | "ldi" | "ldd" | "nop" | "di" | "ei" => {}
        "ex" if args == &["de", "hl"] => {}
        _ => return 0,
    }
    let (_, writes, _) = register_effects(line, slots, options, &BTreeSet::new());
    if writes & register_mask("a") != 0 {
        return 0;
    }
    let (_, written_flags) = combine_flag_effects(line);
    old & !written_flags
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    let live = combine_liveness(lines, slots, options);
    let mut equivalent = 0u8;
    let mut output = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        let test = matches!(line, Line::Op(op, args)
            if op == "or" && (args == &["a"] || args == &["a", "a"]));
        if test && live[at].flags & !equivalent == 0 {
            // No flags were changed: do not replace a partial fact with the
            // full OR mask, even when all current observers need only Z.
            continue;
        }
        equivalent = next_equivalence(line, equivalent, slots, options);
        output.push(line.clone());
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erased_or_keeps_the_actual_partial_flag_facts() {
        // Exercise this pass directly: ordinary dead-instruction cleanup can
        // erase the first OR before the production wrapper reaches this pass.
        let lines: Vec<_> = "add a,b\nor a\nld (OUTPUT),a\nor a\nadc a,0\nld (OUTPUT+1),a\nret"
            .lines()
            .map(Line::parse)
            .collect();
        let values = BTreeMap::new();
        let options = MachineOptions::default();
        let slots = Slots::with_options(&values, &BTreeSet::new(), &lines, &options);
        let output = apply(&lines, &slots, &options);
        let expected: Vec<_> = "add a,b\nld (OUTPUT),a\nor a\nadc a,0\nld (OUTPUT+1),a\nret"
            .lines()
            .map(Line::parse)
            .collect();
        assert_eq!(
            output, expected,
            "the second OR still has to clear ADD carry"
        );
    }
}
