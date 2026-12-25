//! A final spill choice after register promotion. A single-use snapshot
//! can travel in one stack word instead of two absolute RAM accesses.
//! PUSH + POP is 2 bytes and 21 T-states, vs 6 bytes and 26 for A,
//! 6 and 32 for HL, or 8 and 40 for BC/DE. No frame pointer is needed.
//! Reloading a saved HL directly into IX costs 3 bytes and 25 T-states
//! for the pair, down from 7 bytes and 36 T-states via a frame slot.
use super::*;

/// Every path through this region must reach the reload before it can
/// leave. Callers check for additional entries into their own region.
fn closed_body(lines: &[Line], edges: &[Vec<usize>], first: usize, reload: usize) -> bool {
    for (at, line) in lines.iter().enumerate().take(reload).skip(first) {
        let successors = match line {
            Line::Label(_) => 1,
            Line::Op(op, args) => {
                if args.iter().any(|s| matches!(s.as_str(), "sp" | "(sp)")) {
                    return false;
                }
                match op.as_str() {
                    "ret" | "halt" | "push" | "pop" | "db" | "dw" => return false,
                    "jr" | "jp" => args.len(),
                    "djnz" => 2,
                    _ => 1,
                }
            }
            _ => return false,
        };
        if edges[at].len() != successors || edges[at].iter().any(|n| !(first..=reload).contains(n))
        {
            return false;
        }
    }
    true
}

/// A save can span a local branch if control enters only through the
/// push and cannot escape before the pop. Labels are the only possible
/// jump targets, so a straight-line interval needs no predecessor scan.
pub(super) fn closed_save(lines: &[Line], edges: &[Vec<usize>], push: usize, pop: usize) -> bool {
    let first = push + 1;
    closed_body(lines, edges, first, pop)
        && (!lines[first..pop]
            .iter()
            .any(|l| matches!(l, Line::Label(_)))
            || edges.iter().enumerate().all(|(from, next)| {
                (push..pop).contains(&from) || next.iter().all(|to| !(first..=pop).contains(to))
            }))
}

/// A reload followed by another save splits the lifetime of A. The
/// second interval can often use a callee-preserved register even when
/// the first one cannot. Two LDs have the same size as PUSH/POP AF and
/// take 8 instead of 21 clocks. The original stack budget remains safe.
fn register_saves(lines: &mut [Line], slots: &Slots<'_>, options: &MachineOptions) {
    if !lines
        .iter()
        .any(|line| matches!(line, Line::Op(op, args) if op == "push" && args == &["af"]))
    {
        return;
    }
    let edges = successors(lines);
    let effects = instruction_effects(lines, slots, options);
    let live = solve_liveness(&edges, &effects);
    let mut start = None;
    for at in 0..lines.len() {
        let Line::Op(op, args) = &lines[at] else {
            continue;
        };
        if op == "push" {
            start = (args == &["af"]).then_some(at);
        } else if op == "pop" {
            let Some(push) = start.take() else { continue };
            if args != &["af"] || live[at].flags != 0 || !closed_save(lines, &edges, push, at) {
                continue;
            }
            // Protect both the original contents of the chosen byte and
            // the saved accumulator on every path, including calls.
            let busy = effects[push + 1..at]
                .iter()
                .fold(live[push].registers, |mask, effect| {
                    mask | effect.read.registers | effect.write.registers
                });
            if let Some(reg) = ["b", "c", "d", "e", "h", "l"]
                .into_iter()
                .find(|reg| busy & register_mask(reg) == 0)
            {
                lines[push] = Line::Op("ld".into(), vec![reg.into(), "a".into()]);
                lines[at] = Line::Op("ld".into(), vec!["a".into(), reg.into()]);
            }
        }
    }
}

