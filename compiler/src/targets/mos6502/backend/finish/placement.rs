//! Order whole routines along direct tail jumps. Keep both endpoints of
//! every relative branch in the same group, even a branch to another
//! routine's shared return. Placement can only shorten such a span.
use super::{inverse, Layout};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

fn entry(name: &str) -> bool {
    name.starts_with("__eb_fn_") || name.starts_with("__eb_outline_")
}

impl Layout<'_> {
    pub(super) fn fallthrough(&self) -> Option<String> {
        let first = self
            .lines
            .iter()
            .position(|s| s.trim() == ".segment \"CODE\"")?
            + 1;
        // For each branch, record the last line that must travel with its
        // first line. A running maximum also covers overlapping intervals.
        let mut through = vec![0; self.ops.len()];
        for (at, &(op, arg)) in self.ops.iter().enumerate() {
            if inverse(op).is_some() {
                let to = *self.labels.get(arg)?;
                let left = at.min(to);
                through[left] = through[left].max(at.max(to));
            }
        }

        let mut ranges = Vec::new();
        let mut entries = HashSet::new();
        let mut start = first;
        let mut last_op = None;
        let mut limit = 0;
        for (at, &(op, arg)) in self.ops.iter().enumerate().skip(first) {
            if op.is_empty() && entry(arg) {
                entries.insert(self.pc[at]);
                if let Some(end) = last_op.filter(|&i| self.terminal(i)) {
                    // Keep any additional labels at the entry with that
                    // entry. A branch to such an alias pins the boundary.
                    if limit <= end {
                        ranges.push(start..end + 1);
                        start = end + 1;
                        last_op = None;
                    }
                }
            }
            limit = limit.max(through[at]);
            if !op.is_empty() {
                last_op = Some(at);
            }
        }
        let end = last_op.filter(|&i| self.terminal(i))? + 1;
        ranges.push(start..end);
        let heads: HashMap<_, _> = ranges
            .iter()
            .enumerate()
            .map(|(i, r)| (self.pc[r.start], i))
            .collect();
        let mut next = vec![None; ranges.len()];
        let mut incoming = vec![false; ranges.len()];
        // Preserve the original start address and distinct entry points,
        // including functions whose entire body is a single jump.
        incoming[0] = true;
        for (i, r) in ranges.iter().enumerate() {
            let last = r.end - 1;
            let (op, target) = self.ops[last];
            if op != "jmp" || !entry(target) || entries.contains(&self.pc[last]) {
                continue;
            }
            let Some(&dest) = heads.get(&self.pc[*self.labels.get(target)?]) else {
                continue;
            };
            if i != dest && !incoming[dest] {
                next[i] = Some(dest);
                incoming[dest] = true;
            }
        }
        if next.iter().all(Option::is_none) {
            return None;
        }

        // Each range starts and finishes in CODE. Queue interleaved switch
        // tables in their original order, independent of routine placement.
        let mut tables = Vec::new();
        let mut code = true;
        let mut keep = vec![true; end];
        for (at, &line) in self.lines.iter().enumerate().take(end).skip(first) {
            match line.trim() {
                ".segment \"RODATA\"" => code = false,
                ".segment \"CODE\"" if !code => {
                    tables.push(line);
                    keep[at] = false;
                    code = true;
                }
                ".segment \"CODE\"" => (),
                s if s.starts_with(".segment ") => return None,
                _ => (),
            }
            if !code {
                tables.push(line);
                keep[at] = false;
            }
        }
        if !code {
            return None;
        }
        let mut out = self.lines[..first].join("\n");
        out.push('\n');
        // Relative branches can bind otherwise independent routines into
        // cyclic groups. Emit chains first, then break any remaining cycle
        // by retaining the jump that closes it.
        let mut emitted = vec![false; ranges.len()];
        let heads = (0..ranges.len()).filter(|&i| i == 0 || !incoming[i]);
        for i in heads.chain(0..ranges.len()) {
            if emitted[i] {
                continue;
            }
            let mut cursor = Some(i);
            while let Some(id) = cursor {
                let mut lines = ranges[id].clone();
                emitted[id] = true;
                cursor = next[id].filter(|&to| !emitted[to]);
                lines.end -= usize::from(cursor.is_some());
                for at in lines.filter(|&at| keep[at]) {
                    writeln!(out, "{}", self.lines[at]).unwrap();
                }
            }
        }
        for line in tables.into_iter().chain(self.lines[end..].iter().copied()) {
            writeln!(out, "{line}").unwrap();
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place(code: &str) -> Option<String> {
        let asm = format!(".segment \"CODE\"\n{code}");
        Layout::new(&asm)?.fallthrough()
    }

    #[test]
    fn keeps_aliases_distinct_and_tables_in_original_order() {
        let source = "__eb_fn_a:\n lda #1\n jmp __eb_fn_c\n\
            .segment \"RODATA\"\ntab1:\n .byte <__eb_fn_a\n.segment \"CODE\"\n\
            __eb_fn_b:\n jmp __eb_fn_c\n\
            .segment \"RODATA\"\ntab2:\n .byte <__eb_fn_b\n.segment \"CODE\"\n\
            __eb_fn_c:\n rts\n";
        let result = place(source).unwrap();
        assert!(result.contains(" lda #1\n__eb_fn_c:\n rts"));
        assert!(result.contains("__eb_fn_b:\n jmp __eb_fn_c"));
        assert!(result.find("tab1:").unwrap() < result.find("tab2:").unwrap());
    }

    #[test]
    fn a_branch_across_a_boundary_pins_both_sides() {
        let source = "__eb_fn_a:\n lda #1\n jmp __eb_fn_c\n\
            __eb_fn_b:\n bne exit\n rts\n__eb_fn_c:\n lda #0\nexit:\n rts\n";
        assert!(place(source).is_none());
        assert!(place(&source.replace("bne exit", "bne missing")).is_none());
        assert!(place(&source.replace("bne exit", "bne *+2")).is_none());
    }

    #[test]
    fn cyclic_groups_keep_a_closing_jump() {
        let source = "__eb_fn_a:\n rts\n__eb_fn_b:\n tax\n jmp __eb_fn_c\n\
            __eb_fn_c:\n dex\n jmp __eb_fn_b\n";
        let result = place(source).unwrap();
        assert!(result.ends_with(" tax\n__eb_fn_c:\n dex\n jmp __eb_fn_b\n"));
    }
}
