//! Machine cleanup restricted to compiler-private, non-address-taken storage.
//! Neither volatile reads nor user objects participate in value forwarding.
use super::register_constants::immediate;
use super::*;

fn parsed(line: &str) -> (&str, &str) {
    let line = line.split_once(';').map_or(line, |(code, _)| code).trim();
    line.split_once(char::is_whitespace)
        .map_or((line, ""), |(a, b)| (a, b.trim()))
}
pub(super) fn offset(operand: &str) -> Option<usize> {
    operand
        .strip_prefix("__eb_frames+")?
        .split('+')
        .try_fold(0usize, |sum, n| Some(sum + n.parse::<usize>().ok()?))
}
fn key(operand: &str, private: &BTreeSet<usize>) -> Option<String> {
    if let Some(offset) = offset(operand) {
        return private.contains(&offset).then(|| format!("m{offset}"));
    }
    if let Some((name, byte)) = scratch_byte(operand) {
        return Some(format!("{name}+{byte}"));
    }
    None
}
pub(super) fn private_bytes(f: &Function, frame: &Frame) -> BTreeSet<usize> {
    let mut private = BTreeSet::new();
    let mut excluded = BTreeSet::new();
    let taken: BTreeSet<_> = f
        .instructions
        .iter()
        .filter_map(|inst| match inst {
            Inst::Address {
                address: Address::Value(v),
                ..
            } => Some(*v),
            _ => None,
        })
        .collect();
    for (v, slot) in frame.values.iter().enumerate() {
        let Some(slot) = slot else { continue };
        let bytes = (frame.base + slot)..(frame.base + slot + usize::from(f.values[v].size));
        if taken.contains(&v) || f.values[v].size > 4 {
            excluded.extend(bytes);
        } else {
            private.extend(bytes);
        }
    }
    for byte in excluded {
        private.remove(&byte);
    }
    private
}

fn nz_live_after(lines: &[String]) -> Vec<bool> {
    let mut after = vec![true; lines.len()];
    let mut live = true;
    for (index, line) in lines.iter().enumerate().rev() {
        after[index] = live;
        let (op, _) = parsed(line);
        live = if line.trim_end().ends_with(':') {
            true
        } else {
            match op {
                // These operations define N/Z without observing their old
                // values. Arithmetic/rotates may read carry, which is separate.
                "lda" | "ldx" | "ldy" | "adc" | "sbc" | "and" | "ora" | "eor" | "cmp" | "cpx"
                | "cpy" | "bit" | "tax" | "tay" | "txa" | "tya" | "inx" | "iny" | "dex" | "dey"
                | "inc" | "dec" | "asl" | "lsr" | "rol" | "ror" | "pla" | "plp" => false,
                // Whole-program results use memory, with no return-flags ABI.
                "rts" => false,
                "sta" | "stx" | "sty" | "pha" | "clc" | "sec" | "cld" | "sed" | "clv" | "cli"
                | "sei" | "nop" | "" => live,
                // Includes flag observations, all edges/calls and unknowns.
                _ => true,
            }
        };
    }
    after
}