/// A private byte counter already in A at the loop test need only be
/// saved on iterations that enter the body. CP overwrites all flags on
/// the next trip, so POP AF before the increment is unobservable.
/// Select disjoint loops so the additional peak is one stack word.
fn counter_spills(
    lines: &[Line],
    edges: &[Vec<usize>],
    slots: &Slots<'_>,
    live: &[Vec<u64>],
) -> Option<Vec<Line>> {
    if !slots.retain_private {
        return None;
    }
    let mut output = Vec::new();
    let mut start = 0;
    for (back, line) in lines.iter().enumerate() {
        if !matches!(line, Line::Op(op, args) if matches!(op.as_str(), "jr" | "jp") && args.len() == 1)
        {
            continue;
        }
        let &[head] = edges[back].as_slice() else {
            continue;
        };
        if head <= start || head + 6 >= back {
            continue;
        }
        let init = head - 1;
        let first = head + 3;
        let reload = back - 3;
        let Some(counter) = slot_access(&lines[init], slots) else {
            continue;
        };
        if slots.pinned(counter.at, counter.width) {
            continue;
        }
        let same = |at: usize, write| {
            slot_access(&lines[at], slots)
                .is_some_and(|a| a.at == counter.at && a.register == "a" && a.write == write)
        };
        if !same(init, true)
            || !same(reload, false)
            || !same(back - 1, true)
            || !matches!(&lines[head + 1], Line::Op(op, args) if op == "cp" && args.len() == 1)
            || !matches!(&lines[back - 2], Line::Op(op, args) if matches!(op.as_str(), "inc" | "dec") && args == &["a"])
        {
            continue;
        }
        let test = first - 1;
        match &lines[test] {
            Line::Op(op, args) if op == "ret" && args.len() == 1 => {}
            Line::Op(op, args)
                if matches!(op.as_str(), "jr" | "jp")
                    && args.len() == 2
                    && edges[test].len() == 2
                    && !(head..=back).contains(&edges[test][0])
                    && !live_after(counter, &edges[test][..1], live, slots) => {}
            _ => continue,
        }
        if edges.iter().enumerate().any(|(from, next)| {
            !(init..=back).contains(&from) && next.iter().any(|to| (head..=back).contains(to))
        }) || !closed_body(lines, edges, first, reload)
            || lines[first..reload].iter().any(|line| {
                slot_access(line, slots)
                    .is_some_and(|a| (a.at..a.at + a.width).contains(&counter.at))
            })
        {
            continue;
        }
        output.extend_from_slice(&lines[start..init]);
        output.extend_from_slice(&lines[head..first]);
        output.push(Line::Op("push".into(), vec!["af".into()]));
        output.extend_from_slice(&lines[first..reload]);
        output.push(Line::Op("pop".into(), vec!["af".into()]));
        output.push(lines[back - 2].clone());
        start = back;
    }
    if start == 0 {
        return None;
    }
    output.extend_from_slice(&lines[start..]);
    relative_ranges_valid(&output).then_some(output)
}

struct StackWeb {
    group: BTreeSet<usize>,
    active: Vec<bool>,
    post: Vec<bool>,
    saving: i32,
}

fn stack_access(a: SlotAccess<'_>) -> bool {
    a.register == "a" || pair(a.register).is_some() || (!a.write && a.register == "ix")
}

