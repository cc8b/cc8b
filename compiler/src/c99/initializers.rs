//! Turn dense runs of constant stores into a copy from read-only data.
//! Only closed, single-use expression trees participate. The run ends at
//! any observer (including a label or a volatile access). Writes to distinct
//! bytes of the same object may then be sorted by destination. The ordinary
//! aggregate copy analysis still has to prove both ranges for native lowering.
use super::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet};

struct Write<'a> {
    object: &'a str,
    offset: usize,
    byte: u8,
    range: std::ops::Range<usize>,
}

// Match the address tree from its store backwards. Do not fold through
// casts, wrapping address arithmetic or a value used by another instruction.
fn byte_store<'a>(f: &'a Function, end: usize, private: &[bool]) -> Option<Write<'a>> {
    let Inst::Store {
        address,
        src,
        volatile: false,
    } = f.instructions[end]
    else {
        return None;
    };
    let mut start = end;
    let mut previous = |id: ValueId| {
        start = start.checked_sub(1)?;
        let inst = &f.instructions[start];
        (private[id] && verify::destination(inst) == Some(id)).then_some(inst)
    };
    let Inst::Const { value, .. } = previous(src)? else {
        return None;
    };
    if f.values[src].size != 1 {
        return None;
    }
    let mut pointer = address;
    let mut offset = 0usize;
    let object = loop {
        match previous(pointer)? {
            Inst::Address {
                address: Address::Global(name),
                ..
            } => break name.as_str(),
            Inst::Binary {
                op: Binary::Add,
                lhs,
                rhs,
                ..
            } if f.values[pointer] == ValueType::WORD => {
                let Inst::Const { value, .. } = previous(*rhs)? else {
                    return None;
                };
                offset = offset.checked_add(*value as usize)?;
                pointer = *lhs;
            }
            _ => return None,
        }
    };
    Some(Write {
        object,
        offset,
        byte: (*value).try_into().ok()?,
        range: start..end + 1,
    })
}

/// Two adjacent nonvolatile byte assignments with closed address trees
/// have no observer between them. Reuse the lower address calculation and
/// write one little-endian word. Both native targets allow unaligned words.
/// Do this after pooling so a pair cannot split a longer initializer.
pub(super) fn pair_stores(program: &mut Program) -> bool {
    let extents: BTreeMap<_, _> = program
        .objects
        .iter()
        .filter(|o| !o.read_only && o.data.len() <= usize::from(u16::MAX))
        .map(|o| (o.name.as_str(), o.data.len()))
        .collect();
    let mut changed = false;
    for f in &mut program.functions {
        let private = verify::single_use_values(f);
        let mut pairs = Vec::new();
        let mut previous: Option<Write<'_>> = None;
        for at in 0..f.instructions.len() {
            let Some(write) = byte_store(f, at, &private) else {
                continue;
            };
            if let Some(first) = previous.take() {
                if first.range.end == write.range.start
                    && first.object == write.object
                    && first.offset.abs_diff(write.offset) == 1
                    && extents
                        .get(write.object)
                        .is_some_and(|&n| first.offset.max(write.offset) < n)
                {
                    let (lo, hi) = if first.offset < write.offset {
                        (&first, &write)
                    } else {
                        (&write, &first)
                    };
                    let bits = u16::from_le_bytes([lo.byte, hi.byte]);
                    pairs.push((first.range.start..write.range.end, lo.range.clone(), bits));
                    continue;
                }
            }
            previous = Some(write);
        }
        if pairs.is_empty() {
            continue;
        }
        let original = std::mem::take(&mut f.instructions);
        let mut start = 0;
        for (both, low, bits) in pairs {
            f.instructions
                .extend_from_slice(&original[start..both.start]);
            f.instructions
                .extend_from_slice(&original[low.start..low.end - 2]);
            let Inst::Store { address, .. } = original[low.end - 1] else {
                unreachable!()
            };
            let src = f.values.len();
            f.values.push(ValueType::WORD);
            f.instructions.push(Inst::Const {
                dst: src,
                value: u32::from(bits),
            });
            f.instructions.push(Inst::Store {
                address,
                src,
                volatile: false,
            });
            start = both.end;
        }
        f.instructions.extend_from_slice(&original[start..]);
        super::opt::compact(f);
        changed = true;
    }
    changed
}

#[derive(Default)]
struct Pool {
    names: BTreeSet<String>,
    literals: BTreeMap<Vec<u8>, String>,
}

impl Pool {
    fn intern(&mut self, data: Vec<u8>) -> String {
        let mut i = self.literals.len();
        self.literals
            .entry(data)
            .or_insert_with(|| loop {
                let name = format!("__cc8b_init_{i}");
                if self.names.insert(name.clone()) {
                    break name;
                }
                i += 1;
            })
            .clone()
    }
}

fn collect(
    run: &mut BTreeMap<usize, Write<'_>>,
    pool: &mut Pool,
    replacements: &mut BTreeMap<usize, (usize, Vec<Inst>)>,
    values: &mut Vec<ValueType>,
) {
    let sorted: Vec<_> = std::mem::take(run).into_values().collect();
    for part in sorted.chunk_by(|a, b| a.offset + 1 == b.offset) {
        // The native copy recognizer handles records larger than eight
        // bytes. A uniform run is better left to the fill selector.
        if part.len() <= 8 || part.iter().all(|w| w.byte == part[0].byte) {
            continue;
        }
        let target = &part[0];
        let literal = pool.intern(part.iter().map(|w| w.byte).collect());
        let base = values.len();
        values.extend([ValueType::WORD; 4]);
        values.push(ValueType {
            size: part.len() as u16,
            signed: false,
        });
        let code = vec![
            Inst::Address {
                dst: base,
                address: Address::Global(target.object.into()),
            },
            Inst::Const {
                dst: base + 1,
                value: target.offset as u32,
            },
            Inst::Binary {
                dst: base + 2,
                op: Binary::Add,
                lhs: base,
                rhs: base + 1,
            },
            Inst::Address {
                dst: base + 3,
                address: Address::Global(literal),
            },
            Inst::Load {
                dst: base + 4,
                address: base + 3,
                volatile: false,
            },
            Inst::Store {
                address: base + 2,
                src: base + 4,
                volatile: false,
            },
        ];
        for w in part {
            replacements.insert(w.range.start, (w.range.end, Vec::new()));
        }
        replacements.get_mut(&target.range.start).unwrap().1 = code;
    }
}