fn forward(lines: &[String], private: &BTreeSet<usize>) -> Vec<String> {
    let mut out = Vec::new();
    let mut memory = HashMap::<String, usize>::new();
    let mut a = None;
    let mut a_nz = false;
    let mut y = None;
    let nz_after = nz_live_after(lines);
    let mut next = 256usize;
    for (index, original) in lines.iter().enumerate() {
        let (op, operand) = parsed(original);
        if original.trim_end().ends_with(':')
            || matches!(
                op,
                "jmp"
                    | "jsr"
                    | "rts"
                    | "brk"
                    | "beq"
                    | "bne"
                    | "bcc"
                    | "bcs"
                    | "bmi"
                    | "bpl"
                    | "bvc"
                    | "bvs"
            )
        {
            memory.clear();
            a = None;
            a_nz = false;
            y = None;
            out.push(original.clone());
            continue;
        }
        // Widening can leave the *left* operand equal to the identity.
        // LDA has the same addressing modes, memory read and N/Z result as
        // these byte operations. All preserve C/V, even in decimal mode.
        let op = match (op, a) {
            ("ora" | "eor", Some(0)) | ("and", Some(255)) => "lda",
            _ => op,
        };
        let mut operand = operand.to_owned();
        if matches!(op, "lda" | "adc" | "sbc" | "and" | "ora" | "eor" | "cmp") {
            if let Some(value) = key(&operand, private)
                .and_then(|k| memory.get(&k).copied())
                .filter(|&v| v < 256)
            {
                operand = format!("#{value}");
            }
        }
        match op {
            "lda" => {
                let atom = if let Some(n) = immediate(&operand) {
                    usize::from(n)
                } else if let Some(k) = key(&operand, private)
                    .or_else(|| operand.starts_with('#').then(|| operand.clone()))
                {
                    *memory.entry(k).or_insert_with(|| {
                        next += 1;
                        next
                    })
                } else {
                    next += 1;
                    next
                };
                if a == Some(atom) && (a_nz || !nz_after[index]) {
                    continue;
                }
                a = Some(atom);
                a_nz = true;
            }
            "sta" => {
                if let Some(k) = key(&operand, private) {
                    // A still has a value at a control-flow join, even when
                    // its identity and N/Z relationship are unknown. A store
                    // gives that snapshot an identity; it does not establish
                    // flags. A later private reload can therefore disappear
                    // only when its N/Z definition is unnecessary.
                    let atom = *a.get_or_insert_with(|| {
                        next += 1;
                        next
                    });
                    // Rewriting the same compiler-private byte is inert.
                    // Keep the load (and its N/Z result) when still used.
                    if offset(&operand).is_some() && memory.get(&k) == Some(&atom) {
                        continue;
                    }
                    memory.insert(k, atom);
                } else {
                    // Unknown writes include indirect/indexed accesses and
                    // out-of-object scratch expressions. Never retain a fact
                    // for a byte they may have changed through another alias.
                    memory.clear();
                }
            }
            "and" | "ora" | "eor" => {
                if let Some(rhs) = immediate(&operand) {
                    if let Some(lhs) = a.filter(|&v| v < 256) {
                        let value = match op {
                            "and" => (lhs as u8) & rhs,
                            "ora" => (lhs as u8) | rhs,
                            _ => (lhs as u8) ^ rhs,
                        };
                        if a != Some(usize::from(value)) || !a_nz {
                            out.push(format!("    lda #{value}"));
                        }
                        a = Some(usize::from(value));
                        a_nz = true;
                        continue;
                    }
                    if (matches!(op, "ora" | "eor") && rhs == 0 || op == "and" && rhs == 255)
                        && a_nz
                    {
                        continue;
                    }
                    if op == "and" && rhs == 0 || op == "ora" && rhs == 255 {
                        out.push(format!("    lda #{rhs}"));
                        a = Some(usize::from(rhs));
                        a_nz = true;
                        continue;
                    }
                }
                next += 1;
                a = Some(next);
                a_nz = true;
            }
            "adc" | "sbc" | "txa" | "tya" | "pla" => {
                next += 1;
                a = Some(next);
                a_nz = true;
            }
            "asl" | "lsr" | "rol" | "ror" if operand == "a" || operand.is_empty() => {
                next += 1;
                a = Some(next);
                a_nz = true;
            }
            "asl" | "lsr" | "rol" | "ror" | "inc" | "dec" => {
                if let Some(k) = key(&operand, private) {
                    memory.remove(&k);
                } else {
                    memory.clear();
                }
                a_nz = false;
            }
            "stx" | "sty" => {
                if let Some(k) = key(&operand, private) {
                    memory.remove(&k);
                } else {
                    memory.clear();
                }
            }
            "ldy" => {
                let value = immediate(&operand);
                if value.is_some() && value == y && !nz_after[index] {
                    continue;
                }
                // INY/DEY produce exactly the same Y and N/Z as the following
                // immediate load, including wrap at 0/255; both preserve C/V.
                let step = y.zip(value).and_then(|(old, new)| {
                    if new == old.wrapping_add(1) {
                        Some("iny")
                    } else if new == old.wrapping_sub(1) {
                        Some("dey")
                    } else {
                        None
                    }
                });
                y = value;
                a_nz = false;
                if let Some(step) = step {
                    out.push(format!("    {step}"));
                    continue;
                }
            }
            "iny" | "dey" => {
                y = y.map(|value: u8| value.wrapping_add(if op == "iny" { 1 } else { 255 }));
                a_nz = false;
            }
            "tay" => {
                y = a.filter(|&value| value < 256).map(|value| value as u8);
                a_nz = false;
            }
            "ldx" | "inx" | "dex" | "cmp" | "cpx" | "cpy" | "tax" | "bit" | "plp" => {
                a_nz = false;
            }
            "clc" | "sec" | "cld" | "sed" | "clv" | "cli" | "sei" | "nop" | "pha" | "php" | "" => {}
            _ => {
                memory.clear();
                a = None;
                a_nz = false;
                y = None;
            }
        }
        if (op, operand.as_str()) == parsed(original) {
            out.push(original.clone());
        } else {
            out.push(format!("    {op} {operand}"));
        }
    }
    out
}

