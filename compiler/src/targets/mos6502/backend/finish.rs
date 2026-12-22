//! Final transfer selection after shared routines and switch tables have
//! settled. Only shorten code. The existing size model overestimates any
//! optional zero-page promotion, so new branches fit either frame layout.
use super::selection::instruction_bytes;
use std::collections::HashMap;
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
    fn new(text: &'a str) -> Option<Self> {
        Self::parse(text, false)
    }

    fn parse(text: &'a str, mut code: bool) -> Option<Self> {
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
                pos += instruction_bytes(s)? as isize;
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
                let (op, arg) = self.ops[src];
                if op.is_empty()
                    || inverse(op).is_some()
                    || self.terminal(src)
                    || matches!(op, "brk" | "php" | "plp" | "pha" | "pla" | "tsx" | "txs")
                    || (op == "jsr"
                        && !arg.starts_with("__eb_fn_")
                        && !arg.starts_with("__eb_outline_"))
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

    // Bcc body / RTS / body: can branch on the inverse condition to
    // another bare RTS. Never delete a chosen destination. Branch and
    // return both preserve A, X, Y and the complete processor status.
    fn returns(&self) -> Option<String> {
        let mut patch = HashMap::new();
        let anchors: Vec<_> = (1..self.ops.len())
            .filter(|&i| self.ops[i].0 == "rts" && inverse(self.ops[i - 1].0).is_none())
            .collect();
        for (i, &(op, arg)) in self.ops.iter().enumerate() {
            let Some(other) = inverse(op) else { continue };
            if self.ops.get(i + 1) != Some(&("rts", ""))
                || !self
                    .target(arg)
                    .is_some_and(|j| j > i + 1 && self.pc[j] == self.pc[i] + 3)
            {
                continue;
            }
            let Some(&target) = anchors
                .iter()
                .filter(|&&j| self.fits(i, j, 1))
                .min_by_key(|&&j| self.pc[i].abs_diff(self.pc[j]))
            else {
                continue;
            };
            let label = format!("{ANCHOR}rts_{target}");
            patch.insert(target, format!("{label}:\n{}", self.lines[target]));
            patch.insert(i, format!("    {other} {label}"));
            patch.insert(i + 1, String::new());
        }
        self.render(patch)
    }
}

/// Reordering a function can lengthen an existing branch as well as
/// introduce a new one. Check every displacement before accepting it.
pub(super) fn branches_fit(body: &str) -> bool {
    Layout::parse(body, true).is_some_and(|layout| {
        layout.ops.iter().enumerate().all(|(i, &(op, target))| {
            inverse(op).is_none()
                || layout
                    .target(target)
                    .is_some_and(|to| layout.fits(i, to, 0))
        })
    })
}

pub(super) fn simplify_jumps(source: &str) -> Option<String> {
    if source.contains(ANCHOR) {
        return None;
    }
    let mut best = None;
    for _ in 0..4 {
        let Some(next) = Layout::new(best.as_deref().unwrap_or(source))?.jumps() else {
            break;
        };
        best = Some(next);
    }
    best
}

pub(super) fn optimize(source: &str) -> Option<String> {
    if source.contains(ANCHOR) {
        return None;
    }
    let mut best = simplify_jumps(source);
    if let Some(next) = Layout::new(best.as_deref().unwrap_or(source))?.loads() {
        best = Some(next);
    }
    if let Some(next) = Layout::new(best.as_deref().unwrap_or(source))?.joins() {
        best = Some(next);
    }
    if let Some(next) = Layout::new(best.as_deref().unwrap_or(source))?.returns() {
        best = Some(next);
    }
    if let Some(next) = Layout::new(best.as_deref().unwrap_or(source))?.fallthrough() {
        best = Some(next);
    }
    if let Some(next) = Layout::new(best.as_deref().unwrap_or(source))?.short_jumps() {
        best = Some(next);
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(body: &str) -> String {
        format!(".segment \"CODE\"\n__eb_fn_sample:\n{body}\n")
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
