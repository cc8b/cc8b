//! Available loads across branches in functions without volatile accesses.
//!
//! A fact holds only while both the destination register and the effective
//! address are unchanged. Stores invalidate every fact that can overlap
//! the write. Calls and unmodelled instructions kill the entire state.
//! At a join a required reload can sometimes stay on the fallthrough path alone.
use super::*;
use std::collections::VecDeque;
use std::ops::Range;

/// Track memory identity separately from the spelling of the operand.
/// Indexed facts depend on IX, so a surviving fact and a new indexed
/// write always have the same base, even on a wrap through address zero.
#[derive(Clone, PartialEq, Eq)]
enum Location<'a> {
    Global(&'a str, Range<usize>),
    Frame(Range<usize>),
    Indexed(i8),
    Unknown,
}

impl<'a> Location<'a> {
    fn of(line: &Line, operand: &str, slots: &'a Slots<'_>) -> Self {
        if let Some(offset) = indexed_address(operand) {
            return Self::Indexed(offset);
        }
        if let Some((name, bytes)) = slots.global_range(line) {
            return Self::Global(name, bytes);
        }
        if let Some(slot) = slot_access(line, slots) {
            if !slots.pinned(slot.at, slot.width) {
                return Self::Frame(slot.at..slot.at + slot.width);
            }
        }
        Self::Unknown
    }

    fn disjoint(&self, other: &Self) -> bool {
        use Location::*;
        match (self, other) {
            (Indexed(a), Indexed(b)) => a != b,
            (Global(..), Frame(_)) | (Frame(_), Global(..)) => true,
            (Global(a, _), Global(b, _)) if a != b => true,
            (Global(_, a), Global(_, b)) | (Frame(a), Frame(b)) => {
                a.end <= b.start || b.end <= a.start
            }
            _ => false,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Available<'a> {
    register: &'a str,
    source: &'a str,
    dependencies: u8,
    location: Location<'a>,
}

fn fact<'a>(line: &'a Line, slots: &'a Slots<'_>) -> Option<Available<'a>> {
    let [dst, src] = operands(line, "ld")? else {
        return None;
    };
    let (register, source) = if memory(dst).is_some() {
        (src, dst)
    } else {
        (dst, src)
    };
    let address = memory(source)?;
    let location = Location::of(line, source, slots);
    let pointer = match address {
        "hl" | "bc" | "de" => register_mask(address),
        _ if matches!(location, Location::Indexed(_)) => register_mask("ix"),
        _ if !matches!(location, Location::Unknown) => 0,
        _ => return None,
    };
    let data = register_mask(register);
    if data == 0 || data & pointer != 0 {
        return None;
    }
    Some(Available {
        register,
        source,
        dependencies: data | pointer,
        location,
    })
}

fn transfer<'a>(
    state: &mut Vec<Available<'a>>,
    line: &'a Line,
    slots: &'a Slots<'_>,
    options: &MachineOptions,
) {
    let Line::Op(op, args) = line else {
        if matches!(line,Line::Other(s) if !s.trim().is_empty()) {
            state.clear();
        }
        return;
    };
    if args.iter().any(|s| indexed(s)) && indexed_bytes(op, args).is_none() {
        state.clear();
        return;
    }
    match op.as_str() {
        "ld" if args.len() == 2 && !args.iter().any(|s| matches!(s.as_str(), "i" | "r")) => {
            if memory(&args[0]).is_some() {
                let written = Location::of(line, &args[0], slots);
                state.retain(|f| f.location.disjoint(&written));
            }
        }
        "inc" | "dec" if args.len() == 1 && indexed_address(&args[0]).is_some() => {
            let written = Location::of(line, &args[0], slots);
            state.retain(|f| f.location.disjoint(&written));
        }
        "jp" | "jr" | "djnz" | "ret" | "cp" | "bit" | "nop" | "push" | "pop" => {}
        "ex" if args == &["de", "hl"] => {}
        "inc" | "dec" | "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "res" | "set"
            if args.iter().all(|a| memory(a).is_none()) => {}
        "add" | "adc" | "sbc" | "sub" | "or" | "xor" | "and" | "neg" | "rlca" | "rrca" | "rla"
        | "rra" | "daa" | "cpl" | "scf" | "ccf" => {}
        _ => {
            state.clear();
            return;
        }
    }
    let (_, written, _) = register_effects(line, slots, options, &BTreeSet::new());
    state.retain(|f| f.dependencies & written == 0);
    if let Some(loaded) = fact(line, slots) {
        state.push(loaded);
    }
}

