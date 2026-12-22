//! Reuse a live HL instead of rebuilding a scaled address from scratch.
//!
//! Number word sums by the two captured register values, never by a slot
//! name or an instruction position. The normal forwarding transfer handles
//! alias invalidation and retains modular offsets for pair steps. No memory
//! operation outside a removable private load is deleted or reordered.
use super::*;

type Word = [Value; 2];

fn adds_to_hl(line: &Line) -> bool {
    matches!(line, Line::Op(op, args) if op == "add" && args.first().is_some_and(|r| r == "hl"))
}

fn reloads_hl(line: &Line) -> bool {
    matches!(line, Line::Op(op, args) if op == "ld"
        && matches!(args.as_slice(), [dst, src] if dst == "hl" && memory(src).is_some()))
}

/// Recognize HL += constant, including a relocatable object plus an offset.
fn displacement(lines: &[Line]) -> Option<(&str, KnownWord)> {
    let [Line::Op(load, args), Line::Op(add, sum), ..] = lines else {
        return None;
    };
    let [pair, value] = args.as_slice() else {
        return None;
    };
    if load != "ld"
        || !matches!(pair.as_str(), "bc" | "de")
        || register_mask(value) != 0
        || add != "add"
        || sum != &["hl", pair.as_str()]
    {
        return None;
    }
    Some((pair, KnownWord::parse(value)?))
}

/// After spill selection, several accesses to base[index + k] can each
/// save index on the stack. Keep the first effective address and add only
/// the difference between displacements. Work backwards so a later save
/// can disappear before examining its predecessor.
pub(super) fn chain_offsets(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !slots.retain_private {
        return None;
    }
    let mut facts = None;
    let mut edits = BTreeMap::new();
    for (start, line) in lines.iter().enumerate().rev() {
        if !matches!(line, Line::Op(op, args) if op == "push" && args == &["hl"]) {
            continue;
        }
        let Some((_, base)) = displacement(&lines[start + 1..]) else {
            continue;
        };
        let (live, effects) =
            facts.get_or_insert_with(|| instruction_liveness(lines, slots, options));
        let mut end = start + 3;
        while let Some(Line::Op(op, args)) = lines.get(end) {
            if !matches!(
                op.as_str(),
                "ld" | "inc" | "dec" | "add" | "sub" | "and" | "or" | "xor" | "cp"
            ) || args.iter().any(|a| matches!(a.as_str(), "sp" | "(sp)"))
                || effects[end].write.registers & register_mask("hl") != 0
                || bytes(&lines[end]).is_none()
            {
                break;
            }
            end += 1;
        }
        if !matches!(lines.get(end), Some(Line::Op(op, args)) if op == "pop" && args == &["hl"]) {
            continue;
        }
        let next = end + 1 + usize::from(matches!(edits.get(&(end + 1)), Some(None)));
        let Some((pair, target)) = displacement(&lines[next..]) else {
            continue;
        };
        let after = live[next + 1];
        if after.registers & register_mask(pair) != 0
            || after.flags & effects[next + 1].write.flags != 0
        {
            continue;
        }
        let delta = match (base, target) {
            (KnownWord::Number(a), KnownWord::Number(b)) => b.wrapping_sub(a),
            (KnownWord::Address(x, a), KnownWord::Address(y, b)) if x == y => b.wrapping_sub(a),
            _ => continue,
        };
        edits.insert(start, None);
        edits.insert(end, None);
        edits.insert(
            next,
            Some(Line::Op("ld".into(), vec![pair.into(), delta.to_string()])),
        );
    }
    if edits.is_empty() {
        return None;
    }
    let output: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(at, line)| edits.remove(&at).unwrap_or_else(|| Some(line.clone())))
        .collect();
    // Consecutive equal strides can use one load of the scratch pair.
    let output = forward(&output, slots);
    relative_ranges_valid(&output).then_some(output)
}

