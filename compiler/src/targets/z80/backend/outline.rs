//! Share repeated code after ABI, register and switch selection. A helper
//! preserves all memory effects and may include direct calls to nonrecursive
//! functions. Its final CALL can become a tail jump on the same return address.
use super::machine::{bytes, Line};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

// Match fixed RAM aliases at their final address. Leave relocatable code and
// read-only symbols symbolic. Emit the original spelling from the first site.
fn canonical(operand: &str, aliases: &HashMap<&str, usize>) -> Option<String> {
    let memory = operand.strip_prefix('(').and_then(|s| s.strip_suffix(')'));
    let expr = memory.unwrap_or(operand);
    let end = expr.find(['+', '-']).unwrap_or(expr.len());
    let (base, mut rest) = expr.split_at(end);
    let mut address = i64::try_from(*aliases.get(base)?).ok()?;
    while !rest.is_empty() {
        let sign = if rest.starts_with('+') {
            1i64
        } else if rest.starts_with('-') {
            -1i64
        } else {
            return None;
        };
        rest = &rest[1..];
        let next = rest.find(['+', '-']).unwrap_or(rest.len());
        let delta = rest[..next].parse::<i64>().ok()?;
        address = address.checked_add(sign.checked_mul(delta)?)?;
        rest = &rest[next..];
    }
    let address = usize::try_from(address).ok()?;
    Some(if memory.is_some() {
        format!("({address})")
    } else {
        address.to_string()
    })
}

pub(super) fn leaf(line: &str, aliases: &HashMap<&str, usize>) -> Option<(String, usize)> {
    let parsed = Line::parse(line);
    let size = bytes(&parsed)?;
    let Line::Op(op, mut args) = parsed else {
        return None;
    };
    // No branches, stack references, data, labels or location-dependent
    // operands. Preserve all memory accesses, including indirect and volatile.
    if !matches!(
        op.as_str(),
        "ld" | "inc"
            | "dec"
            | "add"
            | "adc"
            | "sbc"
            | "sub"
            | "and"
            | "or"
            | "xor"
            | "cp"
            | "rl"
            | "rr"
            | "rlc"
            | "rrc"
            | "sla"
            | "sra"
            | "srl"
            | "bit"
            | "set"
            | "res"
            | "neg"
            | "ldir"
            | "lddr"
            | "ldi"
            | "ldd"
            | "ex"
            | "nop"
            | "daa"
            | "cpl"
            | "scf"
            | "ccf"
            | "rlca"
            | "rrca"
            | "rla"
            | "rra"
    ) || args
        .iter()
        .any(|s| matches!(s.as_str(), "sp" | "(sp)") || s.contains('$'))
    {
        return None;
    }
    for arg in &mut args {
        if let Some(s) = canonical(arg, aliases) {
            *arg = s
        }
    }
    Some((format!("{op} {}", args.join(",")), size))
}

