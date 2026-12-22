//! Recover DJNZ after the instruction selector has split a guarded scan.
//!
//! The input loop counts up from -n in A and borrows E (the low byte of
//! the stride) to save the index. After inlining, B can be a short-lived
//! scratch byte. Recolor it to C and count down from n in B. This removes
//! the save and restore. Ordinary register forwarding then removes any
//! redundant stride reload, including one shared with a preceding scan.
use super::*;

/// The changed region is inside a private byte-returning C function.
/// A direct call can observe an input either in the callee or after it
/// returns. Follow *both* edges without assuming any register is killed.
/// Tail transfers already have ordinary jump edges. Unknown calls still
/// observe every register and flag.
struct Facts {
    live: Vec<CombineLive>,
    effects: Vec<InstructionEffects>,
    edges: Vec<Vec<usize>>,
}

impl Facts {
    fn analyze(lines: &[Line], labels: &BTreeMap<&str, usize>) -> Self {
        let values = BTreeMap::new();
        let slots = Slots::new(&values, &BTreeSet::new(), &[]);
        let options = MachineOptions {
            return_registers: BTreeSet::from(["a".to_owned()]),
            ..Default::default()
        };
        let mut effects = instruction_effects(lines, &slots, &options);
        let mut edges = successors(lines);
        for (at, line) in lines.iter().enumerate() {
            if let Some([name]) = operands(line, "call") {
                if let Some(&entry) = labels.get(name.as_str()) {
                    edges[at].push(entry);
                    effects[at].read = CombineLive::default();
                    effects[at].write = CombineLive::default();
                }
            }
        }
        let live = solve_liveness(&edges, &effects);
        Self {
            live,
            effects,
            edges,
        }
    }

    fn inputs(&self, at: usize) -> u8 {
        let e = &self.effects[at];
        e.read.registers | (self.live[at].registers & !e.write.registers)
    }
}

struct Scan {
    init: usize,
    save: usize,
    reload: usize,
    back: usize,
    count: u8,
}

impl Scan {
    fn parse(lines: &[Line], back: usize, labels: &BTreeMap<&str, usize>) -> Option<Self> {
        let [cond, target] = jump(&lines[back])? else {
            return None;
        };
        if cond != "nz" || !target.starts_with("__eb_label_") {
            return None;
        }
        let head = *labels.get(target.as_str())?;
        let mut init = head.checked_sub(1)?;
        if matches!(operands(&lines[init], "ld"), Some([de, n]) if de == "de" && number(n).is_some())
        {
            init = init.checked_sub(1)?;
        }
        let save = head + 3;
        let reload = back.checked_sub(5)?;
        if save >= reload || back + 1 >= lines.len() {
            return None;
        }
        let [a, seed] = operands(&lines[init], "ld")? else {
            return None;
        };
        let [pair, stride] = operands(&lines[reload + 1], "ld")? else {
            return None;
        };
        let count = u8::try_from(number(seed)?).ok()?.wrapping_neg();
        let [test, addr] = operands(&lines[head + 1], "bit")? else {
            return None;
        };
        let [skip, to] = jump(&lines[head + 2])? else {
            return None;
        };
        if a != "a"
            || !matches!(pair.as_str(), "e" | "de")
            || number(stride).is_none()
            || number(test)? > 7
            || addr != "(hl)"
            || !matches!(skip.as_str(), "z" | "nz")
            || labels.get(to.as_str()) != Some(&(reload + 2))
            || operands(&lines[save], "ld")? != ["e", "a"]
            || operands(&lines[reload], "ld")? != ["a", "e"]
            || operands(&lines[back - 2], "add")? != ["hl", "de"]
            || operands(&lines[back - 1], "inc")? != ["a"]
        {
            return None;
        }
        Some(Self {
            init,
            save,
            reload,
            back,
            count,
        })
    }

    /// Reject entries from shared suffixes, switch tables or address
    /// operands. Only the guard may enter the latch without running the body.
    fn closed(&self, lines: &[Line], entry: usize, labels: &BTreeMap<&str, usize>) -> bool {
        if entry != 0
            && !matches!(&lines[entry-1], Line::Op(op,args)
            if op=="ret" && args.is_empty() || matches!(op.as_str(),"jp"|"jr") && args.len()==1)
        {
            return false;
        }
        lines.iter().enumerate().all(|(at, line)| {
            label_operands(line).all(|name| {
                let Some(&to) = labels.get(name) else {
                    return false;
                };
                if !(entry + 1..=self.back).contains(&to) {
                    return true;
                }
                if jump(line).is_none_or(|args| args.last().is_none_or(|dest| dest != name)) {
                    return false;
                }
                if to < self.init {
                    (entry..self.init).contains(&at)
                } else {
                    at == self.back && to == self.save - 3
                        || at == self.save - 1 && to == self.reload + 2
                        || (self.save + 1..self.reload).contains(&at)
                            && (at + 1..=self.reload).contains(&to)
                }
            })
        })
    }

