//! Final transfer selection after shared routines and switch tables have
//! settled. Only shorten code. An instruction gets its page size only
//! when this layout actually places the operand on the direct page.
use super::selection::instruction_bytes_in;
use std::collections::{BTreeSet, HashMap};
mod placement;
const ANCHOR: &str = "__cc8b_finish_";

fn inverse(op: &str) -> Option<&'static str> {
    Some(match op {
        "bcc" => "bcs",
        "bcs" => "bcc",
        "beq" => "bne",
        "bne" => "beq",
        "bmi" => "bpl",
        "bpl" => "bmi",
        "bvc" => "bvs",
        "bvs" => "bvc",
        _ => return None,
    })
}

fn private(name: &str) -> bool {
    if name.starts_with("__eb_fn_") {
        return false;
    }
    ["__block", "__internal", "__eb_outline_"]
        .iter()
        .any(|kind| {
            name.rsplit_once(kind)
                .is_some_and(|(_, n)| n.parse::<usize>().is_ok())
        })
}

struct Layout<'a> {
    lines: Vec<&'a str>,
    ops: Vec<(&'a str, &'a str)>,
    labels: HashMap<&'a str, usize>,
    pc: Vec<isize>,
    uses: HashMap<&'a str, usize>,
}

impl<'a> Layout<'a> {
    #[cfg(test)]
    fn new(text: &'a str) -> Option<Self> {
        Self::parse(text, false, &BTreeSet::new())
    }

    fn parse(text: &'a str, mut code: bool, direct: &BTreeSet<String>) -> Option<Self> {
        let lines: Vec<_> = text.lines().collect();
        let mut ops = Vec::with_capacity(lines.len());
        let mut pc = Vec::with_capacity(lines.len());
        let mut labels = HashMap::new();
        let mut uses = HashMap::new();
        let mut pos = 0;
        let mut indirect = false;
        let mut tables = false;
        for (at, line) in lines.iter().enumerate() {
            let s = line.split(';').next()?.trim();
            // Count reads of internal label addresses, including both halves
            // of indirect jump tables in RODATA and exported aliases.
            if !s.ends_with(':') {
                for word in s
                    .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .filter(|s| s.contains("__"))
                {
                    *uses.entry(word).or_default() += 1;
                }
            }
            if !code && s.starts_with(".byte <") && s.contains("__block") {
                tables = true;
            }
            pc.push(pos);
            if s.starts_with(".segment ") {
                code = s == ".segment \"CODE\"";
                ops.push(("", ""));
            } else if !code || s.is_empty() {
                ops.push(("", ""));
            } else if let Some(label) = s.strip_suffix(':') {
                if labels.insert(label, at).is_some() {
                    return None;
                }
                ops.push(("", label));
            } else {
                if s.contains('*') {
                    return None;
                }
                pos += instruction_bytes_in(s, direct)? as isize;
                let (op, arg) = s.split_once(char::is_whitespace).unwrap_or((s, ""));
                let arg = arg.trim();
                // The only supported indirect transfer uses the compiler's
                // explicit split tables. An unknown destination blocks rewriting.
                if op == "jmp" && arg.starts_with('(') {
                    if arg != "(__eb_dst)" {
                        return None;
                    }
                    indirect = true;
                }
                ops.push((op, arg));
            }
        }
        if indirect && !tables {
            return None;
        }
        // Keep the end PC too, so a final group needs no special case.
        pc.push(pos);
        Some(Self {
            lines,
            ops,
            labels,
            pc,
            uses,
        })
    }
    fn target(&self, name: &str) -> Option<usize> {
        let mut i = *self.labels.get(name)?;
        while matches!(self.ops.get(i),Some(("",name)) if !name.is_empty()) {
            i += 1;
        }
        (i < self.lines.len()).then_some(i)
    }
    fn fits(&self, from: usize, to: usize, removed: isize) -> bool {
        let offset = self.pc[to] - self.pc[from] - 2 - if to > from { removed } else { 0 };
        (-128..=127).contains(&offset)
    }
    fn terminal(&self, i: usize) -> bool {
        matches!(self.ops[i].0, "jmp" | "rts" | "rti")
    }

