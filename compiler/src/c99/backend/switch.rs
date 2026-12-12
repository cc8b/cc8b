//! Dense byte switches, recognized while the typed IR and its original CFG
//! are still available. Tables are emitted before machine cleanup, with an
//! explicit successor set for its temporary-storage liveness analysis.
use super::*;

#[derive(Default)]
pub(super) struct Output {
    pub tables: String,
    pub edges: BTreeMap<String, Vec<String>>,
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
    program: &'a Program,
    function: &'a Function,
    known: &'a [Option<Known>],
    uses: &'a [usize],
    definitions: Vec<Option<usize>>,
    counts: Vec<usize>,
    escaped: BTreeSet<ValueId>,
    escaped_locals: BTreeSet<LocalId>,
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

    /// A deferred load reads its backing object at use time. Follow every
    /// copy/promotion ancestor, not just the first comparison's operand, and
    /// prove any such storage lies within a different allocated object.
    fn storage_preserved(&self, mut value: ValueId, target: &str) -> bool {
        for _ in 0..8 {
            let Some(at) = self.definitions[value] else {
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

    /// Initializing a separate bounded local does not change the captured
    /// selector. Unknown addresses, escaped locals, writes outside an object,
    /// and stores into an ancestor's deferred backing storage remain barriers.
    fn local_store_preserves(&self, inst: &Inst, selector: ValueId) -> bool {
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
            && self.storage_preserved(selector, name)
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
        // byte. The prefix may initialize a proven separate local, but no
        // control edge or unknown write may make a prior widening copy stand
        // in for the current byte. Check deferred backing storage as well as
        // explicit temporary aliases before allowing a bounded local store.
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
                ) && !self.local_store_preserves(inst, selector)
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
        // Keep sparse controls linear. This cost test counts both byte tables,
        // even though separate code/data banks may favor code reduction alone.
        let dispatch = if span == 256 {
            17
        } else {
            24 + usize::from(minimum != 0) * 3
        };
        if cases.len() * 2 < span || cases.len() * 7 <= dispatch + span * 2 {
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
            let dst = destination(inst)?;
            if dst == selector || self.byte_snapshot(dst, start, 0) != Some(snapshot) {
                continue;
            }
            if self
                .function
                .instructions
                .iter()
                .enumerate()
                .all(|(user, inst)| !operands(inst).contains(&dst) || removed.contains(&user))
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
    program: &Program,
    f: &Function,
    known: &[Option<Known>],
    uses: &[usize],
) -> BTreeMap<usize, Plan> {
    let mut facts = Facts {
        program,
        function: f,
        known,
        uses,
        definitions: vec![None; f.values.len()],
        counts: vec![0; f.values.len()],
        escaped: BTreeSet::new(),
        escaped_locals: super::super::opt::escaping_locals(f)
            .0
            .into_iter()
            .collect(),
        incoming: BTreeMap::new(),
    };
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = destination(inst) {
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
