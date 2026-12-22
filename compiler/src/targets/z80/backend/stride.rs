//! Lower proven record walks using the existing Z80 pointer slot.
use super::*;

pub(super) enum Action {
    Seed {
        slot: String,
        initial: String,
    },
    Advance {
        slot: String,
        stride: u8,
        result: ValueId,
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
            walk.multiply,
            Action::Advance {
                slot,
                stride: walk.stride,
                result: walk.result,
            },
        );
    }
    actions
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
}