/// A jump to a private label can bypass the next load if every explicit
/// reference has that exact value in the destination register. Check all
/// references, including address expressions and indirect dispatch. Only
/// JP and JR preserve the complete input state on the taken edge.
fn jump_inputs<'a>(
    lines: &'a [Line],
    before: &[Option<Vec<Available<'a>>>],
) -> BTreeMap<&'a str, Vec<Available<'a>>> {
    let mut inputs = BTreeMap::<_, Vec<Available>>::new();
    for (line, state) in lines.iter().zip(before) {
        for name in label_operands(line) {
            let facts = match line {
                Line::Op(op, args)
                    if matches!(op.as_str(), "jp" | "jr")
                        && args.last().is_some_and(|target| target == name) =>
                {
                    state.as_deref().unwrap_or_default()
                }
                _ => &[],
            };
            inputs
                .entry(name)
                .and_modify(|all| all.retain(|f| facts.contains(f)))
                .or_insert_with(|| facts.to_vec());
        }
    }
    inputs
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    if lines.is_empty() {
        return vec![];
    }
    let edges = successors(lines);
    let mut before = vec![None; lines.len()];
    before[0] = Some(Vec::new());
    let mut queue = VecDeque::from([0]);
    while let Some(i) = queue.pop_front() {
        let mut state = before[i].clone().unwrap();
        transfer(&mut state, &lines[i], slots, options);
        for &next in &edges[i] {
            if let Some(old) = &mut before[next] {
                let n = old.len();
                old.retain(|v| state.contains(v));
                if old.len() == n {
                    continue;
                }
            } else {
                before[next] = Some(state.clone());
            }
            queue.push_back(next);
        }
    }
    let mut result = Vec::with_capacity(lines.len());
    let inputs = std::cell::OnceCell::new();
    for (line, input) in lines.iter().zip(&before) {
        if let (Some(input), Some(loaded)) = (input, fact(line, slots)) {
            if matches!(line,Line::Op(_,args) if args[0]==loaded.register) {
                if input.contains(&loaded) {
                    continue;
                }
                if reg8(loaded.register).is_some() && bytes(line).is_some_and(|n| n > 1) {
                    if let Some(prev) = input
                        .iter()
                        .find(|f| f.source == loaded.source && reg8(f.register).is_some())
                    {
                        result.push(Line::Op(
                            "ld".into(),
                            vec![loaded.register.into(), prev.register.into()],
                        ));
                        continue;
                    }
                }
                if let Some(Line::Label(name)) = result.last() {
                    let jumps = inputs.get_or_init(|| jump_inputs(lines, &before));
                    if jumps
                        .get(name.as_str())
                        .is_some_and(|s| s.contains(&loaded))
                    {
                        // Slide only the label. No extra branch, speculative
                        // read, or duplication of the fallthrough reload.
                        result.insert(result.len() - 1, line.clone());
                        continue;
                    }
                }
            }
        }
        result.push(line.clone());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reads(body: &str) -> usize {
        let lines: Vec<_> = body.lines().map(Line::parse).collect();
        let values = BTreeMap::new();
        let slots = Slots::new(&values, &BTreeSet::new(), &lines);
        apply(&lines, &slots, &MachineOptions::default())
            .iter()
            .filter(|l| matches!(l,Line::Op(op,args) if op=="ld" && args==&["a","(hl)"]))
            .count()
    }

    #[test]
    fn reuse_requires_every_path_to_preserve_address_and_contents() {
        for (between, count) in [
            ("inc b", 1),
            ("ld h,c", 2),
            ("ld (de),a", 2),
            ("call other", 2),
            ("ld a,7", 2),
            ("inc (hl)", 2),
        ] {
            assert_eq!(
                reads(&format!(
                    "ld a,(hl)\nor a\njr z,next\n{between}\nnext:\nld a,(hl)\nret"
                )),
                count,
                "{between}"
            );
        }
    }

    #[test]
    fn word_reads_need_disjoint_physical_bytes_in_the_same_address_space() {
        let values = BTreeMap::from([("word".into(), (0x1000, 2)), ("high".into(), (0x1001, 1))]);
        let options = MachineOptions {
            address_retention: true,
            global_sizes: BTreeMap::from([("__eb_obj_pair".into(), 4)]).into(),
            ..Default::default()
        };
        for (source, store, reuse) in [
            ("word", "high", false),
            ("word", "__eb_obj_pair", true),
            ("__eb_obj_pair", "word", true),
            ("__eb_obj_pair", "__eb_obj_pair+1", false),
            ("__eb_obj_pair+1", "__eb_obj_pair", true),
            ("__eb_obj_pair", "__eb_obj_pair+2", true),
            ("__eb_obj_pair", "__eb_obj_pair+4", false),
            ("__eb_obj_pair", "hl", false),
            ("__eb_obj_pair", "ix+2", false),
        ] {
            let load = format!("ld bc,({source})");
            let body = format!("{load}\nld ({store}),a\n{load}\nret");
            let lines: Vec<_> = body.lines().map(Line::parse).collect();
            let slots = Slots::with_options(&values, &BTreeSet::new(), &lines, &options);
            let result = apply(&lines, &slots, &options);
            assert_eq!(result.len(), lines.len() - usize::from(reuse), "{body}");
        }
    }

    #[test]
    fn only_disjoint_fields_with_an_unchanged_base_and_value_survive() {
        for (between, reuse) in [
            ("ld (ix-128),h", true),
            ("ld (ix+127),7", true),
            ("inc (ix-1)", true),
            ("dec (ix+1)", true),
            ("ld (ix),l", false),
            ("ld (ix-0),7", false),
            ("inc (ix+0)", false),
            ("ld ix,1234", false),
            ("pop ix", false),
            ("ld ixh,0", false),
            ("ld (hl),a", false),
            ("inc c", false),
            ("call helper", false),
            ("ld (ix+128),b", false),
        ] {
            let source = format!("ld c,(ix+0)\njr z,join\n{between}\njoin:\nld a,(ix+0)\nret");
            let lines: Vec<_> = source.lines().map(Line::parse).collect();
            let values = BTreeMap::new();
            let slots = Slots::new(&values, &BTreeSet::new(), &lines);
            let selected = apply(&lines, &slots, &MachineOptions::default());
            assert_eq!(
                selected[selected.len() - 2] == Line::parse("ld a,c"),
                reuse,
                "{between}"
            );
        }
    }

    #[test]
    fn bypass_requires_a_proof_at_every_reference_to_the_private_label() {
        for (extra, bypass) in [
            ("", true),
            ("jp c,__eb_label_join", true),
            ("inc hl\njr c,__eb_label_join", false),
            ("ld (bc),a\njr c,__eb_label_join", false),
            ("inc a\njp c,__eb_label_join", false),
            ("djnz __eb_label_join", false),
            ("ld de,__eb_label_join+1", false),
            (
                "jr c,mutate\njp (hl) ; cc8b targets: __eb_label_join\nmutate:",
                false,
            ),
        ] {
            let body = format!(
                "ld a,(hl)\nor a\njr z,__eb_label_join\n{extra}\ncall change\n\
                 __eb_label_join:\nld a,(hl)\nret"
            );
            let lines: Vec<_> = body.lines().map(Line::parse).collect();
            let values = BTreeMap::new();
            let slots = Slots::new(&values, &BTreeSet::new(), &lines);
            let result = apply(&lines, &slots, &MachineOptions::default());
            assert_eq!(
                result[result.len() - 2] == Line::parse("__eb_label_join:"),
                bypass,
                "{extra}"
            );
        }
    }
}
