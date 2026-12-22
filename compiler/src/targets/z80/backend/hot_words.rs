//! Keep a frequently used private pointer in HL and IX across calls.
//!
//! After stack allocation a field address may be saved separately even
//! though its base is already in IX. Use that base until the last indexed
//! access, then remove reloads only on paths where the same physical word
//! is still resident. No additional register is reserved in the public ABI.
use super::*;
use std::collections::VecDeque;

fn op(line: &Line, name: &str, reg: &str) -> bool {
    matches!(line, Line::Op(code, args) if code == name && args == &[reg])
}

/// A direct callee can *establish* IX = incoming HL without preserving IX.
/// Only argument copies may precede the capture. Summarize the entire suffix,
/// including every call and tail transfer, under the ordinary clobber rules.
pub(in super::super) fn captures_hl(source: &str, options: &MachineOptions) -> bool {
    let Some((entry, mut rest)) = source.split_once('\n') else {
        return false;
    };
    if !matches!(Line::parse(entry), Line::Label(_)) {
        return false;
    }
    while let Some((text, tail)) = rest.split_once('\n') {
        let line = Line::parse(text);
        if op(&line, "push", "hl") {
            return tail.split_once('\n').is_some_and(|(pop, suffix)| {
                op(&Line::parse(pop), "pop", "ix")
                    && !clobbered_registers(suffix, options).contains("ix")
            });
        }
        if !matches!(line, Line::Op(code, args) if code == "ld" && args.len() == 2
            && reg8(&args[0]).is_some() && register_mask(&args[0]) & register_mask("hl") == 0
            && reg8(&args[1]).is_some())
        {
            return false;
        }
        rest = tail;
    }
    false
}

/// Each fact names an equality with the *current* contents of a private
/// physical word. Only straight-line stack saves are tracked. A label drops
/// the stack facts, so there is no depth inference at joins or loop headers.
#[derive(Clone, Default, PartialEq, Eq)]
struct Resident {
    hl: Option<usize>,
    ix: Option<usize>,
    stack: Vec<Option<usize>>,
}

impl Resident {
    fn meet(&mut self, other: &Self) {
        if self.hl != other.hl {
            self.hl = None;
        }
        if self.ix != other.ix {
            self.ix = None;
        }
        if self.stack != other.stack {
            self.stack.clear();
        }
    }

    fn step(&mut self, line: &Line, slots: &Slots<'_>, writes: u8, captures: &BTreeSet<String>) {
        let Line::Op(code, args) = line else {
            self.stack.clear();
            return;
        };
        let input = self.hl;
        if writes & register_mask("hl") != 0 {
            self.hl = None;
        }
        if writes & register_mask("ix") != 0 {
            self.ix = None;
        }
        if let Some(a) = slot_access(line, slots) {
            // Even a pinned transfer can overwrite half of an unpinned word.
            if a.write {
                for value in [&mut self.hl, &mut self.ix]
                    .into_iter()
                    .chain(&mut self.stack)
                {
                    if value.is_some_and(|base| a.at < base + 2 && base < a.at + a.width) {
                        *value = None;
                    }
                }
            }
            if slots.pinned(a.at, a.width) {
                return;
            }
            match a.register {
                "hl" => self.hl = Some(a.at),
                "ix" => self.ix = Some(a.at),
                _ => {}
            }
        }
        match (code.as_str(), args.as_slice()) {
            ("push", [src]) => self.stack.push(if src == "hl" { input } else { None }),
            ("pop", [dst]) => {
                let saved = self.stack.pop().flatten();
                match dst.as_str() {
                    "hl" => self.hl = saved,
                    "ix" => self.ix = saved,
                    _ => {}
                }
            }
            ("call", [target]) if captures.contains(target) => self.ix = input,
            _ => {}
        }
    }
}

fn inputs(
    lines: &[Line],
    slots: &Slots<'_>,
    effects: &[InstructionEffects],
    captures: &BTreeSet<String>,
) -> Vec<Option<Resident>> {
    let edges = successors(lines);
    let mut before = vec![None; lines.len()];
    before[0] = Some(Resident::default());
    let mut queue = VecDeque::from([0]);
    while let Some(at) = queue.pop_front() {
        let mut out = before[at].clone().unwrap();
        out.step(&lines[at], slots, effects[at].write.registers, captures);
        for &next in &edges[at] {
            let mut merged = out.clone();
            if let Some(old) = &before[next] {
                merged.meet(old);
                if &merged == old {
                    continue;
                }
            }
            before[next] = Some(merged);
            queue.push_back(next);
        }
    }
    before
}