    // NMOS lacks BRA. An immediate load establishes Z, while falling
    // through a conditional branch proves the inverse condition. These
    // facts survive stores, but never a label or an unknown instruction.
    // Run last: the selected branch is no longer a syntactic terminator.
    fn short_jumps(&self) -> Option<String> {
        let mut taken = None;
        let mut patch = HashMap::new();
        for (at, &(op, arg)) in self.ops.iter().enumerate() {
            taken = match op {
                "lda" | "ldx" | "ldy" => super::register_constants::immediate(arg).map(|v| {
                    if v == 0 {
                        "beq"
                    } else {
                        "bne"
                    }
                }),
                "clc" => Some("bcc"),
                "sec" => Some("bcs"),
                "sta" | "stx" | "sty" => taken,
                "jmp" => {
                    if let Some(branch) = taken {
                        if self.target(arg).is_some_and(|to| self.fits(at, to, 1)) {
                            patch.insert(at, format!("    {branch} {arg}"));
                        }
                    }
                    None
                }
                _ => inverse(op),
            };
        }
        self.render(patch)
    }
    fn render(&self, patch: HashMap<usize, String>) -> Option<String> {
        if patch.is_empty() {
            return None;
        }
        let mut out = String::new();
        for (at, line) in self.lines.iter().enumerate() {
            let line = patch.get(&at).map_or(*line, String::as_str);
            if !line.is_empty() {
                out.push_str(line);
                out.push('\n');
            }
        }
        Some(out)
    }

    // A branch or table entry can target a label immediately before
    // the JMP. Only cross unused aliases generated by this backend.
    fn fallthrough_jump(&self, mut at: usize) -> Option<(usize, &str)> {
        while let Some(&("", name)) = self.ops.get(at) {
            if !private(name) || self.uses.contains_key(name) {
                return None;
            }
            at += 1;
        }
        let &("jmp", name) = self.ops.get(at)? else {
            return None;
        };
        Some((at, name))
    }

    // Thread only direct transfers. Each pass shortens a chain by one
    // hop. Retain every label that can also be reached by fallthrough.
    fn jumps(&self) -> Option<String> {
        let mut patch = HashMap::new();
        let mut dead = false;
        for (i, &(op, arg)) in self.ops.iter().enumerate() {
            if op.is_empty() && private(arg) && !self.uses.contains_key(arg) {
                continue;
            }
            if dead && (op == "rts" || op == "jmp" && self.labels.contains_key(arg)) {
                patch.insert(i, String::new());
                continue;
            }
            dead = self.terminal(i);
            let branch = inverse(op);
            if !matches!(op, "jmp" | "jsr") && branch.is_none() {
                continue;
            }
            let Some(dst) = self.target(arg) else {
                continue;
            };
            if op != "jsr" && dst > i && self.pc[dst] == self.pc[i + 1] {
                patch.insert(i, String::new());
                continue;
            }
            // The alternate edge may now fit the relative form.
            if let Some(other) = branch {
                if let Some((jump, to)) = self.fallthrough_jump(i + 1) {
                    if dst > jump
                        && self.pc[dst] == self.pc[jump] + 3
                        && self.target(to).is_some_and(|j| self.fits(i, j, 3))
                    {
                        patch.insert(i, format!("    {other} {to}"));
                        patch.insert(jump, String::new());
                        continue;
                    }
                }
            }
            if patch.contains_key(&i) {
                continue;
            }
            let (next, to) = self.ops[dst];
            if op == "jmp" && next == "rts" {
                patch.insert(i, "    rts".into());
            } else if next == "jmp"
                && to != arg
                && self
                    .target(to)
                    .is_some_and(|j| j != i && (branch.is_none() || self.fits(i, j, 0)))
            {
                patch.insert(i, format!("    {op} {to}"));
            }
        }
        self.render(patch)
    }

    // A 6502 load changes N/Z. It may cross only a carry or overflow
    // branch, and only if *both* arms perform the same reads in order.
    fn loads(&self) -> Option<String> {
        let mut patch = HashMap::new();
        for (i, &(op, name)) in self.ops.iter().enumerate() {
            if !matches!(op, "bcc" | "bcs" | "bvc" | "bvs")
                || !private(name)
                || self.uses.get(name) != Some(&1)
            {
                continue;
            }
            let Some(&label) = self.labels.get(name) else {
                continue;
            };
            if label <= i || !self.terminal(label - 1) {
                continue;
            }
            let mut n = 1;
            while i + n < label
                && label + n < self.ops.len()
                && matches!(self.ops[i + n].0, "lda" | "ldx" | "ldy")
                && self.ops[i + n] == self.ops[label + n]
            {
                patch.insert(i + n - 1, self.lines[i + n].to_owned());
                patch.insert(label + n, String::new());
                n += 1;
            }
            if n > 1 {
                patch.insert(i + n - 1, self.lines[i].to_owned());
            }
        }
        self.render(patch)
    }

