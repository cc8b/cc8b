//! Place frequently accessed zero-initialized objects in the space left
//! after explicit requests and the selected activation overlay. Price the
//! actual machine operands, then try the chosen placement through the
//! normal lowering and whole-image cost checks.

use super::{object_segment, outline, selection, ObjectPlacement, Program};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy)]
struct Item {
    size: usize,
    savings: usize,
}

/// Solve the 0/1 knapsack exactly. Capacity is at most one hardware page.
/// Each row records only whether taking that object beats the previous
/// solution. Ties retain the earlier declaration.
fn choose(items: &[Item], capacity: usize) -> Vec<bool> {
    let mut best = vec![0; capacity + 1];
    let mut take = Vec::with_capacity(items.len());
    for &Item { size, savings } in items {
        let mut row = vec![false; capacity + 1];
        for available in (size..=capacity).rev() {
            let trial = best[available - size] + savings;
            if trial > best[available] {
                best[available] = trial;
                row[available] = true;
            }
        }
        take.push(row);
    }
    let mut selected = vec![false; items.len()];
    let mut room = capacity;
    for i in (0..items.len()).rev() {
        if take[i][room] {
            selected[i] = true;
            room -= items[i].size;
        }
    }
    selected
}

pub(super) fn candidate(program: &Program, assembly: &str, capacity: usize) -> Option<Program> {
    if capacity == 0 {
        return None;
    }
    // Byte alignment makes placement additive. A larger alignment could
    // move the entire segment and displace an explicitly requested object.
    let mut eligible = BTreeMap::new();
    for (index, obj) in program.objects.iter().enumerate() {
        if obj.placement == ObjectPlacement::Default
            && obj.alignment <= 1
            && (1..=capacity).contains(&obj.data.len())
            && object_segment(obj) == "BSS"
        {
            eligible.insert(format!("__eb_obj_{}", obj.name), index);
        }
    }
    if eligible.is_empty() {
        return None;
    }
    let direct = eligible.keys().cloned().collect();
    let absolute = BTreeSet::new();
    let mut gains = vec![0; program.objects.len()];
    for line in assembly.lines() {
        let code = line.split(';').next()?.trim();
        let Some((_, arg)) = code.split_once(char::is_whitespace) else {
            continue;
        };
        let base = arg.trim().split(',').next()?;
        if !base.starts_with("__eb_obj_") {
            continue;
        }
        let Some((Some(symbol), offset)) = outline::expression(base) else {
            continue;
        };
        let Some(&index) = eligible.get(&symbol) else {
            continue;
        };
        if !matches!(usize::try_from(offset), Ok(n) if n < program.objects[index].data.len()) {
            // Never turn an out-of-object addend into a wrapping operand.
            eligible.remove(&symbol);
            gains[index] = 0;
            continue;
        }
        if let (Some(wide), Some(narrow)) = (
            selection::instruction_bytes_in(code, &absolute),
            selection::instruction_bytes_in(code, &direct),
        ) {
            gains[index] += wide.saturating_sub(narrow);
        }
    }
    let candidates: Vec<_> = gains
        .iter()
        .enumerate()
        .filter(|(_, n)| **n > 0)
        .map(|(i, &savings)| {
            (
                i,
                Item {
                    size: program.objects[i].data.len(),
                    savings,
                },
            )
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    let items: Vec<_> = candidates.iter().map(|(_, item)| *item).collect();
    let chosen = choose(&items, capacity);
    let mut trial = program.clone();
    let mut promote = BTreeSet::new();
    for ((i, _), selected) in candidates.into_iter().zip(chosen) {
        if selected {
            trial.objects[i].placement = ObjectPlacement::ZeroPage;
            promote.insert(trial.objects[i].name.clone());
        }
    }
    // References and relocations use names. Move the new requests last,
    // keeping all explicit requests and their padding in declaration order.
    trial
        .objects
        .sort_by_key(|object| promote.contains(&object.name));
    Some(trial)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_charge_encodable_savings_within_one_object() {
        let source =
            "#include <stdint.h>\nuint8_t bins[4]; uint8_t read(uint8_t n) { return bins[n]; }";
        let p = crate::c99::compile(source, &[], &["read".into()], true).unwrap();
        let choose = |text: &str, available| candidate(&p, text, available).is_some();
        assert!(choose("lda __eb_obj_bins,x", 4));
        assert!(choose("ldx __eb_obj_bins,y", 4));
        assert!(!choose("lda __eb_obj_bins,y", 4));
        assert!(!choose("lda __eb_obj_bins,x", 3));
        assert!(choose("inc __eb_obj_bins+3", 4));
        for offset in ["-1", "+4"] {
            let text = format!("lda __eb_obj_bins\nsta __eb_obj_bins{offset},x\ninc __eb_obj_bins");
            assert!(!choose(&text, 4));
        }
    }

    #[test]
    fn compare_whole_objects_instead_of_greedily_filling_the_page() {
        let objects = [
            Item {
                size: 3,
                savings: 5,
            },
            Item {
                size: 2,
                savings: 3,
            },
            Item {
                size: 2,
                savings: 3,
            },
        ];
        assert_eq!(choose(&objects, 0), [false; 3]);
        assert_eq!(choose(&objects, 2), [false, true, false]);
        assert_eq!(choose(&objects, 3), [true, false, false]);
        assert_eq!(choose(&objects, 4), [false, true, true]);
        assert_eq!(choose(&objects, 7), [true; 3]);
    }
}