/// A straight-line PUSH/POP interval can use a preserved register instead.
/// For a derived pointer, fold its flag-neutral pair steps into the signed
/// displacement. Neither the old derived HL nor the shifted IX may be live.
fn save(
    lines: &mut Vec<Line>,
    before: &[Option<Resident>],
    live: &[CombineLive],
    effects: &[InstructionEffects],
    push: usize,
    pop: usize,
) -> bool {
    let untouched = |reg| {
        effects[push + 1..pop]
            .iter()
            .all(|e| e.write.registers & register_mask(reg) == 0)
    };
    if op(&lines[pop], "pop", "hl") && untouched("hl") {
        lines.remove(pop);
        lines.remove(push);
        return true;
    }
    if !op(&lines[pop], "pop", "ix") || !untouched("ix") {
        return false;
    }
    let mut first = push;
    let mut delta = 0i32;
    while first > 0 {
        if op(&lines[first - 1], "inc", "hl") {
            delta += 1;
        } else if op(&lines[first - 1], "dec", "hl") {
            delta -= 1;
        } else {
            break;
        }
        first -= 1;
    }
    if !before[first]
        .as_ref()
        .is_some_and(|r| r.hl.is_some() && r.hl == r.ix)
    {
        return false;
    }
    if delta != 0 {
        let Some(Line::Op(_, args)) = lines.get(pop + 1) else {
            return false;
        };
        if live[push].registers & register_mask("hl") != 0
            || live[pop + 1].registers & register_mask("ix") != 0
        {
            return false;
        }
        let Some((index, disp)) = args
            .iter()
            .enumerate()
            .find_map(|(n, arg)| Some((n, indexed_address(arg)?)))
        else {
            return false;
        };
        let Ok(offset) = i8::try_from(i32::from(disp) + delta) else {
            return false;
        };
        let Line::Op(_, args) = &mut lines[pop + 1] else {
            return false;
        };
        args[index] = format!("(ix{offset:+})");
    }
    lines.remove(pop);
    lines.drain(first..=push);
    true
}

pub(in super::super) fn apply(
    source: &str,
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
    captures: &BTreeSet<String>,
) -> Option<String> {
    if !options.isolated_frame
        || !options.address_retention
        || !options.indexed_addressing
        || !(source.contains("ld ix,(") || source.contains("pop ix"))
        || !source.contains("call ")
    {
        return None;
    }
    let mut lines: Vec<_> = source.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines)
        || lines.iter().any(|line| match line {
            Line::Op(code, args) => {
                bytes(line).is_none()
                    || args.iter().any(|a| matches!(a.as_str(), "sp" | "(sp)"))
                    || matches!(code.as_str(), "db" | "dw" | "halt")
                    || (code == "ex" && args != &["de", "hl"])
                    || (code == "call"
                        && (args.len() != 1 || !options.calls.contains_key(&args[0])))
            }
            Line::Other(text) => !text.trim().is_empty(),
            _ => false,
        })
    {
        return None;
    }
    let slots = Slots::with_options(values, pinned, &lines, options);
    let original = lines.len();
    // Removing a capture changes the value of IX after its last use.
    // Recompute before giving that live range to another candidate.
    let states = 'retry: loop {
        let (live, effects) = instruction_liveness(&lines, &slots, options);
        let before = inputs(&lines, &slots, &effects, captures);
        let mut start = None;
        for at in 0..lines.len() {
            match &lines[at] {
                Line::Op(code, _) if code == "push" => {
                    start = op(&lines[at], "push", "hl").then_some(at)
                }
                Line::Op(code, _) if code == "pop" => {
                    if let Some(push) = start.take() {
                        if save(&mut lines, &before, &live, &effects, push, at) {
                            continue 'retry;
                        }
                    }
                }
                Line::Op(code, _) if !matches!(code.as_str(), "jr" | "jp" | "djnz" | "ret") => {}
                _ => start = None,
            }
        }
        break before;
    };
    let kept: Vec<_> = lines
        .into_iter()
        .zip(states)
        .filter_map(|(line, state)| {
            if let (Some(r), Some(a)) = (state, slot_access(&line, &slots)) {
                if !a.write
                    && !slots.pinned(a.at, a.width)
                    && match a.register {
                        "hl" => r.hl == Some(a.at),
                        "ix" => r.ix == Some(a.at),
                        _ => false,
                    }
                {
                    return None;
                }
            }
            Some(line)
        })
        .collect();
    (kept.len() < original && relative_ranges_valid(&kept))
        .then(|| kept.iter().map(|l| l.text() + "\n").collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_summary_alone_does_not_make_a_frame_private() {
        let body = "ld hl,(p)\nld ix,(p)\ncall child\nld hl,(p)\nret";
        let child = "child:\npush hl\npop ix\nret\n";
        let mut options = MachineOptions {
            address_retention: true,
            indexed_addressing: true,
            ..Default::default()
        };
        options.calls.insert("child".into(), CallAbi::default());
        options
            .call_preserved
            .insert("child".into(), BTreeSet::from(["h".into(), "l".into()]));
        assert!(captures_hl(child, &options));
        let values = BTreeMap::from([("p".into(), (512, 2))]);
        let captured = BTreeSet::from(["child".into()]);
        assert!(apply(body, &values, &BTreeSet::new(), &options, &captured).is_none());
    }
}
