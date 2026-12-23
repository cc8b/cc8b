//! Lower proven record walks using the existing Z80 pointer slot.
use super::*;

pub(super) enum Action {
    Rebase {
        slot: String,
        base: String,
    },
    Address {
        dst: ValueId,
        cursor: ValueId,
    },
    OffsetByte {
        dst: ValueId,
        cursor: ValueId,
        bias: u8,
    },
    Seed {
        slot: String,
        initial: String,
    },
    Advance {
        slot: String,
        stride: u8,
        result: ValueId,
        store: usize,
    },
}

type Actions = BTreeMap<usize, Action>;

pub(super) fn plans(program: &Program, f: &Function, frame: &Frame) -> Actions {
    let mut actions = Actions::new();
    for walk in crate::c99::stride::walks(program, f, frame) {
        let slot = layout::local(f, walk.slot);
        let name = layout::global(program, &program.objects[walk.object].name);
        actions.insert(
            walk.head,
            Action::Seed {
                slot: slot.clone(),
                initial: expression(&name, walk.initial),
            },
        );
        actions.insert(
            walk.address.start,
            Action::Advance {
                slot,
                stride: walk.stride,
                result: walk.result,
                store: walk.address.end,
            },
        );
    }
    actions
}

/// The caller proves isolated stores. Reads must not observe the biased
/// slot either. An aligned buffer preserves the low byte without correction.
pub(super) fn rebased(
    program: &Program,
    f: &Function,
    frame: &Frame,
    bases: &BTreeMap<String, u16>,
    loads: &BTreeSet<usize>,
) -> Option<Actions> {
    let plan = crate::c99::cursor::plan(program, f, frame, |at| {
        matches!(f.instructions[at], Inst::Store { .. }) || loads.contains(&at)
    })?;
    let bias = *bases.get(&plan.base)? as u8;
    let mut actions = Actions::new();
    actions.insert(
        0,
        Action::Rebase {
            slot: layout::local(f, plan.slot),
            base: plan.base,
        },
    );
    for (at, (dst, cursor)) in plan.addresses {
        if frame.known[dst].is_some() {
            return None;
        }
        actions.insert(at, Action::Address { dst, cursor });
    }
    if bias != 0 {
        for (at, (dst, cursor)) in plan.low_bytes {
            if frame.known[dst].is_some() {
                return None;
            }
            actions.insert(at, Action::OffsetByte { dst, cursor, bias });
        }
    }
    Some(actions)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_walks(body: &str) -> usize {
        let source = format!(
            "#include <stdint.h>\n\
            typedef struct {{ uint8_t tag, data[22]; }} Record;\n\
            Record rows[11]; uint8_t limit;\n\
            uint8_t scan(void) {{ uint8_t i, value = 0u; Record *p;\n\
              for (i = 0u; i < 11u; ++i) {{\n\
                p = &rows[i]; if (!p->tag) continue;\n\
                {body}\n\
                value ^= p->data[15];\n\
              }} return value; }}"
        );
        let program = crate::c99::compile(&source, &[], &["scan".into()], true).unwrap();
        let frames = layout::frames(&program).unwrap();
        let f = &program.functions[0];
        let frame = &frames[0];
        if !private::isolated(f, frame) {
            return 0;
        }
        plans(&program, f, frame).len() / 2
    }

    #[test]
    fn one_increment_and_one_record_assignment_are_required_on_every_trip() {
        assert_eq!(count_walks("if (limit) break;"), 1);
        for body in [
            "if (limit) ++i;",
            "if (limit) i=0u;",
            "if (limit) p=&rows[0];",
            "if (limit) ((uint8_t *)&p)[1]=0u;",
            "if (limit) *(volatile uint8_t *)&i=0u;",
        ] {
            assert_eq!(count_walks(body), 0, "{body}");
        }
    }

    #[test]
    fn nested_row_walk_requires_an_exact_single_use_word_scale() {
        let source = include_str!("../../../../tests/fixtures/row_walk.c");
        let walks = |p: &Program| {
            let frame = &layout::frames(p).unwrap()[0];
            crate::c99::stride::walks(p, &p.functions[0], frame)
        };
        let p = crate::c99::compile(source, &[], &["transform".into()], true).unwrap();
        let found = walks(&p);
        let [scan] = found.as_slice() else {
            panic!("expected one nested walk")
        };
        assert_eq!((scan.stride, scan.count), (16, 17));
        let code = &p.functions[0].instructions;
        let [Inst::Const { dst: scale, .. }, Inst::Binary {
            dst: product,
            op: Binary::Shl,
            ..
        }, Inst::Const { dst: size, .. }, Inst::Binary {
            dst: offset,
            op: Binary::Mul,
            ..
        }, Inst::Binary {
            op: Binary::Add, ..
        }] = code[scan.address.clone()]
        else {
            panic!("expected a word shift followed by a byte-pointer scale")
        };
        for src in [scale, product, size, offset] {
            let mut shared = p.clone();
            let f = &mut shared.functions[0];
            let dst = f.values.len();
            f.values.push(f.values[src]);
            f.instructions
                .insert(scan.address.end + 1, Inst::Copy { dst, src });
            assert!(walks(&shared).is_empty());
        }
        for (at, value) in [(scan.address.start, 8), (scan.address.start + 2, 2)] {
            let mut changed = p.clone();
            changed.functions[0].instructions[at] = Inst::Const {
                dst: if at == scan.address.start {
                    scale
                } else {
                    size
                },
                value,
            };
            assert!(walks(&changed).is_empty());
        }
        // An inner back edge must not execute the assignment again.
        let mut repeat = p.clone();
        let inner = repeat.functions[0].instructions[scan.address.end + 1..scan.latch]
            .iter_mut()
            .find(|i| matches!(i, Inst::Jump(_)))
            .unwrap();
        *inner = Inst::Jump(scan.body);
        assert!(walks(&repeat).is_empty());
    }

    #[test]
    fn a_narrow_walk_must_not_wrap_or_discard_a_shared_intermediate() {
        let source = concat!(
            "#define ROW_BYTES 16\n",
            include_str!("../../../../tests/fixtures/record_scan.c")
        );
        let program = crate::c99::compile(source, &[], &["scan".into()], true).unwrap();
        let walks = |p: &Program| {
            let frame = &layout::frames(p).unwrap()[0];
            crate::c99::stride::walks(p, &p.functions[0], frame)
        };
        let found = walks(&program);
        let [plan] = found.as_slice() else {
            panic!("expected one record walk")
        };
        let code = &program.functions[0].instructions;
        let [Inst::Binary {
            op: Binary::Mul,
            dst: product,
            ..
        }, Inst::Cast { dst: extended, .. }, Inst::Binary {
            op: Binary::Add, ..
        }] = code[plan.address.clone()]
        else {
            panic!("expected a narrowed product and a zero extension");
        };
        // Model an explicitly byte-truncated subscript. The 17th element
        // starts at byte zero again, not at the next page.
        let mut wrapping = program.clone();
        let Inst::Const { value, .. } = &mut wrapping.functions[0].instructions[plan.head + 3]
        else {
            unreachable!()
        };
        *value = 17;
        assert!(walks(&wrapping).is_empty());
        for src in [product, extended] {
            let mut shared = program.clone();
            let f = &mut shared.functions[0];
            let dst = f.values.len();
            f.values.push(f.values[src]);
            f.instructions
                .insert(plan.address.end + 1, Inst::Copy { dst, src });
            assert!(walks(&shared).is_empty());
        }
    }

    fn can_rebase(body: &str, private: bool, bounded: bool) -> bool {
        let source = format!(
            r#"
            #include <stdint.h>
            uint8_t data[1024], other[1024];
            uint16_t saved;
            static void paint(uint16_t pos, uint8_t n) {{
                do {{
                    data[pos] = n;
                    ++pos;
                    {body}
                    data[pos] = n;
                    pos += 9u;
                }} while (--n);
            }}
            void run(uint16_t pos, uint8_t n) {{ paint(pos, n); }}
        "#
        );
        let mut program = crate::c99::compile(&source, &[], &["run".into()], true).unwrap();
        if !private {
            program.roots.push("paint".into());
        }
        let frames = layout::frames(&program).unwrap();
        let index = program
            .functions
            .iter()
            .position(|f| f.name == "paint")
            .unwrap();
        crate::c99::cursor::plan(&program, &program.functions[index], &frames[index], |_| {
            bounded
        })
        .is_some()
    }

    #[test]
    fn rebasing_requires_a_private_frame_and_complete_closed_induction() {
        assert!(can_rebase("if (n & 1u) --pos;", true, true));
        assert!(!can_rebase("", false, true));
        assert!(!can_rebase("", true, false));
        for body in [
            "saved = pos;",
            "if (n & 1u) pos = 0u;",
            "pos = 255u - pos;",
            "pos += n;",
            "other[pos] = n;",
            "((uint8_t *)&pos)[1] = n;",
            "*(volatile uint8_t *)&pos = n;",
            "if (pos > 511u) break;",
        ] {
            assert!(!can_rebase(body, true, true), "{body}");
        }
    }
}