/// Find one straight-line interval where a register pair temporarily
/// holds another value. A save is safe only if the pair is dead at the
/// restore, and neither an entry nor an exit can split the interval.
fn save_interval(
    lines: &[Line],
    pair: &str,
    web: &word_promote::Web,
    after: &[CombineLive],
    effects: &[InstructionEffects],
    options: &MachineOptions,
) -> Option<std::ops::Range<usize>> {
    enum Save {
        Existing,
        Insert(usize),
    }
    let mask = register_mask(pair);
    let mut interval = None;
    let mut pending = None;
    for (at, line) in lines.iter().enumerate() {
        if !web.live[at] || web.sites.contains(&at) {
            if pending.is_some() {
                return None;
            }
            continue;
        }
        if pending.is_none() && matches!(line, Line::Label(name) if name.starts_with("__eb_label_"))
        {
            continue;
        }
        let Line::Op(op, args) = line else {
            return None;
        };
        // An unknown instruction may have no modeled writes. Check the
        // instruction and stack contract before trusting a clear write mask.
        bytes(line)?;
        if args.iter().any(|s| matches!(s.as_str(), "sp" | "(sp)"))
            || matches!(op.as_str(), "halt" | "db" | "dw")
            || (op == "ex" && args != &["de", "hl"])
            || (op == "call" && !args.last().is_some_and(|s| options.calls.contains_key(s)))
        {
            return None;
        }
        if pending.is_none() {
            if op == "push" && args == &[pair] {
                pending = Some(Save::Existing);
                continue;
            }
            if effects[at].write.registers & mask == 0 {
                continue;
            }
            pending = Some(Save::Insert(at));
        }
        // A matching pre-existing save already protects the cursor.
        if matches!(pending, Some(Save::Existing)) && op == "pop" && args == &[pair] {
            pending = None;
            continue;
        }
        if matches!(op.as_str(), "jp" | "jr" | "djnz" | "ret" | "push" | "pop") {
            return None;
        }
        if let Some(Save::Insert(start)) = pending {
            if after[at].registers & mask == 0 {
                if interval.replace(start..at + 1).is_some() {
                    return None;
                }
                pending = None;
            }
        }
    }
    if pending.is_some() {
        return None;
    }
    interval
}

