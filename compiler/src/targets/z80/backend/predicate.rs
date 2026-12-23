//! Fuse the callers of a private carry-producing predicate with its exits.
//!
//! This is a link-time decision. Inlining the C expression before allocation
//! can spill the enclosing cursor and counter. Here the leaf already has a
//! register assignment and every surviving use of its result is visible.
//! For a profiled leaf with mixed uses, keep the callable entry and fuse
//! just one frequent test. The profile never relaxes a liveness check.
use super::*;
use std::borrow::Cow;
use std::ops::Range;

/// A register substituted for the literal zero must have one definition,
/// reached on every path to every use. All transfers inside a candidate
/// are direct local jumps, so no branch may bypass that definition.
fn zero_seed(body: &[Line], effects: &[InstructionEffects], reg: &str) -> Option<usize> {
    let mask = register_mask(reg);
    let mut writes = (0..body.len()).filter(|&at| effects[at].write.registers & mask != 0);
    let seed = writes.next()?;
    if writes.next().is_some() || operands(&body[seed], "ld")? != [reg, "0"] {
        return None;
    }
    let edges = successors(body);
    edges[..seed]
        .iter()
        .flatten()
        .all(|&to| to <= seed)
        .then_some(seed)
}

struct Predicate<'a> {
    body: &'a [Line],
    omit: BTreeSet<usize>,
    scratch: Option<(usize, u8)>,
    labels: BTreeMap<&'a str, usize>,
}

impl<'a> Predicate<'a> {
    fn parse(body: &'a [Line]) -> Option<Self> {
        // LD A,0 / RLA returns C as a byte. A preceding return of the
        // same zero is a short-circuit failure, including RET C / RET Z.
        let [prefix @ .., load, rotate, ret] = body else {
            return None;
        };
        let [dst, zero] = operands(load, "ld")? else {
            return None;
        };
        if dst != "a" || !operands(rotate, "rla")?.is_empty() || !operands(ret, "ret")?.is_empty() {
            return None;
        }
        let labels: BTreeMap<_, _> = body
            .iter()
            .enumerate()
            .filter_map(|(at, line)| match line {
                Line::Label(s) => Some((s.as_str(), at)),
                _ => None,
            })
            .collect();
        for (at, line) in prefix.iter().enumerate() {
            match line {
                Line::Label(s) if s.starts_with("__eb_label_") => continue,
                Line::Op(name, args) if matches!(name.as_str(), "jr" | "jp") => {
                    if !labels.contains_key(args.last()?.as_str()) {
                        return None;
                    }
                }
                // Permit the flag-neutral pair copy, never an open stack
                // interval or a use of the original return address.
                Line::Op(name, args)
                    if name == "push"
                        && args == &["hl"]
                        && operands(prefix.get(at + 1)?, "pop")? == ["ix"] => {}
                Line::Op(name, args)
                    if name == "pop"
                        && args == &["ix"]
                        && operands(prefix.get(at.checked_sub(1)?)?, "push")? == ["hl"] => {}
                Line::Op(name, args)
                    if name == "ret"
                        && matches!(args.as_slice(), [cc] if matches!(cc.as_str(), "c" | "nc" | "z" | "nz")) =>
                    {}
                Line::Op(name, args)
                    if matches!(
                        name.as_str(),
                        "ld" | "add"
                            | "sub"
                            | "adc"
                            | "sbc"
                            | "neg"
                            | "and"
                            | "or"
                            | "xor"
                            | "cp"
                            | "inc"
                            | "dec"
                            | "bit"
                            | "rrca"
                            | "rlca"
                    ) && !args.iter().any(|s| {
                        matches!(s.as_str(), "sp" | "(sp)" | "r" | "i") || s.contains('$')
                    }) && label_operands(line).next().is_none() => {}
                _ => return None,
            }
        }
        let values = BTreeMap::new();
        let slots = Slots::new(&values, &BTreeSet::new(), body);
        let (live, effects) = instruction_liveness(body, &slots, &MachineOptions::default());
        let mut omit = BTreeSet::new();
        for (at, line) in prefix.iter().enumerate() {
            if operands(line, "ret").is_none() {
                continue;
            }
            let prev = at.checked_sub(1)?;
            if &body[prev] == load {
                omit.insert(prev);
            } else if operands(&body[prev], "ret").is_none() {
                return None;
            }
            if operands(&body[at + 1], "ret").is_none()
                && live[at].registers & register_mask("a") != 0
            {
                return None;
            }
        }
        let mut scratch = None;
        if zero != "0" {
            if reg8(zero).is_none() || zero == "a" {
                return None;
            }
            let seed = zero_seed(body, &effects, zero)?;
            if omit.iter().any(|&at| at < seed) {
                return None;
            }
            // Only discard this definition at sites where the caller
            // also has no use for its value.
            if effects[..prefix.len()]
                .iter()
                .enumerate()
                .all(|(at, e)| omit.contains(&at) || e.read.registers & register_mask(zero) == 0)
            {
                scratch = Some((seed, register_mask(zero)));
            }
        }
        Some(Self {
            body: prefix,
            omit,
            scratch,
            labels,
        })
    }

