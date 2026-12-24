//! Dense byte switches, recognized while the typed IR and its original CFG
//! are still available. Tables are emitted before machine cleanup, with an
//! explicit successor set for its temporary-storage liveness analysis.
use super::*;
use crate::c99::switch_plan::{self, Plan};

#[derive(Default)]
pub(super) struct Output {
    pub tables: String,
}

struct Z80Switches<'a> {
    known: &'a [Option<Known>],
}

impl switch_plan::Target for Z80Switches<'_> {
    fn constant(&self, value: ValueId) -> Option<u32> {
        match self.known[value] {
            Some(Known::Constant(value)) => Some(value),
            _ => None,
        }
    }

    fn profitable(&self, cases: usize, minimum: u8, span: usize) -> bool {
        // Include every word-table byte in CODE cost. The complete native
        // selection guard verifies the final result after machine cleanup.
        let dispatch = if span == 256 {
            16
        } else {
            21 + usize::from(minimum != 0) * 2
        };
        cases * 5 > dispatch + span * 2
    }
}

pub(super) fn plans(
    f: &Function,
    known: &[Option<Known>],
    uses: &[usize],
) -> BTreeMap<usize, Plan> {
    switch_plan::plans(f, Z80Switches { known }, uses)
}

impl Emitter<'_> {
    pub(super) fn switch_dispatch(&mut self, plan: &Plan, output: &mut Output) {
        let table = format!(
            "__eb_z80_switch_table_{}_{}",
            self.function.name, self.labels
        );
        self.labels += 1;
        self.load_a(plan.selector, 0);
        if plan.minimum != 0 {
            self.line("sub", plan.minimum.to_string());
        }
        if plan.targets.len() != 256 {
            self.line("cp", plan.targets.len().to_string());
            self.line("jp", format!("nc,{}", self.block(plan.default)));
        }
        self.line("ld", "l,a");
        self.line("ld", "h,0");
        self.line("add", "hl,hl");
        self.line("ld", format!("de,{table}"));
        self.line("add", "hl,de");
        self.line("ld", "e,(hl)");
        self.line("inc", "hl");
        self.line("ld", "d,(hl)");
        self.line("ex", "de,hl");
        let targets: Vec<_> = plan
            .targets
            .iter()
            .map(|&label| self.block(label))
            .collect();
        let edges: BTreeSet<_> = targets.iter().cloned().collect();
        self.line(
            "jp",
            format!(
                "(hl) ; cc8b targets: {}",
                edges.into_iter().collect::<Vec<_>>().join(",")
            ),
        );
        writeln!(output.tables, "{table}:").unwrap();
        for chunk in targets.chunks(8) {
            writeln!(output.tables, "    dw {}", chunk.join(",")).unwrap();
        }
    }
}