fn dead_loads(lines: &[String], private: &BTreeSet<usize>) -> Vec<String> {
    lines
        .iter()
        .enumerate()
        .filter(|(index, line)| {
            let (op, operand) = parsed(line);
            // The first instruction reads either no memory or a private IR
            // value byte, and the following LDA replaces both A and N/Z.
            // Do not remove user/local/argument reads, including volatile or
            // MMIO accesses. Carry and overflow are unchanged by either LDA.
            !(op == "lda"
                && (operand.starts_with('#')
                    || offset(operand).is_some_and(|byte| private.contains(&byte)))
                && lines
                    .get(index + 1)
                    .is_some_and(|next| parsed(next).0 == "lda"))
        })
        .map(|(_, line)| line.clone())
        .collect()
}

fn dead_stores(
    lines: &[String],
    private: &BTreeSet<usize>,
    indirect_edges: &BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    if private.is_empty() {
        return lines.to_vec();
    }
    let ids: HashMap<_, _> = private
        .iter()
        .enumerate()
        .map(|(id, &address)| (address, id))
        .collect();
    let words = private.len().div_ceil(64);
    let n = lines.len();
    let labels: HashMap<_, _> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| line.trim().strip_suffix(':').map(|s| (s.to_owned(), i)))
        .collect();
    let mut used = vec![vec![0; words]; n];
    let mut defs = vec![None; n];
    let mut next = vec![vec![]; n];
    for (i, line) in lines.iter().enumerate() {
        let (op, operand) = parsed(line);
        // Both indexed loads and stores read the two bytes of a direct
        // zero-page frame pointer before accessing the target byte.
        if let Some(low) = operand
            .strip_prefix('(')
            .and_then(|s| s.strip_suffix("),y"))
            .and_then(offset)
        {
            for byte in [low, low + 1] {
                if let Some(&id) = ids.get(&byte) {
                    bit_set(&mut used[i], id);
                }
            }
        }
        if let Some(id) = offset(operand)
            .and_then(|address| ids.get(&address))
            .copied()
        {
            if op == "sta" {
                defs[i] = Some(id);
            } else if matches!(
                op,
                "lda"
                    | "ldx"
                    | "ldy"
                    | "adc"
                    | "sbc"
                    | "and"
                    | "ora"
                    | "eor"
                    | "cmp"
                    | "cpx"
                    | "cpy"
                    | "asl"
                    | "lsr"
                    | "rol"
                    | "ror"
                    | "inc"
                    | "dec"
            ) {
                bit_set(&mut used[i], id);
            }
        }
        // Shared aggregate helpers access pointed-to bytes. Keep all preceding
        // temporary stores observable at these explicit escape boundaries.
        if op == "jsr" && matches!(operand, "__eb_copy" | "__eb_copy_small" | "__eb_zero")
            || operand.starts_with("#<(__eb_frames+")
        {
            for id in 0..private.len() {
                bit_set(&mut used[i], id);
            }
        }
        if op == "rts" || op == "brk" {
            continue;
        }
        if op == "jmp" && operand.starts_with('(') {
            let targets = i
                .checked_sub(1)
                .and_then(|previous| lines[previous].trim().strip_suffix(':'))
                .and_then(|site| indirect_edges.get(site));
            if let Some(targets) = targets {
                for target in targets {
                    if let Some(&target) = labels.get(target) {
                        next[i].push(target);
                    }
                }
            } else {
                // Unknown indirect destinations may observe any private cell.
                // Generated jump tables supply their complete successor set.
                for id in 0..private.len() {
                    bit_set(&mut used[i], id);
                }
            }
            continue;
        }
        if matches!(
            op,
            "jmp" | "beq" | "bne" | "bcc" | "bcs" | "bmi" | "bpl" | "bvc" | "bvs"
        ) {
            if let Some(&target) = labels.get(operand) {
                next[i].push(target);
            }
            if op == "jmp" {
                continue;
            }
        }
        if i + 1 < n {
            next[i].push(i + 1);
        }
    }
    let mut incoming = vec![vec![0; words]; n];
    let mut outgoing = incoming.clone();
    loop {
        let mut changed = false;
        for i in (0..n).rev() {
            let mut live = vec![0; words];
            for &successor in &next[i] {
                for (a, b) in live.iter_mut().zip(&incoming[successor]) {
                    *a |= *b;
                }
            }
            outgoing[i] = live.clone();
            if let Some(dst) = defs[i] {
                bit_clear(&mut live, dst);
            }
            for (a, b) in live.iter_mut().zip(&used[i]) {
                *a |= *b;
            }
            if incoming[i] != live {
                incoming[i] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    lines
        .iter()
        .enumerate()
        .filter(|(i, _)| {
            defs[*i].is_none_or(|dst| outgoing[*i][dst / 64] & (1u64 << (dst % 64)) != 0)
        })
        .map(|(_, line)| line.clone())
        .collect()
}
fn fallthrough(lines: &[String], start: usize, target: &str) -> bool {
    for line in &lines[start..] {
        if let Some(label) = line.trim().strip_suffix(':') {
            if label == target {
                return true;
            }
        } else if !line.trim().is_empty() {
            return false;
        }
    }
    false
}
fn branches(lines: &[String], indirect_edges: &BTreeMap<String, Vec<String>>) -> Vec<String> {
    use std::collections::HashSet;
    let mut addresses = Vec::with_capacity(lines.len());
    let mut labels = HashMap::new();
    let mut returns = HashSet::new();
    // Switch table references live in RODATA, outside this function's text.
    // The site label itself identifies the machine CFG edge for later passes.
    let mut referenced = HashSet::new();
    for (site, targets) in indirect_edges {
        referenced.insert(site.as_str());
        referenced.extend(targets.iter().map(String::as_str));
    }
    let mut pc = 0usize;
    for (i, line) in lines.iter().enumerate() {
        addresses.push(pc);
        let code = line.split(';').next().unwrap().trim();
        if let Some(label) = code.strip_suffix(':') {
            if labels.insert(label, pc).is_some() {
                return lines.to_vec();
            }
        } else if !code.is_empty() {
            let Some(bytes) = selection::instruction_bytes(code) else {
                return lines.to_vec();
            };
            let (op, operand) = parsed(code);
            if op == "jmp" && operand.starts_with('(') {
                let site = i
                    .checked_sub(1)
                    .and_then(|prev| lines[prev].trim().strip_suffix(':'));
                if !site.is_some_and(|name| indirect_edges.contains_key(name)) {
                    return lines.to_vec();
                }
            }
            if code == "rts" {
                returns.insert(pc);
            }
            // Address expressions such as #<(label+1) count as uses too.
            if operand.contains("__internal") {
                referenced.extend(operand.split(|c: char| c != '_' && !c.is_ascii_alphanumeric()));
            }
            pc += bytes;
        }
    }
    let mut out = Vec::with_capacity(lines.len());
    let mut skip_until = 0;
    for (i, line) in lines.iter().enumerate() {
        if i < skip_until {
            continue;
        }
        let (op, operand) = parsed(line);
        let opposite = match op {
            "beq" => Some("bne"),
            "bne" => Some("beq"),
            "bcc" => Some("bcs"),
            "bcs" => Some("bcc"),
            "bmi" => Some("bpl"),
            "bpl" => Some("bmi"),
            "bvc" => Some("bvs"),
            "bvs" => Some("bvc"),
            _ => None,
        };
        if (op == "jmp" || opposite.is_some()) && fallthrough(lines, i + 1, operand) {
            continue;
        }
        if let Some(opposite) = opposite {
            // Folding one long branch often leaves its now-unused internal
            // label between the next branch and JMP. Cross only private
            // labels when every alias of the JMP is unreferenced.
            let mut jump = i + 1;
            while let Some(label) = lines.get(jump).and_then(|s| s.trim().strip_suffix(':')) {
                if referenced.contains(label)
                    || label
                        .rsplit_once("__internal")
                        .is_none_or(|(_, n)| n.parse::<usize>().is_err())
                {
                    break;
                }
                jump += 1;
            }
            if let Some(("jmp", target)) = lines.get(jump).map(|s| parsed(s)) {
                if let Some(&target_pc) = labels.get(target) {
                    // The replacement removes three bytes before a forward
                    // target. The displacement starts just after the branch.
                    let end = addresses[i] + 2;
                    let distance = target_pc as isize
                        - end as isize
                        - if target_pc > addresses[jump] { 3 } else { 0 };
                    if (-128..=127).contains(&distance) && fallthrough(lines, jump + 1, operand) {
                        out.push(format!("    {opposite} {target}"));
                        skip_until = jump + 1;
                        continue;
                    }
                }
            }
        }
        out.push(line.clone());
    }
    // Let branch shortening converge first. Branching directly to a shared
    // RTS saves three bytes. An isolated JMP to that RTS can still save two.
    if out.len() == lines.len() {
        for line in &mut out {
            let (op, target) = parsed(line);
            if op == "jmp" && labels.get(target).is_some_and(|pc| returns.contains(pc)) {
                *line = "    rts".to_owned();
            }
        }
    }
    out
}
pub(super) fn optimize(
    text: &str,
    f: &Function,
    frame: &Frame,
    indirect_edges: &BTreeMap<String, Vec<String>>,
) -> String {
    let private = private_bytes(f, frame);
    let mut lines: Vec<_> = text.lines().map(str::to_owned).collect();
    for _ in 0..8 {
        let next = branches(
            &dead_loads(
                &dead_stores(&forward(&lines, &private), &private, indirect_edges),
                &private,
            ),
            indirect_edges,
        );
        if next == lines {
            break;
        }
        lines = next;
    }
    let mut output = lines.join("\n");
    output.push('\n');
    output
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;

    #[test]
    fn neighboring_y_constants_use_steps_with_live_flags_and_wrap() {
        for old in 0u16..256 {
            for (delta, step) in [(1u8, "iny"), (255u8, "dey")] {
                let new = (old as u8).wrapping_add(delta);
                let source: Vec<_> = format!(
                    "ldy #{old}\nsta (__eb_dst),y\nlda #7\nldy #{new}\nphp\nsty result\nrts"
                )
                .lines()
                .map(str::to_owned)
                .collect();
                let selected = forward(&source, &BTreeSet::new());
                assert!(selected.iter().any(|line| line.trim() == step));
                assert!(!selected
                    .iter()
                    .any(|line| line.trim() == format!("ldy #{new}")));
            }
        }
    }

    #[test]
    fn y_steps_require_an_unclobbered_known_value() {
        for clobber in ["ldy unknown", "tay", "jsr callee", "join:"] {
            let source: Vec<_> = format!("ldy #4\n{clobber}\nldy #5\nphp\nrts")
                .lines()
                .map(str::to_owned)
                .collect();
            assert!(forward(&source, &BTreeSet::new())
                .iter()
                .any(|line| line == "ldy #5"));
        }
    }

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn bitwise_left_identity_loads_once_and_defines_flags() {
        let private = BTreeSet::new();
        for (op, identity) in [("ora", 0), ("eor", 0), ("and", 255)] {
            for value in 0..=255 {
                let input = lines(&format!("lda #${value:02x}\n{op} port,x\nbne next"));
                let result = dead_loads(&forward(&input, &private), &private);
                if value == identity {
                    assert_eq!(result, lines("    lda port,x\nbne next"));
                } else {
                    assert_eq!(result, input);
                }
            }
            let input = lines(&format!(
                "lda #{identity}\nsta dst\nldx index\n{op} (ptr),y\nphp"
            ));
            assert_eq!(
                forward(&input, &private),
                lines(&format!(
                    "lda #{identity}\nsta dst\nldx index\n    lda (ptr),y\nphp"
                ))
            );
            for barrier in ["jsr other", "entry:", "lda port", "txa"] {
                let input = lines(&format!("lda #{identity}\n{barrier}\n{op} port\nphp"));
                assert_eq!(forward(&input, &private), input);
            }
        }
    }

    #[test]
    fn branch_cleanup_crosses_only_unused_internal_aliases() {
        let edges = BTreeMap::new();
        for (op, inverse) in [
            ("bne", "beq"),
            ("beq", "bne"),
            ("bcs", "bcc"),
            ("bcc", "bcs"),
            ("bpl", "bmi"),
            ("bmi", "bpl"),
            ("bvc", "bvs"),
            ("bvs", "bvc"),
        ] {
            let body = format!(
                "{op} skip\nf__internal1:\nf__internal2:\njmp end\nskip:\nlda #3\nend:\nrts"
            );
            assert_eq!(
                branches(&lines(&body), &edges),
                lines(&format!("    {inverse} end\nskip:\nlda #3\nend:\nrts"))
            );
        }
        // Actual two-jump lowering. The first iteration makes the internal
        // label unused. The next iteration can fold the remaining JMP.
        let body =
            lines("beq f__internal1\njmp yes\nf__internal1:\njmp no\nyes:\nlda #1\nno:\nrts");
        let first = branches(&body, &edges);
        assert_eq!(
            branches(&first, &edges),
            lines("    beq no\nyes:\nlda #1\nno:\nrts")
        );
    }

    #[test]
    fn branch_cleanup_protects_other_entries_and_ambiguous_layouts() {
        let body = "beq skip\nf__internal1:\nf__internal2:\njmp target\nskip:\nlda #1\ntarget:\nsta value\nrts";
        for reference in [
            "bne f__internal1",
            "jmp f__internal2",
            "jsr f__internal1",
            "lda #<(f__internal2+1)",
            "lda\t#<f__internal2",
            "ldx #>f__internal1",
            "ldy f__internal2,x",
            "jmp (unknown)",
            "f__internal2:",
            ".byte $00",
        ] {
            let source = lines(&format!("{reference}\n{body}"));
            assert_eq!(branches(&source, &BTreeMap::new()), source, "{reference}");
        }
        let source = lines(&format!("site:\njmp (__eb_dst)\n{body}"));
        let switch = BTreeMap::from([("site".to_string(), vec!["f__internal2".to_string()])]);
        assert_eq!(branches(&source, &switch), source);
        let other = BTreeMap::from([("site".to_string(), vec!["skip".to_string()])]);
        assert!(branches(&source, &other)
            .iter()
            .any(|s| s.trim() == "bne target"));
        let public = lines(&body.replace("f__internal2", "entry"));
        assert_eq!(branches(&public, &BTreeMap::new()), public);
    }

    #[test]
    fn relative_range_uses_the_post_rewrite_pc_and_native_address_widths() {
        let edges = BTreeMap::new();
        let branch = "bcc skip\nf__internal3:\njmp target\nskip:\n";
        // A zero-page object indexed by Y still needs absolute,Y for LDA.
        for n in [124, 125] {
            let source = lines(&format!(
                "{branch}lda __eb_a+0,y\n{}target:\nlda #1\nrts",
                "nop\n".repeat(n)
            ));
            let output = branches(&source, &edges);
            assert_eq!(output[0].trim() == "bcs target", n + 3 <= 127);
        }
        for n in [126, 127] {
            let source = lines(&format!("target:\n{}{branch}rts", "nop\n".repeat(n)));
            let output = branches(&source, &edges);
            assert_eq!(output[n + 1].trim() == "bcs target", n + 2 <= 128);
        }
    }

    #[test]
    fn local_jumps_to_bare_returns_fold_even_out_of_branch_range() {
        let edges = BTreeMap::new();
        let source = lines(&format!(
            "bne skip\nf__internal1:\njmp alias\nskip:\n{}end:\nalias:\nrts",
            "nop\n".repeat(128)
        ));
        let mut expected = source.clone();
        expected[2] = "    rts".into();
        assert_eq!(branches(&source, &edges), expected);
        for jump in [
            "jmp external",
            "jmp end+1",
            "jmp (end)",
            "jsr end",
            "jmp value",
        ] {
            let source = lines(&format!("{jump}\nlda #1\nvalue:\nldx #0\nend:\nrts"));
            assert_eq!(branches(&source, &edges), source);
        }
    }

    #[test]
    fn aggregate_helpers_observe_staged_private_bytes() {
        let private = BTreeSet::from([12]);
        for helper in ["__eb_copy", "__eb_copy_small", "__eb_zero"] {
            let source = lines(&format!("lda #7\nsta __eb_frames+12\njsr {helper}\nrts"));
            assert_eq!(dead_stores(&source, &private, &BTreeMap::new()), source);
        }
    }

    #[test]
    fn overwritten_immediate_loads_do_not_drop_reads_or_observed_flags() {
        assert_eq!(
            dead_loads(&lines("lda #0\nlda #1\nlda ($40),y"), &BTreeSet::new()),
            lines("lda ($40),y")
        );
        for source in [
            "lda $5000\nlda #1",
            "lda #0\nbeq done\nlda #1",
            "lda #0\ndone:\nlda #1",
            "lda #0\nsta $5000\nlda #1",
            "lda #0\nphp\nlda #1",
        ] {
            assert_eq!(dead_loads(&lines(source), &BTreeSet::new()), lines(source));
        }
    }

    #[test]
    fn overwritten_private_loads_preserve_reads_flags_and_boundaries() {
        let private = BTreeSet::from([12, 13]);
        assert_eq!(
            dead_loads(
                &lines("lda __eb_frames+12\nlda __eb_frames+13\nlda $5000"),
                &private
            ),
            lines("lda $5000")
        );
        for source in [
            "lda __eb_frames+11\nlda #1",
            "lda __eb_obj_user\nlda #1",
            "lda ($40),y\nlda #1",
            "lda function__local0\nlda #1",
            "lda __eb_frames+12,x\nlda #1",
            "lda __eb_frames+12\nphp\nlda #1",
            "lda __eb_frames+12\nbeq done\nlda #1",
            "lda __eb_frames+12\ndone:\nlda #1",
            "lda __eb_frames+12\nsta $5000\nlda #1",
            "lda __eb_frames+12\njsr callee\nlda #1",
        ] {
            assert_eq!(dead_loads(&lines(source), &private), lines(source));
        }
    }

    #[test]
    fn unknown_accumulator_store_captures_value_without_inventing_flags() {
        let private = BTreeSet::from([12]);
        assert_eq!(
            forward(
                &lines("join:\nsta __eb_frames+12\nlda __eb_frames+12\nsta $5000\nrts"),
                &private
            ),
            lines("join:\nsta __eb_frames+12\nsta $5000\nrts")
        );
        for observer in ["beq done", "bmi done", "php", "jsr callee"] {
            let source = format!("join:\nsta __eb_frames+12\nlda __eb_frames+12\n{observer}");
            assert_eq!(forward(&lines(&source), &private), lines(&source));
        }
        let source = "join:\nsta __eb_frames+12\nsta ($40),y\nlda __eb_frames+12\nrts";
        assert_eq!(forward(&lines(source), &private), lines(source));
    }

    #[test]
    fn redundant_private_store_keeps_flags_and_user_stores() {
        let private = BTreeSet::from([12]);
        assert_eq!(
            forward(
                &lines("lda __eb_frames+12\nsta __eb_frames+12\nbeq done"),
                &private
            ),
            lines("lda __eb_frames+12\nbeq done")
        );
        for source in [
            "lda __eb_frames+11\nsta __eb_frames+11",
            "lda __eb_obj_user\nsta __eb_obj_user",
            "lda ($40),y\nsta ($40),y",
        ] {
            assert_eq!(forward(&lines(source), &private), lines(source));
        }
    }

    #[test]
    fn scratch_aliases_invalidate_the_same_byte() {
        assert_eq!(
            key("__eb_src", &BTreeSet::new()),
            key("__eb_src+0", &BTreeSet::new())
        );
        assert_eq!(
            key("__eb_dst+1", &BTreeSet::new()),
            key("__eb_dst+0+1", &BTreeSet::new())
        );
        let source = "lda #1\nsta __eb_src\nlda #2\nsta __eb_src+0\nlda __eb_src\nsta __eb_dst";
        let result = forward(&lines(source), &BTreeSet::new()).join("\n");
        assert!(!result.contains("lda #1\nsta __eb_dst"));
        assert_eq!(
            result,
            "lda #1\nsta __eb_src\nlda #2\nsta __eb_src+0\nsta __eb_dst"
        );
        let source = "lda #1\nsta __eb_src\nlda #2\nsta __eb_src+0\nlda #1\nsta __eb_src";
        assert_eq!(forward(&lines(source), &BTreeSet::new()), lines(source));
        assert_eq!(key("__eb_src+2", &BTreeSet::new()), None);
        let source = "lda #1\nsta __eb_dst\nlda #2\nsta __eb_src+2\nlda __eb_dst";
        assert_eq!(forward(&lines(source), &BTreeSet::new()), lines(source));
    }

    #[test]
    fn cached_accumulator_and_y_respect_live_flags_and_control_boundaries() {
        let private = BTreeSet::from([12]);
        let source = "ldy #32\nlda ($40),y\nora #8\nsta __eb_frames+12\nldy #32\nlda __eb_frames+12\nsta ($40),y\nrts";
        let result = forward(&lines(source), &private);
        assert_eq!(
            result,
            lines("ldy #32\nlda ($40),y\nora #8\nsta __eb_frames+12\nsta ($40),y\nrts")
        );
        for observer in [
            "beq done",
            "bmi done",
            "php",
            "jsr callee",
            "done:",
            "unknown",
        ] {
            let source = format!("lda __eb_frames+12\nldy #1\nlda __eb_frames+12\n{observer}\nrts");
            assert_eq!(
                forward(&lines(&source), &private),
                lines(&source),
                "{observer}"
            );
            let source = format!("ldy #32\nlda #0\nldy #32\n{observer}\nrts");
            assert_eq!(
                forward(&lines(&source), &private),
                lines(&source),
                "{observer}"
            );
        }
        let source = "ldy #255\niny\nlda #3\nldy #0\nsta ($40),y\nrts";
        assert_eq!(
            forward(&lines(source), &private),
            lines("ldy #255\niny\nlda #3\nsta ($40),y\nrts")
        );
        let source = "ldy #32\njsr callee\nldy #32\nlda ($40),y\nrts";
        assert_eq!(forward(&lines(source), &private), lines(source));
        let source = "ldy #32\nloop:\nldy #32\nlda ($40),y\nrts";
        assert_eq!(forward(&lines(source), &private), lines(source));
        let source = "ldy #32\nunknown\nldy #32\nlda ($40),y\nrts";
        assert_eq!(forward(&lines(source), &private), lines(source));
        // Eliminating the first reload must not claim it restored N/Z: the
        // later reload still has to establish flags for the branch.
        for value in ["1", "128"] {
            let source =
                format!("lda #0\nldy #{value}\nlda #0\nsta __eb_frames+12\nlda #0\nbeq done");
            let wanted = format!("lda #0\nldy #{value}\nsta __eb_frames+12\nlda #0\nbeq done");
            assert_eq!(forward(&lines(&source), &private), lines(&wanted));
        }
    }
}