pub(super) fn optimize(p: &mut Program, profile: &crate::profile::Profile) -> bool {
    let sizes: BTreeMap<_, _> = p
        .objects
        .iter()
        .filter(|o| !o.read_only && o.data.len() <= u16::MAX as usize)
        .map(|o| (o.name.as_str(), o.data.len()))
        .collect();
    let mut pool = Pool::default();
    pool.names.extend(p.objects.iter().map(|o| o.name.clone()));
    pool.names
        .extend(p.functions.iter().map(|f| f.name.clone()));
    for f in &mut p.functions {
        if profile.protects(&f.name)
            || f.instructions
                .iter()
                .filter(|i| matches!(i, Inst::Store { .. }))
                .count()
                <= 8
        {
            continue;
        }
        let private = verify::single_use_values(f);
        let mut run: BTreeMap<usize, Write<'_>> = BTreeMap::new();
        let mut replacements = BTreeMap::new();
        let mut values = f.values.clone();
        let mut end = 0;
        for at in 0..f.instructions.len() {
            let Some(write) = byte_store(f, at, &private) else {
                continue;
            };
            if sizes
                .get(write.object)
                .is_none_or(|&size| write.offset >= size)
            {
                continue;
            }
            if end != write.range.start
                || run.contains_key(&write.offset)
                || run
                    .first_key_value()
                    .is_some_and(|(_, prev)| prev.object != write.object)
            {
                collect(&mut run, &mut pool, &mut replacements, &mut values);
            }
            end = write.range.end;
            run.insert(write.offset, write);
        }
        collect(&mut run, &mut pool, &mut replacements, &mut values);
        if replacements.is_empty() {
            continue;
        }
        let original = std::mem::take(&mut f.instructions);
        let mut start = 0;
        for (at, (end, code)) in replacements {
            f.instructions.extend_from_slice(&original[start..at]);
            f.instructions.extend(code);
            start = end;
        }
        f.instructions.extend_from_slice(&original[start..]);
        f.values = values;
        super::opt::compact(f);
    }
    let changed = !pool.literals.is_empty();
    for (data, name) in pool.literals {
        p.objects.push(Object {
            placement: ObjectPlacement::Default,
            name,
            data,
            relocations: vec![],
            read_only: true,
            alignment: 1,
        });
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(qualifier: &str, between: &str) -> Program {
        let mut source = format!("#include <stdint.h>\n{qualifier} uint8_t buffer[13]; volatile uint8_t observe;\nvoid init(void) {{\n");
        for i in [3, 4, 1, 2, 5, 6, 10, 7, 8, 9] {
            source.push_str(&format!("buffer[{i}] = {}u;\n", 10 + i));
            if i == 5 {
                source.push_str(between);
            }
        }
        source.push('}');
        crate::c99::compile(&source, &[], &["init".into()], true).unwrap()
    }

    #[test]
    fn constants_follow_destination_order_without_touching_neighbors() {
        let mut p = program("", "");
        assert!(optimize(&mut p, &Default::default()));
        verify::verify(&p).unwrap();
        let literal = p.objects.last().unwrap();
        assert!(literal.read_only);
        assert_eq!(literal.data, (11..=20).collect::<Vec<_>>());
        let f = &p.functions[0];
        assert_eq!(
            f.instructions
                .iter()
                .filter(|i| matches!(i, Inst::Store { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn word_stores_obey_address_order_and_observation_barriers() {
        for (qualifier, between, second, pair) in [
            ("", "", 0, true),
            ("", "", 2, true),
            ("volatile", "", 0, false),
            ("", "out = bytes[1];", 2, false),
            ("", "", 1, false),
            ("", "", 3, false),
        ] {
            let source = format!(
                "#include <stdint.h>\n{qualifier} uint8_t bytes[4]; volatile uint8_t out;\n\
                 void init(void) {{ bytes[1]=18; {between} bytes[{second}]=52; }}"
            );
            let mut p = crate::c99::compile(&source, &[], &["init".into()], true).unwrap();
            let before = p.clone();
            assert_eq!(pair_stores(&mut p), pair, "{source}");
            verify::verify(&p).unwrap();
            if pair {
                let expected = if second == 0 { 0x1234 } else { 0x3412 };
                let f = &p.functions[0];
                assert!(f.instructions.windows(2).any(|window| matches!(window,
                    [Inst::Const { dst, value }, Inst::Store { src, volatile: false, .. }]
                    if dst == src && *value == expected && f.values[*dst] == ValueType::WORD
                )));
            } else {
                assert_eq!(p, before);
            }
        }
    }

    #[test]
    fn observations_volatile_and_duplicate_writes_stop_coalescing() {
        for (qualifier, effect) in [
            ("volatile", ""),
            ("", "observe=buffer[1];"),
            ("", "buffer[1]=99u;"),
        ] {
            let mut p = program(qualifier, effect);
            let before = p.clone();
            assert!(!optimize(&mut p, &Default::default()));
            assert_eq!(p, before);
        }
    }
}
