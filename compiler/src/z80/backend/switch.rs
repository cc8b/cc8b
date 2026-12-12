//! Dense byte switches, recognized while the typed IR and its original CFG
//! are still available. Tables are emitted before machine cleanup, with an
//! explicit successor set for its temporary-storage liveness analysis.
use super::*;

#[derive(Default)]
pub(super) struct Output {
    pub tables: String,
}

pub(super) struct Plan {
    pub end: usize,
    pub omitted: BTreeSet<usize>,
    selector: ValueId,
    minimum: u8,
    targets: Vec<Label>,
    default: Label,
}

struct Facts<'a> {
    function: &'a Function,
    known: &'a [Option<Known>],
    uses: &'a [usize],
    definitions: Vec<Option<usize>>,
    counts: Vec<usize>,
    escaped: BTreeSet<ValueId>,
    incoming: BTreeMap<Label, usize>,
}

impl Facts<'_> {
    /// Resolve a single captured unsigned byte, allowing only lossless copies
    /// and integer promotions. A signed byte or a word merely having small
    /// case constants is not proof of a byte-valued selector.
    fn byte_snapshot(&self, value: ValueId, before: usize, depth: usize) -> Option<ValueId> {
        if depth == 8 || self.counts[value] != 1 || self.escaped.contains(&value) {
            return None;
        }
        let at = self.definitions[value]?;
        if at >= before {
            return None;
        }
        let ty = self.function.values[value];
        if ty.size == 1 && ty.signed {
            return None;
        }
        match self.function.instructions[at] {
            Inst::Copy { src, .. } => self.byte_snapshot(src, at, depth + 1),
            Inst::Cast {
                src,
                boolean: false,
                ..
            } if self.function.values[src].size <= ty.size => {
                self.byte_snapshot(src, at, depth + 1)
            }
            _ if ty == ValueType::BYTE => Some(value),
            _ => None,
        }
    }

    fn comparison(&self, at: usize) -> Option<(ValueId, ValueId, u8, Label, Label)> {
        let Inst::Binary {
            dst,
            op: Binary::Eq,
            lhs,
            rhs,
        } = self.function.instructions.get(at)?
        else {
            return None;
        };
        let Inst::Branch { condition, yes, no } = self.function.instructions.get(at + 1)? else {
            return None;
        };
        if condition != dst || self.uses[*dst] != 1 || self.counts[*dst] != 1 {
            return None;
        }
        let (selector, constant) = match (&self.known[*lhs], &self.known[*rhs]) {
            (_, Some(Known::Constant(value))) => (*lhs, *value),
            (Some(Known::Constant(value)), _) => (*rhs, *value),
            _ => return None,
        };
        Some((
            self.byte_snapshot(selector, at, 0)?,
            selector,
            u8::try_from(constant).ok()?,
            *yes,
            *no,
        ))
    }

    fn plan(&self, start: usize) -> Option<Plan> {
        let (snapshot, selector, _, _, _) = self.comparison(start)?;
        // All selector captures must belong to this execution of the source
        // byte. A straight-line pure prefix prevents a widening copy from a
        // previous loop iteration or an intervening unknown write being used
        // as evidence that the current word still contains an unsigned byte.
        let definition = self.definitions[snapshot]?;
        if self.function.instructions[definition + 1..start]
            .iter()
            .any(|inst| {
                !matches!(
                    inst,
                    Inst::Const { .. }
                        | Inst::Address { .. }
                        | Inst::Copy { .. }
                        | Inst::Cast { .. }
                        | Inst::Unary { .. }
                        | Inst::Binary { .. }
                        | Inst::Rotate { .. }
                        | Inst::WideningMul { .. }
                        | Inst::BcdAdd { .. }
                )
            })
        {
            return None;
        }
        let mut cases = BTreeMap::new();
        let mut interior = BTreeSet::new();
        let mut at = start;
        let (end, default) = loop {
            let (source, _, constant, yes, no) = self.comparison(at)?;
            if source != snapshot || cases.insert(constant, yes).is_some() {
                return None;
            }
            // No goto, alternate predecessor, or selected case may enter a
            // comparison that the table will replace.
            if self.incoming.get(&no) != Some(&1)
                || !matches!(self.function.instructions.get(at + 2), Some(Inst::Label(label)) if *label == no)
            {
                return None;
            }
            interior.insert(no);
            at += 3;
            if let Some(Inst::Jump(default)) = self.function.instructions.get(at) {
                break (at, *default);
            }
            let Some(Inst::Const { dst, .. }) = self.function.instructions.get(at) else {
                return None;
            };
            if !matches!(self.known[*dst], Some(Known::Constant(_))) {
                return None;
            }
            at += 1;
        };
        if cases.len() < 6
            || interior.contains(&default)
            || cases.values().any(|target| interior.contains(target))
        {
            return None;
        }
        let minimum = *cases.keys().next()?;
        let maximum = *cases.keys().next_back()?;
        let span = usize::from(maximum) - usize::from(minimum) + 1;
        // Include every word-table byte in CODE cost. The complete native
        // selection guard verifies the final result after machine cleanup.
        let dispatch = if span == 256 {
            16
        } else {
            21 + usize::from(minimum != 0) * 2
        };
        if cases.len() * 2 < span || cases.len() * 5 <= dispatch + span * 2 {
            return None;
        }
        let targets = (minimum..=maximum)
            .map(|value| cases.get(&value).copied().unwrap_or(default))
            .collect();
        // Read the actual first comparison operand, which is live here in
        // the original CFG. Its older canonical ancestor may already occupy
        // a reused colored slot, or be memory-backed before an earlier store.
        // Only discard identity captures whose every observer is removed.
        let mut removed: BTreeSet<_> = (start..=end).collect();
        let mut omitted = BTreeSet::new();
        for at in (0..start).rev() {
            let inst = &self.function.instructions[at];
            if !matches!(inst, Inst::Copy { .. } | Inst::Cast { boolean: false, .. }) {
                continue;
            }
            let dst = verify::destination(inst)?;
            if dst == selector || self.byte_snapshot(dst, start, 0) != Some(snapshot) {
                continue;
            }
            if self
                .function
                .instructions
                .iter()
                .enumerate()
                .all(|(user, inst)| !verify::uses(inst).contains(&dst) || removed.contains(&user))
            {
                removed.insert(at);
                omitted.insert(at);
            }
        }
        Some(Plan {
            end,
            omitted,
            selector,
            minimum,
            targets,
            default,
        })
    }
}

pub(super) fn plans(
    f: &Function,
    known: &[Option<Known>],
    uses: &[usize],
) -> BTreeMap<usize, Plan> {
    let mut facts = Facts {
        function: f,
        known,
        uses,
        definitions: vec![None; f.values.len()],
        counts: vec![0; f.values.len()],
        escaped: BTreeSet::new(),
        incoming: BTreeMap::new(),
    };
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = verify::destination(inst) {
            facts.definitions[dst] = Some(at);
            facts.counts[dst] += 1;
        }
        match inst {
            Inst::Address {
                address: Address::Value(value),
                ..
            } => {
                facts.escaped.insert(*value);
            }
            Inst::Jump(label) => *facts.incoming.entry(*label).or_default() += 1,
            Inst::Branch { yes, no, .. } => {
                *facts.incoming.entry(*yes).or_default() += 1;
                *facts.incoming.entry(*no).or_default() += 1;
            }
            _ => {}
        }
    }
    let mut result = BTreeMap::new();
    let mut at = 0;
    while at < f.instructions.len() {
        if let Some(plan) = facts.plan(at) {
            let next = plan.end + 1;
            result.insert(at, plan);
            at = next;
        } else {
            at += 1;
        }
    }
    result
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