/// A counted store can walk either a pointer or a saved word index.
/// Move constants to the entry and carry the effective address in HL.
/// DJNZ executes the body at least once, including when B starts at zero.
fn store_loop(lines: &[Line], isolated: bool) -> Option<(usize, Vec<Line>)> {
    let [head @ Line::Label(label), tail @ ..] = lines else {
        return None;
    };
    let mut body = tail;
    if !label.starts_with("__eb_label_") {
        return None;
    }
    let is = |line: &Line, op: &str, args: &[&str]| matches!(line, Line::Op(name, operands) if name == op && operands == args);
    let constant = |line: &Line, register: &str| {
        matches!(line, Line::Op(op, args) if op == "ld" &&
            matches!(args.as_slice(), [r, n] if r == register && number(n).is_some()))
    };
    let displaced = is(body.first()?, "push", &["hl"]);
    let mut output = Vec::new();
    if displaced {
        if !isolated || displacement(&body[1..])?.0 != "de" {
            return None;
        }
        output.extend_from_slice(&body[1..3]);
        body = &body[3..];
    }
    if is(body.first()?, "xor", &["a"]) || constant(&body[0], "a") {
        output.push(body[0].clone());
        body = &body[1..];
    }
    let (store, tail) = body.split_first()?;
    // The store must not read the old displacement in DE. B may be
    // the data byte as well as the counter, so leave the store in place.
    if !matches!(store, Line::Op(op,args) if op == "ld" &&
        matches!(args.as_slice(), [dst, src] if dst == "(hl)" &&
            (matches!(src.as_str(), "a" | "b" | "c") || number(src).is_some())))
    {
        return None;
    }
    body = tail;
    if displaced {
        if !is(body.first()?, "pop", &["hl"]) {
            return None;
        }
        body = &body[1..];
    }
    // A is invariant even if its initializer precedes the matched loop.
    let stride = match body {
        [pair, ..] if constant(pair, "de") => 1,
        [lo, hi, ..] if constant(lo, "e") && (constant(hi, "d") || is(hi, "ld", &["d", "a"])) => 2,
        _ => return None,
    };
    let [advance, back, rest @ ..] = &body[stride..] else {
        return None;
    };
    if !is(advance, "add", &["hl", "de"]) || !is(back, "djnz", &[label]) {
        return None;
    }
    output.extend_from_slice(&body[..stride]);
    output.extend([head.clone(), store.clone(), advance.clone(), back.clone()]);
    Some((lines.len() - rest.len(), output))
}

pub(super) fn strided_stores(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !options.address_retention
        || !lines
            .iter()
            .any(|line| matches!(line, Line::Op(op, _) if op == "djnz"))
    {
        return None;
    }
    let mut facts = None;
    let mut out = Vec::new();
    let mut copied = 0;
    for (head, line) in lines.iter().enumerate() {
        let Line::Label(label) = line else { continue };
        let Some((length, patch)) = store_loop(&lines[head..], options.isolated_frame) else {
            continue;
        };
        let exit = head + length;
        if exit == lines.len() || !single_entry(lines, head, exit - 1, label) {
            continue;
        }
        let (live, effects) = facts.get_or_insert_with(|| {
            let slots = Slots::with_options(values, pinned, lines, options);
            instruction_liveness(lines, &slots, options)
        });
        // The final ADD uses the effective address instead of the index.
        // Consult the fallthrough edge alone for HL, which is live on the
        // backedge by construction.
        let first = &effects[exit];
        let required = first.read.registers | (live[exit].registers & !first.write.registers);
        if required & register_mask("hl") != 0 || live[exit - 1].flags != 0 {
            continue;
        }
        out.extend_from_slice(&lines[copied..head]);
        out.extend(patch);
        copied = exit;
    }
    if copied == 0 {
        return None;
    }
    out.extend_from_slice(&lines[copied..]);
    relative_ranges_valid(&out).then_some(out)
}

#[derive(Default)]
struct Sums {
    values: BTreeMap<(Word, Word), Word>,
    // Reuse the ordinary forwarding transfer without adopting any of its
    // suggested replacements. Liveness refers to the original instructions.
    scratch: Vec<Line>,
}