    fn emit(&self, lines: &[Line], facts: &Facts) -> Option<Vec<Line>> {
        let a = register_mask("a");
        let bc = register_mask("bc");
        let changed = bc | register_mask("e");
        // BIT sets the loop's flags on entry. INC A and DJNZ can disagree
        // on all but carry at exit. A no longer contains zero on exhaustion.
        if facts.live[self.save].registers & (a | bc) != 0
            || facts.inputs(self.back + 1) & (a | bc) != 0
            || facts.live[self.back].flags & !C != 0
        {
            return None;
        }
        let mut out = vec![Line::Op(
            "ld".into(),
            vec!["b".into(), self.count.to_string()],
        )];
        out.extend_from_slice(&lines[self.init + 1..self.save]);
        let mut written = 0;
        let mut at = self.save + 1;
        while at < self.reload {
            let line = &lines[at];
            let e = &facts.effects[at];
            written |= e.write.registers;
            if facts.edges[at].iter().any(|&to| {
                !(self.save + 1..=self.reload).contains(&to) && facts.inputs(to) & changed != 0
            }) {
                return None;
            }
            if let Some(patch) = self.recover(lines, facts, at) {
                out.extend(patch);
                at += 2;
                continue;
            }
            if let Some(patch) = self.reverse_compare(lines, facts, at) {
                out.extend(patch);
                at += 4;
                continue;
            }
            let mut next = line.clone();
            match &mut next {
                Line::Label(_) => {}
                Line::Op(op, _) if matches!(op.as_str(), "jr" | "jp") => {
                    if facts.edges[at].is_empty() || e.read.registers != 0 {
                        return None;
                    }
                }
                Line::Op(op, args) => {
                    let touched = e.read.registers | e.write.registers;
                    if matches!(op.as_str(), "call" | "rst" | "djnz")
                        || touched & (register_mask("c") | register_mask("e")) != 0
                    {
                        return None;
                    }
                    if touched & register_mask("b") != 0 {
                        if !args.iter().any(|s| s == "b") {
                            return None;
                        }
                        for arg in args.iter_mut().filter(|s| *s == "b") {
                            *arg = "c".into();
                        }
                    }
                }
                _ => return None,
            }
            out.push(next);
            at += 1;
        }
        // Never enlarge the caller-visible clobber set. Both B and C must
        // already have been written by the original native body.
        if written & bc != bc {
            return None;
        }
        out.extend_from_slice(&lines[self.reload + 1..self.back - 1]);
        out.push(Line::Op(
            "djnz".into(),
            vec![jump(&lines[self.back])?[1].clone()],
        ));
        Some(out)
    }

    /// An observed index is the saved byte plus k. Since that byte is
    /// now -B modulo 256, load k and subtract B instead.
    fn recover(&self, lines: &[Line], facts: &Facts, at: usize) -> Option<[Line; 2]> {
        let [load, add, ..] = &lines[at..self.reload] else {
            return None;
        };
        let [reg, k] = operands(add, "add")? else {
            return None;
        };
        if operands(load, "ld")? != ["a", "e"]
            || reg != "a"
            || number(k)? > 255
            || facts.live[at + 1].flags != 0
        {
            return None;
        }
        Some([
            Line::Op("ld".into(), vec!["a".into(), k.clone()]),
            Line::Op("sub".into(), vec!["b".into()]),
        ])
    }

    /// A swapped unsigned comparison needs no second scratch byte when
    /// both operands and the flags are dead on both outgoing edges.
    fn reverse_compare(&self, lines: &[Line], facts: &Facts, at: usize) -> Option<[Line; 3]> {
        let [save, load, cmp, jump, ..] = &lines[at..self.reload] else {
            return None;
        };
        let [cond, target] = operands(jump, "jr")? else {
            return None;
        };
        let after = facts.live[at + 3];
        if operands(save, "ld")? != ["c", "a"]
            || operands(load, "ld")? != ["a", "b"]
            || operands(cmp, "cp")? != ["c"]
            || cond != "nc"
            || after.flags != 0
            || after.registers & (register_mask("a") | register_mask("bc")) != 0
            || facts.edges[at + 3]
                .iter()
                .any(|&to| !(self.save + 1..=self.reload).contains(&to))
        {
            return None;
        }
        Some([
            Line::Op("cp".into(), vec!["c".into()]),
            Line::Op("jr".into(), vec!["c".into(), target.clone()]),
            Line::Op("jr".into(), vec!["z".into(), target.clone()]),
        ])
    }
}

pub(super) fn apply(lines: &[Line], private: &BTreeSet<&str>) -> Option<Vec<Line>> {
    let labels = label_indices(lines);
    let mut facts = None;
    let mut entry = None;
    let mut start = 0;
    let mut out = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        if let Line::Label(name) = line {
            if !name.starts_with("__eb_label_") {
                entry = name
                    .strip_prefix("__eb_fn_")
                    .filter(|name| private.contains(name))
                    .map(|_| at);
            }
        }
        let Some(first) = entry else { continue };
        let Some(scan) = Scan::parse(lines, at, &labels) else {
            continue;
        };
        if scan.init < start.max(first + 1) || !scan.closed(lines, first, &labels) {
            continue;
        }
        if let Some(patch) = scan.emit(
            lines,
            facts.get_or_insert_with(|| Facts::analyze(lines, &labels)),
        ) {
            out.extend_from_slice(&lines[start..scan.init]);
            out.extend(patch);
            start = at + 1;
        }
    }
    if start == 0 {
        return None;
    }
    out.extend_from_slice(&lines[start..]);
    relative_ranges_valid(&out).then_some(out)
}
