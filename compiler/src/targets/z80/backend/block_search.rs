//! Select CPIR for bounded byte scans. A repeated search saves clocks at a small
//! setup cost in bytes. Charging that cost to a single allocation trial
//! would make the size selector replace a good register loop with spills.
use super::*;

fn target<'a>(line: &'a Line, condition: &str) -> Option<&'a str> {
    let Line::Op(op, args) = line else {
        return None;
    };
    let [cc, name] = args.as_slice() else {
        return None;
    };
    (matches!(op.as_str(), "jr" | "jp") && cc == condition).then_some(name)
}

fn loads_base(line: &Line) -> bool {
    matches!(line,Line::Op(op,args) if op=="ld" &&
        matches!(args.as_slice(),[r,address] if r=="hl" && KnownWord::parse(address).is_some()))
}

/// Both forms start at zero and advance by one. The latch must branch
/// back only on an unsigned index strictly below the constant bound and
/// return that same bound on exhaustion. A zero count means 65536 to CPIR.
fn scan_limit(lines: &[Line], head: usize, step: usize, index: &str) -> Option<u8> {
    let Line::Label(label) = &lines[head] else {
        return None;
    };
    let [inc, copy, Line::Op(cp, args), back, miss, ret] = lines.get(step..step + 6)? else {
        return None;
    };
    let [n] = args.as_slice() else { return None };
    let limit = u8::try_from(number(n)?).ok()?;
    (limit != 0
        && label.starts_with("__eb_label_")
        && inc == &Line::parse(&format!("inc {index}"))
        && copy == &Line::parse(&format!("ld a,{index}"))
        && cp == "cp"
        && target(back, "c")? == label
        && miss == &Line::parse(&format!("ld a,{n}"))
        && ret == &Line::parse("ret")
        && recompute::single_entry(lines, head, step + 3, label))
    .then_some(limit)
}

/// A simple forward scan returns the first index or the bound. Select
/// this smaller form before inferring which registers the callee preserves.
/// CPIR consumes BC even when the original index occupied B alone.
pub(super) fn pointer(lines: &[Line], options: &MachineOptions) -> Option<Vec<Line>> {
    if !options.block_search || options.return_registers.iter().any(|r| r != "a") {
        return None;
    }
    for (start, window) in lines.windows(16).enumerate() {
        let [zero, init, base, Line::Label(_), read, Line::Op(test, operand), ..] = window else {
            continue;
        };
        // Register allocation may already have shortened the hit path to
        // LD A,B / RET Z. Both forms leave the index in A on a match.
        let step = match &lines[start + 6..] {
            [skip, found, ret, Line::Label(step), ..]
                if target(skip, "nz") == Some(step)
                    && found == &Line::parse("ld a,b")
                    && ret == &Line::parse("ret") =>
            {
                start + 9
            }
            [found, ret, Line::Label(_), ..]
                if found == &Line::parse("ld a,b") && ret == &Line::parse("ret z") =>
            {
                start + 8
            }
            _ => continue,
        };
        if zero != &Line::parse("xor a")
            || init != &Line::parse("ld b,a")
            || !loads_base(base)
            || read != &Line::parse("ld a,(hl)")
            || lines[step + 1] != Line::parse("inc hl")
        {
            continue;
        }
        let Some(n) = scan_limit(lines, start + 3, step + 2, "b") else {
            continue;
        };
        let key = match (test.as_str(), operand.as_slice()) {
            ("or", [a]) if a == "a" => zero.clone(),
            ("cp", [src])
                if matches!(src.as_str(), "c" | "d" | "e")
                    || number(src).is_some_and(|k| k <= 255) =>
            {
                Line::parse(&format!("ld a,{src}"))
            }
            _ => continue,
        };
        let mut out = lines[..start].to_vec();
        out.extend([
            base.clone(),
            key,
            Line::parse(&format!("ld bc,{n}")),
            Line::parse("cpir"),
            Line::parse(&format!("ld a,{n}")),
            Line::parse("ret nz"),
            Line::parse("dec a"),
            Line::parse("sub c"),
            Line::parse("ret"),
        ]);
        out.extend_from_slice(&lines[step + 8..]);
        return relative_ranges_valid(&out).then_some(out);
    }
    None
}

/// XOR or SUB can clear A through another register containing the same
/// byte. Follow only uninterrupted register copies, stopping at any label.
fn clears_a(prefix: &[Line]) -> bool {
    let Some((Line::Op(op, args), before)) = prefix.split_last() else {
        return false;
    };
    if !matches!(op.as_str(), "xor" | "sub") || args.len() != 1 {
        return false;
    }
    let (mut left, mut right) = ("a", args[0].as_str());
    for line in before.iter().rev() {
        if left == right {
            return true;
        }
        let Line::Op(op, args) = line else { break };
        if op != "ld" || args.len() != 2 || !args.iter().all(|r| reg8(r).is_some()) {
            break;
        }
        if left == args[0] {
            left = &args[1];
        }
        if right == args[0] {
            right = &args[1];
        }
    }
    left == right
}

