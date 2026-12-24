//! Order whole routines along direct tail jumps. Keep both endpoints of
//! every relative branch in the same group, even a branch to another
//! routine's shared return. Placement can only shorten such a span.
use super::{inverse, Layout};
use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::ops::Range;

fn entry(name: &str) -> bool {
    name.starts_with("__eb_fn_") || name.starts_with("__eb_outline_")
}

impl Layout<'_> {
    /// Only split at complete routines with no fallthrough, relative
    /// edges or alternate labels straddling the boundary.
    fn groups(&self) -> Option<Vec<Range<usize>>> {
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
        let mut start = first;
        let mut last_op = None;
        let mut limit = 0;
        for (at, &(op, arg)) in self.ops.iter().enumerate().skip(first) {
            if op.is_empty() && entry(arg) {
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
        Some(ranges)
    }

    pub(super) fn fallthrough(&self) -> Option<String> {
        let ranges = self.groups()?;
        let entries: HashSet<_> = self
            .ops
            .iter()
            .enumerate()
            .filter_map(|(at, &(op, arg))| (op.is_empty() && entry(arg)).then_some(self.pc[at]))
            .collect();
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

        let mut order = Vec::with_capacity(ranges.len());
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
                order.push(lines);
            }
        }
        self.render_groups(ranges.first()?.start..ranges.last()?.end, order)
    }

    /// A taken NMOS branch costs one extra clock when its target and
    /// the PC *after* the branch occupy different pages. Never trade a
    /// new crossing on an unmeasured path for a saving elsewhere.
    fn saved_crossings(&self, group: &Range<usize>, shift: isize) -> Option<usize> {
        let mut saved = 0;
        for at in group.clone() {
            let (op, arg) = self.ops[at];
            if inverse(op).is_none() {
                continue;
            }
            let target = *self.labels.get(arg)?;
            if !group.contains(&target) {
                return None;
            }
            let from = self.pc[at] + 2;
            let to = self.pc[target];
            match (
                from >> 8 != to >> 8,
                (from + shift) >> 8 != (to + shift) >> 8,
            ) {
                (false, true) => return None,
                (true, false) => saved += 1,
                _ => (),
            }
        }
        Some(saved)
    }

    /// Select disjoint adjacent swaps in linear time. Each pair occupies
    /// exactly the same address interval either way. The first entry stays
    /// fixed, and equal scores favor the existing order at this position.
    pub(super) fn pages(&self) -> Option<String> {
        let mut groups = self.groups()?;
        if groups.len() < 3 {
            return None;
        }
        let region = groups.first()?.start..groups.last()?.end;
        let bytes = |g: &Range<usize>| self.pc[g.end] - self.pc[g.start];
        let mut best = vec![0; groups.len() + 1];
        for i in (1..groups.len() - 1).rev() {
            let (a, b) = (&groups[i], &groups[i + 1]);
            best[i] = best[i + 1];
            if let (Some(left), Some(right)) = (
                self.saved_crossings(a, bytes(b)),
                self.saved_crossings(b, -bytes(a)),
            ) {
                best[i] = best[i].max(left + right + best[i + 2]);
            }
        }
        if best[1] == 0 {
            return None;
        }
        let mut i = 1;
        while i + 1 < groups.len() {
            if best[i] > best[i + 1] {
                groups.swap(i, i + 1);
                i += 1;
            }
            i += 1;
        }
        self.render_groups(region, groups)
    }

    fn render_groups(&self, region: Range<usize>, order: Vec<Range<usize>>) -> Option<String> {
        let Range { start: first, end } = region;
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
        for lines in order {
            for at in lines.filter(|&at| keep[at]) {
                writeln!(out, "{}", self.lines[at]).unwrap();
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

    fn prefix(size: usize) -> String {
        format!(
            ".segment \"CODE\"\n__eb_fn_start:\n{} rts\n",
            " nop\n".repeat(size - 1)
        )
    }

    const COUNT: &str = "__eb_fn_count:\nagain:\n dex\n bne again\n rts\n";
    const OTHER: &str = "__eb_fn_next:\n tay\n iny\n tya\n rts\n";

    #[test]
    fn price_the_branch_from_the_next_pc_at_every_page_offset() {
        // DEX is the loop target. The branch starts one byte later and
        // the hardware compares the page of the following RTS.
        for offset in 0..256 {
            let first = prefix(256 + offset);
            let text = format!("{first}{COUNT}{OTHER}");
            let placed = Layout::new(&text).unwrap().pages();
            if offset >= 253 {
                assert_eq!(placed, Some(format!("{first}{OTHER}{COUNT}")));
            } else {
                assert!(placed.is_none(), "unnecessary swap at {offset}");
            }
        }
    }

    #[test]
    fn never_pay_for_a_new_crossing_even_when_the_net_count_falls() {
        // Two backwards edges cross. Swapping the two functions would
        // fix both, but make one of the second function's branches worse.
        let two = "__eb_fn_two:\nretry:\n dex\n bne retry\n bcs retry\n rts\n";
        let text = format!("{}{two}{COUNT}", prefix(253));
        assert!(Layout::new(&text).unwrap().pages().is_none());

        // An entry alias and its incoming edge cannot be separated.
        let pinned = COUNT.replace(" bne again", " bne again\n beq alias");
        let text = format!("{}{pinned}alias:\n{OTHER}", prefix(253));
        assert!(Layout::new(&text).unwrap().pages().is_none());
    }

    #[test]
    fn choose_disjoint_swaps_over_the_entire_layout() {
        let first = prefix(253);
        let middle = format!("__eb_fn_middle:\n{} rts\n", " nop\n".repeat(251));
        let two = "__eb_fn_two:\nretry:\n dex\n bne retry\n bcs retry\n rts\n";
        // Sliding the middle routine left fixes one crossing. Sliding it
        // right instead fixes two. There is no penalty inside the filler.
        let text = format!("{first}{COUNT}{middle}{two}");
        assert_eq!(
            Layout::new(&text).unwrap().pages(),
            Some(format!("{first}{COUNT}{two}{middle}"))
        );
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
