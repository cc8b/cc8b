//! Feed a sequence of byte reads directly to the private register ABI.
//!
//! Keep the original read order, including the load of a record pointer.
//! Direct reads use A as scratch. A run of fields can load register arguments
//! straight from IX. A large tuple also has memory arguments, so every read
//! must be proved disjoint from the callee's outgoing argument slots.

use super::*;

enum Source {
    Literal(u8),
    Snapshot(ValueId),
    Direct(ValueId),
    Field {
        capture: Option<ValueId>,
        offset: i8,
    },
}

#[derive(Default)]
pub(super) struct Plans {
    calls: BTreeMap<usize, Vec<Source>>,
    pub(super) omitted: BTreeSet<usize>,
}

struct Facts<'a> {
    f: &'a Function,
    frame: &'a Frame,
    bounded: &'a BTreeSet<usize>,
    definitions: Vec<Option<usize>>,
    uses: Vec<usize>,
}

impl Facts<'_> {
    fn literal(&self, v: ValueId) -> Option<u32> {
        match self.frame.known[v] {
            Some(Known::Constant(n)) => Some(n),
            _ => None,
        }
    }

    fn read(&self, v: ValueId, before: usize) -> Option<(usize, ValueId)> {
        let at = self.definitions[v]?;
        let Inst::Load {
            address,
            volatile: false,
            ..
        } = self.f.instructions[at]
        else {
            return None;
        };
        (at < before && self.bounded.contains(&at)).then_some((at, address))
    }

    // Nested fields and array members can contribute separate constants.
    // Fold them as word arithmetic, then check the final IX displacement.
    fn field(
        &self,
        mut base: ValueId,
        mut before: usize,
        omitted: &mut BTreeSet<usize>,
    ) -> Option<(ValueId, i8, usize)> {
        let mut offset = 0i16;
        loop {
            let at = self.definitions[base]?;
            if at >= before || self.f.values[base].size != 2 {
                return None;
            }
            let Inst::Binary {
                op: Binary::Add,
                lhs,
                rhs,
                ..
            } = self.f.instructions[at]
            else {
                return Some((base, i8::try_from(offset).ok()?, before));
            };
            if self.uses[base] != 1 {
                return None;
            }
            offset = offset.wrapping_add(self.literal(rhs)? as i16);
            omitted.insert(at);
            before = at;
            base = lhs;
        }
    }

    fn plan(&self, call: usize, args: &[ValueId]) -> Option<(Vec<Source>, BTreeSet<usize>)> {
        if args.iter().any(|&arg| self.f.values[arg].size != 1) {
            return None;
        }
        // Computed arguments before the run of reads already have live
        // snapshots at the call. Keep those definitions and their effects
        // in place. The ownership check below excludes any interleaving.
        let prefix = args
            .iter()
            .rposition(|&arg| {
                self.literal(arg).is_none()
                    && (self.uses[arg] != 1 || self.read(arg, call).is_none())
            })
            .map_or(0, |last| last + 1);
        if args.len() - prefix < 2 {
            return None;
        }
        let mut omitted = BTreeSet::new();
        let mut inputs = Vec::with_capacity(args.len());
        for &arg in &args[..prefix] {
            inputs.push(if let Some(n) = self.literal(arg) {
                Source::Literal(n as u8)
            } else {
                self.definitions[arg]?;
                Source::Snapshot(arg)
            });
        }
        let mut previous = None;
        let mut pointer = None;
        let mut fields = 0;
        let mut byte_reads = 0;
        for &arg in &args[prefix..] {
            if let Some(n) = self.literal(arg) {
                inputs.push(Source::Literal(n as u8));
                continue;
            }
            let (at, address) = self.read(arg, call)?;
            if previous.is_some_and(|p| p >= at) {
                return None;
            }
            byte_reads += 1;
            omitted.insert(at);
            if self.frame.known[address].is_some() {
                inputs.push(Source::Direct(address));
            } else {
                let (base, offset, before) = self.field(address, at, &mut omitted)?;
                let (load, source) = self.read(base, before)?;
                self.frame.known[source].as_ref()?;
                let capture = match pointer {
                    None if previous.is_none_or(|p| p < load) => {
                        pointer = Some(base);
                        omitted.insert(load);
                        Some(source)
                    }
                    Some(id) if id == base => None,
                    _ => return None,
                };
                inputs.push(Source::Field { capture, offset });
                fields += 1;
            }
            previous = Some(at);
        }
        if byte_reads < 2 || pointer.is_some_and(|id| self.uses[id] != fields) {
            return None;
        }
        // The entire slice must be owned by this call. Only instructions
        // already rematerialized by the emitter may be interspersed.
        for at in *omitted.first()?..call {
            if !omitted.contains(&at) && !matches!(self.f.instructions[at], Inst::Refine { .. }) {
                self.frame.known[verify::destination(&self.f.instructions[at])?].as_ref()?;
            }
        }
        Some((inputs, omitted))
    }
}