/// A byte search may have an arbitrary secondary predicate, including
/// another retry. Only replace the path from a mismatch to the next test.
fn select(
    lines: &[Line],
    head: usize,
    facts: &mut Option<(Vec<CombineLive>, Vec<InstructionEffects>)>,
) -> Option<(usize, Vec<Line>)> {
    let [Line::Label(label), base, sum, key, compare, branch] = lines.get(head..head + 6)? else {
        return None;
    };
    let skip = target(branch, "nz")?;
    if !loads_base(base)
        || sum != &Line::parse("add hl,de")
        || !(key == &Line::parse("ld a,b") || key == &Line::parse("ld a,c"))
        || compare != &Line::parse("cp (hl)")
        || lines[head - 2..head] != [Line::parse("ld e,a"), Line::parse("ld d,0")]
        || !clears_a(&lines[..head - 2])
    {
        return None;
    }
    let latch = head
        + 6
        + lines[head + 6..]
            .iter()
            .position(|l| matches!(l,Line::Label(s) if s==skip))?;
    let step = latch
        + lines[latch..]
            .iter()
            .take_while(|l| matches!(l, Line::Label(_)))
            .count();
    let n = scan_limit(lines, head, step, "e")?;
    // Avoid expanding short scans where the extra setup can outweigh
    // even a complete sweep of the array.
    if n < 8 {
        return None;
    }
    let miss = format!("{label}_miss");
    if lines.iter().any(|l| matches!(l,Line::Label(s) if s==&miss)) {
        return None;
    }
    // The match now leaves HL one past the key and changes A and flags.
    // Unknown calls consume all registers. A byte function only returns A.
    let (live, effects) = facts.get_or_insert_with(|| {
        let opts = MachineOptions {
            return_registers: BTreeSet::from(["a".into()]),
            ..Default::default()
        };
        let values = BTreeMap::new();
        let slots = Slots::new(&values, &BTreeSet::new(), &[]);
        instruction_liveness(lines, &slots, &opts)
    });
    let matched = live[head + 5];
    if matched.flags != 0
        || matched.registers & (register_mask("a") | register_mask("hl")) != 0
        || effects[head + 6..step]
            .iter()
            .any(|e| e.write.registers & register_mask("d") != 0)
    {
        return None;
    }
    // DE and HL were already overwritten. Restore BC on both exits so
    // earlier interprocedural register preservation decisions remain valid.
    // After computing the address E is free to save C. D is always zero.
    let mut out = vec![Line::parse("ld de,0")];
    out.extend_from_slice(&lines[head..head + 3]);
    out.push(Line::parse(&format!("ld a,{n}")));
    out.push(Line::parse("sub e"));
    if key == &Line::parse("ld a,b") {
        out.extend(
            [
                "ld e,c", "ld c,a", "ld a,b", "ld b,d", "cpir", "ld b,a", "ld a,c", "ld c,e",
            ]
            .map(Line::parse),
        );
    } else {
        out.extend(
            [
                "ld e,b", "ld b,a", "ld a,c", "ld c,b", "ld b,d", "cpir", "ld b,e", "ld e,c",
                "ld c,a", "ld a,e",
            ]
            .map(Line::parse),
        );
    }
    // CPIR distinguishes a match on the last byte from exhaustion by Z.
    // The matched index is limit - 1 - the remaining count, modulo 256.
    out.push(Line::Op("jr".into(), vec!["nz".into(), miss.clone()]));
    out.push(Line::parse("cpl"));
    out.push(Line::parse(&format!("add a,{n}")));
    out.push(Line::parse("ld e,a"));
    out.extend_from_slice(&lines[head + 6..step + 4]);
    out.push(Line::Label(miss));
    Some((step + 4, out))
}