    // A compiler-owned call always returns to the next instruction.
    // An unknown routine might inspect or consume bytes at the return PC.
    fn shareable(&self, at: usize) -> bool {
        let (op, arg) = self.ops[at];
        !op.is_empty()
            && inverse(op).is_none()
            && !self.terminal(at)
            && !matches!(op, "brk" | "php" | "plp" | "pha" | "pla" | "tsx" | "txs")
            && (op != "jsr" || arg.starts_with("__eb_fn_") || arg.starts_with("__eb_outline_"))
    }

    // The two arms end with the same instructions, but one reaches the
    // join by JMP and one falls through. Move that existing JMP back to
    // the matching suffix. No extra transfer or return address is needed.
    fn joins(&self) -> Option<String> {
        let mut patch = HashMap::new();
        let mut keep = vec![false; self.lines.len()];
        for (i, &(op, name)) in self.ops.iter().enumerate() {
            if op != "jmp" || !private(name) || keep[i] {
                continue;
            }
            let Some(&end) = self.labels.get(name) else {
                continue;
            };
            let mut n = 0;
            // The jump can also be a loop backedge. The earlier suffix
            // stops at the start of the image, the later one at the
            // intervening label or JMP. Neither can cross the other.
            while n < i && n < end {
                let (src, dst) = (i - n - 1, end - n - 1);
                if !self.shareable(src)
                    || self.ops[src] != self.ops[dst]
                    || keep[src]
                    || patch.contains_key(&src)
                    || patch
                        .get(&dst)
                        .is_some_and(|l: &String| !l.starts_with(ANCHOR))
                {
                    break;
                }
                n += 1;
            }
            if n == 0 {
                continue;
            }
            let donor = end - n;
            let label = format!("{ANCHOR}join_{donor}");
            keep[donor..end].fill(true);
            patch.insert(donor, format!("{label}:\n{}", self.lines[donor]));
            for k in i - n..i {
                patch.insert(k, String::new());
            }
            patch.insert(i, format!("    jmp {label}"));
        }
        self.render(patch)
    }

    // Two labels can name the same jump destination. Only equate
    // different names when both resolve to the same instruction.
    fn same_step(&self, a: usize, b: usize) -> bool {
        let left = self.ops[a];
        let right = self.ops[b];
        left == right
            || (left.0 == "jmp"
                && right.0 == "jmp"
                && self
                    .target(left.1)
                    .is_some_and(|to| self.target(right.1) == Some(to)))
    }

    // The native 65816 selector can still use a routine's return ABI
    // and private storage after this pass. Do not give instructions
    // from one routine the register-liveness assumptions of another.
    // A bare RTS or JMP cannot change a register or flag.
    fn compatible_exit(&self, branch: usize, end: usize, copy: &[usize]) -> bool {
        if copy.len() == 1 {
            return true;
        }
        let from = branch.min(copy[0]);
        let to = end.max(copy[copy.len() - 1]);
        self.ops[from..=to]
            .iter()
            .all(|(op, name)| !op.is_empty() || (!name.is_empty() && !name.starts_with("__eb_")))
    }

    // A removable path is straight-line code up to a return or a direct
    // jump. Keep all entries referenced by branches, tables or exports.
    fn exit_end(&self, branch: usize, next: usize) -> Option<usize> {
        let start = branch + 1;
        let last = (start..next).rfind(|&i| !self.ops[i].0.is_empty())?;
        let (op, arg) = self.ops[last];
        if !(op == "rts" || op == "jmp" && !arg.starts_with('(')) {
            return None;
        }
        (start..last)
            .all(|i| {
                let (op, name) = self.ops[i];
                if op.is_empty() {
                    private(name) && !self.uses.contains_key(name)
                } else {
                    self.shareable(i)
                }
            })
            .then_some(last)
    }

