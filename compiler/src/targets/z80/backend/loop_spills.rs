//! Split a spill around the guarded body of a counted record walk.
//!
//! At the header A holds the counter and HL the cursor. A bit test through
//! HL or a byte test in a spare register leaves both intact. Only the body
//! needs to save them to the frame and reload them at the latch. The body
//! may call other functions, change either slot or leave the loop early.
//! All its entries from the guard see exactly the original frame contents.
use super::*;

fn operands<'a>(line: &'a Line, op: &str) -> Option<&'a [String]> {
    match line {
        Line::Op(name, args) if name == op => Some(args),
        _ => None,
    }
}

fn jump(line: &Line) -> Option<&[String]> {
    operands(line, "jr").or_else(|| operands(line, "jp"))
}

fn stride_pair<'a>(stride: &'a Line, advance: &Line) -> Option<&'a str> {
    let [pair, constant] = operands(stride, "ld")? else {
        return None;
    };
    (matches!(pair.as_str(), "bc" | "de")
        && number(constant).is_some()
        && operands(advance, "add")? == ["hl", pair.as_str()])
    .then_some(pair)
}

/// The caller has verified an unsigned >= exit. With a proven nonempty
/// loop, CP can move to the latch and its carry controls the backedge.
fn nonempty_backedge(seed: &Line, compare: &Line, back: &Line) -> Option<Line> {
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
    let limit = number(n)?;
    let Line::Op(branch, target) = back else {
        return None;
    };
    (initial < limit && limit <= 255)
        .then(|| Line::Op(branch.clone(), vec!["c".into(), target[0].clone()]))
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

struct Scan<'a> {
    lines: &'a [Line],
    slots: &'a Slots<'a>,
    labels: BTreeMap<&'a str, usize>,
    references: BTreeMap<&'a str, usize>,
    live: Vec<CombineLive>,
    slot_live: Vec<Vec<u64>>,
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

    fn post_increment(&self, head: usize) -> Option<(std::ops::Range<usize>, Vec<Line>)> {
        let [Line::Label(header), save_index, compare, exit, load, test, skip] =
            self.lines.get(head..head + 7)?
        else {
            return None;
        };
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
        let latch = *self.labels.get(restore.as_str())?;
        let (bit, when) = bit_test(test, condition)?;
        let live = &self.live[head + 6];
        if live.flags != 0 || live.registers & register_mask("a") != 0 || latch <= head + 6 {
            return None;
        }
        let [restore_label, reload_ptr, stride, advance, save_ptr, reload_index, count, back] =
            self.lines.get(latch..latch + 8)?
        else {
            return None;
        };
        let end = latch + 8;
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
        let index = self.spill(save_index, reload_index, "a", &[done])?;
        let pointer = self.spill(save_ptr, reload_ptr, "hl", &[done])?;
        if pointer.contains(&index.start) {
            return None;
        }
        // The initial pointer store and the latch store establish identical
        // RAM/HL equalities. Only a constant counter seed may intervene.
        let start = head.checked_sub(2)?;
        let seed = &self.lines[start + 1];
        if self.lines[start] != *save_ptr
            || !(matches!(operands(seed, "xor"), Some([a]) if a == "a")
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
            && exit_condition == "nc"
            && self.live[head].registers & register_mask(pair) == 0
        {
            nonempty_backedge(seed, compare, back)
        } else {
            None
        };
        let mut out = vec![seed.clone()];
        if repeat.is_some() {
            out.extend([stride.clone(), Line::Label(header.clone())]);
        } else {
            out.extend([Line::Label(header.clone()), compare.clone(), exit.clone()]);
        }
        out.extend([
            Line::Op("bit".into(), vec![bit.to_string(), "(hl)".into()]),
            Line::Op(branch.clone(), vec![when.into(), step.clone()]),
            save_ptr.clone(),
            save_index.clone(),
        ]);
        out.extend_from_slice(&self.lines[head + 7..latch]);
        out.extend([
            restore_label.clone(),
            reload_ptr.clone(),
            reload_index.clone(),
        ]);
        if let Some(repeat) = repeat {
            out.extend([
                stride.clone(),
                Line::Label(step),
                advance.clone(),
                count.clone(),
                compare.clone(),
                repeat,
            ]);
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
    /// skipped records too. The rotated exit here goes directly to RET.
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
            || operands(exit, "ret")? != ["nc"]
            || operands(load, "ld")? != ["a", "(hl)"]
        {
            return None;
        }
        // We reload both pairs even on the final active iteration. Neither
        // may contribute to a return value. A and the final CP are unchanged.
        let pairs = register_mask("hl") | register_mask(stride_pair(stride, advance)?);
        if self.live[head].registers & pairs != 0 {
            return None;
        }
        let [when, restore] = jump(skip)? else {
            return None;
        };
        let latch = *self.labels.get(restore.as_str())?;
        let [restore_label, reload_index, count, store, back] = self.lines.get(latch..latch + 5)?
        else {
            return None;
        };
        if latch <= head + 9
            || operands(count, "inc")? != ["a"]
            || store != save_index
            || jump(back)? != [header.as_str()]
        {
            return None;
        }
        // The sole exit at the header is a return. The private slots are
        // dead there, and every active body still sees both original stores.
        let index = self.spill(save_index, reload_index, "a", &[])?;
        let pointer = self.spill(save_ptr, reload_ptr, "hl", &[])?;
        if pointer.contains(&index.start) {
            return None;
        }

        // Test in a scratch byte, leaving A as the loop index. INC followed
        // by DEC tests zero even for 255. Only the Z flag is equivalent.
        let live = &self.live[head + 9];
        if !matches!(when.as_str(), "z" | "nz")
            || live.flags != 0
            || live.registers & register_mask("a") != 0
        {
            return None;
        }
        let tmp = ["b", "c", "d", "e"]
            .into_iter()
            .find(|r| (live.registers | pairs) & register_mask(r) == 0)?;
        let Line::Op(branch, _) = skip else {
            return None;
        };
        let repeat = nonempty_backedge(seed, compare, back)?;
        let step = self.step_label(header)?;
        let mut out = vec![
            seed.clone(),
            base.clone(),
            stride.clone(),
            Line::Label(header.clone()),
            advance.clone(),
            Line::Op("ld".into(), vec![tmp.into(), "(hl)".into()]),
        ];
        if matches!(operands(test, "or"), Some([a]) if a == "a") {
            out.push(Line::Op("inc".into(), vec![tmp.into()]));
        } else if operands(test, "dec")? != ["a"] {
            return None;
        }
        out.extend([
            Line::Op("dec".into(), vec![tmp.into()]),
            Line::Op(branch.clone(), vec![when.clone(), step.clone()]),
            save_ptr.clone(),
            save_index.clone(),
        ]);
        out.extend_from_slice(&self.lines[head + 10..latch]);
        out.extend([
            restore_label.clone(),
            reload_ptr.clone(),
            reload_index.clone(),
            stride.clone(),
            Line::Label(step),
            count.clone(),
            compare.clone(),
            repeat,
            Line::Op("ret".into(), vec![]),
        ]);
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
    let scan = Scan {
        lines,
        slots: &slots,
        labels,
        references,
        live: combine_liveness(lines, &slots, options),
        slot_live: slot_liveness(&accesses, &successors(lines), &slots)?,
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
    (size(&out)? < size(lines)? && relative_ranges_valid(&out)).then_some(out)
}