pub(in super::super) fn apply(code: &str, byte_results: &BTreeSet<&str>) -> Option<String> {
    if !code.contains("    cp (hl)") {
        return None;
    }
    let lines: Vec<_> = code.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return None;
    }
    let mut facts = None;
    let mut enabled = false;
    let mut out = String::new();
    let original: Vec<_> = code.split_inclusive('\n').collect();
    let mut copied = 0;
    for (head, line) in lines.iter().enumerate() {
        let Line::Label(name) = line else { continue };
        if !name.starts_with("__eb_label_") {
            enabled = name
                .strip_prefix("__eb_fn_")
                .is_some_and(|f| byte_results.contains(f));
        }
        if enabled && head >= copied + 3 {
            if let Some((end, patch)) = select(&lines, head, &mut facts) {
                out.extend(original[copied..head - 3].iter().copied());
                for line in patch {
                    out.push_str(&line.text());
                    out.push('\n');
                }
                copied = end;
            }
        }
    }
    if copied == 0 {
        return None;
    }
    out.extend(original[copied..].iter().copied());
    let checked: Vec<_> = out.lines().map(Line::parse).collect();
    relative_ranges_valid(&checked).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pointer_search_requires_a_private_unit_stride_scan_and_a_byte_result() {
        let source = "xor a
    ld b,a
    ld hl,table
__eb_label_next:
    ld a,(hl)
    cp c
    jr nz,__eb_label_step
    ld a,b
    ret
__eb_label_step:
    inc hl
    inc b
    ld a,b
    cp 12
    jr c,__eb_label_next
    ld a,12
    ret";
        let select = |code: &str, result: &str| {
            let options = MachineOptions {
                block_search: true,
                return_registers: BTreeSet::from([result.to_owned()]),
                ..Default::default()
            };
            pointer(&code.lines().map(Line::parse).collect::<Vec<_>>(), &options)
        };
        let code = select(source, "a").unwrap();
        // Preserve the key before reusing C for the count.
        assert_eq!(code[1], Line::parse("ld a,c"));
        assert_eq!(code[2], Line::parse("ld bc,12"));
        assert_eq!(code[3], Line::parse("cpir"));
        let folded = source.replace(
            "jr nz,__eb_label_step\n    ld a,b\n    ret",
            "ld a,b\n    ret z",
        );
        assert_eq!(select(&folded, "a").unwrap(), code);
        assert!(select(&folded.replace("ret z", "ret nz"), "a").is_none());
        assert!(select(&folded.replace("ret z", "ret z\n    inc b"), "a").is_none());
        assert!(select(source, "hl").is_none());
        for invalid in [
            source.replace("12", "0"),
            source.replace("cp c", "cp b"),
            source.replace("cp c", "cp l"),
            source.replace("inc hl", "dec hl"),
            source.replace("ld a,12", "ld a,11"),
            format!("jr z,__eb_label_step\n{source}"),
        ] {
            assert!(select(&invalid, "a").is_none(), "{invalid}");
        }
    }

    const FILTER: &str = "__eb_fn_lookup:
    xor a
    ld e,a
    ld d,0
__eb_label_next:
    ld hl,table
    add hl,de
    ld a,b
    cp (hl)
    jr nz,__eb_label_step
    ld a,c
    or a
    jr z,__eb_label_step
    ld a,e
    ret
__eb_label_step:
    inc e
    ld a,e
    cp 31
    jr c,__eb_label_next
    ld a,31
    ret
";

    #[test]
    fn search_needs_a_nonempty_suffix_and_a_private_latch() {
        let select = |code: &str| apply(code, &BTreeSet::from(["lookup"]));
        assert!(select(FILTER).unwrap().contains("    cpir\n"));
        assert!(apply(FILTER, &BTreeSet::new()).is_none());
        for source in [
            FILTER.replace("xor a", "ld a,c"),
            FILTER.replace("xor a", "xor c"),
            FILTER.replace("31", "0"),
            FILTER.replace("31", "256"),
            FILTER.replace("ld a,31", "ld a,30"),
            FILTER.replace("inc e", "dec e"),
            FILTER.replace("jr c,", "jr nz,"),
            FILTER.replace("inc e", "ld (output),a\n    inc e"),
            FILTER.replace("ld d,0", "ld d,1"),
            FILTER.replace("ld a,c", "ld d,a\n    ld a,c"),
            FILTER.replace("ld a,c", "ld a,(hl)"),
            FILTER.replace("ld a,c", "adc a,c"),
            FILTER.replace("ld a,c", "or c"),
            FILTER.replace("ld a,c", "call unknown\n    ld a,c"),
            format!("jr z,__eb_label_step\n{FILTER}"),
            format!("jr z,__eb_label_next\n{FILTER}"),
            format!("{FILTER}__eb_label_next_miss:\n    ret\n"),
        ] {
            assert!(select(&source).is_none(), "{source}");
        }
    }

    #[test]
    fn expanding_a_scan_must_keep_other_relative_branches_in_range() {
        let size = encoded_bytes(FILTER).unwrap();
        let code = format!(
            "    jr z,done\n{FILTER}{}done:\n    ret\n",
            "    nop\n".repeat(127 - size)
        );
        assert!(relative_ranges_valid(
            &code.lines().map(Line::parse).collect::<Vec<_>>()
        ));
        assert!(apply(&code, &BTreeSet::from(["lookup"])).is_none());
    }
}
