//! Keep a short run of indexed reads on the pointer already in HL.
//!
//! Stack spill selection can expose a PUSH HL / POP IX copy. When neither
//! pair survives the reads, stepping HL avoids the copy and the IX prefixes.
//! Only word increments and decrements are used so flags and wraparound
//! match the original signed displacements. Keep every read in order.
use super::*;

fn field(line: &Line) -> Option<(&str, i8)> {
    let Line::Op(op, args) = line else {
        return None;
    };
    let [dst, src] = args.as_slice() else {
        return None;
    };
    if op != "ld" || !matches!(dst.as_str(), "a" | "b" | "c" | "d" | "e") {
        return None;
    }
    Some((dst, indexed_address(src)?))
}

pub(super) fn apply(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !options.indexed_addressing {
        return None;
    }
    let mut out = Vec::new();
    let mut copied = 0;
    let mut live = None;
    for (at, pair) in lines.windows(2).enumerate() {
        let [Line::Op(push, src), Line::Op(pop, dst)] = pair else {
            continue;
        };
        if push != "push" || src != &["hl"] || pop != "pop" || dst != &["ix"] {
            continue;
        }
        let mut fields = Vec::new();
        let mut cursor = 0;
        let mut steps = 0;
        for (reg, offset) in lines[at + 2..].iter().map_while(field) {
            let delta = i16::from(offset) - cursor;
            steps += usize::from(delta.unsigned_abs());
            fields.push((reg, delta));
            cursor = i16::from(offset);
        }
        // The copy saves 3 bytes and 25 T, each field another 2 bytes
        // and 12 T. Each step costs 1 byte and 6 T, so even a size tie
        // saves at least 7 T.
        if fields.is_empty() || steps > 3 + 2 * fields.len() {
            continue;
        }
        let end = at + 2 + fields.len();
        let live = live.get_or_insert_with(|| {
            let slots = Slots::with_options(values, pinned, lines, options);
            combine_liveness(lines, &slots, options)
        });
        if live[end - 1].registers & (register_mask("hl") | register_mask("ix")) != 0 {
            continue;
        }
        out.extend_from_slice(&lines[copied..at]);
        for (reg, delta) in fields {
            let step = if delta < 0 { "dec" } else { "inc" };
            for _ in 0..delta.unsigned_abs() {
                out.push(Line::Op(step.into(), vec!["hl".into()]));
            }
            out.push(Line::Op("ld".into(), vec![reg.into(), "(hl)".into()]));
        }
        copied = end;
    }
    if copied == 0 {
        return None;
    }
    out.extend_from_slice(&lines[copied..]);
    relative_ranges_valid(&out).then_some(out)
}