    // Bcc body / exit / body: can instead branch on the inverse
    // condition to an identical nearby exit. A single RTS and a far
    // JMP are both common cases. No new call, stack slot or jump.
    fn exits(&self) -> Option<String> {
        // Private labels need no space. Retain segment and entry barriers
        // so a donor cannot span two independently movable sections.
        let code: Vec<_> = (0..self.ops.len())
            .filter(|&i| !self.ops[i].0.is_empty() || !private(self.ops[i].1))
            .collect();
        let mut patch = HashMap::<usize, String>::new();
        let mut keep = vec![false; self.ops.len()];
        for (pos, &i) in code.iter().enumerate() {
            let (op, name) = self.ops[i];
            let Some(other) = inverse(op) else { continue };
            let Some(next) = self.target(name) else {
                continue;
            };
            let bytes = self.pc[next] - self.pc[i] - 2;
            if !(1..=127).contains(&bytes) {
                continue;
            }
            let Some(end) = self.exit_end(i, next) else {
                continue;
            };
            let until = code.partition_point(|&j| j <= end);
            let path = &code[pos + 1..until];
            if path.iter().any(|&j| keep[j] || patch.contains_key(&j)) {
                continue;
            }
            // For forward edges, branch displacement is measured after
            // removing this copy. Other edits can only shorten the span.
            let low = code.partition_point(|&j| self.pc[j] < self.pc[i] + 2 - 128);
            let high = code.partition_point(|&j| self.pc[j] <= self.pc[next] + 127);
            let donor = (low..high)
                .filter_map(|at| code.get(at..at + path.len()))
                .filter(|copy| copy[0] != path[0] && self.fits(i, copy[0], bytes))
                .filter(|copy| {
                    path.iter().zip(*copy).all(|(&a, &b)| {
                        self.same_step(a, b) && !patch.get(&b).is_some_and(String::is_empty)
                    })
                })
                .filter(|copy| self.compatible_exit(i, end, copy))
                .min_by_key(|copy| self.pc[i].abs_diff(self.pc[copy[0]]));
            let Some(donor) = donor else { continue };
            let first = donor[0];
            let kind = if self.ops[first].0 == "rts" {
                "rts"
            } else {
                "exit"
            };
            let label = format!("{ANCHOR}{kind}_{first}");
            for &j in donor {
                keep[j] = true;
            }
            patch.insert(first, format!("{label}:\n{}", self.lines[first]));
            patch.insert(i, format!("    {other} {label}"));
            for &j in path {
                patch.insert(j, String::new());
            }
        }
        self.render(patch)
    }
}

/// Reordering a function can lengthen an existing branch as well as
/// introduce a new one. Check every displacement before accepting it.
pub(super) fn branches_fit(body: &str) -> bool {
    Layout::parse(body, true, &BTreeSet::new()).is_some_and(|layout| {
        layout.ops.iter().enumerate().all(|(i, &(op, target))| {
            inverse(op).is_none()
                || layout
                    .target(target)
                    .is_some_and(|to| layout.fits(i, to, 0))
        })
    })
}

pub(super) fn simplify_jumps(source: &str, direct: &BTreeSet<String>) -> Option<String> {
    if source.contains(ANCHOR) {
        return None;
    }
    let mut best = None;
    for _ in 0..4 {
        let layout = Layout::parse(best.as_deref().unwrap_or(source), false, direct)?;
        let Some(next) = layout.jumps() else { break };
        best = Some(next);
    }
    best
}

