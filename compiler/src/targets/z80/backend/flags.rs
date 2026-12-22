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

/// On the path past the first k-1 failed tests, DEC A tests the original
/// byte against k, modulo 256. No entry may skip a decrement. Every taken
/// edge and the final miss must discard A and all flags (DEC preserves C).
fn countdowns(lines: &[Line], live: &[CombineLive]) -> BTreeSet<usize> {
    let mut result = BTreeSet::new();
    let mut labels = BTreeMap::new();
    let dead = |at: usize| live[at].registers & register_mask("a") == 0 && live[at].flags == 0;
    for (start, line) in lines.iter().enumerate() {
        if let Line::Label(name) = line {
            labels.insert(name, start);
        }
    }
    for (start, line) in lines.iter().enumerate() {
        if !matches!(line, Line::Op(op, args) if op == "cp" && args == &["1"]) {
            continue;
        }
        for (i, pair) in lines[start..].chunks_exact(2).enumerate() {
            let [Line::Op(cp, value), Line::Op(branch, args)] = pair else {
                break;
            };
            if cp != "cp"
                || value.len() != 1
                || value[0].parse::<u8>().ok().map(usize::from) != Some(i + 1)
                || !matches!(branch.as_str(), "jp" | "jr")
                || args.len() != 2
                || args[0] != "z"
                || !labels.get(&args[1]).is_some_and(|&target| dead(target))
            {
                break;
            }
            let jump = start + 2 * i + 1;
            if i > 0 && dead(jump) {
                result.extend((start..jump).step_by(2));
                break;
            }
        }
    }
    result
}

/// After OR A takes its zero branch, A and every flag (including parity
/// and the undocumented result bits) already match XOR A. The private
/// block must have no fallthrough or address uses. Every incoming edge
/// must establish the same zero result.
fn remove_zero_clears(lines: &mut Vec<Line>) {
    let mut zero = BTreeSet::new();
    let mut other = BTreeSet::new();
    for (at, line) in lines.iter().enumerate() {
        if let Line::Op(op, args) = line {
            if matches!(op.as_str(), "jp" | "jr")
                && args.len() == 2
                && args[0] == "z"
                && args[1].starts_with("__eb_label_")
                && args[1]
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || c == b'_')
                && at > 0
                && matches!(&lines[at - 1], Line::Op(op, args) if op == "or" && args == &["a"])
            {
                zero.insert(args[1].as_str());
                continue;
            }
        }
        other.extend(label_operands(line));
    }
    if zero.is_empty() {
        return;
    }
    let mut remove = Vec::new();
    for (at, window) in lines.windows(3).enumerate() {
        let [Line::Op(jump, args), Line::Label(label), Line::Op(clear, value)] = window else {
            continue;
        };
        if matches!(jump.as_str(), "jp" | "jr")
            && args.len() == 1
            && zero.contains(label.as_str())
            && !other.contains(label.as_str())
            && clear == "xor"
            && value == &["a"]
        {
            remove.push(at + 2);
        }
    }
    if !remove.is_empty() {
        let mut remove = remove.into_iter().peekable();
        let mut at = 0;
        lines.retain(|_| {
            let keep = remove.next_if_eq(&at).is_none();
            at += 1;
            keep
        });
    }
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    let live = combine_liveness(lines, slots, options);
    let decrements = countdowns(lines, &live);
    let mut equivalent = 0u8;
    let mut output = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        if decrements.contains(&at) {
            output.push(Line::Op("dec".into(), vec!["a".into()]));
            equivalent = 0;
            continue;
        }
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
    remove_zero_clears(&mut output);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_requires_private_comparisons_and_dead_outputs_on_every_exit() {
        let select = |source: &str| {
            let lines: Vec<_> = source.lines().map(Line::parse).collect();
            let values = BTreeMap::new();
            let options = MachineOptions::default();
            let slots = Slots::with_options(&values, &BTreeSet::new(), &lines, &options);
            apply(&lines, &slots, &options)
                .iter()
                .map(Line::text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let source = "cp 1\njr z,one\ncp 2\njp z,two\nret\none:\nret\ntwo:\nret";
        assert_eq!(select(source).matches("dec a").count(), 2);
        for blocked in [
            source.replace("one:\nret", "one:\nld (out),a\nret"),
            source.replace("two:\nret", "two:\nret c\nret"),
            source.replace("jp z,two\nret", "jp z,two\npush af\nret"),
            source.replace("cp 2", "entry:\ncp 2"),
            source.replace("cp 2", "cp 3"),
            source.replace("jr z,one", "jr nz,one"),
        ] {
            assert!(!select(&blocked).contains("dec a"), "{blocked}");
        }
    }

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
