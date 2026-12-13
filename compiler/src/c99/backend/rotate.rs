//! Consume the final ROL carry directly on the 6502. Only ordinary
//! in-place objects are eligible for read-modify-write instructions.
use super::*;
use crate::c99::rotate_plan::{self as proof, Input, Layout, Plan};
impl Layout for Frame {
    fn constant(&self, value: ValueId) -> Option<u32> {
        if let Some(Known::Constant(n)) = self.known[value] {
            Some(n)
        } else {
            None
        }
    }
    fn address(&self, value: ValueId) -> Option<(&str, i32)> {
        if let Some(Known::Address(name, offset)) = &self.known[value] {
            Some((name, *offset))
        } else {
            None
        }
    }
    fn local_name(&self, function: &Function, id: usize) -> String {
        local_symbol(function, id)
    }
    fn global_name(&self, program: &Program, name: &str) -> String {
        global_symbol(program, name)
    }

    fn private_locals(&self, function: &Function) -> BTreeSet<usize> {
        let (escaped, origins) = super::super::opt::escaping_locals(function);
        let mut private: BTreeSet<_> = function
            .locals
            .iter()
            .enumerate()
            .filter(|(id, l)| !l.volatile && !function.params.contains(id) && !escaped.contains(id))
            .map(|(id, _)| id)
            .collect();
        // The proof tracks complete scalar accesses at offset zero. Reject a
        // derived address that did not remain a direct reference to that slot.
        for (v, locals) in origins.iter().enumerate() {
            for &id in locals {
                if self
                    .address(v)
                    .is_none_or(|(name, offset)| offset != 0 || name != local_symbol(function, id))
                {
                    private.remove(&id);
                }
            }
        }
        private
    }
}

impl Emitter<'_> {
    pub(super) fn carry_plan(&self) -> Plan {
        let plan = proof::plan(self.program, self.function, self.frame, true);
        // The shared proof permits a separate destination on register-rich
        // machines. This lowering needs exactly the same input and output.
        for rotation in plan.rotations.values() {
            let Input::Address(src) = rotation.input else {
                return Plan::default();
            };
            if rotation.left != 1 || self.frame.address(src) != self.frame.address(rotation.address)
            {
                return Plan::default();
            }
        }
        plan
    }

    pub(super) fn carry_rotate(&mut self, at: usize, plan: &Plan) -> bool {
        if let Some(rotation) = plan.rotations.get(&at) {
            let base = self.direct_address(rotation.address).unwrap();
            self.line("lda", format!("{base}+{}", rotation.width - 1));
            self.line("asl", "a");
            for byte in 0..rotation.width {
                self.line("rol", format!("{base}+{byte}"));
            }
            return true;
        }
        if let Some(branch) = plan.branches.get(&at) {
            let other = self.fresh();
            self.line(if branch.when_set { "bcc" } else { "bcs" }, &other);
            self.line("jmp", self.block(branch.yes));
            self.label(&other);
            self.line("jmp", self.block(branch.no));
            return true;
        }
        if let Some(&output) = plan.outputs.get(&at) {
            self.line("lda", "#0");
            self.line("rol", "a");
            self.line("sta", self.slot(output, 0));
            if self.ty(output).size > 1 {
                self.line("lda", "#0");
                for byte in 1..usize::from(self.ty(output).size) {
                    self.line("sta", self.slot(output, byte));
                }
            }
            return true;
        }
        plan.skip.contains(&at)
    }
}
