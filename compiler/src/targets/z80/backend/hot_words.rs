//! Keep a frequently used private pointer in HL and IX across calls.
//!
//! After stack allocation a field address may be saved separately even
//! though its base is already in IX. Use that base until the last indexed
//! access, then remove reloads only on paths where the same physical word
//! is still resident. No additional register is reserved in the public ABI.
use super::*;
use std::collections::VecDeque;
use std::ops::Range;

fn op(line: &Line, name: &str, reg: &str) -> bool {
    matches!(line, Line::Op(code, args) if code == name && args == &[reg])
}

/// Only flag-neutral argument copies that leave HL intact may precede
/// the capture. A label would admit another incoming edge.
fn entry_copy(source: &str) -> Option<Range<usize>> {
    let (entry, mut rest) = source.split_once('\n')?;
    if !matches!(Line::parse(entry), Line::Label(_)) {
        return None;
    }
    while let Some((text, tail)) = rest.split_once('\n') {
        let line = Line::parse(text);
        if op(&line, "push", "hl") {
            let (pop, suffix) = tail.split_once('\n')?;
            return op(&Line::parse(pop), "pop", "ix")
                .then_some(source.len() - rest.len()..source.len() - suffix.len());
        }
        if !matches!(line, Line::Op(code, args) if code == "ld" && args.len() == 2
            && reg8(&args[0]).is_some() && register_mask(&args[0]) & register_mask("hl") == 0
            && reg8(&args[1]).is_some())
        {
            return None;
        }
        rest = tail;
    }
    None
}

/// A direct callee can *establish* IX = incoming HL without preserving IX.
/// Summarize the entire suffix, including every call and tail transfer.
pub(in super::super) fn captures_hl(source: &str, options: &MachineOptions) -> bool {
    entry_copy(source)
        .is_some_and(|copy| !clobbered_registers(&source[copy.end..], options).contains("ix"))
}

/// Each fact names an equality with the *current* contents of a private
/// physical word. Only straight-line stack saves are tracked. A label drops
/// the stack facts, so there is no depth inference at joins or loop headers.
#[derive(Clone, Default, PartialEq, Eq)]
struct Resident {
    hl: Option<usize>,
    ix: Option<usize>,
    equal: bool,
    stack: Vec<Saved>,
}

/// A saved HL can still be resident in IX even when no frame slot
/// names the pointer. Invalidate each comparison on a register write.
#[derive(Clone, Default, PartialEq, Eq)]
struct Saved {
    word: Option<usize>,
    matches_hl: bool,
    matches_ix: bool,
}

impl Resident {
    fn same_pointer(&self) -> bool {
        self.equal || (self.hl.is_some() && self.hl == self.ix)
    }

