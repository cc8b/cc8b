//! Coalesce an adjacent aggregate snapshot and store only when the source is a
//! bounded immutable global and the destination is a bounded writable global.
//! The existing forward-copy helper then has full snapshot semantics: none of
//! its writes can change any later read. Unknown addresses, escaping snapshots,
//! volatile accesses and incomplete bounds retain the original two copies.
use super::*;
use std::collections::VecDeque;

const MAX_SET: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
enum Fact {
    Numbers(Vec<u16>),
    Global(usize, Vec<u16>),
    Local(usize, u16),
}

fn set(mut numbers: Vec<u16>) -> Option<Vec<u16>> {
    numbers.sort_unstable();
    numbers.dedup();
    (numbers.len() <= MAX_SET).then_some(numbers)
}

impl Fact {
    fn join(&self, other: &Self) -> Option<Self> {
        match (self, other) {
            (Self::Numbers(a), Self::Numbers(b)) => {
                Some(Self::Numbers(set(a.iter().chain(b).copied().collect())?))
            }
            (Self::Global(a, x), Self::Global(b, y)) if a == b => {
                Some(Self::Global(*a, set(x.iter().chain(y).copied().collect())?))
            }
            (Self::Local(a, x), Self::Local(b, y)) if a == b && x == y => Some(self.clone()),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cell {
    fact: Fact,
    /// A still-current value with the same complete local contents. Redefining
    /// that value detaches the relation before any later branch refinement.
    source: Option<ValueId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct State {
    values: Vec<Option<Fact>>,
    locals: Vec<Option<Cell>>,
}

impl State {
    fn clear(&mut self) {
        self.values.fill(None);
        self.locals.fill(None);
    }

    fn join(&mut self, other: &Self) -> bool {
        let old = self.clone();
        for (ours, theirs) in self.values.iter_mut().zip(&other.values) {
            *ours = ours
                .as_ref()
                .zip(theirs.as_ref())
                .and_then(|(a, b)| a.join(b));
        }
        for (ours, theirs) in self.locals.iter_mut().zip(&other.locals) {
            *ours = ours.as_ref().zip(theirs.as_ref()).and_then(|(a, b)| {
                Some(Cell {
                    fact: a.fact.join(&b.fact)?,
                    source: a.source.filter(|source| b.source == Some(*source)),
                })
            });
        }
        *self != old
    }

    fn define(&mut self, value: ValueId, fact: Option<Fact>) {
        for local in self.locals.iter_mut().flatten() {
            if local.source == Some(value) {
                local.source = None;
            }
        }
        self.values[value] = fact;
    }

    fn refine(&mut self, value: ValueId, fact: Fact) {
        self.values[value] = Some(fact.clone());
        for local in self.locals.iter_mut().flatten() {
            if local.source == Some(value) {
                local.fact = fact.clone();
            }
        }
    }
}

struct Context<'a> {
    program: &'a Program,
    function: &'a Function,
    frame: &'a Frame,
}

impl Context<'_> {
    fn known(&self, value: ValueId) -> Option<Fact> {
        match self.frame.known[value].as_ref()? {
            Known::Constant(n) if self.function.values[value].size <= 2 => {
                Some(Fact::Numbers(vec![(*n as u16) & self.mask(value)?]))
            }
            Known::Address(name, offset) => {
                let offset = u16::try_from(*offset).ok()?;
                self.program
                    .objects
                    .iter()
                    .position(|o| *name == global_symbol(self.program, &o.name))
                    .map(|id| Fact::Global(id, vec![offset]))
                    .or_else(|| {
                        self.function
                            .locals
                            .iter()
                            .enumerate()
                            .find(|(id, local)| {
                                !local.volatile && *name == local_symbol(self.function, *id)
                            })
                            .map(|(id, _)| Fact::Local(id, offset))
                    })
            }
            _ => None,
        }
    }

    fn mask(&self, value: ValueId) -> Option<u16> {
        let ty = self.function.values[value];
        if ty.signed {
            return None;
        }
        match ty.size {
            1 => Some(255),
            2 => Some(65535),
            _ => None,
        }
    }

    fn value(&self, state: &State, value: ValueId) -> Option<Fact> {
        state.values[value]
            .clone()
            .or_else(|| self.known(value))
            .or_else(|| {
                (self.function.values[value] == ValueType::BYTE)
                    .then(|| Fact::Numbers((0..256).collect()))
            })
    }

    fn binary(
        &self,
        state: &State,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
    ) -> Option<Fact> {
        let a = self.value(state, lhs)?;
        let b = self.value(state, rhs)?;
        let mask = self.mask(dst)?;
        if let (Fact::Global(object, offsets), Fact::Numbers(numbers)) = (&a, &b) {
            if matches!(op, Binary::Add | Binary::Sub) && mask == 65535 {
                let mut result = Vec::new();
                for offset in offsets {
                    for number in numbers {
                        result.push(if op == Binary::Add {
                            offset.checked_add(*number)?
                        } else {
                            offset.checked_sub(*number)?
                        });
                    }
                }
                return Some(Fact::Global(*object, set(result)?));
            }
        }
        if let (Fact::Numbers(_), Fact::Global(_, _)) = (&a, &b) {
            if op == Binary::Add {
                return self.binary(state, dst, op, rhs, lhs);
            }
        }
        if let (Fact::Local(local, offset), Fact::Numbers(numbers)) = (&a, &b) {
            if numbers.len() == 1 && matches!(op, Binary::Add | Binary::Sub) && mask == 65535 {
                return Some(Fact::Local(
                    *local,
                    if op == Binary::Add {
                        offset.checked_add(numbers[0])?
                    } else {
                        offset.checked_sub(numbers[0])?
                    },
                ));
            }
        }
        let (Fact::Numbers(a), Fact::Numbers(b)) = (a, b) else {
            return None;
        };
        let mut result = BTreeSet::new();
        for a in a {
            for &b in &b {
                let value = match op {
                    Binary::Add => a.wrapping_add(b),
                    Binary::Sub => a.wrapping_sub(b),
                    Binary::Mul => a.wrapping_mul(b),
                    Binary::And => a & b,
                    Binary::Or => a | b,
                    Binary::Xor => a ^ b,
                    Binary::Shl if b < self.function.values[lhs].size * 8 => {
                        a.wrapping_shl(u32::from(b))
                    }
                    Binary::Shr if b < self.function.values[lhs].size * 8 => a >> b,
                    _ => return None,
                } & mask;
                result.insert(value);
                if result.len() > MAX_SET {
                    return None;
                }
            }
        }
        Some(Fact::Numbers(result.into_iter().collect()))
    }

    fn readonly_load(&self, address: Fact, width: u16) -> Option<Fact> {
        if !matches!(width, 1 | 2) {
            return None;
        }
        let Fact::Global(object, offsets) = address else {
            return None;
        };
        let object = &self.program.objects[object];
        if !object.read_only || !object.relocations.is_empty() {
            return None;
        }
        let mut values = Vec::new();
        for offset in offsets {
            let at = usize::from(offset);
            let bytes = object.data.get(at..at.checked_add(usize::from(width))?)?;
            values.push(
                u16::from(bytes[0])
                    | if width == 2 {
                        u16::from(bytes[1]) << 8
                    } else {
                        0
                    },
            );
        }
        Some(Fact::Numbers(set(values)?))
    }

    fn transfer(&self, state: &mut State, inst: &Inst) {
        let mut loaded_local = None;
        let result = match inst {
            Inst::Const { dst, value } => self
                .mask(*dst)
                .map(|mask| Fact::Numbers(vec![*value as u16 & mask])),
            Inst::Address { dst, .. } => self.known(*dst),
            Inst::Copy { src, .. } => self.value(state, *src),
            Inst::Cast {
                dst,
                src,
                boolean: false,
            } => match self.value(state, *src) {
                Some(Fact::Numbers(values)) => self.mask(*dst).and_then(|mask| {
                    Some(Fact::Numbers(set(values
                        .into_iter()
                        .map(|n| n & mask)
                        .collect())?))
                }),
                fact if self.function.values[*dst].size == self.function.values[*src].size => fact,
                _ => None,
            },
            Inst::Binary { dst, op, lhs, rhs } => self.binary(state, *dst, *op, *lhs, *rhs),
            Inst::WideningMul { dst, lhs, rhs } => {
                self.binary(state, *dst, Binary::Mul, *lhs, *rhs)
            }
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                let width = self.function.values[*dst].size;
                match self.value(state, *address) {
                    Some(Fact::Local(local, 0))
                        if !self.function.locals[local].volatile
                            && self.function.locals[local].size == width =>
                    {
                        loaded_local = Some(local);
                        state.locals[local]
                            .as_ref()
                            .map(|cell| cell.fact.clone())
                            .or_else(|| {
                                (self.function.values[*dst] == ValueType::BYTE)
                                    .then(|| Fact::Numbers((0..256).collect()))
                            })
                    }
                    Some(address) if self.mask(*dst).is_some() => {
                        self.readonly_load(address, width)
                    }
                    _ => None,
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                let width = self.function.values[*src].size;
                match self.value(state, *address) {
                    Some(Fact::Local(local, offset))
                        if !self.function.locals[local].volatile
                            && usize::from(offset) + usize::from(width)
                                <= usize::from(self.function.locals[local].size) =>
                    {
                        state.locals[local] =
                            if offset == 0 && self.function.locals[local].size == width {
                                self.value(state, *src).map(|fact| Cell {
                                    fact,
                                    source: Some(*src),
                                })
                            } else {
                                None
                            };
                    }
                    Some(Fact::Global(object, offsets))
                        if !self.program.objects[object].read_only
                            && offsets.iter().all(|offset| {
                                usize::from(*offset) + usize::from(width)
                                    <= self.program.objects[object].data.len()
                            }) => {}
                    _ => state.clear(),
                }
                None
            }
            Inst::Call { .. }
            | Inst::Vram { .. }
            | Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Fill { .. }
            | Inst::Load { volatile: true, .. }
            | Inst::Store { volatile: true, .. } => {
                state.clear();
                None
            }
            _ => None,
        };
        if let Some(dst) = destination(inst) {
            let local_fact = result.clone();
            state.define(dst, result);
            if let Some(local) = loaded_local {
                state.locals[local] = local_fact.map(|fact| Cell {
                    fact,
                    source: Some(dst),
                });
            }
        }
    }

    /// Only an immediately preceding comparison is used. Nothing can redefine
    /// its operands between that comparison and the branch, including on loops.
    fn edge(&self, state: &mut State, at: usize, yes: bool) -> bool {
        let Inst::Branch { condition, .. } = self.function.instructions[at] else {
            return true;
        };
        let Some(Inst::Binary { dst, op, lhs, rhs }) = at
            .checked_sub(1)
            .and_then(|at| self.function.instructions.get(at))
        else {
            return true;
        };
        if *dst != condition || self.mask(*lhs).is_none() || self.mask(*rhs).is_none() {
            return true;
        }
        let (Some(Fact::Numbers(a)), Some(Fact::Numbers(b))) =
            (self.value(state, *lhs), self.value(state, *rhs))
        else {
            return true;
        };
        let compare = |a: u16, b: u16| match op {
            Binary::Eq => Some(a == b),
            Binary::Ne => Some(a != b),
            Binary::Lt => Some(a < b),
            Binary::Le => Some(a <= b),
            Binary::Gt => Some(a > b),
            Binary::Ge => Some(a >= b),
            _ => None,
        };
        if compare(0, 0).is_none() {
            return true;
        }
        let left: Vec<_> = a
            .iter()
            .copied()
            .filter(|a| b.iter().any(|b| compare(*a, *b) == Some(yes)))
            .collect();
        let right: Vec<_> = b
            .iter()
            .copied()
            .filter(|b| a.iter().any(|a| compare(*a, *b) == Some(yes)))
            .collect();
        if left.is_empty() || right.is_empty() {
            return false;
        }
        state.refine(*lhs, Fact::Numbers(left));
        state.refine(*rhs, Fact::Numbers(right));
        true
    }
}

#[derive(Clone, Debug)]
pub(super) struct Plan {
    pub source: ValueId,
    pub output: String,
    pub size: u16,
}

pub(super) fn plans(
    program: &Program,
    function: &Function,
    frame: &Frame,
    uses: &[usize],
) -> BTreeMap<usize, Plan> {
    let mut candidates = BTreeSet::new();
    let mut definitions = vec![0; function.values.len()];
    let mut taken = vec![false; function.values.len()];
    for inst in &function.instructions {
        if let Some(dst) = destination(inst) {
            definitions[dst] += 1;
        }
        if let Inst::Address {
            address: Address::Value(value),
            ..
        } = inst
        {
            taken[*value] = true;
        }
    }
    for (at, pair) in function.instructions.windows(2).enumerate() {
        if let [Inst::Load {
            dst,
            address: source,
            volatile: false,
        }, Inst::Store {
            address,
            src,
            volatile: false,
        }] = pair
        {
            let size = function.values[*dst].size;
            if size > 8
                && dst == src
                && uses[*dst] == 1
                && !taken[*dst]
                && definitions[*dst] == 1
                && definitions[*source] == 1
                && definitions[*address] == 1
                && !taken[*source]
                && !taken[*address]
            {
                candidates.insert(at);
            }
        }
    }
    if candidates.is_empty() {
        return BTreeMap::new();
    }
    let Ok(edges) = crate::c99::verify::successors(function) else {
        return BTreeMap::new();
    };
    let context = Context {
        program,
        function,
        frame,
    };
    let n = function.instructions.len();
    let mut entries = vec![None; n];
    entries[0] = Some(State {
        values: vec![None; function.values.len()],
        locals: vec![None; function.locals.len()],
    });
    let mut pending = VecDeque::from([0]);
    let mut queued = vec![false; n];
    queued[0] = true;
    let mut steps = 0;
    while let Some(at) = pending.pop_front() {
        queued[at] = false;
        steps += 1;
        if steps > n.saturating_mul(128) {
            return BTreeMap::new();
        }
        let mut state = entries[at].as_ref().unwrap().clone();
        context.transfer(&mut state, &function.instructions[at]);
        for (edge, &next) in edges[at].iter().enumerate() {
            let mut incoming = state.clone();
            if !context.edge(&mut incoming, at, edge == 0) {
                continue;
            }
            let changed = if let Some(entry) = &mut entries[next] {
                entry.join(&incoming)
            } else {
                entries[next] = Some(incoming);
                true
            };
            if changed && !queued[next] {
                pending.push_back(next);
                queued[next] = true;
            }
        }
    }
    let mut plans = BTreeMap::new();
    for at in candidates {
        let Some(state) = &entries[at] else { continue };
        let Inst::Load {
            dst,
            address: source,
            ..
        } = function.instructions[at]
        else {
            unreachable!()
        };
        let Inst::Store { address, .. } = function.instructions[at + 1] else {
            unreachable!()
        };
        let size = function.values[dst].size;
        let (Some(Fact::Global(input, offsets)), Some(Fact::Global(output, target))) =
            (context.value(state, source), context.value(state, address))
        else {
            continue;
        };
        let source_object = &program.objects[input];
        let target_object = &program.objects[output];
        if !source_object.read_only
            || target_object.read_only
            || input == output
            || target.len() != 1
            || offsets.is_empty()
            || offsets
                .iter()
                .any(|offset| usize::from(*offset) + usize::from(size) > source_object.data.len())
            || usize::from(target[0]) + usize::from(size) > target_object.data.len()
        {
            continue;
        }
        plans.insert(
            at,
            Plan {
                source,
                output: format!(
                    "{}+{}",
                    global_symbol(program, &target_object.name),
                    target[0]
                ),
                size,
            },
        );
    }
    plans
}

impl Emitter<'_> {
    pub(super) fn aggregate_copy(&mut self, plan: &Plan) {
        self.pointer(plan.source, "__eb_src");
        self.fixed_pointer(&plan.output, "__eb_dst");
        self.copy_count(plan.size);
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
block_t output;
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
        for width in [9, 12, 14, 16, 255, 256] {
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
        assert_eq!(count(&compile("output=table[0];", 8)), 0);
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
        assert_eq!(count(&source_writable), 0);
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
