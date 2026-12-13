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
    let mut parts = memory.unwrap_or(operand).split('+');
    let mut address = *aliases.get(parts.next()?)?;
    for part in parts {
        address = address.checked_add(part.parse::<usize>().ok()?)?;
    }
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
    source
        .lines()
        .find_map(|s| s.strip_prefix("__cc8b_stack_required equ "))?
        .parse()
        .ok()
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
    let plain = optimize_body(source, profile);
    if let Some(rotated) = super::rotate_shared::optimize(source, profile) {
        let trial = optimize_body(&rotated, profile).unwrap_or(rotated);
        if matches!((size(&trial),size(plain.as_deref().unwrap_or(source))),(Some(new),Some(old)) if new<old)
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
            for _ in 0..4 {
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
    let best = super::finish::optimize(best.as_deref().unwrap_or(source), profile).or(best);
    super::hoist::optimize(best.as_deref().unwrap_or(source)).or(best)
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
        .filter(|s| s.starts_with("__eb_z80_outline_"))
        .count();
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
        .map(|&line| {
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
            let (key, size) = if allow_calls && direct_call(line).is_some() {
                (line.to_string(), 3)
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
    let groups = crate::outline::plan(&tokens, &sizes, tail_return);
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
        if let Some(target) = direct_call(last) {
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
            at = end;
            // Reuse the incoming return address only for an adjacent,
            // unconditional RET. A label before RET may have other callers.
            let op = if tail_return(at) {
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
        assert_eq!(compiled.matches("jp __eb_z80_outline_").count(), 3);
        let tails = source.replace("    inc hl\n", "");
        let compiled = optimize(&program(24, &tails)).unwrap();
        assert_eq!(compiled.matches("jp __eb_fn_g").count(), 1);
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