    fn emit(&self, id: &str, cc: &str, target: &str, live: u8, out: &mut Vec<Line>) {
        let rename = |name: &str| format!("__eb_label_inlined_{id}_{name}");
        let done = rename("done");
        let miss = if cc == "z" { target } else { &done };
        for (at, line) in self.body.iter().enumerate() {
            if self.omit.contains(&at)
                || self
                    .scratch
                    .is_some_and(|(seed, mask)| seed == at && live & mask == 0)
            {
                continue;
            }
            out.push(match line {
                Line::Label(name) => Line::Label(rename(name)),
                Line::Op(name, args) if name == "ret" => {
                    let mut args = args.clone();
                    args.push(miss.into());
                    Line::Op("jr".into(), args)
                }
                Line::Op(name, args) if matches!(name.as_str(), "jr" | "jp") => {
                    let mut args = args.clone();
                    let last = args.last_mut().expect("validated local jump");
                    *last = rename(last);
                    Line::Op(name.clone(), args)
                }
                _ => line.clone(),
            });
        }
        let carry = if cc == "z" { "nc" } else { "c" };
        out.push(Line::Op("jr".into(), vec![carry.into(), target.into()]));
        if cc == "nz" {
            out.push(Line::Label(done));
        }
    }
}

fn boundary(line: &Line) -> bool {
    matches!(line, Line::Label(s) if !s.starts_with("__eb_label_"))
}

/// Suffix sharing may leave the predicate with a jump to another
/// routine's return sequence. Follow one direct edge to a straight-line
/// return block. The shared label and its instructions stay in place.
/// Keeping labels out of the appended block also keeps every label index
/// in the parsed predicate relative to the original function body.
fn predicate_body(lines: &[Line], range: Range<usize>) -> Option<Cow<'_, [Line]>> {
    let body = &lines[range.clone()];
    let Some([target]) = body.last().and_then(jump) else {
        return Some(Cow::Borrowed(body));
    };
    if !target.starts_with("__eb_label_") {
        return None;
    }
    let at = lines
        .iter()
        .position(|l| matches!(l, Line::Label(s) if s == target))?;
    if range.contains(&at) {
        return None;
    }
    let tail = &lines[at + 1..];
    let end = tail.iter().position(|line| match line {
        Line::Op(op, _) => matches!(op.as_str(), "jr" | "jp" | "ret"),
        _ => true,
    })?;
    if !operands(&tail[end], "ret")?.is_empty() {
        return None;
    }
    // Parse the combined path below, including the zero definition,
    // scratch register uses and legality of every copied instruction.
    Some(Cow::Owned(
        [&body[..body.len() - 1], &tail[..=end]].concat(),
    ))
}