impl Sums {
    fn add(&mut self, state: &mut Registers, src: &str) {
        if let Some(KnownWord::Number(delta)) = KnownWord::from_pair(state, src) {
            state.advance_pair("hl", delta);
            return;
        }
        let inputs = (state.pair_values("hl"), state.pair_values(src));
        let sum = self
            .values
            .entry(inputs)
            .or_insert_with(|| [state.fresh(), state.fresh()]);
        for (id, value) in pair("hl").unwrap().into_iter().zip(sum.iter()) {
            state.bytes[id] = value.clone();
        }
    }

    fn step(&mut self, line: &Line, state: &mut Registers, slots: &Slots<'_>) {
        if let Line::Op(op, args) = line {
            if adds_to_hl(line) && args.len() == 2 && pair(&args[1]).is_some() {
                self.add(state, &args[1]);
                return;
            }
            // A conditional exit preserves register values on fallthrough.
            // Every entry label starts a new set of value identities.
            if matches!(op.as_str(), "jp" | "jr") && args.len() == 2 {
                return;
            }
        } else {
            self.values.clear();
        }
        self.scratch.clear();
        forward_into(
            std::slice::from_ref(line),
            slots,
            state,
            false,
            &mut self.scratch,
        );
    }
}

/// A sequence of disposable writes to HL. Intervening instructions stay
/// in place and must neither consume HL nor observe a discarded flag.
struct Window {
    initial: Word,
    writes: Vec<usize>,
}

impl Window {
    fn replacement(&self, lines: &[Line], state: &Registers) -> Option<Vec<Line>> {
        // A cursor saved before a field test may still be in HL with a
        // small displacement on fallthrough. The private reload and any
        // following steps can then be priced as a single net adjustment.
        if !self
            .writes
            .iter()
            .any(|&at| adds_to_hl(&lines[at]) || reloads_hl(&lines[at]))
        {
            return None;
        }
        let result = state.pair_values("hl");
        let delta = if self.initial == result {
            0
        } else {
            let (base, from) = state.addresses.get(&self.initial)?;
            let (other, to) = state.addresses.get(&result)?;
            if base != other {
                return None;
            }
            to.wrapping_sub(*from) as i16
        };
        let count = usize::from(delta.unsigned_abs());
        let mut size = 0;
        let mut clocks = 0;
        for &at in &self.writes {
            size += bytes(&lines[at])?;
            clocks += timing::fixed(&lines[at])?;
        }
        let op = if delta < 0 { "dec" } else { "inc" };
        let step = Line::Op(op.into(), vec!["hl".into()]);
        if count * bytes(&step)? >= size || count as u32 * timing::fixed(&step)? >= clocks {
            return None;
        }
        Some(vec![step; count])
    }
}

fn disposable(line: &Line, effect: &InstructionEffects, live: CombineLive) -> bool {
    let hl = register_mask("hl");
    matches!(line, Line::Op(op, _) if matches!(op.as_str(), "ld" | "add" | "inc" | "dec"))
        && effect.removable
        && effect.write.registers & hl != 0
        && effect.write.registers & !hl == 0
        && effect.write.flags & live.flags == 0
}

fn boundary(line: &Line, effect: &InstructionEffects) -> bool {
    let Line::Op(op, _) = line else { return true };
    matches!(op.as_str(), "call" | "jp" | "jr" | "djnz" | "ret" | "halt")
        || (effect.read.registers | effect.write.registers) & register_mask("hl") != 0
}