pub(super) fn plans(
    f: &Function,
    frame: &Frame,
    bounded: &BTreeSet<usize>,
    names: &HashMap<&str, usize>,
    abis: &[abi::FunctionAbi],
    indexed: bool,
) -> Plans {
    let mut plans = Plans::default();
    if bounded.len() < 2
        || !f
            .instructions
            .iter()
            .any(|i| matches!(i,Inst::Call { args, .. } if args.len() >= 2))
    {
        return plans;
    }
    let mut definitions = vec![None; f.values.len()];
    let mut uses = vec![0; f.values.len()];
    let mut mutable = verify::escaped_values(f);
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(v) = verify::destination(inst) {
            if definitions[v].replace(at).is_some() {
                mutable.insert(v);
            }
        }
        for v in verify::uses(inst) {
            uses[v] += 1;
        }
    }
    for v in mutable {
        definitions[v] = None;
    }
    let facts = Facts {
        f,
        frame,
        bounded,
        definitions,
        uses,
    };
    for (at, inst) in f.instructions.iter().enumerate() {
        let Inst::Call { function, args, .. } = inst else {
            continue;
        };
        let parts = &abis[names[function.as_str()]].arguments;
        if parts.len() < 2
            || parts
                .iter()
                .any(|&(param, byte, reg)| byte != 0 || reg == "a" && param + 1 != args.len())
        {
            continue;
        }
        if let Some((sources, omitted)) = facts.plan(at, args) {
            if !indexed && sources.iter().any(|s| matches!(s, Source::Field { .. })) {
                continue;
            }
            plans.calls.insert(at, sources);
            plans.omitted.extend(omitted);
        }
    }
    plans
}

impl Plans {
    pub(super) fn emit(&self, e: &mut Emitter<'_>, at: usize, id: usize) -> bool {
        let Some(sources) = self.calls.get(&at) else {
            return false;
        };
        let parts = &e.abis[id].arguments;
        for (param, source) in sources.iter().enumerate() {
            let register = parts.iter().find(|p| p.0 == param).map(|p| p.2);
            let dst = register.unwrap_or("a");
            match *source {
                Source::Literal(n) => e.line("ld", format!("{dst},{n}")),
                Source::Direct(address) => {
                    e.line("ld", format!("a,({})", e.direct(address).unwrap()));
                }
                Source::Snapshot(value) => {
                    e.load_a(value, 0);
                }
                Source::Field { capture, offset } => {
                    if let Some(address) = capture {
                        e.line("ld", format!("ix,({})", e.direct(address).unwrap()));
                    }
                    e.line("ld", format!("{dst},(ix{offset:+})"));
                }
            }
            if dst != "a" && matches!(source, Source::Direct(_) | Source::Snapshot(_)) {
                e.line("ld", format!("{dst},a"));
            }
            if register.is_none() {
                let local = e.program.functions[id].params[param];
                let slot = e.frames[id].base + e.frames[id].locals[local];
                e.line("ld", format!("({slot}),a"));
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::copy::ProofCache;
    use super::*;

    fn planned(args: &str) -> usize {
        let source = format!(
            r#"
            #include <stdint.h>
            uint8_t input[4], output[3];
            volatile uint8_t device;
            static void send(uint8_t a, uint8_t b, uint8_t c) {{
                output[0]=a; output[1]=b; output[2]=c;
            }}
            void entry(uint8_t *p) {{ send({args}); send(1, 2, 3); }}
            "#
        );
        let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
        let frames = layout::frames(&program).unwrap();
        let names: HashMap<_, _> = program
            .functions
            .iter()
            .enumerate()
            .map(|(id, f)| (f.name.as_str(), id))
            .collect();
        let id = names["entry"];
        let mut proofs = ProofCache::default();
        let bounded = proofs.bounded_loads(&program);
        plans(
            &program.functions[id],
            &frames[id],
            bounded.get("entry").unwrap_or(&BTreeSet::new()),
            &names,
            &abi::plan(&program, true),
            true,
        )
        .calls
        .len()
    }

    #[test]
    fn only_owned_nonvolatile_in_bounds_reads_can_feed_the_call() {
        assert_eq!(planned("input[0], input[3], 5"), 1);
        assert_eq!(planned("input[0] + 1u, input[2], input[3]"), 1);
        for args in [
            "input[0], input[1], device",
            "input[0], input[1], *p",
            "input[0], input[1], input[4]",
            "input[0], input[1], input[2] + 1u",
        ] {
            assert_eq!(planned(args), 0, "{args}");
        }
    }
}
