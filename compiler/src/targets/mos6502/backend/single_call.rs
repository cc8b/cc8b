//! A private body with exactly one call site can borrow that site's
//! continuation. Keep the already allocated operands and ABI intact.
//! This avoids extending temporary lifetimes or growing the frame arena.
use super::*;
use std::borrow::Cow;

fn merge(caller: &str, callee: &str, name: &str) -> Option<String> {
    let entry = format!("__eb_fn_{name}");
    let call = format!("jsr {entry}");
    let done = format!("{name}__inline_exit");
    let (comments, body) = callee.split_once(&format!("{entry}:\n"))?;
    let body = body.trim_end();
    let (code, last) = body.rsplit_once('\n').unwrap_or(("", body));
    if last.trim() != "rts"
        || comments
            .lines()
            .any(|l| !l.trim().is_empty() && !l.trim().starts_with(';'))
        || code.lines().filter(|l| l.trim() == "rts").count() > 2
        || body.contains(&done)
        || caller.contains(&done)
    {
        return None;
    }
    let mut result = String::with_capacity(caller.len() + callee.len());
    let mut found = false;
    for line in caller.lines() {
        if line.trim() != call {
            writeln!(result, "{line}").unwrap();
            continue;
        }
        if found {
            return None;
        }
        found = true;
        result.push_str(comments);
        let mut exits = false;
        for instruction in code.lines() {
            if instruction.trim() == "rts" {
                writeln!(result, "    jmp {done}").unwrap();
                exits = true;
            } else {
                writeln!(result, "{instruction}").unwrap();
            }
        }
        if exits {
            writeln!(result, "{done}:").unwrap();
        }
    }
    // Short branches in either body can grow, including branches to
    // formerly adjacent returns. Reject any unproved displacement.
    (found && finish::branches_fit(&result)).then_some(result)
}

pub(super) fn append(
    assembly: &mut String,
    bodies: &[selection::Candidate],
    program: &Program,
    graph: &CallGraph,
    profile: &crate::profile::Profile,
) {
    // Rechecking a growing caller for every sibling (or wrapper) could
    // otherwise be quadratic. Charge failed attempts too. Remaining sites
    // are already valid calls and never trigger another layout.
    let mut budget = bodies
        .iter()
        .map(|b| b.text.len())
        .sum::<usize>()
        .saturating_mul(4);
    let mut text: Vec<_> = bodies
        .iter()
        .map(|b| Cow::Borrowed(b.text.as_str()))
        .collect();
    let mut removed = BTreeSet::new();
    for &id in graph.order.iter().rev() {
        let f = &program.functions[id];
        let CallSites::One(caller) = graph.sites[id] else {
            continue;
        };
        if !bodies[id].switches.tables.is_empty()
            || !bodies[caller].switches.tables.is_empty()
            || !graph.private[id]
            || profile.protects(&f.name) && !profile.protects(&program.functions[caller].name)
        {
            continue;
        }
        let Some(remaining) = budget.checked_sub(text[caller].len() + text[id].len()) else {
            continue;
        };
        budget = remaining;
        if let Some(merged) = merge(&text[caller], &text[id], &f.name) {
            text[caller] = Cow::Owned(merged);
            text[id] = Cow::Borrowed("");
            removed.insert(format!(".export .ident(\"{0}\") := __eb_fn_{0}", f.name));
        }
    }
    if !removed.is_empty() {
        *assembly = assembly
            .lines()
            .filter(|line| !removed.contains(*line))
            .map(|line| format!("{line}\n"))
            .collect();
    }
    for (body, text) in bodies.iter().zip(text) {
        body.append_text(assembly, &text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_the_call_continuation_only_when_every_branch_still_fits() {
        let caller = "start:\n    jsr __eb_fn_child\n    lda #3\n    rts\n";
        let child =
            "__eb_fn_child:\n    beq finish\n    lda #2\n    rts\nfinish:\n    lda #1\n    rts\n";
        let out = merge(caller, child, "child").unwrap();
        assert!(!out.contains("jsr"));
        assert!(out.contains("jmp child__inline_exit"));
        assert!(out.contains("child__inline_exit:\n    lda #3"));
        let long = format!(
            "    beq end\n{}    jsr __eb_fn_child\nend:\n    rts\n",
            "    nop\n".repeat(124)
        );
        assert!(finish::branches_fit(&long));
        assert!(merge(&long, child, "child").is_none());
        assert!(merge(&format!("{caller}{caller}"), child, "child").is_none());
        assert!(merge(caller, &child.replace("lda #2", "rts\n    rts"), "child").is_none());
    }
}
