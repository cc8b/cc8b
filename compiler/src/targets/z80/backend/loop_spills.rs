//! Split a spill around the guarded body of a counted record walk.
//!
//! At the header A holds the counter and HL the cursor. A bit test through
//! HL or a byte test in a spare register leaves both intact. Only the body
//! needs to save them to the frame and reload them at the latch. The body
//! may call other functions, change either slot or leave the loop early.
//! With a private, read-only index we can also bias its saved value so
//! that the final increment sets Z. Observable uses keep the C index.
use super::*;

fn stride_pair<'a>(stride: &'a Line, advance: &Line) -> Option<&'a str> {
    let [pair, constant] = operands(stride, "ld")? else {
        return None;
    };
    (matches!(pair.as_str(), "bc" | "de")
        && number(constant).is_some()
        && operands(advance, "add")? == ["hl", pair.as_str()])
    .then_some(pair)
}

/// An unsigned >= exit can move to the latch only if the first test passes.
fn nonempty_range(seed: &Line, compare: &Line) -> Option<std::ops::Range<u8>> {
    let initial = match seed {
        Line::Op(op, args) if op == "xor" && args == &["a"] => 0,
        _ => {
            let [a, n] = operands(seed, "ld")? else {
                return None;
            };
            if a != "a" {
                return None;
            }
            number(n)?
        }
    };
    let [n] = operands(compare, "cp")? else {
        return None;
    };
    let limit = u8::try_from(number(n)?).ok()?;
    let initial = u8::try_from(initial).ok()?;
    (initial < limit).then_some(initial..limit)
}

struct Rotation {
    seed: Line,
    body: Vec<Line>,
    tail: Vec<Line>,
}

/// Keep the original memory read. The caller checks that neither A nor
/// any of the old test flags can reach a use on either successor.
fn bit_test(test: &Line, condition: &str) -> Option<(u32, &'static str)> {
    match (test, condition) {
        (Line::Op(op, args), "c" | "nc") if args.is_empty() => {
            let bit = match op.as_str() {
                "rrca" => 0,
                "rlca" => 7,
                _ => return None,
            };
            Some((bit, if condition == "c" { "nz" } else { "z" }))
        }
        (_, "z" | "nz") => {
            let [mask] = operands(test, "and")? else {
                return None;
            };
            let mask = u8::try_from(number(mask)?).ok()?;
            mask.is_power_of_two().then_some((
                mask.trailing_zeros(),
                if condition == "z" { "z" } else { "nz" },
            ))
        }
        _ => None,
    }
}

/// Branch on the same single memory read while keeping the counter in A.
/// Only the branch outcome is equivalent. Neither successor may observe
/// the previous accumulator or flags, and the stride must survive a skip.
fn guard(
    test: &Line,
    condition: &str,
    live: &CombineLive,
    stride: &str,
) -> Option<(Vec<Line>, String)> {
    if live.flags != 0 || live.registers & register_mask("a") != 0 {
        return None;
    }
    if let Some((bit, when)) = bit_test(test, condition) {
        return Some((
            vec![Line::Op("bit".into(), vec![bit.to_string(), "(hl)".into()])],
            when.into(),
        ));
    }
    if !matches!(condition, "z" | "nz") {
        return None;
    }
    let reserved = live.registers | register_mask(stride);
    let tmp = ["b", "c", "d", "e"]
        .into_iter()
        .find(|r| reserved & register_mask(r) == 0)?;
    let mut out = vec![Line::Op("ld".into(), vec![tmp.into(), "(hl)".into()])];
    // DEC tests for one. INC followed by DEC tests for zero even for 255.
    if matches!(operands(test, "or"), Some([a]) if a == "a") {
        out.push(Line::Op("inc".into(), vec![tmp.into()]));
    } else if operands(test, "dec")? != ["a"] {
        return None;
    }
    out.push(Line::Op("dec".into(), vec![tmp.into()]));
    Some((out, condition.into()))
}

struct Scan<'a> {
    lines: &'a [Line],
    slots: &'a Slots<'a>,
    labels: BTreeMap<&'a str, usize>,
    references: BTreeMap<&'a str, usize>,
    live: Vec<CombineLive>,
    slot_live: Vec<Vec<u64>>,
    edges: Vec<Vec<usize>>,
    options: &'a MachineOptions,
}

