//! Preserve the possible global offsets of a pointer saved in a word local.
//!
//! A store to an array element can be isolated from the caller's frame even
//! when the caller tests fields before passing the element to a helper. Carry
//! only bounds, never an affine identity or an assumption that two reloads
//! have the same value. An incoming back edge starts with no facts. That
//! makes a forward pass sufficient and prevents reusing a previous iteration.

use super::{Base, Bounds, Value};
use crate::c99::{ir::*, verify};
use std::collections::BTreeMap;

type Slots = BTreeMap<LocalId, Bounds>;

pub(super) struct Pointers {
    edges: Vec<Vec<usize>>,
    incoming: Vec<Option<Slots>>,
}

impl Pointers {
    pub(super) fn new(f: &Function) -> Option<Self> {
        if !f
            .locals
            .iter()
            .any(|local| local.size == 2 && !local.volatile)
        {
            return None;
        }
        let edges = verify::successors(f).ok()?;
        let mut incoming = vec![None; edges.len()];
        for (at, targets) in edges.iter().enumerate() {
            for &to in targets {
                if to <= at {
                    incoming[to] = Some(Slots::new());
                }
            }
        }
        Some(Self { edges, incoming })
    }

    pub(super) fn forget(&mut self, at: usize) {
        self.incoming[at] = None;
    }

    /// The caller has already rejected or invalidated unbounded writes and
    /// calls. Every remaining write is either to a global or within one local.
    pub(super) fn step(&mut self, at: usize, f: &Function, values: &[Value]) -> Option<Bounds> {
        let mut slots = self.incoming[at].take().unwrap_or_default();
        let mut loaded = None;
        let word_local = |id: LocalId| f.locals[id].size == 2 && !f.locals[id].volatile;
        match f.instructions[at] {
            Inst::Store {
                address,
                src,
                volatile,
            } => {
                let dest = &values[address].affine;
                if let Base::Local(id) = dest.base {
                    // Any overlapping store, even a byte store, kills the word.
                    slots.remove(&id);
                    if !volatile
                        && word_local(id)
                        && dest.index.is_none()
                        && dest.offset == 0
                        && f.values[src].size == 2
                    {
                        if let Some(bounds) = &values[src].fact.bounds {
                            slots.insert(id, bounds.clone());
                        }
                    }
                }
            }
            Inst::Load {
                address,
                dst,
                volatile: false,
            } if f.values[dst].size == 2 => {
                let src = &values[address].affine;
                if let Base::Local(id) = src.base {
                    if word_local(id) && src.index.is_none() && src.offset == 0 {
                        loaded = slots.get(&id).cloned();
                    }
                }
            }
            Inst::FarStore { .. } | Inst::Fill { .. } => slots.clear(),
            _ => {}
        }

        // Retain facts common to every path. Move the ordinary fallthrough
        // state instead of cloning a map for every instruction.
        let mut forward = self.edges[at]
            .iter()
            .copied()
            .filter(|&to| to > at)
            .peekable();
        while let Some(to) = forward.next() {
            if let Some(old) = &mut self.incoming[to] {
                old.retain(|id, bounds| slots.get(id) == Some(bounds));
            } else if forward.peek().is_some() {
                self.incoming[to] = Some(slots.clone());
            } else {
                self.incoming[to] = Some(slots);
                break;
            }
        }
        loaded
    }
}

#[cfg(test)]
mod tests {
    use super::super::ProofCache;
    use crate::c99;

    // The call must reload the pointer after at least one branch. The last
    // byte of the last element is exactly the end of the destination array.
    fn bounded(body: &str) -> bool {
        let source = format!(
            "#include <stdint.h>\n\
             typedef struct {{uint8_t tag, key, data;}} item;\n\
             item list[9]; uint8_t flag;\n\
             static void set(item *p) {{ if (p->key) p->data=p->key; }}\n\
             static void change(uint8_t *q) {{ if (*q) *q=0u; }}\n\
             void run(uint8_t i, uint8_t *q) {{ item *p; {body} }}"
        );
        let program = c99::compile(&source, &[], &["run".into()], true).unwrap();
        assert!(program.functions.iter().any(|f| f.name == "set"));
        ProofCache::default()
            .bounded_writes(&program)
            .contains("set")
    }