pub(super) fn apply(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    // A private reload can reuse a saved pair even without an ADD.
    // As for all other writes, disposable() requires a removable access.
    let repeated_add = lines
        .iter()
        .filter(|line| adds_to_hl(line))
        .nth(1)
        .is_some();
    let private_reload = |line: &Line| reloads_hl(line) && slot_access(line, slots).is_some();
    if !repeated_add && !lines.iter().any(private_reload) {
        return None;
    }
    let (live, effects) = instruction_liveness(lines, slots, options);
    let mut state = Registers::new();
    state.address_retention = true;
    let mut sums = Sums::default();
    let mut window: Option<Window> = None;
    let mut output = Vec::new();
    let mut copied = 0;
    for (at, (line, effect)) in lines.iter().zip(effects).enumerate() {
        if disposable(line, &effect, live[at]) {
            let pending = window.get_or_insert_with(|| Window {
                initial: state.pair_values("hl"),
                writes: Vec::new(),
            });
            pending.writes.push(at);
        } else if boundary(line, &effect) {
            if let Some(pending) = window.take() {
                if let Some(steps) = pending.replacement(lines, &state) {
                    // Keep all intervening operations, including setup of
                    // other registers that might be live after this window.
                    for index in pending.writes {
                        output.extend_from_slice(&lines[copied..index]);
                        copied = index + 1;
                    }
                    output.extend(steps);
                }
            }
        }
        sums.step(line, &mut state, slots);
    }
    if copied == 0 {
        return None;
    }
    output.extend_from_slice(&lines[copied..]);
    Some(output)
}

/// Carry a zero-extended byte index through a loop in BC or DE. The
/// preheader still copies A and clears the high byte. The latch steps the
/// low byte directly, then copies it into A for the original bound test.
/// INC/DEC on either byte has identical flags, including on wraparound.
pub(super) fn carry_index(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !options.address_retention {
        return None;
    }
    let mut facts = None;
    let mut out = None;
    let mut copied = 0;
    for (head, start) in lines.windows(5).enumerate() {
        let [Line::Label(label), base, low, high, sum] = start else {
            continue;
        };
        if head < copied || !label.starts_with("__eb_label_") || !adds_to_hl(sum) {
            continue;
        }
        let (lo, hi) = match sum {
            Line::Op(_, args) if args == &["hl", "de"] => ("e", "d"),
            Line::Op(_, args) if args == &["hl", "bc"] => ("c", "b"),
            _ => continue,
        };
        if !matches!(base, Line::Op(op, args) if op == "ld" &&
            matches!(args.as_slice(), [r, addr] if r == "hl" && KnownWord::parse(addr).is_some()))
            || !matches!(low, Line::Op(op, args) if op == "ld" && args == &[lo, "a"])
            || !matches!(high, Line::Op(op, args) if op == "ld" && args == &[hi, "0"])
        {
            continue;
        }
        let Some(back) = (head + 8..lines.len()).find(|&at| {
            matches!(&lines[at], Line::Op(op, args) if matches!(op.as_str(), "jr" | "jp")
                && args.len() == 2 && args[1] == *label)
        }) else {
            continue;
        };
        let [load, Line::Op(step, reg), test] = &lines[back - 3..back] else {
            continue;
        };
        if !matches!(load, Line::Op(op, args) if op == "ld" && args == &["a", lo])
            || !matches!(step.as_str(), "inc" | "dec")
            || reg != &["a"]
            || !matches!(test, Line::Op(op, args) if op == "cp" &&
                matches!(args.as_slice(), [n] if number(n).is_some()))
        {
            continue;
        }
        let (live, effects) = facts.get_or_insert_with(|| {
            instruction_liveness(
                lines,
                &Slots::with_options(values, pinned, lines, options),
                options,
            )
        });
        // The old low byte remains in the pair on the original exit. D or
        // B must still be zero at the backedge, even after a nested call.
        if live[back].registers & register_mask(lo) != 0
            || effects[head + 5..back]
                .iter()
                .any(|e| e.write.registers & register_mask(hi) != 0)
            || !single_entry(lines, head, back, label)
        {
            continue;
        }
        let result = out.get_or_insert_with(|| lines.to_vec());
        result[head..head + 4].rotate_left(2);
        result[back - 3] = Line::Op(step.clone(), vec![lo.into()]);
        result[back - 2] = load.clone();
        copied = back + 1;
    }
    out.filter(|result| relative_ranges_valid(result))
}