    fn meet(&mut self, other: &Self) {
        self.equal = self.same_pointer() && other.same_pointer();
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
        let equal = self.same_pointer();
        self.equal = equal && writes & (register_mask("hl") | register_mask("ix")) == 0;
        if writes & register_mask("hl") != 0 {
            self.hl = None;
            for saved in &mut self.stack {
                saved.matches_hl = false;
            }
        }
        if writes & register_mask("ix") != 0 {
            self.ix = None;
            for saved in &mut self.stack {
                saved.matches_ix = false;
            }
        }
        if let Some(a) = slot_access(line, slots) {
            // Even a pinned transfer can overwrite half of an unpinned word.
            if a.write {
                for value in [&mut self.hl, &mut self.ix]
                    .into_iter()
                    .chain(self.stack.iter_mut().map(|saved| &mut saved.word))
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
            ("push", [src]) => self.stack.push(if src == "hl" {
                Saved {
                    word: input,
                    matches_hl: true,
                    matches_ix: equal,
                }
            } else {
                Saved::default()
            }),
            ("pop", [dst]) => {
                let saved = self.stack.pop().unwrap_or_default();
                match dst.as_str() {
                    "hl" => {
                        self.hl = saved.word;
                        self.equal = saved.matches_ix;
                    }
                    "ix" => {
                        self.ix = saved.word;
                        self.equal = saved.matches_hl;
                    }
                    _ => {}
                }
            }
            ("call", [target]) if captures.contains(target) => {
                self.ix = input;
                self.equal = writes & register_mask("hl") == 0;
            }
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
    if !before[first].as_ref().is_some_and(Resident::same_pointer) {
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

/// Model only operations whose register writes and stack effects are known.
/// Conditional calls conservatively kill all register facts on fallthrough.
fn modelled(lines: &[Line], options: &MachineOptions) -> bool {
    complete_dispatches(lines)
        && !lines.iter().any(|line| match line {
            Line::Op(code, args) => {
                bytes(line).is_none()
                    || args.iter().any(|a| matches!(a.as_str(), "sp" | "(sp)"))
                    || matches!(code.as_str(), "db" | "dw" | "halt")
                    || (code == "ex" && args != &["de", "hl"])
                    || (code == "call"
                        && args
                            .last()
                            .is_none_or(|target| !options.calls.contains_key(target)))
            }
            Line::Other(text) => !text.trim().is_empty(),
            _ => false,
        })
}

/// Callees are selected before their callers. Keep a private entry copy
/// removable only while every caller supplies HL in IX too. Defer all
/// edits until selection ends, so no caller depends on a stronger clobber
/// summary than the original body proves.
#[derive(Default)]
pub(in super::super) struct EntryCopies {
    candidates: BTreeMap<String, Range<usize>>,
    supplied: BTreeSet<String>,
}

impl EntryCopies {
    pub(in super::super) fn register(&mut self, name: String, source: &str) {
        if let Some(span) = entry_copy(source) {
            self.candidates.insert(name, span);
        }
    }

    pub(in super::super) fn observe(
        &mut self,
        source: &str,
        values: &BTreeMap<String, (usize, usize)>,
        pinned: &BTreeSet<String>,
        options: &MachineOptions,
        captures: &BTreeSet<String>,
    ) {
        if !options
            .calls
            .keys()
            .any(|name| self.candidates.contains_key(name))
        {
            return;
        }
        let lines: Vec<_> = source.lines().map(Line::parse).collect();
        if !modelled(&lines, options) {
            for name in options.calls.keys() {
                self.candidates.remove(name);
            }
            return;
        }
        // Physical slot equalities require isolation. Register copies and
        // balanced saves remain valid even in a caller with escaping locals.
        let empty = BTreeMap::new();
        let slots = if options.isolated_frame {
            Slots::with_options(values, pinned, &lines, options)
        } else {
            Slots::new(&empty, pinned, &lines)
        };
        let effects = instruction_effects(&lines, &slots, options);
        let before = inputs(&lines, &slots, &effects, captures);
        for (line, state) in lines.iter().zip(before) {
            let Line::Op(code, args) = line else { continue };
            let Some(target) = args.last() else { continue };
            if !matches!(code.as_str(), "call" | "jr" | "jp")
                || !self.candidates.contains_key(target)
            {
                continue;
            }
            if state.as_ref().is_some_and(Resident::same_pointer) {
                self.supplied.insert(target.clone());
            } else {
                self.candidates.remove(target);
            }
        }
    }

    pub(in super::super) fn finish(&self, body: &mut String) {
        if let Some((label, _)) = body.split_once(":\n") {
            if let Some(span) = self
                .candidates
                .get(label)
                .filter(|_| self.supplied.contains(label))
            {
                body.replace_range(span.clone(), "");
            }
        }
    }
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
    if !modelled(&lines, options) {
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
    fn every_incoming_edge_must_supply_the_pointer_in_both_registers() {
        let callee = "read:\nld b,a\npush hl\npop ix\nld a,(ix+1)\nret\n";
        let capture = "push hl\npop ix\n";
        let frame = BTreeMap::from([("slot".into(), (600, 2)), ("high".into(), (601, 1))]);
        let mut options = MachineOptions {
            isolated_frame: true,
            ..Default::default()
        };
        options.calls.insert("read".into(), CallAbi::default());
        options.calls.insert("helper".into(), CallAbi::default());
        let test = |callers: &[&str], options: &MachineOptions| {
            let mut copies = EntryCopies::default();
            copies.register("read".into(), callee);
            for source in callers {
                copies.observe(source, &frame, &BTreeSet::new(), options, &BTreeSet::new());
            }
            let mut body = callee.to_owned();
            copies.finish(&mut body);
            body != callee
        };
        let direct = format!("{capture}call read\nret");
        let slot = "ld (slot),hl\nld ix,(slot)\njp read";
        assert!(test(&[&direct, slot], &options));
        assert!(!test(&[], &options));
        for invalid in [
            "ld l,a\ncall read",
            "ld ix,other\njp read",
            "jr z,skip\ninc hl\nskip:\ncall nz,read",
            "call helper\ncall read",
            "call read\njp read",
            "ex (sp),hl\ncall read",
            "push hl\nld ix,other\npop hl\ncall read",
            "ld (slot),hl\nld (high),a\nld ix,(slot)\ncall read",
            "jp (hl)\ncall read",
        ] {
            assert!(
                !test(&[&direct, &format!("{capture}{invalid}")], &options),
                "{invalid}"
            );
        }
        options.isolated_frame = false;
        assert!(test(&[&direct], &options));
        assert!(!test(&[slot], &options));
    }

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