impl Scan<'_> {
    fn spill(
        &self,
        store: &Line,
        load: &Line,
        register: &str,
        exits: &[usize],
    ) -> Option<std::ops::Range<usize>> {
        let a = slot_access(store, self.slots)?;
        let b = slot_access(load, self.slots)?;
        (a.write
            && !b.write
            && a.register == register
            && b.register == register
            && a.at == b.at
            && !self.slots.pinned(a.at, a.width)
            && !live_after(a, exits, &self.slot_live, self.slots))
        .then_some(a.at..a.at + a.width)
    }

    fn step_label(&self, header: &str) -> Option<String> {
        let name = format!("{header}_advance");
        (!self.labels.contains_key(name.as_str()) && !self.references.contains_key(name.as_str()))
            .then_some(name)
    }

    /// Short-circuit guards can share a 'continue' block with the active
    /// path. Only the guard can skip the reloads. Follow its empty forward
    /// blocks to the actual latch, leaving all other predecessors intact.
    fn latch(&self, target: &str, guard: usize) -> Option<usize> {
        let mut at = *self.labels.get(target)?;
        if at <= guard {
            return None;
        }
        loop {
            let next = self.lines.get(at + 1)?;
            if matches!(next, Line::Label(_)) {
                at += 1;
                continue;
            }
            let Some([label]) = jump(next) else {
                return Some(at);
            };
            let to = *self.labels.get(label.as_str())?;
            if to <= at {
                return None;
            }
            at = to;
        }
    }

    /// Count only branches from the guard and its body. A second entry,
    /// including a label used as data, could bring in an unbiased index.
    /// No side exit may expose the changed slot or pass flags to an
    /// unknown routine. External jumps to known C functions take no flags.
    fn closed_counter(&self, body: &std::ops::Range<usize>, counter: SlotAccess<'_>) -> bool {
        let region = body.start..=body.end; // Include the latch label.
        let mut internal = BTreeMap::<&str, usize>::new();
        for at in body.start - 1..body.end {
            let line = &self.lines[at];
            if let Some(target) = jump(line)
                .or_else(|| operands(line, "djnz"))
                .and_then(|args| args.last())
            {
                if !self.labels.contains_key(target.as_str())
                    && !self.options.calls.contains_key(target)
                {
                    return false;
                }
                *internal.entry(target).or_default() += 1;
            }
            for &to in &self.edges[at] {
                if !region.contains(&to) && live_after(counter, &[to], &self.slot_live, self.slots)
                {
                    return false;
                }
            }
        }
        self.lines[region].iter().all(|line| match line {
            Line::Label(name) => {
                name.starts_with("__eb_label_")
                    && internal.get(name.as_str()) == self.references.get(name.as_str())
            }
            _ => true,
        })
    }

    /// Restoring an index on an exit costs one ADD per hit, even when
    /// argument allocation schedules other copies after the index load.
    /// Stop at the first possible transfer. A local jump can rejoin the
    /// walk, and a conditional return can still take the backedge.
    fn exits_after_copies(&self, remaining: std::ops::Range<usize>) -> bool {
        for at in remaining {
            match &self.lines[at] {
                Line::Op(op, args) if op == "ld" && args.len() == 2 => continue,
                Line::Op(op, args) if op == "ret" => return args.is_empty(),
                Line::Op(op, args) if op == "jp" => {
                    return args.len() == 1
                        && self.options.calls.contains_key(&args[0])
                        && self.edges[at].is_empty();
                }
                _ => return false,
            }
        }
        false
    }

    /// Store i - end in a private byte. Fold the inverse adjustment
    /// into each constant offset, or recover i just before returning it.
    /// Reject writes, overlapping word reads and flag-sensitive users.
    fn biased_body(
        &self,
        body: std::ops::Range<usize>,
        counter: SlotAccess<'_>,
        limit: u8,
    ) -> Option<Vec<Line>> {
        if !self.closed_counter(&body, counter) {
            return None;
        }
        let mut result = Vec::new();
        let mut it = body;
        while let Some(at) = it.next() {
            let line = &self.lines[at];
            result.push(line.clone());
            let Some(access) = slot_access(line, self.slots) else {
                continue;
            };
            if !(access.at..access.at + access.width).contains(&counter.at) {
                continue;
            }
            if access.write || access.register != "a" {
                return None;
            }
            let offset = match &self.lines[at + 1] {
                Line::Op(op, args) if op == "add" && matches!(&args[..], [a, _] if a == "a") => {
                    let add = it.next()?;
                    if self.live[add].flags != 0 {
                        return None;
                    }
                    u8::try_from(number(&args[1])?).ok()?
                }
                _ if self.live[at].flags == 0 && self.exits_after_copies(it.clone()) => 0,
                _ => return None,
            };
            result.push(Line::Op(
                "add".into(),
                vec!["a".into(), offset.wrapping_add(limit).to_string()],
            ));
        }
        Some(result)
    }

    /// On the kth iteration the biased byte is start + k - end modulo
    /// 256. The trip count is in 1..=255, so only the final INC sets Z.
    /// Otherwise retain the ordinary index and compare on the backedge.
    fn rotate(
        &self,
        seed: &Line,
        compare: &Line,
        back: &Line,
        body: std::ops::Range<usize>,
        save_index: &Line,
        exit: Option<usize>,
    ) -> Option<Rotation> {
        let range = nonempty_range(seed, compare)?;
        let Line::Op(branch, target) = back else {
            return None;
        };
        let repeat =
            |condition: &str| Line::Op(branch.clone(), vec![condition.into(), target[0].clone()]);
        let dead = exit.map_or_else(
            || named_registers(&self.options.return_registers) & register_mask("a") == 0,
            |at| self.live[at].flags == 0 && self.live[at].registers & register_mask("a") == 0,
        );
        if dead {
            let counter = slot_access(save_index, self.slots)?;
            if let Some(body) = self.biased_body(body.clone(), counter, range.end) {
                return Some(Rotation {
                    seed: Line::Op(
                        "ld".into(),
                        vec!["a".into(), range.start.wrapping_sub(range.end).to_string()],
                    ),
                    body,
                    tail: vec![repeat("nz")],
                });
            }
        }
        Some(Rotation {
            seed: seed.clone(),
            body: self.lines[body].to_vec(),
            tail: vec![compare.clone(), repeat("c")],
        })
    }

    fn post_increment(&self, head: usize) -> Option<(std::ops::Range<usize>, Vec<Line>)> {
        // A store at the join and identical stores on both incoming
        // edges establish the same index. In the latter form, the latch
        // increments A *before* advancing HL. CP kills the changed flags.
        let [Line::Label(header), next, ..] = &self.lines[head..] else {
            return None;
        };
        let split = operands(next, "cp").is_some();
        let save_index = if split {
            &self.lines[head.checked_sub(1)?]
        } else {
            next
        };
        let compare_at = head + 1 + usize::from(!split);
        let [compare, exit, load, test, skip, body @ ..] = &self.lines[compare_at..] else {
            return None;
        };
        let first = self.lines.len() - body.len();
        // There must be exactly one backedge, and no address use or other
        // direct or indirect entry that could supply a different HL.
        if self.references.get(header.as_str()) != Some(&1)
            || operands(load, "ld")? != ["a", "(hl)"]
            || !matches!(operands(compare, "cp")?, [n] if number(n).is_some())
        {
            return None;
        }
        let [exit_condition, done] = jump(exit)? else {
            return None;
        };
        let [condition, restore] = jump(skip)? else {
            return None;
        };
        let done = *self.labels.get(done.as_str())?;
        let latch = self.latch(restore, first - 1)?;
        // A preceding pass may already carry the cursor through the body
        // in HL. In that case only the index needs a shorter live range.
        let restore_label = &self.lines[latch];
        let (cursor, stride, advance, reload_index, count, tail) =
            match (split, &self.lines[latch + 1..]) {
                (true, [reload, count, save, stride, advance, tail @ ..]) if save == save_index => {
                    (None, stride, advance, reload, count, tail)
                }
                (false, [stride, advance, reload, count, tail @ ..])
                    if stride_pair(stride, advance).is_some() =>
                {
                    (None, stride, advance, reload, count, tail)
                }
                (false, [load, stride, advance, save, reload, count, tail @ ..]) => {
                    (Some((load, save)), stride, advance, reload, count, tail)
                }
                _ => return None,
            };
        let [back, rest @ ..] = tail else {
            return None;
        };
        let end = self.lines.len() - rest.len();
        if done < end
            || jump(back)? != [header.as_str()]
            || !matches!(count, Line::Op(op, args)
            if matches!(op.as_str(), "inc" | "dec") && args == &["a"])
        {
            return None;
        }
        // Move the reload of A before the stride calculation. Neither the
        // constant load nor ADD HL,rr consumes A or a prior flag.
        let pair = stride_pair(stride, advance)?;
        let (test, when) = guard(test, condition, &self.live[first - 1], pair)?;
        let index = self.spill(save_index, reload_index, "a", &[done])?;
        let start = head.checked_sub(1 + usize::from(cursor.is_some()))?;
        if let Some((reload, save)) = cursor {
            // The initial store and latch store must establish the same
            // RAM/HL equality, independent of the byte holding the index.
            let pointer = self.spill(save, reload, "hl", &[done])?;
            if pointer.contains(&index.start) || self.lines[start] != *save {
                return None;
            }
        }
        // Shared initialization can issue several stores of the same
        // accumulator. Keep those stores and their original producer.
        let seed = if split {
            self.lines[..start].iter().rev().find(|line| {
                !matches!(operands(line, "ld"), Some([dst, src]) if memory(dst).is_some() && src == "a")
            })?
        } else {
            &self.lines[head - 1]
        };
        if !(matches!(operands(seed, "xor"), Some([a]) if a == "a")
            || matches!(operands(seed, "ld"), Some([a,n]) if a == "a" && number(n).is_some()))
        {
            return None;
        }
        let step = self.step_label(header)?;
        let Line::Op(branch, _) = skip else {
            return None;
        };
        // The fallthrough from the new latch must be the old exit. Use
        // the saved branch bytes to carry a constant stride across skips,
        // but never overwrite a live incoming value of the pair.
        let repeat = if done == end
            && operands(count, "inc").is_some()
            && exit_condition == "nc"
            && self.live[head].registers & register_mask(pair) == 0
        {
            self.rotate(seed, compare, back, first..latch, save_index, Some(done))
        } else {
            None
        };
        let mut out = Vec::new();
        if let Some(rotation) = &repeat {
            out.push(rotation.seed.clone());
            out.extend([stride.clone(), Line::Label(header.clone())]);
        } else {
            out.extend([
                seed.clone(),
                Line::Label(header.clone()),
                compare.clone(),
                exit.clone(),
            ]);
        }
        out.extend(test);
        out.push(Line::Op(branch.clone(), vec![when, step.clone()]));
        if let Some((_, save)) = cursor {
            out.push(save.clone());
        }
        out.push(save_index.clone());
        out.extend_from_slice(
            repeat
                .as_ref()
                .map_or(&self.lines[first..latch], |r| &r.body),
        );
        out.push(restore_label.clone());
        if let Some((reload, _)) = cursor {
            out.push(reload.clone());
        }
        out.push(reload_index.clone());
        if let Some(repeat) = repeat {
            out.extend([
                stride.clone(),
                Line::Label(step),
                advance.clone(),
                count.clone(),
            ]);
            out.extend(repeat.tail);
        } else {
            out.extend([
                Line::Label(step),
                stride.clone(),
                advance.clone(),
                count.clone(),
                back.clone(),
            ]);
        }
        Some((start..end, out))
    }

    /// A scan that advances before testing can carry the stride across
    /// skipped records too. Rotate only into a return or the original
    /// fallthrough block, with neither private spill live on that edge.
    fn pre_increment(&self, head: usize) -> Option<(std::ops::Range<usize>, Vec<Line>)> {
        let start = head.checked_sub(4)?;
        let [seed, save_index, base, initial_ptr] = self.lines.get(start..head)? else {
            return None;
        };
        let [Line::Label(header), compare, exit, reload_ptr, stride, advance, save_ptr, load, test, skip] =
            self.lines.get(head..head + 10)?
        else {
            return None;
        };
        if self.references.get(header.as_str()) != Some(&1)
            || !matches!(operands(base, "ld")?, [r,n] if r == "hl" && KnownWord::parse(n).is_some())
            || initial_ptr != save_ptr
            || operands(load, "ld")? != ["a", "(hl)"]
        {
            return None;
        }
        // We reload both pairs even on the final active iteration. Neither
        // may contribute to a return value. A and the final CP are unchanged.
        let pair = stride_pair(stride, advance)?;
        let pairs = register_mask("hl") | register_mask(pair);
        if self.live[head].registers & pairs != 0 {
            return None;
        }
        let [when, restore] = jump(skip)? else {
            return None;
        };
        let latch = self.latch(restore, head + 9)?;
        let [restore_label, reload_index, count, store, back] = self.lines.get(latch..latch + 5)?
        else {
            return None;
        };
        if operands(count, "inc")? != ["a"]
            || store != save_index
            || jump(back)? != [header.as_str()]
        {
            return None;
        }
        let done = if operands(exit, "ret").is_some_and(|args| args == ["nc"]) {
            None
        } else {
            let [cc, target] = jump(exit)? else {
                return None;
            };
            let at = *self.labels.get(target.as_str())?;
            if cc != "nc" || at != latch + 5 {
                return None;
            }
            Some(at)
        };
        let index = self.spill(save_index, reload_index, "a", done.as_slice())?;
        let pointer = self.spill(save_ptr, reload_ptr, "hl", done.as_slice())?;
        if pointer.contains(&index.start) {
            return None;
        }

        let (test, when) = guard(test, when, &self.live[head + 9], pair)?;
        let Line::Op(branch, _) = skip else {
            return None;
        };
        let repeat = self.rotate(seed, compare, back, head + 10..latch, save_index, done)?;
        let step = self.step_label(header)?;
        let mut out = vec![
            repeat.seed,
            base.clone(),
            stride.clone(),
            Line::Label(header.clone()),
            advance.clone(),
        ];
        out.extend(test);
        out.extend([
            Line::Op(branch.clone(), vec![when, step.clone()]),
            save_ptr.clone(),
            save_index.clone(),
        ]);
        out.extend(repeat.body);
        out.extend([
            restore_label.clone(),
            reload_ptr.clone(),
            reload_index.clone(),
            stride.clone(),
            Line::Label(step),
            count.clone(),
        ]);
        out.extend(repeat.tail);
        if done.is_none() {
            out.push(Line::Op("ret".into(), vec![]));
        }
        Some((start..latch + 5, out))
    }
}