    #[test]
    fn precomputed_element_address_survives_a_conditional_value_only_with_a_full_bound() {
        // The address is evaluated before the conditional. It can be
        // different on every trip even though it has a single definition.
        for (body, expected) in [
            ("if (i < 9u) list[i].data = flag ? a : b;", true),
            ("for (i=0; i<9u; ++i) list[i].data = flag ? a : b;", true),
            ("for (i=0; i<10u; ++i) list[i].data = flag ? a : b;", false),
            ("if (i < 9u) { *q=1u; list[i].data = flag ? a : b; }", false),
            ("*(flag ? &list[0].data : q) = i ? a : b;", false),
        ] {
            let source = format!(
                "#include <stdint.h>\n\
                 typedef struct {{ uint8_t tag, key, data; }} item;\n\
                 item list[9]; uint8_t flag, a, b;\n\
                 void run(uint8_t i, uint8_t *q) {{ {body} }}"
            );
            let program = c99::compile(&source, &[], &["run".into()], true).unwrap();
            let actual = ProofCache::default()
                .bounded_writes(&program)
                .contains("run");
            assert_eq!(actual, expected, "{body}");
        }
    }

    #[test]
    fn a_dominating_row_pointer_survives_only_bounded_inner_loops() {
        for (rows, cols, init, extra, expected) in [
            (32, 16, "p = row;", "", true),
            (32, 16, "p = row;", "if (flag) continue;", true),
            (33, 16, "p = row;", "", false),
            (32, 17, "p = row;", "", false),
            (32, 16, "if (flag) p = row;", "", false),
            (32, 16, "p = row;", "if (flag) p = q;", false),
            (32, 16, "p = row;", "((uint8_t *)&p)[1] = flag;", false),
            (32, 16, "p = row;", "if (flag) change(q);", false),
        ] {
            let source = format!(
                r#"
                #include <stdint.h>
                uint8_t pixels[512], flag;
                static void change(uint8_t *out) {{ if (*out) *out = flag; }}
                void paint(uint8_t *q) {{
                    uint8_t i, j;
                    uint8_t *p;
                    for (i = 0; i < {rows}u; ++i) {{
                        uint8_t *row = pixels + ((uint16_t)i << 4);
                        {init}
                        for (j = 0; j < {cols}u; ++j) {{
                            {extra}
                            p[j] = i;
                        }}
                    }}
                }}
                "#
            );
            let program = c99::compile(&source, &[], &["paint".into()], true).unwrap();
            let safe = ProofCache::default().bounded_writes(&program);
            assert_eq!(safe.contains("paint"), expected, "{source}");
        }
    }

    #[test]
    fn guarded_elements_reach_a_callee_only_inside_the_object() {
        assert!(bounded("for(i=0u;i<9u;++i){p=&list[i];if(p->tag)set(p);}"));
        assert!(bounded(
            "if(i>=9u)return; p=&list[i]; if(flag)++flag; set(p);"
        ));
        assert!(!bounded(
            "if(i>9u)return; p=&list[i]; if(flag)++flag; set(p);"
        ));
        assert!(!bounded("p=&list[i]; if(i>=9u)return; set(p);"));
    }

    #[test]
    fn aliases_and_unproved_predecessors_kill_an_earlier_pointer() {
        for mutation in [
            "if(flag)p=(item *)q;",
            "if(flag)change(q);",
            "if(flag)*q=0u;",
            "if(flag)*((uint8_t *)&p+1u)=0u;",
            "if(flag)*(volatile uint8_t *)&p=0u;",
        ] {
            assert!(
                !bounded(&format!("p=&list[0]; {mutation} set(p);")),
                "{mutation}"
            );
        }
        assert!(!bounded("p=&list[0]; while(i){set(p); p=(item *)q; --i;}"));
        assert!(!bounded("p=&list[0]; if(flag)set(p); set((item *)q);"));
    }
}
