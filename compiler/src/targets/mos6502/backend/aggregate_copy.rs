//! Lower aggregate transfers whose complete source and destination are disjoint.
use super::*;
pub(super) use crate::c99::aggregate_copy::plans;
use crate::c99::aggregate_copy::Plan;

impl Emitter<'_> {
    fn record_operand(&mut self, address: ValueId, scratch: &str) -> String {
        if let Some(direct) = self.direct_address(address) {
            return format!("{direct},y");
        }
        self.pointer(address, scratch);
        format!("({scratch}),y")
    }

    pub(super) fn aggregate_copy(&mut self, at: usize, plan: &Plan) -> usize {
        let mut end = at + 2;
        // A disjoint ordinary copy can run backwards. Reuse the register
        // result loop where DEX can test the sign without a comparison.
        // The native 65816 copy contract keeps ascending destination writes.
        if self.frame.cpu == MosCpu::Nmos6502 && plan.size <= 128 {
            if let (Some(src), Some(dst)) = (
                self.direct_address(plan.source),
                self.direct_address(plan.output),
            ) {
                // Keep consecutive disjoint transfers on the same X
                // countdown. Only skip address arithmetic already folded
                // by this frame. Each direct pair costs six bytes, so 20
                // pairs plus DEX/BPL still fit a single backward branch.
                let mut pairs = vec![(src, dst)];
                for (&next, item) in self.frame.copies.range(end..).take(19) {
                    if !self
                        .frame
                        .copies
                        .range(at..next)
                        .all(|(_, p)| p.independent(item))
                    {
                        break;
                    }
                    if !self.function.instructions[end..next].iter().all(|inst| {
                        matches!(inst,
                            Inst::Const { dst, .. } | Inst::Address { dst, .. }
                            | Inst::Binary { dst, op: Binary::Add | Binary::Sub, .. }
                            if matches!(self.frame.known[*dst], Some(Known::Address(..) | Known::Constant(_))))
                    }) {
                        break;
                    }
                    let (Some(src), Some(dst)) = (
                        self.direct_address(item.source),
                        self.direct_address(item.output),
                    ) else {
                        break;
                    };
                    pairs.push((src, dst));
                    end = next + 2;
                }
                self.copy_direct(&pairs, plan.size);
                return end;
            }
        }
        if plan.size <= 256 {
            // Both spans are disjoint and wholly inside ordinary objects.
            // One Y traversal therefore covers the whole copy, including
            // page crossings, without a runtime pointer check or helper.
            let src = self.record_operand(plan.source, "__eb_src");
            let dst = self.record_operand(plan.output, "__eb_dst");
            let repeat = self.fresh();
            self.line("ldy", "#0");
            self.label(&repeat);
            self.line("lda", src);
            self.line("sta", dst);
            self.line("iny", "");
            // INY itself tests the end of a full page when Y wraps.
            if plan.size < 256 {
                self.line("cpy", format!("#{}", plan.size));
            }
            self.line("bne", repeat);
            return end;
        }
        self.pointer(plan.source, "__eb_src");
        self.pointer(plan.output, "__eb_dst");
        self.copy_count(plan.size);
        end
    }

    /// A static callee frame is disjoint from its caller and all globals.
    /// Only an immediate ordinary store to one of those allocated objects
    /// may consume the result directly. A second use (including address
    /// capture) would require a snapshot across subsequent calls.
    pub(super) fn store_call_result(
        &mut self,
        at: usize,
        callee: &Function,
        value: ValueId,
        uses: &[usize],
    ) -> bool {
        let size = self.ty(value).size;
        // The descending loop uses BPL after DEX. Leave register results
        // and small scalar stores to the ordinary ABI selection.
        if uses[value] != 1 || !(3..=128).contains(&size) {
            return false;
        }
        let Some(Inst::Store {
            address,
            src,
            volatile: false,
        }) = self.function.instructions.get(at + 1)
        else {
            return false;
        };
        if *src != value {
            return false;
        }
        let Some(output) = self.placement_store(*address, usize::from(size)) else {
            return false;
        };
        self.copy_direct(&[(format!("{}__result", callee.name), output)], size);
        true
    }

    fn copy_direct(&mut self, pairs: &[(String, String)], size: u16) {
        debug_assert!((1..=128).contains(&size));
        let repeat = self.fresh();
        self.line("ldx", format!("#{}", size - 1));
        self.label(&repeat);
        for (src, dst) in pairs {
            self.line("lda", format!("{src},x"));
            self.line("sta", format!("{dst},x"));
        }
        self.line("dex", "");
        self.line("bpl", repeat);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(body: &str, width: usize) -> Program {
        let source = format!(
            r#"
#include <stdint.h>
typedef struct {{ uint8_t bytes[{width}]; }} block_t;
static const block_t table[4] = {{ {{ {{1}} }}, {{ {{2}} }}, {{ {{3}} }}, {{ {{4}} }} }};
static const uint8_t selectors[4][2] = {{ {{0,251}}, {{2,250}}, {{1,249}}, {{3,248}} }};
block_t output, rows[5];
void entry(uint8_t index, uint8_t *unknown) {{ {body} }}
"#
        );
        crate::c99::compile(&source, &[], &["entry".into()], true).unwrap()
    }

    fn count(program: &Program) -> usize {
        let frames = frames(program).unwrap();
        program
            .functions
            .iter()
            .zip(&frames)
            .map(|(function, frame)| {
                let mut uses = vec![0; function.values.len()];
                for inst in &function.instructions {
                    for value in operands(inst) {
                        uses[value] += 1;
                    }
                }
                plans(program, function, frame, &uses).len()
            })
            .sum()
    }

    #[test]
    fn static_and_guarded_table_copies_have_complete_object_bounds() {
        for width in [5, 7, 8, 9, 12, 14, 16, 255, 256] {
            assert_eq!(count(&compile("output=table[2];", width)), 1, "{width}");
            assert_eq!(
                count(&compile("if(index>=4u)return; output=table[index];", width)),
                1,
                "{width}"
            );
        }
        assert_eq!(count(&compile("output=table[index & 3u];", 12)), 1);
        assert_eq!(
            count(&compile(
                "if(index>=4u)return; output=table[selectors[index][0]];",
                12
            )),
            1
        );
        assert_eq!(count(&compile("output=table[0];", 4)), 0);
    }

    #[test]
    fn mutable_subobjects_must_be_disjoint_for_every_selector() {
        for width in [5, 7, 9, 64] {
            for body in [
                "rows[4]=rows[index & 3u];",
                "rows[index & 3u]=rows[4];",
                "if(index<4u) rows[4]=rows[index];",
            ] {
                assert_eq!(count(&compile(body, width)), 1, "{body} {width}");
            }
            for body in [
                "rows[0]=rows[0];",
                "rows[3]=rows[index & 3u];",
                "rows[index & 3u]=rows[1];",
                "rows[index]=output;",
                "*(block_t *)((uint8_t *)rows+1u)=rows[0];",
                "rows[0]=*(block_t *)((uint8_t *)rows+1u);",
            ] {
                assert_eq!(count(&compile(body, width)), 0, "{body} {width}");
            }
        }
    }

    #[test]
    fn source_target_bounds_numeric_addresses_and_writes_fail_closed() {
        for body in [
            "output=table[index];",
            "output=table[index & 7u];",
            "if(index>=4u)return; index=7u; output=table[index];",
            "if(index>=4u)return; output=table[selectors[index][1]];",
            "output=*(const block_t *)(uint16_t)0xfffcu;",
            "*(block_t *)unknown=table[0];",
            "output=*(const block_t *)unknown;",
            "output=*(volatile const block_t *)&table[0];",
            "*(volatile block_t *)&output=table[0];",
        ] {
            assert_eq!(count(&compile(body, 12)), 0, "{body}");
        }
        let mut source_writable = compile("output=table[0];", 12);
        source_writable
            .objects
            .iter_mut()
            .find(|o| o.name == "table")
            .unwrap()
            .read_only = false;
        assert_eq!(count(&source_writable), 1);
        let mut destination_readonly = compile("output=table[0];", 12);
        destination_readonly
            .objects
            .iter_mut()
            .find(|o| o.name == "output")
            .unwrap()
            .read_only = true;
        assert_eq!(count(&destination_readonly), 0);
    }

    #[test]
    fn loop_facts_converge_and_do_not_trust_the_first_iteration() {
        assert_eq!(
            count(&compile(
                "index=0u; while(index<4u){ output=table[index]; ++index; }",
                12
            )),
            1
        );
        assert_eq!(
            count(&compile(
                "index=0u; while(index<5u){ output=table[index]; ++index; }",
                12
            )),
            0
        );
        assert_eq!(
            count(&compile(
                "if(index>=4u)return; while(index<6u){ output=table[index]; ++index; }",
                12
            )),
            0
        );
    }

    #[test]
    fn snapshots_addresses_and_effect_boundaries_remain_materialized() {
        let base = compile("if(index>=4u)return; output=table[index];", 12);
        let load = base.functions[0]
            .instructions
            .iter()
            .position(
                |inst| matches!(inst,Inst::Load{dst,..}if base.functions[0].values[*dst].size==12),
            )
            .unwrap();
        let Inst::Load {
            dst,
            address: source,
            ..
        } = base.functions[0].instructions[load]
        else {
            panic!()
        };
        for boundary in [
            Inst::Call {
                dst: None,
                function: "external".into(),
                args: vec![],
            },
            Inst::Label(999),
        ] {
            let mut program = base.clone();
            if matches!(boundary, Inst::Call { .. }) {
                program.functions.push(Function {
                    name: "external".into(),
                    params: vec![],
                    return_type: None,
                    locals: vec![],
                    values: vec![],
                    instructions: vec![Inst::Return(None)],
                });
            }
            program.functions[0].instructions.insert(load + 1, boundary);
            assert_eq!(count(&program), 0);
        }
        let mut escaped = base.clone();
        let value = escaped.functions[0].values.len();
        escaped.functions[0].values.push(ValueType::WORD);
        escaped.functions[0].instructions.push(Inst::Address {
            dst: value,
            address: Address::Value(dst),
        });
        assert_eq!(count(&escaped), 0);
        let mut redefined = base;
        redefined.functions[0].instructions.insert(
            load,
            Inst::Const {
                dst: source,
                value: 0xffff,
            },
        );
        assert_eq!(count(&redefined), 0);
    }
}