// Enlarging a loop can push an existing JR out of range. Promote only the
// affected edges and recheck all DJNZ and byte-table spans before accepting.
fn relax(lines: &mut [Line]) -> Option<usize> {
    loop {
        let (positions, labels) = offsets(lines)?;
        let mut changed = false;
        for (index, line) in lines.iter_mut().enumerate() {
            let Line::Op(code, args) = line else { continue };
            if code == "jr" {
                let delta = *labels.get(args.last()?)? as isize - (positions[index] + 2) as isize;
                if i8::try_from(delta).is_err() {
                    *code = "jp".into();
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    if !relative_ranges_valid(lines) {
        return None;
    }
    lines.iter().map(bytes).sum()
}

/// The call must be followed immediately by a boolean test and branch.
/// A caller that consumes the returned byte needs the original function.
fn test_branch(rest: &[Line]) -> Option<(&str, &str)> {
    let [test, branch, ..] = rest else {
        return None;
    };
    if operands(test, "or")? != ["a"] {
        return None;
    }
    let [cc, target] = jump(branch)? else {
        return None;
    };
    (matches!(cc.as_str(), "z" | "nz") && target.starts_with("__eb_label_")).then_some((cc, target))
}

fn attempt(lines: &[Line], entry: usize, name: &str, hot: bool) -> Option<Vec<Line>> {
    if entry != 0
        && !matches!(&lines[entry - 1], Line::Op(op,a)
        if op == "ret" && a.is_empty() || matches!(op.as_str(),"jp"|"jr") && a.len()==1)
    {
        return None;
    }
    let end = (entry + 1..lines.len())
        .find(|&at| boundary(&lines[at]))
        .unwrap_or(lines.len());
    let body = predicate_body(lines, entry + 1..end)?;
    let leaf = Predicate::parse(&body)?;
    let mut sites = BTreeMap::new();
    let mut calls = 0;
    let mut keep = end;
    for (at, line) in lines.iter().enumerate() {
        if (entry..end).contains(&at) {
            continue;
        }
        // The suffix pass can give an unrelated function a direct jump
        // into the predicate. Leave that tail intact for the other user.
        // An address taken as data still disqualifies the whole leaf.
        for label in label_operands(line) {
            let Some(&offset) = leaf.labels.get(label) else {
                continue;
            };
            if !matches!(line, Line::Op(op, args)
                if matches!(op.as_str(), "jr" | "jp") && args.last()?.as_str() == label)
            {
                return None;
            }
            keep = keep.min(entry + 1 + offset);
        }
        let args = match line {
            Line::Op(_, args) | Line::IndirectJump(args) => args,
            _ => continue,
        };
        if !args.iter().any(|s| s.contains(name)) {
            continue;
        }
        // Only a direct, unconditional call can be retained. In particular
        // a table entry or an address expression still vetoes the trial.
        if operands(line, "call")? != [name] {
            return None;
        }
        calls += 1;
        if let Some(branch) = test_branch(&lines[at + 1..]) {
            sites.insert(at, branch);
        } else if !hot {
            return None;
        }
    }
    if sites.is_empty() {
        return None;
    }
    // A retained branch must never jump back into the removed prefix.
    if lines[keep..end]
        .iter()
        .flat_map(label_operands)
        .any(|label| leaf.labels.get(label).is_some_and(|i| entry + 1 + i < keep))
    {
        return None;
    }
    let values = BTreeMap::new();
    let slots = Slots::new(&values, &BTreeSet::new(), &[]);
    let mut effects = instruction_effects(lines, &slots, &MachineOptions::default());
    // At link time a caller can itself be an outlined helper, including
    // one whose caller consumes flags. Treat every return as observable.
    for (line, effect) in lines.iter().zip(&mut effects) {
        if operands(line, "ret").is_some() {
            effect.read = CombineLive {
                registers: REGISTERS,
                flags: u8::MAX,
            };
        }
    }
    let edges = successors(lines);
    let live = solve_liveness(&edges, &effects);
    sites.retain(|&site, _| {
        let after = live[site + 2];
        after.registers & register_mask("a") == 0 && after.flags == 0
    });
    let shared = sites.len() != calls;
    if sites.is_empty() || (shared && !hot) {
        return None;
    }
    let code: Vec<_> = lines.iter().map(Line::text).collect();
    let weights = timing::call_weights(&code.iter().map(String::as_str).collect::<Vec<_>>());
    // The profile measures the whole leaf. Rank individual calls by the
    // outliner's estimate and pay for at most one extra copy. Other callers
    // still need the original entry and its byte result.
    if shared {
        let best = *sites.keys().max_by_key(|&&at| weights[at])?;
        sites.retain(|&at, _| at == best);
    }
    // An unweighted site must not grow the image. With several eligible
    // uses, cap each at four trips. Give a single hot site twice that
    // allowance, including all branch relaxation in the final cost.
    const MAX_TRIPS: usize = 4;
    let cap = if shared { 2 * MAX_TRIPS } else { MAX_TRIPS };
    let trips: usize = sites
        .keys()
        .map(|&at| weights[at])
        .filter(|&weight| weight > 1)
        .map(|weight| weight.min(cap))
        .sum();
    let mut out = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if at == entry && !shared {
            at = keep;
        } else if let Some(&(cc, target)) = sites.get(&at) {
            leaf.emit(
                &format!("{name}_{at}"),
                cc,
                target,
                live[at + 2].registers,
                &mut out,
            );
            at += 3;
        } else {
            out.push(lines[at].clone());
            at += 1;
        }
    }
    let old: usize = lines.iter().map(bytes).sum::<Option<_>>()?;
    let new = relax(&mut out)?;
    // Charge an instruction fetch per extra byte against the eliminated
    // CALL, RET and OR A. Extra conditional branches on the failure path
    // can consume the savings from removing the carry-to-byte conversion.
    (4 * new.saturating_sub(old) <= trips * (17 + 10 + 4)).then_some(out)
}

pub(super) fn inline(
    lines: &mut Vec<Line>,
    private: &BTreeSet<&str>,
    hot: impl Fn(&str) -> bool,
) -> bool {
    let mut changed = false;
    for name in private {
        let target = format!("__eb_fn_{name}");
        let Some(index) = lines
            .iter()
            .position(|l| matches!(l,Line::Label(s) if s==&target))
        else {
            continue;
        };
        if let Some(result) = attempt(lines, index, &target, hot(name)) {
            *lines = result;
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = "__eb_fn_run:
    call __eb_fn_below
    or a
    jr z,__eb_label_skip
    inc b
__eb_label_skip:
    xor a
    ld d,a
    ret
__eb_fn_below:
    ld d,0
    ld a,(hl)
    cp b
    ld a,d
    ret z
    ld a,c
    cp b
    ld a,d
    rla
    ret";

    fn rewrite(code: &str) -> Option<String> {
        private_bytes(code, &BTreeSet::from(["below"]), |_| false)
    }

    #[test]
    fn fusion_requires_control_of_every_use_and_every_entry() {
        let reduced = rewrite(SOURCE).unwrap();
        assert!(!reduced.contains("__eb_fn_below"));
        assert!(!reduced.contains("ld d,0"));
        assert!(reduced.contains("jr nc,__eb_label_skip"));
        assert!(private_bytes(SOURCE, &BTreeSet::new(), |_| false).is_none());
        for invalid in [
            SOURCE.replace("or a", "and 1"),
            SOURCE.replace("jr z", "jr c"),
            SOURCE.replace("inc b", "ld b,a"),
            SOURCE.replace("inc b", "adc a,b"),
            SOURCE.replace("xor a", "push af\n    pop bc\n    xor a"),
            SOURCE.replace("xor a", "ret"),
            SOURCE.replace("ret\n__eb_fn_below", "nop\n__eb_fn_below"),
            SOURCE.replace("ld d,0", "ld d,1"),
            SOURCE.replace("ld d,0", "ld d,0\n    inc de"),
            SOURCE.replace(
                "ld d,0",
                "jr c,__eb_label_inner\n    ld d,0\n__eb_label_inner:",
            ),
            SOURCE.replace("ld d,0", "push hl\n    ld d,0"),
            SOURCE.replace("ld d,0", "call helper\n    ld d,0"),
            SOURCE.replace("ld d,0", "jp nz,helper\n    ld d,0"),
            SOURCE.replace("ret z", "ret pe"),
            SOURCE.replace("ld a,c", "add a,c"),
            SOURCE.replace("ld a,c", "ld a,c\n    ld d,0"),
            SOURCE.replace("inc b", "call __eb_fn_below"),
            format!("{SOURCE}\n    dw __eb_fn_below"),
            format!("{SOURCE}\n    jp (hl)"),
            format!(
                "    dw __eb_label_inside\n{}",
                SOURCE.replace("ld a,c", "__eb_label_inside:\n    ld a,c")
            ),
        ] {
            assert!(rewrite(&invalid).is_none(), "{invalid}");
        }
        let live = SOURCE.replace("xor a\n    ld d,a", "xor a\n    ld b,d");
        assert!(rewrite(&live).unwrap().contains("ld d,0"));
    }

    #[test]
    fn a_shared_return_survives_inlining_without_a_dangling_edge() {
        let shared = SOURCE.replace("ld a,c", "__eb_label_tail:\n    ld a,c");
        let program = format!("{shared}\n__eb_fn_other:\n    jp __eb_label_tail");
        let code = rewrite(&program).unwrap();
        assert!(!code.contains("__eb_fn_below:"));
        assert!(
            code.contains("__eb_label_tail:\n    ld a,c\n    cp b\n    ld a,d\n    rla\n    ret")
        );
        assert!(code.contains("jp __eb_label_tail"));
        let backward = program
            .replace("ld a,(hl)", "__eb_label_again:\n    ld a,(hl)")
            .replace("ld a,c", "jr z,__eb_label_again\n    ld a,c");
        assert!(rewrite(&backward).is_none());
        for transfer in ["call", "dw", "ld hl,"] {
            assert!(rewrite(
                &program.replace("jp __eb_label_tail", &format!("{transfer} __eb_label_tail"))
            )
            .is_none());
        }
    }

    #[test]
    fn only_a_closed_external_return_can_complete_a_predicate() {
        let (prefix, tail) = SOURCE.rsplit_once("    cp b").unwrap();
        let code = format!(
            "{prefix}    jr __eb_label_common\n__eb_fn_other:\n    ld d,0\n__eb_label_common:\n    cp b{tail}"
        );
        for op in ["jr", "jp"] {
            let selected =
                rewrite(&code.replace("jr __eb_label_common", &format!("{op} __eb_label_common")))
                    .unwrap();
            assert!(!selected.contains("__eb_fn_below"));
            assert_eq!(selected.matches("__eb_label_common:").count(), 1);
            assert!(selected.ends_with(&format!("    cp b{tail}\n")));
        }
        for invalid in [
            code.replace("jr __eb_label_common", "jr nz,__eb_label_common"),
            code.replace("jr __eb_label_common", "jp __eb_label_missing"),
            code.replace("jr __eb_label_common", "jp __eb_fn_other"),
            code.replace("ld a,c", "__eb_label_again:\n    ld a,c")
                .replace("jr __eb_label_common", "jr __eb_label_again"),
            code.replace("    rla", "__eb_label_mid:\n    rla"),
            code.replace("    rla", "    call __eb_fn_other\n    rla"),
            code.replace("    rla", "    ld d,0\n    ld a,d\n    rla"),
            code.replace("    rla", "    jr z,__eb_label_skip\n    rla"),
            code.replace("    rla", "    ret z\n    rla"),
            code.replace("    rla\n    ret", "    rla"),
        ] {
            assert!(rewrite(&invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn post_inline_constants_require_all_entries_to_agree() {
        let source = SOURCE
            .replace("xor a\n    ld d,a", "xor a\n    ld b,d")
            .replace(
                "    call __eb_fn_below",
                "    ld de,7\n__eb_label_entry:\n    call __eb_fn_below",
            )
            .replace("    ld d,0", "    push hl\n    pop ix\n    ld d,0");
        assert!(!rewrite(&source).unwrap().contains("ld d,0"));
        for entry in [
            "call __eb_label_entry",
            "dw __eb_label_entry",
            "jp __eb_label_entry",
        ] {
            let program = format!("{source}\n__eb_fn_other:\n    {entry}\n    ret");
            assert!(rewrite(&program).unwrap().contains("ld d,0"), "{entry}");
        }
    }

    #[test]
    fn expansion_relaxes_jumps_but_preserves_other_displacement_limits() {
        let span = |op: &str, count| {
            let code = format!("{op} end\n{}end:\n    ret", "    inc a\n".repeat(count));
            let mut lines: Vec<_> = code.lines().map(Line::parse).collect();
            relax(&mut lines).map(|_| lines[0].clone())
        };
        assert_eq!(span("jr", 127), Some(Line::parse("jr end")));
        assert_eq!(span("jr", 128), Some(Line::parse("jp end")));
        assert_eq!(span("djnz", 128), None);
        for n in [255, 256] {
            let code = format!(
                "db __eb_label_end-__eb_label_base\n__eb_label_base:\n{}__eb_label_end:\n    ret",
                "    inc a\n".repeat(n)
            );
            let mut lines: Vec<_> = code.lines().map(Line::parse).collect();
            assert_eq!(relax(&mut lines).is_some(), n == 255);
        }
    }
}