// Direct calls are position independent. Only compiler-generated entries
// participate, excluding absolute addresses, local labels and runtime traps.
pub(super) fn direct_call(line: &str) -> Option<&str> {
    let name = line.trim().strip_prefix("call ")?;
    ((name.starts_with("__eb_fn_") || name.starts_with("__eb_z80_outline_"))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some(name)
}

fn direct_tail_jump(line: &str) -> Option<&str> {
    let name = line.trim().strip_prefix("jp ")?;
    ((name.starts_with("__eb_fn_") || name.starts_with("__eb_z80_outline_"))
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
    .then_some(name)
}

// The original stack bound covers ordinary calls and spill words. Charge
// two more bytes for each *simultaneous* CALL to an outlined block. Walking
// the final call graph also catches a non-leaf helper calling a function
// with its own helpers. JP (including a tail jump) adds no return address.
fn extra_stack(code: &str) -> Option<usize> {
    type Graph<'a> = HashMap<&'a str, Vec<(&'a str, usize)>>;
    fn depth<'a>(
        name: &'a str,
        graph: &Graph<'a>,
        memo: &mut HashMap<&'a str, Option<usize>>,
    ) -> Option<usize> {
        if let Some(n) = memo.get(name) {
            return *n;
        }
        memo.insert(name, None); // Reject unexpected recursion.
        let mut peak = 0;
        for &(child, cost) in graph.get(name).into_iter().flatten() {
            peak = peak.max(cost + depth(child, graph, memo)?);
        }
        memo.insert(name, Some(peak));
        Some(peak)
    }
    let mut graph = Graph::new();
    let mut caller = "";
    let entry = |name: &str| name.starts_with("__eb_fn_") || name.starts_with("__eb_z80_outline_");
    for line in code.lines().map(str::trim) {
        if let Some(label) = line.strip_suffix(':').filter(|name| entry(name)) {
            caller = label;
        } else if let Some((op @ ("call" | "jp"), args)) = line.split_once(' ') {
            let name = args.rsplit(',').next()?.trim();
            if entry(name) {
                let cost = if op == "call" && name.starts_with("__eb_z80_outline_") {
                    2
                } else {
                    0
                };
                graph.entry(caller).or_default().push((name, cost));
            }
        }
    }
    let mut memo = HashMap::new();
    let mut peak = 0;
    for name in graph.keys() {
        peak = peak.max(depth(name, &graph, &mut memo)?);
    }
    Some(peak)
}

pub(super) fn canonical_aliases(header: &str) -> HashMap<&str, usize> {
    let aliases: HashMap<&str, usize> = header
        .lines()
        .filter_map(|s| {
            let (name, n) = s.split_once(" equ ")?;
            Some((name, n.parse().ok()?))
        })
        .collect();
    aliases
}

pub(super) fn stack_bound(source: &str) -> Option<usize> {
    // All three consumers raise the bound by replacing the exact declaration.
    // Accept only the compiler's decimal spelling and newline convention.
    let mut bounds = source
        .split_inclusive('\n')
        .filter_map(|s| s.strip_prefix("__cc8b_stack_required equ "));
    let first = bounds.next()?.strip_suffix('\n')?;
    let bytes = first.parse::<usize>().ok()?;
    (bounds.next().is_none() && first == bytes.to_string()).then_some(bytes)
}

pub(super) fn optimize(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    // The two plans compete for overlapping sites. A non-leaf trial can
    // also run out of stack while the simpler leaf-only choice still fits.
    if source.lines().any(|s| s.starts_with("__eb_z80_outline_")) {
        return None;
    }
    fn size(source: &str) -> Option<usize> {
        super::machine::encoded_bytes(
            source
                .split_once("__cc8b_code_start:\n")?
                .1
                .split_once("__cc8b_code_end:\n")?
                .0,
        )
    }
    fn valid(source: &str) -> bool {
        if !source.contains("    db __eb_label_") {
            return true;
        }
        let Some((_, body)) = source.split_once("__cc8b_code_start:\n") else {
            return false;
        };
        let Some((code, _)) = body.split_once("__cc8b_code_end:\n") else {
            return false;
        };
        let lines = code.lines().map(Line::parse).collect::<Vec<_>>();
        super::machine::relative_ranges_valid(&lines)
    }
    let plain = optimize_body(source, profile).filter(|s| valid(s));
    if let Some(rotated) = super::rotate_shared::optimize(source, profile) {
        let trial = optimize_body(&rotated, profile).unwrap_or(rotated);
        if valid(&trial)
            && matches!((size(&trial),size(plain.as_deref().unwrap_or(source))),(Some(new),Some(old)) if new<old)
        {
            return Some(trial);
        }
    }
    plain
}

fn optimize_body(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let stack = stack_bound(source)?;
    // Reconsider overlapping subruns in the emitted helpers. An extracted
    // helper can itself call older helpers. Recheck the whole graph against
    // the original stack budget each round and retain only strict size wins.
    let best = [true, false]
        .into_iter()
        .filter_map(|calls| {
            let (mut saved, mut text) = plan(source, profile, calls, stack)?;
            for _ in 0..8 {
                let Some((bytes, next)) = plan(&text, profile, true, stack) else {
                    break;
                };
                saved += bytes;
                text = next;
            }
            Some((saved, text))
        })
        .max_by_key(|p| p.0)
        .map(|p| p.1);
    let current = best.as_deref().unwrap_or(source);
    let best = if let Some((text, required)) = stack_bound(current)
        .and_then(|n| crate::dispatch::optimize(current, crate::dispatch::Cpu::Z80, profile, n))
    {
        let old = stack_bound(current)?;
        Some(text.replacen(
            &format!("__cc8b_stack_required equ {old}\n"),
            &format!("__cc8b_stack_required equ {required}\n"),
            1,
        ))
    } else {
        best
    };
    let best = super::suffix::share(best.as_deref().unwrap_or(source), profile).or(best);
    let best = super::placement::optimize(best.as_deref().unwrap_or(source)).or(best);
    let best = super::finish::optimize(best.as_deref().unwrap_or(source), profile).or(best);
    let mut best = super::hoist::optimize(best.as_deref().unwrap_or(source)).or(best);
    for _ in 0..2 {
        let cur = best.as_deref().unwrap_or(source);
        let Some((_, next)) = plan(cur, profile, true, stack) else {
            break;
        };
        best = Some(next);
    }
    let best = super::suffix::share(best.as_deref().unwrap_or(source), profile).or(best);
    let best = super::placement::optimize(best.as_deref().unwrap_or(source)).or(best);
    let mut best = super::finish::optimize(best.as_deref().unwrap_or(source), profile).or(best);
    // A shorter jump can bring a previously unreachable chain into range.
    // Bound the number of whole-image scans and require each to save bytes.
    for _ in 0..2 {
        let Some(candidate) = super::placement::cluster(best.as_deref().unwrap_or(source), profile)
        else {
            break;
        };
        best = Some(candidate);
    }
    super::thread_jumps::optimize(best.as_deref().unwrap_or(source), profile).or(best)
}

/// Estimate how many round trips a new call adds. Both C functions and
/// extracted helpers can be shared by many sites without a local backedge.
/// Count direct transfers once, without recursively expanding the call
/// graph. A local backedge estimates one extra iteration.
pub(super) fn call_weights(lines: &[&str]) -> Vec<usize> {
    let mut labels = HashMap::new();
    let mut incoming = HashMap::new();
    let mut ends = vec![0; lines.len()];
    for (at, line) in lines.iter().enumerate() {
        if let Some(label) = line.strip_suffix(':') {
            if label.starts_with("__eb_fn_") || label.starts_with("__eb_z80_") {
                labels.clear();
            } else if label.starts_with("__eb_label_") {
                labels.insert(label, at);
            }
        } else if let Some((op @ ("call" | "jr" | "jp" | "djnz"), args)) =
            line.trim().split_once(' ')
        {
            let target = args.rsplit(',').next().unwrap().trim();
            if target.starts_with("__eb_fn_") || target.starts_with("__eb_z80_outline_") {
                *incoming.entry(target).or_insert(0) += 1;
            } else if let Some(&start) = labels.get(target).filter(|_| op != "call") {
                ends[start] = at;
            }
        }
    }
    // A single prefix maximum covers overlapping and nested intervals.
    let mut end = 0;
    let mut weight = 1;
    ends.into_iter()
        .enumerate()
        .map(|(at, last)| {
            if let Some(label) = lines[at].strip_suffix(':') {
                if label.starts_with("__eb_fn_") || label.starts_with("__eb_z80_") {
                    weight = incoming.get(label).copied().unwrap_or(1);
                }
            }
            end = end.max(last);
            weight * (1 + usize::from(at < end))
        })
        .collect()
}

/// CP and BIT produce only flags. Keep a cheap test next to its conditional
/// transfer unless the extraction pays for at least the test's own bytes.
/// For example, LD A,(nn) / CP n takes 20 T-states before a branch. A
/// separate CALL/RET would cost another 27 on *both* branch outcomes.
pub(super) fn branch_test(lines: &[&str], at: usize) -> bool {
    predicate(lines, at, false)
}

/// The load before a zero test can also feed OR A or DEC A. Unlike CP
/// and BIT those write the accumulator, so only use this for pricing
/// the preceding load, never to infer that a test is flag-only.
pub(super) fn accumulator_test(lines: &[&str], at: usize) -> bool {
    predicate(lines, at, true)
}

fn predicate(lines: &[&str], at: usize, accumulator: bool) -> bool {
    let Some([test, transfer]) = lines.get(at..at + 2) else {
        return false;
    };
    let test = test.trim();
    let bit = test.starts_with("bit ") && (!accumulator || test.ends_with(",a"));
    if !(test.starts_with("cp ")
        || bit
        || accumulator && matches!(test, "or a" | "dec a" | "inc a"))
    {
        return false;
    }
    let Some((op, args)) = transfer.trim().split_once(' ') else {
        return false;
    };
    let condition = match op {
        "ret" => args,
        "jr" | "jp" | "call" => match args.split_once(',') {
            Some((c, _)) => c,
            None => return false,
        },
        _ => return false,
    };
    matches!(condition, "z" | "nz")
        || test.starts_with("cp ") && matches!(condition, "c" | "nc" | "p" | "m" | "po" | "pe")
}

/// Apply the same threshold to shared runs and to existing return suffixes.
pub(super) fn minimum_saving(calls: usize, split_bytes: usize) -> usize {
    calls.div_ceil(2).max(split_bytes)
}

fn plan(
    source: &str,
    profile: &crate::profile::Profile,
    allow_calls: bool,
    original_stack: usize,
) -> Option<(usize, String)> {
    let (header, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    let base = body
        .lines()
        .filter_map(|s| {
            s.strip_prefix("__eb_z80_outline_")?
                .strip_suffix(':')?
                .parse::<usize>()
                .ok()
                .map(|n| n + 1)
        })
        .max()
        .unwrap_or(0);
    let aliases = canonical_aliases(header);
    let old_stack = *aliases.get("__cc8b_stack_required")?;
    // Unreferenced block markers can split otherwise identical code. Scan
    // every operand, including inline dispatch tables and switch comments,
    // before removing private labels. No targeted label may move or vanish.
    let used: HashSet<_> = body
        .lines()
        .filter(|l| !l.ends_with(':'))
        .flat_map(|l| l.split(|c: char| !c.is_ascii_alphanumeric() && c != '_'))
        .filter(|s| s.starts_with("__eb_label_"))
        .collect();
    let lines: Vec<_> = body
        .lines()
        .filter(|l| {
            !l.starts_with("__eb_label_")
                || !l.ends_with(':')
                || used.contains(l.trim_end_matches(':'))
        })
        .collect();
    let mut ids = HashMap::new();
    let mut sizes = Vec::new();
    let mut functions = true;
    let mut hot = false;
    let tokens: Vec<_> = lines
        .iter()
        .enumerate()
        .map(|(idx, &line)| {
            // Keep the runtime and embedded switch tables outside all candidates.
            if line.starts_with("__eb_z80_") || line.starts_with("__eb_contract_fail:") {
                functions = false;
            }
            if let Some(name) = line
                .strip_prefix("__eb_fn_")
                .and_then(|s| s.strip_suffix(':'))
            {
                hot = profile.protects(name);
            }
            if line.starts_with("__eb_z80_outline_") {
                functions = true;
                hot = false;
            }
            if !functions || hot {
                return None;
            }
            let (key, size) = if allow_calls {
                if let Some(target) = direct_call(line) {
                    (format!("call {target}"), 3)
                } else if let Some(target) = direct_tail_jump(line)
                    .filter(|_| lines.get(idx + 1).is_none_or(|next| next.ends_with(':')))
                {
                    (format!("call {target}"), 3)
                } else {
                    leaf(line, &aliases)?
                }
            } else {
                leaf(line, &aliases)?
            };
            let id = ids.entry((key, size)).or_insert_with(|| {
                sizes.push(size);
                sizes.len() - 1
            });
            Some(*id)
        })
        .collect();
    let tail_return = |at: usize| lines.get(at).is_some_and(|line| line.trim() == "ret");
    let weights = call_weights(&lines);
    let groups = crate::outline::plan_if(&tokens, &sizes, tail_return, |group| {
        // A final call becomes a tail jump. The helper reuses its return
        // address, so the extraction adds no CALL/RET round trip.
        let last = lines[group.starts[0] + group.length - 1];
        if direct_call(last).is_some() || direct_tail_jump(last).is_some() {
            return true;
        }
        // A jump replacing a terminal RET costs no call.
        let mut calls = 0;
        let mut split_bytes = 0;
        for &at in &group.starts {
            let end = at + group.length;
            if !tail_return(end) {
                calls += weights[at];
                let last = end - 1;
                if branch_test(&lines, last) {
                    let Some(id) = tokens[last] else { return false };
                    split_bytes += sizes[id];
                }
            }
        }
        group.saved >= minimum_saving(calls, split_bytes)
    });
    if groups.is_empty() {
        return None;
    }
    let mut replacements = HashMap::new();
    let mut helpers = String::new();
    let mut saved = 0;
    for (id, group) in groups.iter().enumerate() {
        let id = id + base;
        let label = format!("__eb_z80_outline_{id}");
        let first = group.starts[0];
        writeln!(helpers, "{label}:").unwrap();
        let (last, prefix) = lines[first..first + group.length].split_last()?;
        for line in prefix {
            writeln!(helpers, "{line}").unwrap();
        }
        if let Some(target) = direct_call(last).or_else(|| direct_tail_jump(last)) {
            writeln!(helpers, "    jp {target}").unwrap();
            saved += 1; // the callee consumes the helper's return address
        } else {
            writeln!(helpers, "{last}\n    ret").unwrap();
        }
        saved += group.saved;
        for &site in &group.starts {
            replacements.insert(site, (site + group.length, id));
        }
    }
    let mut rewritten = String::new();
    let mut at = 0;
    let mut calls = 0;
    while at < lines.len() {
        if let Some(&(end, id)) = replacements.get(&at) {
            let ended_with_jp = direct_tail_jump(lines[end - 1]).is_some();
            at = end;
            // Reuse the incoming return address only for an adjacent,
            // unconditional RET or an outlined terminal tail jump.
            let op = if ended_with_jp {
                "jp"
            } else if tail_return(at) {
                at += 1;
                "jp"
            } else {
                calls += 1;
                "call"
            };
            writeln!(rewritten, "    {op} __eb_z80_outline_{id}").unwrap();
        } else {
            writeln!(rewritten, "{}", lines[at]).unwrap();
            at += 1;
        }
    }
    rewritten.push_str(&helpers);
    let stack = original_stack.checked_add(extra_stack(&rewritten)?)?;
    if stack > 256 {
        return None;
    }
    // Every replacement shrinks its region. Branches cannot enter a helper
    // halfway, so no existing relative displacement can get larger.
    let before = super::machine::encoded_bytes(body)?;
    if super::machine::encoded_bytes(&rewritten)?.checked_add(saved)? != before {
        return None;
    }
    let header = header.replacen(
        &format!("__cc8b_stack_required equ {old_stack}\n"),
        &format!("__cc8b_stack_required equ {stack}\n"),
        1,
    );
    let count = groups.len();
    let tails = replacements.len() - calls;
    let output = format!(
        "{header}; Size outlining: {count} helpers, {calls} calls, {tails} tail jumps, {saved} code bytes saved.\n\
         __cc8b_code_start:\n{rewritten}__cc8b_code_end:\n{tail}"
    );
    Some((saved, output))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn optimize(source: &str) -> Option<String> {
        super::optimize(source, &Default::default())
    }

    const BLOCK: &str = "    ld a,(slot)\n    ld (2100),a\n    ld hl,12\n";
    fn program(stack: usize, code: &str) -> String {
        format!("slot equ 2000\nother equ 2000\n__cc8b_stack_required equ {stack}\n__cc8b_code_start:\n{code}__cc8b_code_end:\n")
    }

    #[test]
    fn local_backedges_cover_nested_loops_but_not_other_functions() {
        let body = [
            "__eb_fn_f:",
            "    jp z,__eb_label_done",
            "__eb_label_outer:",
            "    inc a",
            "__eb_label_inner:",
            "    dec c",
            "    jr nz,__eb_label_inner",
            "    djnz __eb_label_outer",
            "__eb_label_done:",
            "    ret",
            "__eb_fn_g:",
            "    jp __eb_label_done",
        ];
        assert_eq!(call_weights(&body), [1, 1, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn nested_calls_are_charged_at_each_entry_to_the_helper() {
        let body = [
            "__eb_fn_start:",
            "    call __eb_z80_outline_0",
            "    jr nz,__eb_z80_outline_0",
            "__eb_z80_outline_0:",
            "__eb_label_loop:",
            "    dec c",
            "    jr nz,__eb_label_loop",
            "    ret",
            "__eb_fn_later:",
            "    jp __eb_z80_outline_0",
        ];
        assert_eq!(call_weights(&body), [1, 1, 1, 3, 6, 6, 3, 3, 1, 1]);
    }

    #[test]
    fn added_calls_need_proportional_savings_and_loops_cost_an_extra_trip() {
        let trial = |block: &str, copies: usize, loops: usize| {
            let mut code = String::new();
            for n in 0..copies {
                let target = if n < loops { "start" } else { "end" };
                writeln!(code, "__eb_fn_f{n}:\n__eb_label_start{n}:").unwrap();
                writeln!(code, "{block}    djnz __eb_label_{target}{n}").unwrap();
                writeln!(code, "    dec c\n__eb_label_end{n}:\n    ret").unwrap();
            }
            plan(&program(32, &code), &Default::default(), true, 32).map(|(bytes, _)| bytes)
        };
        // Four-byte copies save one byte per site less a five-byte helper.
        let small = "    ld a,(slot)\n    inc a\n";
        assert_eq!(trial(small, 6, 0), None);
        assert_eq!(trial(small, 9, 0), None);
        assert_eq!(trial(small, 10, 0), Some(5));
        assert_eq!(trial(small, 10, 1), None);
        // Five copies of a five-byte block save four bytes, enough for
        // three loop sites and two ordinary calls.
        let medium = "    ld a,(slot)\n    cp 7\n";
        assert_eq!(trial(medium, 5, 3), Some(4));
        assert_eq!(trial(medium, 5, 4), None);
        assert_eq!(trial(BLOCK, 6, 6), Some(26));
    }

    #[test]
    fn compare_and_branch_stay_together_when_the_test_alone_pays_for_sharing() {
        let trial = |prefix: &str, test: &str, branch: &str| {
            let mut code = String::new();
            for i in 0..8 {
                writeln!(code, "__eb_fn_f{i}:\n{prefix}    {test}\n    {branch}__eb_label_end{i}\n    dec c\n__eb_label_end{i}:\n    ret").unwrap();
            }
            plan(&program(32, &code), &Default::default(), true, 32)
        };
        let load = "    ld a,(slot)\n";
        assert!(trial(load, "cp 7", "jr nz,").is_none());
        assert!(trial(load, "bit 5,a", "jp z,").is_none());
        // DJNZ uses B, and BIT preserves carry. Neither branch observes
        // the test result, so the usual round-trip threshold applies.
        assert!(trial(load, "cp 7", "djnz ").is_some());
        assert!(trial(load, "bit 5,a", "jr c,").is_some());
        let longer = format!("{load}    ld hl,1234\n");
        assert!(trial(&longer, "cp 7", "jp nc,").is_some());
    }

    #[test]
    fn tail_transfers_do_not_spend_the_round_trip_budget() {
        // Six ordinary calls and a terminal jump save exactly three bytes.
        let small = "    ld a,(slot)\n    inc a\n";
        let mut code = String::new();
        for n in 0..6 {
            writeln!(code, "__eb_fn_f{n}:\n{small}    ret z\n    ret").unwrap();
        }
        writeln!(code, "__eb_fn_g:\n{small}    ret").unwrap();
        let (bytes, text) = plan(&program(32, &code), &Default::default(), true, 32).unwrap();
        assert_eq!(bytes, 3);
        assert_eq!(text.matches("call __eb_z80_outline_0").count(), 6);
        assert_eq!(text.matches("jp __eb_z80_outline_0").count(), 1);

        // A helper ending in a direct call can jump to the original callee.
        let mut code = String::new();
        for n in 0..6 {
            writeln!(
                code,
                "__eb_fn_f{n}:\n    inc a\n    call __eb_fn_g\n    ret z\n    ret"
            )
            .unwrap();
        }
        code.push_str("__eb_fn_g:\n    ret\n");
        let (bytes, text) = plan(&program(32, &code), &Default::default(), true, 32).unwrap();
        assert_eq!(bytes, 2);
        assert!(text.contains("jp __eb_fn_g"));
    }

    #[test]
    fn alias_and_tail_sharing_respect_stack_limit() {
        let calls = format!(
            "f:\n{BLOCK}    inc a\n    ret\ng:\n{}    ret\n",
            BLOCK.replace("slot", "other")
        );
        assert!(optimize(&program(255, &calls)).is_none());
        let compiled = optimize(&program(254, &calls)).unwrap();
        assert!(compiled.contains("__cc8b_stack_required equ 256"));
        assert!(compiled.contains("call __eb_z80_outline_0"));
        assert!(compiled.contains("jp __eb_z80_outline_0"));
        let tails = calls.replace("    inc a\n", "");
        let compiled = optimize(&program(256, &tails)).unwrap();
        assert_eq!(compiled.matches("jp __eb_z80_outline_0").count(), 2);
        assert!(compiled.contains("__cc8b_stack_required equ 256"));
    }

    #[test]
    fn call_sequences_tail_jump_without_losing_real_targets() {
        let mut source = String::new();
        for id in 0..3 {
            source.push_str(&format!(
                "__eb_fn_f{id}:\n    ld a,12\n__eb_label_dead{id}:\n    ld hl,345\n    call __eb_fn_g\n    inc hl\n    ret\n"
            ));
        }
        source.push_str(
            "__eb_fn_g:\n    jr z,__eb_label_keep\n    inc a\n__eb_label_keep:\n    ret\n",
        );
        let compiled = optimize(&program(24, &source)).unwrap();
        assert!(compiled.contains("__eb_label_keep:"));
        assert!(!compiled.contains("__eb_label_dead"));
        assert_eq!(compiled.matches("call __eb_fn_g").count(), 1);
        // The helper is within signed-byte range of all three entries.
        for id in 0..3 {
            let entry = format!("__eb_fn_f{id}:\n    jr __eb_z80_outline_0\n");
            assert!(compiled.contains(&entry), "{compiled}");
        }
        let tails = source.replace("    inc hl\n", "");
        let compiled = optimize(&program(24, &tails)).unwrap();
        assert_eq!(compiled.matches("jr __eb_fn_g").count(), 1);
        assert!(compiled.contains("__cc8b_stack_required equ 24"));
    }

    #[test]
    fn stacked_helpers_count_only_simultaneous_calls() {
        let code =
            "__eb_fn_a:\n    call __eb_z80_outline_0\n    call __eb_z80_outline_0\n    ret\n\
                    __eb_z80_outline_0:\n    call __eb_fn_b\n    ret\n\
                    __eb_fn_b:\n    call nz,__eb_z80_outline_1\n    ret\n\
                    __eb_z80_outline_1:\n    ret\n";
        assert_eq!(super::extra_stack(code), Some(4));
        assert_eq!(
            super::extra_stack(&code.replace("call nz,", "jp nz,")),
            Some(2)
        );
        assert_eq!(
            super::extra_stack(&format!("{code}    jp __eb_fn_a\n")),
            None
        );
    }

    #[test]
    fn control_data_stack_and_location_sensitive_operations_are_barriers() {
        for op in [
            "push af",
            "pop hl",
            "ex (sp),hl",
            "ld sp,hl",
            "ld (slot),sp",
            "ld hl,$+3",
            "dw 1,2,3,4",
            "call f",
            "jp (hl)",
            "ret c",
            "label:",
        ] {
            assert!(leaf(op, &HashMap::new()).is_none(), "{op}");
        }
        let excluded = format!("__eb_z80_helper:\n{BLOCK}{BLOCK}{BLOCK}    ret\n");
        assert!(optimize(&program(32, &excluded)).is_none());
    }
}