pub(super) fn apply(
    lines: &[Line],
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<Vec<Line>> {
    if !options.spill_promotion
        || !options.address_retention
        || !options.isolated_frame
        || !lines.windows(3).any(|w| {
            matches!(w[0], Line::Label(_))
                && (operands(&w[1], "cp").is_some() || operands(&w[2], "cp").is_some())
        })
    {
        return None;
    }
    let slots = Slots::with_options(values, pinned, lines, options);
    let mut labels = BTreeMap::new();
    let mut references = BTreeMap::new();
    for (at, line) in lines.iter().enumerate() {
        if let Line::Label(name) = line {
            labels.insert(name.as_str(), at);
        }
        for label in label_operands(line) {
            *references.entry(label).or_default() += 1;
        }
    }
    let accesses: Vec<_> = lines.iter().map(|line| slot_access(line, &slots)).collect();
    let edges = successors(lines);
    let scan = Scan {
        lines,
        slots: &slots,
        labels,
        references,
        live: combine_liveness(lines, &slots, options),
        slot_live: slot_liveness(&accesses, &edges, &slots)?,
        edges,
        options,
    };
    let mut out = Vec::new();
    let mut copied = 0;
    for head in 2..lines.len() {
        if head - 2 < copied || !matches!(lines[head], Line::Label(_)) {
            continue;
        }
        if let Some((range, replacement)) = scan
            .post_increment(head)
            .or_else(|| scan.pre_increment(head))
        {
            if range.start < copied {
                continue;
            }
            out.extend_from_slice(&lines[copied..range.start]);
            out.extend(replacement);
            copied = range.end;
        }
    }
    if copied == 0 {
        return None;
    }
    out.extend_from_slice(&lines[copied..]);
    let size = |code: &[Line]| code.iter().map(bytes).sum::<Option<usize>>();
    // Price the split *after* allocation. Without a cursor spill the
    // extra stride load can cost more than the branch it replaces, until
    // the index fits in a preserved byte on the taken path.
    let slots = Slots::with_options(values, pinned, &out, options);
    let promoted = promote::apply(&out, &slots, options);
    let limit = size(lines)?;
    if size(&promoted)? < limit && relative_ranges_valid(&promoted) {
        return Some(promoted);
    }
    (size(&out)? < limit && relative_ranges_valid(&out)).then_some(out)
}
