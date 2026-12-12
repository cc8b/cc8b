//! Opt-in sharing after all ABI, register and switch selection is complete.
//! Leaf calls preserve registers and flags, cost 27 T-states including RET,
//! and require two bytes of the reserved hardware stack. No nested extraction.
use super::machine::{bytes, Line};
use std::collections::HashMap;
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

fn leaf(line: &str, aliases: &HashMap<&str, usize>) -> Option<(String, usize)> {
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

pub(super) fn optimize(source: &str, profile: &crate::profile::Profile) -> Option<String> {
    let (header, rest) = source.split_once("__cc8b_code_start:\n")?;
    let (body, tail) = rest.split_once("__cc8b_code_end:\n")?;
    if body.lines().any(|s| s.starts_with("__eb_z80_outline_")) {
        return None;
    }
    let aliases: HashMap<&str, usize> = header
        .lines()
        .filter_map(|s| {
            let (name, n) = s.split_once(" equ ")?;
            Some((name, n.parse().ok()?))
        })
        .collect();
    let old_stack = *aliases.get("__cc8b_stack_required")?;
    let lines: Vec<_> = body.lines().collect();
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
            if !functions || hot {
                return None;
            }
            let (key, size) = leaf(line, &aliases)?;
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
        let label = format!("__eb_z80_outline_{id}");
        let first = group.starts[0];
        writeln!(helpers, "{label}:").unwrap();
        for line in &lines[first..first + group.length] {
            writeln!(helpers, "{line}").unwrap();
        }
        helpers.push_str("    ret\n");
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
    let stack = old_stack.checked_add(if calls > 0 { 2 } else { 0 })?;
    if stack > 256 {
        return None;
    }
    rewritten.push_str(&helpers);
    // Every replacement shrinks its region. Branches cannot enter a leaf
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
    Some(format!("{header}; Size outlining: {} leaves, {calls} calls, {} tail jumps, {saved} code bytes saved.\n__cc8b_code_start:\n{rewritten}__cc8b_code_end:\n{tail}",groups.len(),replacements.len()-calls))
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
