//! Dense byte switches, recognized while the typed IR and its original CFG
//! are still available. Tables are emitted before machine cleanup, with an
//! explicit successor set for its temporary-storage liveness analysis.
use super::*;
use crate::c99::switch_plan::{self, Plan};

#[derive(Clone, Default)]
pub(super) struct Output {
    pub tables: String,
    pub edges: BTreeMap<String, Vec<String>>,
}

struct MosSwitches<'a> {
    program: &'a Program,
    function: &'a Function,
    known: &'a [Option<Known>],
    escaped_locals: BTreeSet<LocalId>,
}

impl MosSwitches<'_> {
    /// A deferred load reads its backing object at use time. Follow every
    /// copy/promotion ancestor, not just the first comparison's operand, and
    /// prove any such storage lies within a different allocated object.
    fn storage_preserved(
        &self,
        mut value: ValueId,
        target: &str,
        definitions: &[Option<usize>],
    ) -> bool {
        for _ in 0..8 {
            let Some(at) = definitions[value] else {
                return false;
            };
            if let Some(Known::Storage(storage)) = &self.known[value] {
                let Inst::Load {
                    address,
                    volatile: false,
                    ..
                } = self.function.instructions[at]
                else {
                    return false;
                };
                let Some(Known::Address(name, offset)) = &self.known[address] else {
                    return false;
                };
                let expected = if *offset == 0 {
                    name.clone()
                } else {
                    format!("{name}{offset:+}")
                };
                if *storage != expected || name == target {
                    return false;
                }
                let extent = self
                    .program
                    .objects
                    .iter()
                    .find(|object| global_symbol(self.program, &object.name) == *name)
                    .map(|object| object.data.len())
                    .or_else(|| {
                        self.function
                            .locals
                            .iter()
                            .enumerate()
                            .find(|(id, local)| {
                                !local.volatile && local_symbol(self.function, *id) == *name
                            })
                            .map(|(_, local)| usize::from(local.size))
                    });
                if !matches!((usize::try_from(*offset).ok(), extent),
                    (Some(start), Some(size)) if start.checked_add(usize::from(self.function.values[value].size))
                        .is_some_and(|end| end <= size))
                {
                    return false;
                }
            }
            match self.function.instructions[at] {
                Inst::Copy { src, .. }
                | Inst::Cast {
                    src,
                    boolean: false,
                    ..
                } => value = src,
                _ => return true,
            }
        }
        false
    }
}

impl switch_plan::Target for MosSwitches<'_> {
    fn constant(&self, value: ValueId) -> Option<u32> {
        match self.known[value] {
            Some(Known::Constant(value)) => Some(value),
            _ => None,
        }
    }

    fn profitable(&self, cases: usize, minimum: u8, span: usize) -> bool {
        // Count both split byte tables in the cost,
        // even though separate code/data banks may favor code reduction alone.
        let dispatch = if span == 256 {
            17
        } else {
            24 + usize::from(minimum != 0) * 3
        };
        cases * 7 > dispatch + span * 2
    }

    /// Initializing a separate bounded local does not change the captured
    /// selector. Unknown addresses, escaped locals, writes outside an object,
    /// and stores into an ancestor's deferred backing storage remain barriers.
    fn preserves_selector(
        &self,
        inst: &Inst,
        selector: ValueId,
        definitions: &[Option<usize>],
    ) -> bool {
        let Inst::Store {
            address,
            src,
            volatile: false,
        } = inst
        else {
            return false;
        };
        let Some(Known::Address(name, offset)) = &self.known[*address] else {
            return false;
        };
        let Some((id, local)) = self
            .function
            .locals
            .iter()
            .enumerate()
            .find(|(id, _)| local_symbol(self.function, *id) == *name)
        else {
            return false;
        };
        let width = usize::from(self.function.values[*src].size);
        !local.volatile
            && !self.escaped_locals.contains(&id)
            && width != 0
            && usize::try_from(*offset)
                .ok()
                .and_then(|start| start.checked_add(width))
                .is_some_and(|end| end <= usize::from(local.size))
            && self.storage_preserved(selector, name, definitions)
    }
}

pub(super) fn plans(
    program: &Program,
    f: &Function,
    known: &[Option<Known>],
    uses: &[usize],
) -> BTreeMap<usize, Plan> {
    let target = MosSwitches {
        program,
        function: f,
        known,
        escaped_locals: crate::c99::opt::escaping_locals(f).0.into_iter().collect(),
    };
    switch_plan::plans(f, target, uses)
}

impl Emitter<'_> {
    pub(super) fn switch_dispatch(&mut self, plan: &Plan, output: &mut Output) {
        let table = self.fresh();
        let high = format!("{table}_high");
        self.line("lda", self.byte(plan.selector, 0));
        if plan.minimum != 0 {
            self.line("sec", "");
            self.line("sbc", format!("#{}", plan.minimum));
        }
        if plan.targets.len() != 256 {
            let valid = self.fresh();
            self.line("cmp", format!("#{}", plan.targets.len()));
            self.line("bcc", &valid);
            self.line("jmp", self.block(plan.default));
            self.label(&valid);
        }
        self.line("tax", "");
        self.line("lda", format!("{table},x"));
        self.line("sta", "__eb_dst");
        self.line("lda", format!("{high},x"));
        self.line("sta", "__eb_dst+1");
        let site = self.fresh();
        self.label(&site);
        self.line("jmp", "(__eb_dst)");
        let targets: Vec<_> = plan
            .targets
            .iter()
            .map(|&label| self.block(label))
            .collect();
        output.edges.insert(site, targets.clone());
        writeln!(output.tables, ".segment \"RODATA\"\n{table}:").unwrap();
        for part in ['<', '>'] {
            if part == '>' {
                writeln!(output.tables, "{high}:").unwrap();
            }
            for chunk in targets.chunks(8) {
                writeln!(
                    output.tables,
                    "    .byte {}",
                    chunk
                        .iter()
                        .map(|target| format!("{part}{target}"))
                        .collect::<Vec<_>>()
                        .join(",")
                )
                .unwrap();
            }
        }
        output.tables.push_str(".segment \"CODE\"\n");
    }
}
