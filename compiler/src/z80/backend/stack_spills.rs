//! A final spill choice after register promotion. A single-use snapshot
//! can travel in one stack word instead of two absolute RAM accesses.
//! PUSH + POP is 2 bytes and 21 T-states, vs 6 bytes and 26 for A,
//! 6 and 32 for HL, or 8 and 40 for BC/DE. No frame pointer is needed.
use super::*;

pub(in super::super) fn apply(
    source: &str,
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    budget: usize,
    options: &MachineOptions,
) -> Option<(String, usize)> {
    let lines: Vec<_> = source.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return None;
    }
    let slots = Slots::with_options(values, pinned, &lines, options);
    let edges = successors(&lines);
    let accesses: Vec<_> = lines.iter().map(|l| slot_access(l, &slots)).collect();
    let live = slot_liveness(&accesses, &edges, &slots)?;
    let flags = flag_liveness(&lines, &edges);
    let mut pending = Vec::<(usize, SlotAccess<'_>)>::new();
    let mut output = lines.clone();
    let mut high_water = 0;
    let mut depths = vec![0; lines.len()];
    for (i, line) in lines.iter().enumerate() {
        // Keep both endpoints in one straight-line region. Compiler-generated
        // calls return with SP restored and have disjoint static frames.
        if !matches!(line, Line::Op(op, args)
            if !matches!(op.as_str(), "jp" | "jr" | "djnz" | "ret" | "push" | "pop" | "halt" | "dw")
            && !args.iter().any(|a| matches!(a.as_str(), "sp" | "(sp)")))
        {
            pending.clear();
            continue;
        }
        let Some(a) = accesses[i] else {
            // A numeric or indirect access can reach a saved slot. Without
            // frame isolation even a call can modify that value. In contrast
            // to register forwarding, the original store disappears here.
            if !slots.retain_private
                && (!local_spills::transparent(line)
                    || matches!(line, Line::Op(_, args) if args.iter().any(|a| memory(a).is_some())))
            {
                pending.clear();
            }
            continue;
        };
        let mut matched = None;
        pending.retain(|&(j, prev)| {
            if prev.at == a.at && prev.width == a.width {
                matched = Some((j, prev));
            }
            prev.at + prev.width <= a.at || a.at + a.width <= prev.at
        });
        if slots.pinned(a.at, a.width) || !(a.register == "a" || pair(a.register).is_some()) {
            continue;
        }
        if a.write {
            pending.push((i, a));
            continue;
        }
        let Some((start, store)) = matched else {
            continue;
        };
        // POP AF also restores the flags. None may reach a consumer, even
        // through a successor block. A later read of either byte also vetoes.
        if (a.register == "a" && edges[i].iter().any(|&n| flags[n] != 0))
            || live_after(a, &edges[i], &live, &slots)
        {
            continue;
        }
        let next_depth = depths[start..i].iter().max()? + 2;
        if next_depth > budget {
            continue;
        }
        // Older saves may surround this pair. A save that started inside
        // it and ends later would pop the wrong word.
        pending.retain(|&(at, _)| at < start);
        high_water = high_water.max(next_depth);
        for d in &mut depths[start..i] {
            *d += 2;
        }
        let pair = |r: &str| {
            if r == "a" {
                String::from("af")
            } else {
                r.into()
            }
        };
        output[start] = Line::Op("push".into(), vec![pair(store.register)]);
        output[i] = Line::Op("pop".into(), vec![pair(a.register)]);
    }
    if high_water == 0 {
        return None;
    }
    let mut text = output.iter().map(Line::text).collect::<Vec<_>>().join("\n");
    text.push('\n');
    Some((text, high_water))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trial(body: &str, budget: usize) -> Option<(String, usize)> {
        let slots = BTreeMap::from([
            ("cell".to_owned(), (0x210, 2)),
            ("lo".to_owned(), (0x210, 1)),
            ("other".to_owned(), (0x212, 2)),
        ]);
        let options = MachineOptions {
            isolated_frame: true,
            address_retention: true,
            ..Default::default()
        };
        apply(body, &slots, &BTreeSet::new(), budget, &options)
    }

    #[test]
    fn visible_frames_cannot_hide_a_store_or_reload_across_unknown_memory() {
        let slots = BTreeMap::from([("cell".to_owned(), (0x210, 2))]);
        for effect in [
            "ld (hl),a",
            "ld (528),a",
            "ld a,(528)",
            "call child",
            "ldir",
        ] {
            let body = format!("ld (cell),hl\n{effect}\nld de,(cell)\nret");
            assert!(
                apply(
                    &body,
                    &slots,
                    &BTreeSet::new(),
                    2,
                    &MachineOptions::default()
                )
                .is_none(),
                "{effect}"
            );
        }
    }

    #[test]
    fn private_words_can_change_pairs_across_a_call() {
        let source = "ld (cell),hl\ncall child\nld de,(cell)\nret\n";
        let (text, extra) = trial(source, 2).unwrap();
        assert_eq!(extra, 2);
        assert_eq!(text, "    push hl\n    call child\n    pop de\n    ret\n");
        assert_eq!(encoded_bytes(&text), Some(6));
        assert_eq!(encoded_bytes(source), Some(11));
        assert!(trial(source, 1).is_none());
    }

    #[test]
    fn nested_intervals_obey_peak_depth_and_never_cross() {
        let nested = "ld (cell),hl\nld (other),de\nld hl,(other)\nld bc,(cell)\nret";
        let (text, extra) = trial(nested, 4).unwrap();
        assert_eq!(extra, 4);
        assert_eq!(
            text,
            "    push hl\n    push de\n    pop hl\n    pop bc\n    ret\n"
        );
        assert_eq!(trial(nested, 2).unwrap().1, 2);
        let crossed = "ld (cell),hl\nld (other),de\nld hl,(cell)\nld bc,(other)\nret";
        let (text, extra) = trial(crossed, 4).unwrap();
        assert_eq!(extra, 2);
        assert_eq!(text.matches("push").count(), 1);
        assert_eq!(text.matches("pop").count(), 1);
    }

    #[test]
    fn preserve_flags_aliases_escapes_and_successor_reads() {
        assert!(trial("ld (lo),a\nadd a,1\nld a,(lo)\nret", 2)
            .unwrap()
            .0
            .contains("pop af"));
        for body in [
            "ld (lo),a\nadd a,1\nld a,(lo)\nadc a,0\nret",
            "ld (lo),a\nsub 1\nld a,(lo)\ndaa\nret",
            "ld (cell),hl\nld a,(528)\nld de,(cell)\nret",
            "ld (cell),hl\nld de,(cell)\nld a,($211)\nret",
            "ld (cell),hl\nld bc,(527)\nld de,(cell)\nret",
            "ld (cell),hl\nld a,(lo)\nld hl,(cell)\nret",
            "ld (cell),hl\nld (lo),a\nld hl,(cell)\nret",
            "ld (cell),hl\nld hl,(cell)\njr z,read\nret\nread:\nld a,(lo)\nret",
            "ld (cell),hl\nld de,cell\nld hl,(cell)\nret",
            "ld (cell),hl\nret nc\nld hl,(cell)\nret",
            "ld (cell),hl\nentry:\nld hl,(cell)\nret",
            "ld (cell),hl\nex (sp),hl\nld hl,(cell)\nret",
            "ld (user),hl\ncall child\nld hl,(user)\nret",
        ] {
            assert!(trial(body, 8).is_none(), "{body}");
        }
    }
}