pub(super) fn optimize(source: &str, direct: &BTreeSet<String>) -> Option<String> {
    if source.contains(ANCHOR) {
        return None;
    }
    let mut best = simplify_jumps(source, direct);
    // Shared exits and routine placement can bring a previously long edge
    // into range. Revisit jumps before replacing terminators with branches.
    // A pass that finds nothing leaves every displacement valid. Reparse
    // the listing only after a successful substitution.
    type Pass = fn(&Layout<'_>) -> Option<String>;
    let passes: [Pass; 6] = [
        |l| l.loads(),
        |l| l.joins(),
        |l| l.exits(),
        |l| l.fallthrough(),
        |l| l.jumps(),
        |l| l.short_jumps(),
    ];
    let mut pending = passes.into_iter();
    while pending.len() != 0 {
        let layout = Layout::parse(best.as_deref().unwrap_or(source), false, direct)?;
        let Some(next) = pending.find_map(|pass| pass(&layout)) else {
            break;
        };
        best = Some(next);
    }
    best
}

/// Only the flat NMOS linker guarantees a page-aligned CODE origin.
/// Work on the winning layout after all instruction sizes have settled.
pub(super) fn place_pages(source: &str, direct: &BTreeSet<String>) -> Option<String> {
    Layout::parse(source, false, direct)?.pages()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simplify_jumps(source: &str) -> Option<String> {
        super::simplify_jumps(source, &BTreeSet::new())
    }

    fn optimize(source: &str) -> Option<String> {
        super::optimize(source, &BTreeSet::new())
    }

    fn code(body: &str) -> String {
        format!(".segment \"CODE\"\n__eb_fn_sample:\n{body}\n")
    }

    #[test]
    fn branches_can_share_a_sequence_and_jump_to_different_aliases() {
        let input = code(
            "    bne more\n    txa\n    jsr __eb_fn_save\n    jmp f__block1\n\
             more:\n    inx\n    txa\nf__internal8:\n    jsr __eb_fn_save\n    jmp f__block2\n\
             f__block1:\nf__block2:\n    rts",
        );
        let output = Layout::new(&input).unwrap().exits().unwrap();
        assert_eq!(output.matches("jsr __eb_fn_save").count(), 1);
        assert!(output.contains("beq __cc8b_finish_exit_"));
        assert_eq!(output.matches("txa").count(), 1);
        assert!(output.contains("f__internal8:"));
        let nested = input.replace("jsr __eb_fn_save", "bcs more");
        let result = Layout::new(&nested).unwrap().exits().unwrap();
        assert!(result.contains("bne more"));
        assert_eq!(result.matches("txa").count(), 2);
        assert_eq!(result.matches("jmp f__block").count(), 1);
        for changed in [
            input.replacen("txa", "tya", 1),
            input.replacen("jmp f__block2", "jmp other", 1),
            input.replace("__eb_fn_save", "external"),
            input.replace("txa", "pla"),
            input.replace("jsr __eb_fn_save", "bcs external"),
            input.replace("f__block1:\nf__block2:", "f__block1:\n    inx\nf__block2:"),
        ] {
            assert!(
                Layout::new(&changed).unwrap().exits().is_none(),
                "{changed}"
            );
        }
    }

    #[test]
    fn shared_instructions_stay_with_their_return_abi() {
        for boundary in ["__eb_fn_other:", "__eb_outline_8:", ".segment \"CODE\""] {
            let input = code(&format!(
                "    bcc more\n    lda #0\n    sta result\n    rts\nmore:\n    jmp external\n\
                 {boundary}\n    lda #0\n    sta result\n    rts"
            ));
            assert!(Layout::new(&input).unwrap().exits().is_none(), "{input}");
        }
    }

    #[test]
    fn shared_exits_do_not_remove_other_entries_or_the_last_copy() {
        let input = code(
            "    bcc more\n    lda #7\nf__block2:\n    rts\n\
             more:\n    bpl done\n    lda #7\n    rts\n\
             done:\n    jmp external",
        );
        let output = Layout::new(&input).unwrap().exits().unwrap();
        assert_eq!(output.matches("lda #7").count(), 1);
        assert_eq!(output.matches("rts").count(), 1);
        assert!(output.contains("bcs __cc8b_finish_exit_"));
        for visible in [
            input.replace("f__block2:", "public_alias:"),
            format!("{input}    jmp f__block2\n"),
            format!("{input}.segment \"RODATA\"\n.byte <f__block2\n"),
        ] {
            let output = Layout::new(&visible).unwrap().exits().unwrap_or(visible);
            assert!(output.contains("bcc more"));
            assert!(output.contains(":\n    rts\nmore:"), "{output}");
        }
    }

    #[test]
    fn shared_jumps_measure_distance_after_removing_the_source() {
        for (forward, limit) in [(true, 127), (false, 123)] {
            for gap in limit..=limit + 1 {
                let skip = "    bcs body\n    jmp far\nbody:\n";
                let target = "    jmp far\n";
                let pad = "    nop\n".repeat(gap);
                let input = if forward {
                    code(&format!("{skip}{pad}{target}"))
                } else {
                    code(&format!("{target}{pad}{skip}    rts"))
                };
                let changed = Layout::new(&input).unwrap().exits();
                assert_eq!(
                    changed.is_some(),
                    gap == limit,
                    "forward={forward}, gap={gap}"
                );
                if let Some(output) = changed {
                    assert_eq!(output.matches("jmp far").count(), 1);
                    assert!(output.contains("bcc __cc8b_finish_exit_"));
                }
            }
        }
    }

    #[test]
    fn placed_operands_can_make_forward_and_backward_branches_reachable() {
        let direct = BTreeSet::from(["__eb_obj_array".to_owned(), "span__local0".to_owned()]);
        for (operand, short) in [
            ("lda __eb_obj_array+0,x", true),
            ("lda __eb_obj_array+0,y", false),
            ("ldx __eb_obj_array+0,y", true),
            ("sta span__local0+1", true),
            ("sta span__local1+1", false),
        ] {
            for backward in [false, true] {
                for extra in [0, 1] {
                    // After removing JMP, the short form spans +127 or -128.
                    let count = if backward { 124 } else { 125 };
                    let gap = format!("    {operand}\n{}", "    nop\n".repeat(count + extra));
                    let edges = "    bcs hit\n    jmp miss\nhit:\n";
                    let input = if backward {
                        code(&format!("miss:\n{gap}{edges}    lda #1\n    rts"))
                    } else {
                        code(&format!("{edges}{gap}miss:\n    lda #1\n    rts"))
                    };
                    for page in [&direct, &BTreeSet::new()] {
                        let result =
                            super::simplify_jumps(&input, page).unwrap_or_else(|| input.clone());
                        let expected = !page.is_empty() && short && extra == 0;
                        assert_eq!(
                            result.contains("bcc miss"),
                            expected,
                            "{operand}, backward={backward}"
                        );
                        assert_eq!(result.contains("jmp miss"), !expected);
                    }
                }
            }
        }
    }

    #[test]
    fn long_branch_can_cross_only_unused_private_aliases() {
        let body = |aliases: &str, gap| {
            code(&format!(
                "    bcs hit\n{aliases}    jmp miss\nhit:\n{}miss:\n    lda #1\n    rts",
                "    nop\n".repeat(gap)
            ))
        };
        let aliases = "sample__internal3:\nsample__block7:\n";
        for gap in [127, 128] {
            let input = body(aliases, gap);
            let output = simplify_jumps(&input).unwrap_or(input);
            assert_eq!(output.contains("bcc miss"), gap == 127, "{output}");
            assert_eq!(output.contains("jmp miss"), gap != 127, "{output}");
        }
        for input in [
            body("external:\n", 10),
            // The first branch reaches the alias but cannot be threaded to miss.
            body(aliases, 127).replace("    bcs hit", "    bmi sample__block7\n    bcs hit"),
            format!(
                "{}.segment \"RODATA\"\n    .byte <sample__internal3\n",
                body(aliases, 10)
            ),
        ] {
            let output = simplify_jumps(&input).unwrap_or(input);
            assert!(
                output.contains("bcs hit") && output.contains("jmp miss"),
                "{output}"
            );
        }
    }

    #[test]
    fn short_jumps_need_a_unique_path_and_a_reachable_destination() {
        for (prefix, branch) in [
            ("lda #0\n    sta output", "beq"),
            ("ldx #$ff", "bne"),
            ("bcc elsewhere", "bcs"),
        ] {
            for gap in [127, 128] {
                let text = code(&format!(
                    "    {prefix}\n    jmp end\nelsewhere:\n{}end:\n    rts",
                    "    nop\n".repeat(gap)
                ));
                let result = Layout::new(&text).unwrap().short_jumps().unwrap_or(text);
                assert_eq!(result.contains(&format!("{branch} end")), gap == 127);
            }
        }
        for extra in ["entry:", "    bit port", "    jsr other", "    lda input"] {
            let text = code(&format!(
                "    ldy #0\n{extra}\n    jmp end\n    nop\nend:\n    rts"
            ));
            assert!(Layout::new(&text).unwrap().short_jumps().is_none());
        }
    }

    #[test]
    fn load_prefix_preserves_flags_and_rejects_multiple_entries() {
        let loads = "    lda (__eb_src),y\n    ldx port\n";
        let input=code(&format!("    bcc sample__block1\n{loads}    adc #1\n    rts\nsample__block1:\n{loads}    sbc #1\n    rts"));
        let result = optimize(&input).unwrap();
        assert_eq!(result,code(&format!("{loads}    bcc sample__block1\n    adc #1\n    rts\nsample__block1:\n    sbc #1\n    rts")));
        for branch in ["beq", "bne", "bmi", "bpl"] {
            assert!(optimize(&input.replace("bcc", branch)).is_none());
        }
        for extra in [
            "    jmp (unknown)",
            "    jmp (__eb_dst)",
            ".segment \"RODATA\"\n    .byte <sample__block1",
            ".export alias := sample__block1",
        ] {
            assert!(optimize(&format!("{input}{extra}\n")).is_none());
        }
        assert!(optimize(&input.replacen("    rts", "    nop", 1)).is_none());
        assert!(optimize(&input.replace("lda (__eb_src),y", "sta (__eb_dst),y")).is_none());
    }

    #[test]
    fn join_keeps_common_writes_and_skips_nonidentical_effects() {
        let body = "    sta port\n    lda next\n";
        let input=code(&format!("    bne sample__block2\n    lda #0\n{body}    jmp sample__block3\nsample__block2:\n    lda #1\n{body}sample__block3:\n    adc #2\n    rts"));
        let result = optimize(&input).unwrap();
        assert!(result.contains("    beq __cc8b_finish_join_"));
        assert_eq!(result.matches(body).count(), 1);
        assert!(result.contains(&format!("{body}sample__block3:")));
        assert!(optimize(&input.replacen("lda next", "lda elsewhere", 1)).is_none());
    }

    #[test]
    fn loop_backedge_shares_the_initial_store_without_retargeting_other_entries() {
        let input = code(
            "    lda #0\n    sta port\nsample__block1:\n    adc #1\n    bcs done\n    sta port\n    jmp sample__block1\ndone:\n    rts",
        );
        let output = Layout::new(&input).unwrap().joins().unwrap();
        assert_eq!(output.matches("sta port").count(), 1);
        let target = output
            .split_once("    jmp ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        assert!(output.contains(&format!("{target}:\n    sta port\nsample__block1:")));
        for edit in ["    sta other", "    bcc sample__block1", "    pha"] {
            let changed = input.replacen("    sta port", edit, 1);
            assert!(Layout::new(&changed).unwrap().joins().is_none());
        }
    }

    #[test]
    fn jump_threading_preserves_else_entries_and_terminates_on_loops() {
        let input=code("    jmp sample__block1\n    rts\nsample__block1:\n    jmp done\nother:\n    lda #7\ndone:\n    rts");
        let result = optimize(&input).unwrap();
        assert!(!result.contains("jmp "));
        assert!(result.contains("other:\n    lda #7\ndone:\n    rts"));
        assert!(optimize(&code("one:\n    jmp one")).is_none());
        let table=code("    jmp done\nsample__block1:\n    rts\ndone:\n    lda #1\n    rts\n.segment \"RODATA\"\n    .byte <sample__block1");
        assert!(optimize(&table).is_none());
    }

    #[test]
    fn return_and_long_branch_ranges_include_the_displacement_byte() {
        for count in [127, 128] {
            let gap = "    nop\n".repeat(count);
            let input = code(&format!("    bne target\n    rts\ntarget:\n{gap}    rts"));
            let code_after = optimize(&input).unwrap_or(input);
            assert_eq!(code_after.contains("beq __cc8b_finish_rts_"), count == 127);
            let input = code(&format!(
                "    bcs skip\n    jmp target\nskip:\n{gap}target:\n    lda #0\n    rts"
            ));
            let code_after = optimize(&input).unwrap_or(input);
            assert_eq!(code_after.contains("bcc target"), count == 127);
        }
        for count in [125, 126] {
            let gap = "    nop\n".repeat(count);
            let input = code(&format!(
                "    rts\n{gap}    bne target\n    rts\ntarget:\n    jmp external"
            ));
            let code_after = optimize(&input).unwrap_or(input);
            assert_eq!(code_after.contains("beq __cc8b_finish_rts_"), count == 125);
        }
    }
}