/// Every path through the latch must have executed the extension. Include
/// dispatch tables and address operands, not just direct jumps.
pub(super) fn single_entry(lines: &[Line], head: usize, back: usize, label: &str) -> bool {
    let mut interior = BTreeSet::new();
    for line in &lines[head + 1..back] {
        if let Line::Label(name) = line {
            if !name.starts_with("__eb_label_") {
                return false;
            }
            interior.insert(name.as_str());
        }
    }
    lines.iter().enumerate().all(|(at, line)| {
        label_operands(line).all(|name| {
            if name == label {
                at == back
            } else {
                (head..back).contains(&at) || !interior.contains(name)
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chained_offsets_require_a_balanced_path_common_base_and_dead_effects() {
        let rewrite = |source: &str| {
            let lines: Vec<_> = source.lines().map(Line::parse).collect();
            let options = MachineOptions {
                address_retention: true,
                isolated_frame: true,
                ..Default::default()
            };
            let values = BTreeMap::new();
            let slots = Slots::with_options(&values, &BTreeSet::new(), &lines, &options);
            chain_offsets(&lines, &slots, &options)
        };
        let body = "push hl\nld de,arr\nadd hl,de\nld a,(hl)\npop hl\nld bc,arr+32\nadd hl,bc\nret";
        assert!(rewrite(body).is_some());
        for changed in [
            body.replace("arr+32", "other+32"),
            body.replace("pop hl", "pop ix"),
            body.replace("ret", "ret c\nret"),
            body.replace("ret", "ld a,c\nret"),
            body.replace("ret", "push af\npop bc\nret"),
        ] {
            assert!(rewrite(&changed).is_none(), "{changed}");
        }
        for barrier in [
            "join:",
            "inc l",
            "ld h,(hl)",
            "call side",
            "ld (addr),sp",
            "push af",
            "ret z",
        ] {
            assert!(
                rewrite(&body.replace("pop hl", &format!("{barrier}\npop hl"))).is_none(),
                "{barrier}"
            );
        }
    }

    fn reuse(source: &str) -> Option<Vec<Line>> {
        let lines: Vec<_> = source.lines().map(Line::parse).collect();
        let values = BTreeMap::from([
            ("cursor".to_owned(), (0x200, 2)),
            ("alias".to_owned(), (0x201, 1)),
        ]);
        let options = MachineOptions {
            address_retention: true,
            ..Default::default()
        };
        let slots = Slots::with_options(&values, &BTreeSet::new(), &lines, &options);
        apply(&lines, &slots, &options)
    }

    #[test]
    fn private_cursor_steps_from_the_tested_field_on_fallthrough() {
        let prefix = "ld (cursor),hl\ninc hl\nld a,(hl)\nor a\njr nz,done\n";
        let suffix = "ld b,(hl)\ndone:\nret\n";
        for (adjustment, expected) in [
            ("inc hl\ninc hl\n", "inc hl\n"),
            ("inc hl\n", ""),
            ("", "dec hl\n"),
        ] {
            let source = format!("{prefix}ld hl,(cursor)\n{adjustment}{suffix}");
            let result = format!("{prefix}{expected}{suffix}");
            assert_eq!(
                reuse(&source).unwrap(),
                result.lines().map(Line::parse).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn cursor_reuse_rejects_aliases_new_entries_clobbers_and_costly_steps() {
        for barrier in [
            "ld (cursor),a",
            "ld (alias),a",
            "ld (513),a",
            "ld (de),a",
            "ld (ix+1),b",
            "ld h,(hl)",
            "call other",
            "another_entry:",
            "inc hl\ninc hl\nld c,(hl)",
        ] {
            let source = format!(
                "ld (cursor),hl\ninc hl\nld a,(hl)\n{barrier}\nld hl,(cursor)\nld b,(hl)\nret"
            );
            assert!(reuse(&source).is_none(), "{source}");
        }
    }
}
