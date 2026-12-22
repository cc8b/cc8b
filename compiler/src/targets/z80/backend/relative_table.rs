//! Use unsigned byte offsets for a dense switch with nearby destinations.
//! A and BC survive as in the original dispatch. HL is the selected target.
//! DE and flags differ, so require them dead on every outgoing edge.
//! Both sequences are exactly twelve bytes before JP (HL). Later passes
//! validate all offsets again after sharing code and moving functions.
use super::*;

pub(in super::super) fn compress(
    body: &str,
    tables: &str,
    options: &MachineOptions,
) -> Option<(String, String)> {
    let (name, data) = tables.split_once(":\n")?;
    if !name.starts_with("__eb_z80_switch_table_") || data.contains(':') {
        return None;
    }
    let mut entries = Vec::new();
    for line in data.lines() {
        entries.extend(line.trim().strip_prefix("dw ")?.split(','));
    }
    let lines: Vec<_> = body.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return None;
    }
    let (_, labels) = offsets(&lines)?;
    let mut targets = BTreeSet::new();
    for &target in &entries {
        targets.insert((*labels.get(target)?, target));
    }
    let &(start, base) = targets.first()?;
    if targets.last()?.0 - start > 255 {
        return None;
    }
    let jump = lines
        .iter()
        .position(|line| matches!(line, Line::IndirectJump(_)))?;
    let Line::IndirectJump(edges) = &lines[jump] else {
        return None;
    };
    if edges.iter().map(String::as_str).collect::<BTreeSet<_>>()
        != entries.iter().copied().collect()
    {
        return None;
    }
    let values = BTreeMap::new();
    let slots = Slots::with_options(&values, &BTreeSet::new(), &lines, options);
    let live = combine_liveness(&lines, &slots, options)[jump];
    if live.flags != 0 || live.registers & register_mask("de") != 0 {
        return None;
    }
    let old = format!(
        "    ld l,a
    ld h,0
    add hl,hl
    ld de,{name}
    add hl,de
    ld e,(hl)
    inc hl
    ld d,(hl)
    ex de,hl
"
    );
    let new = format!(
        "    ld e,a
    ld d,0
    ld hl,{name}
    add hl,de
    ld e,(hl)
    ld hl,{base}
    add hl,de
"
    );
    let (prefix, suffix) = body.split_once(&old)?;
    if !suffix.starts_with("    jp (hl) ; cc8b targets: ")
        || prefix.lines().count() + old.lines().count() != jump
    {
        return None;
    }
    let mut table = format!("{name}:\n");
    for row in entries.chunks(8) {
        let offsets = row
            .iter()
            .map(|label| format!("{label}-{base}"))
            .collect::<Vec<_>>();
        table.push_str(&format!("    db {}\n", offsets.join(",")));
    }
    Some((format!("{prefix}{new}{suffix}"), table))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(span: usize, first: &str) -> Option<(String, String)> {
        let table =
            "__eb_z80_switch_table_test_0:\n    dw __eb_label_b,__eb_label_a,__eb_label_b\n";
        let code = format!(
            "__eb_fn_test:
    ld l,a
    ld h,0
    add hl,hl
    ld de,__eb_z80_switch_table_test_0
    add hl,de
    ld e,(hl)
    inc hl
    ld d,(hl)
    ex de,hl
    jp (hl) ; cc8b targets: __eb_label_a,__eb_label_b
__eb_label_a:
    {first}
    ret
{}__eb_label_b:
    ret
",
            "    nop\n".repeat(span - 2)
        );
        let opts = MachineOptions {
            return_registers: BTreeSet::from(["a".into()]),
            ..Default::default()
        };
        compress(&code, table, &opts)
    }

    #[test]
    fn final_layout_must_fit_all_offsets() {
        let valid = |padding: usize, edge: &str| {
            let source = format!(
                "__eb_label_a:\n{}__eb_label_b:\n    db {edge}\n",
                "    nop\n".repeat(padding)
            );
            relative_ranges_valid(&source.lines().map(Line::parse).collect::<Vec<_>>())
        };
        assert!(valid(255, "__eb_label_b-__eb_label_a"));
        assert!(!valid(256, "__eb_label_b-__eb_label_a"));
        assert!(!valid(1, "__eb_label_a-__eb_label_b"));
        assert!(!valid(1, "__eb_label_x-__eb_label_a"));
    }

    #[test]
    fn relative_table_preserves_repeats_and_rejects_out_of_range_or_live_state() {
        let (body, table) = trial(255, "nop").unwrap();
        assert!(body.contains("ld hl,__eb_label_a\n    add hl,de"));
        assert_eq!(table.matches("__eb_label_b-__eb_label_a").count(), 2);
        assert_eq!(encoded_bytes(&table), Some(3));
        assert!(trial(256, "nop").is_none());
        assert!(trial(40, "ld a,e").is_none());
        assert!(trial(40, "ret c").is_none());
        assert!(trial(40, "call unknown").is_none());
    }
}