/// Protect a resident pair just across its clobber. Restoring before a
/// branch balances the stack even when a successor skips the reload.
/// One PUSH/POP costs 21 T versus at least 32 for a store and a reload.
fn carry_pair(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Option<Vec<Line>> {
    if !slots.retain_private
        || !options.spill_webs
        || !lines
            .iter()
            .any(|l| slot_access(l, slots).is_some_and(|a| !a.write && a.width == 2))
    {
        return None;
    }
    let edges = successors(lines);
    let mut facts = None;
    for (pair, web) in word_promote::same_pair_webs(lines, slots, &edges)? {
        let (after, effects) =
            facts.get_or_insert_with(|| instruction_liveness(lines, slots, options));
        let Some(save) = save_interval(lines, pair, &web, after, effects, options) else {
            continue;
        };
        // An inner loop must not repeat a stack save for a single spill.
        if reaches_self_while_active(save.start, &edges, &web.live) {
            continue;
        }
        let mut out = Vec::with_capacity(lines.len());
        for (at, line) in lines.iter().enumerate() {
            if at == save.start {
                out.push(Line::Op("push".into(), vec![pair.into()]));
            }
            if !web.sites.contains(&at) {
                out.push(line.clone());
            }
            if at + 1 == save.end {
                out.push(Line::Op("pop".into(), vec![pair.into()]));
            }
        }
        if relative_ranges_valid(&out) {
            return Some(out);
        }
    }
    None
}

fn compatible_webs(u: &StackWeb, w: &StackWeb) -> bool {
    if u.group.iter().any(|at| w.group.contains(at)) {
        return false;
    }
    let n = u.active.len();
    let overlaps = (0..n).any(|at| (u.active[at] && w.active[at]) || (u.post[at] && w.post[at]));
    if !overlaps {
        return true;
    }
    let w_in_u = (0..n).all(|at| (!w.active[at] || u.active[at]) && (!w.post[at] || u.post[at]))
        && u.group.iter().all(|&at| !w.active[at] && !w.post[at]);
    if w_in_u {
        return true;
    }
    (0..n).all(|at| (!u.active[at] || w.active[at]) && (!u.post[at] || w.post[at]))
        && w.group.iter().all(|&at| !u.active[at] && !u.post[at])
}

/// A preserved pointer can make the last reload of a spill redundant.
/// Retry stack allocation only when the call analysis has shortened a
/// lifetime, charging both rounds to the same call-path budget.
pub(in super::super) fn allocate(
    body: &mut String,
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    budget: usize,
    options: &MachineOptions,
    captures: Option<&BTreeSet<String>>,
) -> usize {
    let mut used = 0;
    let mut promote = |body: &mut String| {
        if options.spill_promotion && options.word_promotion {
            if let Some((next, cost)) = apply(body, values, pinned, budget - used, options) {
                *body = next;
                used += cost;
            }
        }
    };
    promote(body);
    if let Some(next) = captures.and_then(|c| hot_words::apply(body, values, pinned, options, c)) {
        *body = next;
        promote(body);
    }
    used
}

/// A folded byte update still names its precise frame byte when the
/// address is loaded immediately before it. No branch may enter between
/// the two instructions. Unknown addresses keep the normal barrier.
fn other_frame_update(
    lines: &[Line],
    at: usize,
    slots: &Slots<'_>,
    cell: usize,
    width: usize,
) -> bool {
    if at == 0
        || !matches!(&lines[at], Line::Op(op, args)
        if matches!(op.as_str(), "inc" | "dec") && args == &["(hl)"])
    {
        return false;
    }
    let Some([pair, src]) = operands(&lines[at - 1], "ld") else {
        return false;
    };
    pair == "hl"
        && slots
            .address(src, 1)
            .is_some_and(|byte| !(cell..cell + width).contains(&byte))
}

pub(in super::super) fn apply(
    source: &str,
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    budget: usize,
    options: &MachineOptions,
) -> Option<(String, usize)> {
    if budget < 2 {
        return None;
    }
    let lines: Vec<_> = source.lines().map(Line::parse).collect();
    if lines.is_empty() || !complete_dispatches(&lines) {
        return None;
    }
    let slots = Slots::with_options(values, pinned, &lines, options);
    let edges = successors(&lines);
    let accesses: Vec<_> = lines.iter().map(|l| slot_access(l, &slots)).collect();
    let live = slot_liveness(&accesses, &edges, &slots)?;
    let flags = flag_liveness(&lines, &edges);
    let byte_live = |at: usize, byte: usize| {
        let bit = byte - slots.first;
        live[at][bit / 64] & (1 << (bit % 64)) != 0
    };
    let mut cells = BTreeSet::new();
    for a in accesses.iter().flatten() {
        if !slots.pinned(a.at, a.width) && stack_access(*a) {
            cells.insert((a.at, a.width));
        }
    }
    let mut candidates = Vec::<StackWeb>::new();
    for (cell, width) in cells {
        let touches = |a: SlotAccess<'_>| a.at < cell + width && cell < a.at + a.width;
        let defs: Vec<_> = accesses
            .iter()
            .enumerate()
            .map(|(at, a)| {
                let a = (*a).filter(|&a| touches(a))?;
                if a.write && a.at <= cell && cell + width <= a.at + a.width {
                    Some((cell, true))
                } else if a.write && width == 2 {
                    let other = if a.at <= cell { cell + 1 } else { cell };
                    Some((cell, !byte_live(at, other)))
                } else {
                    Some((cell, a.write))
                }
            })
            .collect();
        for group in webs::components(&defs, cell, &edges) {
            if !group.iter().all(|&i| {
                accesses[i].is_some_and(|a| a.at == cell && a.width == width && stack_access(a))
            }) {
                continue;
            }
            let mut active = vec![false; lines.len()];
            loop {
                let mut changed = false;
                for at in (0..lines.len()).rev() {
                    let after = edges[at].iter().any(|&to| active[to]);
                    let before = if group.contains(&at) {
                        !accesses[at].unwrap().write
                    } else {
                        after
                    };
                    changed |= active[at] != before;
                    active[at] = before;
                }
                if !changed {
                    break;
                }
            }
            if active[0] {
                continue;
            }
            let post: Vec<bool> = (0..lines.len())
                .map(|at| edges[at].iter().any(|&to| active[to]))
                .collect();
            let mut valid = true;
            let mut saving = 0i32;
            for at in 0..lines.len() {
                let in_group = group.contains(&at);
                if !active[at] && !post[at] && !in_group {
                    continue;
                }
                if edges[at].iter().any(|&to| active[to] != post[at]) {
                    valid = false;
                    break;
                }
                if active[at]
                    && slots.web_barrier(&lines[at])
                    && !other_frame_update(&lines, at, &slots, cell, width)
                {
                    valid = false;
                    break;
                }
                match &lines[at] {
                    Line::Label(name) => {
                        if edges[at].len() != 1 || (active[at] && !name.starts_with("__eb_label_"))
                        {
                            valid = false;
                            break;
                        }
                    }
                    Line::IndirectJump(_) => {
                        if edges[at].is_empty() {
                            valid = false;
                            break;
                        }
                    }
                    Line::Op(op, args) => {
                        if args.iter().any(|s| matches!(s.as_str(), "sp" | "(sp)"))
                            || matches!(op.as_str(), "ret" | "halt" | "push" | "pop" | "db" | "dw")
                            || (matches!(op.as_str(), "jr" | "jp") && edges[at].len() != args.len())
                            || (op == "djnz" && edges[at].len() != 2)
                        {
                            valid = false;
                            break;
                        }
                    }
                    Line::Other(s) if !s.trim().is_empty() => {
                        valid = false;
                        break;
                    }
                    Line::Other(_) => {}
                }
                if (active[at] || in_group)
                    && !post[at]
                    && live_after(
                        SlotAccess {
                            at: cell,
                            width,
                            write: false,
                            register: "a",
                        },
                        &edges[at],
                        &live,
                        &slots,
                    )
                {
                    valid = false;
                    break;
                }
                if in_group {
                    let a = accesses[at].unwrap();
                    if a.write {
                        if active[at] || !post[at] || edges[at].is_empty() {
                            valid = false;
                            break;
                        }
                    } else {
                        if !active[at] {
                            valid = false;
                            break;
                        }
                        if a.register == "a" && edges[at].iter().any(|&to| flags[to] != 0) {
                            valid = false;
                            break;
                        }
                        if post[at]
                            && matches!(a.register, "a" | "hl")
                            && reaches_self_while_active(at, &edges, &active)
                        {
                            valid = false;
                            break;
                        }
                    }
                    let Some(old_bytes) = bytes(&lines[at]) else {
                        valid = false;
                        break;
                    };
                    // POP IX includes a prefix. Only use it on a final read:
                    // POP IX + PUSH IX would cost 29T vs 20T for LD IX,(nn).
                    let new_bytes = if a.register == "ix" {
                        if post[at] {
                            valid = false;
                            break;
                        }
                        2
                    } else {
                        1 + i32::from(!a.write && post[at])
                    };
                    saving += old_bytes as i32 - new_bytes;
                } else if active[at] != post[at] || accesses[at].is_some_and(touches) {
                    valid = false;
                    break;
                }
            }
            if valid && saving > 0 {
                candidates.push(StackWeb {
                    group,
                    active,
                    post,
                    saving,
                });
            }
        }
    }
    candidates.sort_by(|a, b| {
        b.saving
            .cmp(&a.saving)
            .then_with(|| a.group.first().cmp(&b.group.first()))
    });
    let mut selected = Vec::<StackWeb>::new();
    let mut depths = vec![0usize; lines.len()];
    let mut high_water = 0usize;
    for candidate in candidates {
        if !selected.iter().all(|u| compatible_webs(u, &candidate)) {
            continue;
        }
        let peak = (0..lines.len())
            .filter(|&at| candidate.active[at] || candidate.post[at])
            .map(|at| depths[at] + 2)
            .max()
            .unwrap_or(2);
        if peak > budget {
            continue;
        }
        for (at, depth) in depths.iter_mut().enumerate() {
            if candidate.active[at] || candidate.post[at] {
                *depth += 2;
            }
        }
        high_water = high_water.max(peak);
        selected.push(candidate);
    }
    let stack_pair = |r: &str| {
        if r == "a" {
            String::from("af")
        } else {
            r.into()
        }
    };
    let mut replacements = BTreeMap::<usize, Vec<Line>>::new();
    for web in &selected {
        for &at in &web.group {
            let a = accesses[at].unwrap();
            let reg = stack_pair(a.register);
            let ops = if a.write {
                vec![Line::Op("push".into(), vec![reg])]
            } else if web.post[at] {
                vec![
                    Line::Op("pop".into(), vec![reg.clone()]),
                    Line::Op("push".into(), vec![reg]),
                ]
            } else {
                vec![Line::Op("pop".into(), vec![reg])]
            };
            replacements.insert(at, ops);
        }
    }
    let mut output = Vec::with_capacity(lines.len());
    for (at, line) in lines.iter().enumerate() {
        if let Some(ops) = replacements.remove(&at) {
            output.extend(ops);
        } else {
            output.push(line.clone());
        }
    }
    if high_water + 2 <= budget {
        let out_edges = successors(&output);
        let out_acc: Vec<_> = output.iter().map(|l| slot_access(l, &slots)).collect();
        if let Some(out_live) = slot_liveness(&out_acc, &out_edges, &slots) {
            if let Some(patch) = counter_spills(&output, &out_edges, &slots, &out_live) {
                output = patch;
                high_water += 2;
            }
        }
    }
    // Protect each profitable cursor, including successive walks in
    // one function. Recompute interference after inserting a save. Each
    // accepted web removes frame accesses and costs at most one word.
    while high_water + 2 <= budget {
        let Some(patch) = carry_pair(&output, &slots, options) else {
            break;
        };
        output = patch;
        high_water += 2;
    }
    if high_water == 0 || !relative_ranges_valid(&output) {
        return None;
    }
    if options.spill_webs && options.cfg_registers {
        register_saves(&mut output, &slots, options);
    }
    if options.instruction_combine {
        if let Some(patch) = recompute::chain_offsets(&output, &slots, options) {
            output = patch;
        }
        if let Some(patch) = shift_in::apply(&output, &slots, options) {
            if relative_ranges_valid(&patch) {
                output = patch;
            }
        }
        let compacted = compact::apply(&output, &slots, options);
        if compacted != output && relative_ranges_valid(&compacted) {
            output = compacted;
        }
    }
    let mut text = output.iter().map(Line::text).collect::<Vec<_>>().join("\n");
    text.push('\n');
    Some((text, high_water))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(body: &str, budget: usize) -> Option<(String, usize)> {
        let slots = BTreeMap::from([
            ("cell".to_owned(), (0x210, 2)),
            ("lo".to_owned(), (0x210, 1)),
            ("other".to_owned(), (0x212, 2)),
        ]);
        let options = MachineOptions {
            isolated_frame: true,
            address_retention: true,
            spill_promotion: true,
            word_promotion: true,
            ..Default::default()
        };
        let mut body = body.to_owned();
        let cost = allocate(&mut body, &slots, &BTreeSet::new(), budget, &options, None);
        (cost > 0).then_some((body, cost))
    }

    #[test]
    fn register_saves_need_dead_flags_and_closed_stack_intervals() {
        let moved = |body: &str| {
            let mut lines: Vec<_> = body.lines().map(Line::parse).collect();
            let values = BTreeMap::new();
            let slots = Slots::new(&values, &BTreeSet::new(), &lines);
            register_saves(&mut lines, &slots, &MachineOptions::default());
            !lines.iter().any(|line| line.text().contains("push af"))
        };
        let body = "push af\nxor a\njr z,restore\ninc l\nrestore:\npop af\nor a\nret";
        assert!(moved(body));
        for unsafe_body in [
            body.replace("or a\nret", "adc a,l\nret"),
            body.replace("or a\nret", "ret z\nret"),
            body.replace("or a\nret", "daa\nret"),
            body.replace("inc l", "call unknown"),
            body.replace("inc l", "add hl,sp"),
            body.replace("inc l", "ret nz"),
            body.replace("inc l", "jp nz,external"),
            body.replace("inc l", "ex (sp),hl"),
            body.replace("inc l", "push bc\npop bc"),
            format!("jr c,restore\n{body}"),
        ] {
            assert!(!moved(&unsafe_body), "{unsafe_body}");
        }
    }

    #[test]
    fn counters_require_balanced_paths_dead_exit_storage_and_a_free_stack_word() {
        let body = "ld (lo),a\nhead:\ncp 5\njr nc,done\ninside:\nadd a,a\nld a,(lo)\ninc a\nld (lo),a\njr head\ndone:\nret\n";
        assert!(trial(body, 2).is_some());
        assert!(trial(body, 1).is_none());
        for changed in [
            format!("jr z,inside\n{body}"),
            format!("jr z,head\n{body}"),
            body.replace("add a,a", "ret z"),
            body.replace("add a,a", "jr c,done"),
            body.replace("add a,a", "jp c,external"),
            body.replace("add a,a", "ld hl,(cell)"),
            body.replace("add a,a", "ld (cell),hl"),
            body.replace("add a,a", "ld hl,lo"),
            body.replace("add a,a", "ld a,(528)"),
            body.replace("add a,a", "ld hl,0\nadd hl,sp"),
            body.replace("done:\nret", "done:\nld a,(lo)\nret"),
            body.replace("cp 5", "adc a,5"),
        ] {
            assert!(trial(&changed, 2).is_none(), "{changed}");
        }
    }

    #[test]
    fn a_folded_frame_update_needs_an_exact_disjoint_address() {
        let slots = BTreeMap::from([
            ("word".to_owned(), (0x210, 2)),
            ("index".to_owned(), (0x212, 1)),
            ("alias".to_owned(), (0x211, 1)),
        ]);
        for (update, safe) in [
            ("ld hl,index\ndec (hl)", true),
            ("ld hl,index\ninc (hl)", true),
            ("ld hl,alias\ndec (hl)", false),
            ("ld hl,word+1\ndec (hl)", false),
            ("ld hl,index+1\ndec (hl)", false),
            ("ld hl,(word)\ndec (hl)", false),
            ("ld hl,index\ndec hl\ndec (hl)", false),
            ("ld hl,index\n__eb_label_join:\ndec (hl)", false),
            ("ld de,index\ndec (hl)", false),
        ] {
            let body = format!("ld (word),hl\n{update}\nld de,(word)\nret");
            assert_eq!(
                apply(
                    &body,
                    &slots,
                    &BTreeSet::new(),
                    2,
                    &MachineOptions::default()
                )
                .is_some(),
                safe,
                "{update}"
            );
        }
    }

    #[test]
    fn visible_frames_cannot_hide_a_store_or_reload_across_unknown_memory() {
        let slots = BTreeMap::from([("cell".to_owned(), (0x210, 2))]);
        for effect in [
            "ld (hl),a",
            "ld (528),a",
            "ld a,(528)",
            "call child",
            "ldir",
        ] {
            let body = format!("ld (cell),hl\n{effect}\nld de,(cell)\nret");
            assert!(
                apply(
                    &body,
                    &slots,
                    &BTreeSet::new(),
                    2,
                    &MachineOptions::default()
                )
                .is_none(),
                "{effect}"
            );
        }
    }

    #[test]
    fn private_words_can_change_pairs_across_a_call() {
        let source = "ld (cell),hl\ncall child\nld de,(cell)\nret\n";
        let (text, extra) = trial(source, 2).unwrap();
        assert_eq!(extra, 2);
        assert_eq!(text, "    push hl\n    call child\n    pop de\n    ret\n");
        assert_eq!(encoded_bytes(&text), Some(6));
        assert_eq!(encoded_bytes(source), Some(11));
        assert!(trial(source, 1).is_none());
    }

    #[test]
    fn indexed_reloads_require_a_final_private_word_and_a_free_stack_word() {
        let body = "ld (cell),hl\nld ix,(cell)\nret";
        let (text, depth) = trial(body, 2).unwrap();
        assert_eq!(depth, 2);
        assert_eq!(text, "    push hl\n    pop ix\n    ret\n");
        let lines: Vec<_> = text.lines().map(Line::parse).collect();
        let cost = timing::cost(&lines).unwrap();
        assert_eq!((cost.bytes, cost.t_states), (4, Some(35)));
        assert_eq!(
            clobbered_registers(&text, &MachineOptions::default()),
            BTreeSet::from(["ix".into()])
        );
        assert!(trial(body, 1).is_none());
        for rejected in [
            "ld (cell),hl\nld ix,(cell)\nld de,(cell)\nret",
            "ld (cell),hl\nld (lo),a\nld ix,(cell)\nret",
            "ld (cell),hl\nld ix,(cell)\nld a,(cell+1)\nret",
            "ld (cell),hl\nret z\nld ix,(cell)\nret",
            "ld (cell),ix\nld de,(cell)\nret",
        ] {
            assert!(trial(rejected, 2).is_none(), "{rejected}");
        }
        for unsupported in ["pop iy", "pop ixh", "pop (ix)", "pop ix,hl"] {
            assert_eq!(encoded_bytes(unsupported), None, "{unsupported}");
        }
    }

    #[test]
    fn nested_intervals_obey_peak_depth_and_never_cross() {
        let nested = "ld (cell),hl\nld (other),de\nld hl,(other)\nld bc,(cell)\nret";
        let (text, extra) = trial(nested, 4).unwrap();
        assert_eq!(extra, 4);
        assert_eq!(
            text,
            "    push hl\n    push de\n    pop hl\n    pop bc\n    ret\n"
        );
        assert_eq!(trial(nested, 2).unwrap().1, 2);
        let crossed = "ld (cell),hl\nld (other),de\nld hl,(cell)\nld bc,(other)\nret";
        let (text, extra) = trial(crossed, 4).unwrap();
        assert_eq!(extra, 2);
        assert_eq!(text.matches("push").count(), 1);
        assert_eq!(text.matches("pop").count(), 1);
    }

    #[test]
    fn preserve_flags_aliases_escapes_and_successor_reads() {
        assert!(trial("ld (lo),a\nadd a,1\nld a,(lo)\nret", 2)
            .unwrap()
            .0
            .contains("pop af"));
        for body in [
            "ld (lo),a\nadd a,1\nld a,(lo)\nadc a,0\nret",
            "ld (lo),a\nsub 1\nld a,(lo)\ndaa\nret",
            "ld (cell),hl\nld a,(528)\nld de,(cell)\nret",
            "ld (cell),hl\nld de,(cell)\nld a,($211)\nret",
            "ld (cell),hl\nld bc,(527)\nld de,(cell)\nret",
            "ld (cell),hl\nld a,(lo)\nld hl,(cell)\nret",
            "ld (cell),hl\nld (lo),a\nld hl,(cell)\nret",
            "ld (cell),hl\nld hl,(cell)\njr z,read\nret\nread:\nld a,(lo)\nret",
            "ld (cell),hl\nld de,cell\nld hl,(cell)\nret",
            "ld (cell),hl\nret nc\nld hl,(cell)\nret",
            "ld (cell),hl\nentry:\nld hl,(cell)\nret",
            "ld (cell),hl\nex (sp),hl\nld hl,(cell)\nret",
            "ld (user),hl\ncall child\nld hl,(user)\nret",
        ] {
            assert!(trial(body, 8).is_none(), "{body}");
        }
    }
}
