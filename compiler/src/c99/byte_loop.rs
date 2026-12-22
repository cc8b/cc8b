//! Select a native byte transfer for a fixed forward loop over named objects
//! or to one fixed volatile data port. Private pointer sources must have
//! a complete object-bound proof for the original indexed load.
//! Match the verified IR, including its byte promotions, after optimization.
//! Keep the original activation layout. Only the two emitters skip the loop.
use super::{ir::*, verify};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slice<'a> {
    pub name: &'a str,
    pub offset: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Source<'a> {
    Bytes(Slice<'a>),
    Parameter(LocalId),
    Fill(u8),
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Destination<'a> {
    Exchange(Slice<'a>),
    Bytes(Slice<'a>),
    Port(u16),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Plan<'a> {
    pub end: usize,
    pub source: Source<'a>,
    pub dest: Destination<'a>,
    pub len: u8,
    pub write_back: Option<(LocalId, u8)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Buffer<'a> {
    Named(Slice<'a>),
    Parameter(LocalId),
}

impl<'a> Buffer<'a> {
    fn named(self) -> Option<Slice<'a>> {
        match self {
            Self::Named(slice) => Some(slice),
            Self::Parameter(_) => None,
        }
    }

    fn offset(self, n: u32) -> Option<Self> {
        if n == 0 {
            return Some(self);
        }
        let mut s = self.named()?;
        s.offset = s.offset.checked_add(n as usize)?;
        Some(Self::Named(s))
    }
}

#[derive(Clone, Copy)]
enum Expr<'a> {
    CounterAddress,
    ParameterAddress(LocalId),
    Index(u32),
    Constant(u32),
    Base(Buffer<'a>),
    Indexed(Buffer<'a>),
    Byte(Buffer<'a>),
}

#[derive(Clone, Copy)]
struct Counter {
    local: LocalId,
    last: u32,
}

// Account for every instruction, even unused reads. A copy must read one
// byte and immediately assign that value, with no other observable effects.
fn transfer<'a>(
    f: &'a Function,
    counter: Option<Counter>,
    body: &'a [Inst],
    mut bounded_read: impl FnMut(usize) -> bool,
) -> Option<(Source<'a>, Destination<'a>)> {
    use Expr::*;
    let (store, code) = body.split_last()?;
    let Inst::Store {
        address,
        src,
        volatile,
    } = *store
    else {
        return None;
    };
    if f.values[src] != ValueType::BYTE {
        return None;
    }
    // Scalar exchanges use a fixed address. Loop transfers must
    // reference the current index exactly once on each memory operand.
    let slice = |expr: Expr<'a>| match (counter, expr) {
        (None, Base(s)) | (Some(_), Indexed(s)) => Some(s),
        _ => None,
    };
    let mut facts = HashMap::new();
    let mut reads = Vec::new();
    let mut exchange = None;
    for (at, inst) in code.iter().enumerate() {
        // A swap must capture both bytes before publishing either, then
        // store each snapshot to the opposite address in the original order.
        if let Inst::Store {
            address,
            src,
            volatile: false,
        } = *inst
        {
            let [(first, _), (second, loaded)] = reads.as_slice() else {
                return None;
            };
            if exchange.is_some() || *loaded != src || slice(*facts.get(&address)?) != Some(*first)
            {
                return None;
            }
            exchange = Some(*second);
            continue;
        }
        let dst = verify::destination(inst)?;
        let ty = f.values[dst];
        let get = |id| facts.get(&id).copied();
        let expr = match inst {
            Inst::Address {
                address: Address::Local(local),
                ..
            } if counter.is_some_and(|c| *local == c.local) => CounterAddress,
            Inst::Address {
                address: Address::Local(id),
                ..
            } if counter.is_some()
                && f.params.contains(id)
                && !f.locals[*id].volatile
                && f.locals[*id].size == 2 =>
            {
                ParameterAddress(*id)
            }
            Inst::Address {
                address: Address::Global(name),
                ..
            } => Base(Buffer::Named(Slice { name, offset: 0 })),
            Inst::Const { value, .. } => Constant(*value),
            Inst::Load {
                address,
                volatile: false,
                ..
            } => match get(*address)? {
                CounterAddress if ty == ValueType::BYTE => Index(0),
                ParameterAddress(id) if ty == ValueType::WORD => Base(Buffer::Parameter(id)),
                expr if ty == ValueType::BYTE && reads.len() < 2 => {
                    let slice = slice(expr)?;
                    if matches!(slice, Buffer::Parameter(_)) && !bounded_read(at) {
                        return None;
                    }
                    reads.push((slice, dst));
                    Byte(slice)
                }
                _ => return None,
            },
            Inst::Cast {
                src,
                boolean: false,
                ..
            } if ty == ValueType::WORD && f.values[*src] == ValueType::BYTE => {
                let Index(n) = get(*src)? else {
                    return None;
                };
                Index(n)
            }
            Inst::Binary {
                op: Binary::Mul,
                lhs,
                rhs,
                ..
            } => match (get(*lhs)?, get(*rhs)?) {
                (Index(n), Constant(1)) | (Constant(1), Index(n)) => Index(n),
                _ => return None,
            },
            Inst::Binary {
                op: Binary::Add,
                lhs,
                rhs,
                ..
            } => match (get(*lhs)?, get(*rhs)?) {
                (Base(s), Constant(n)) | (Constant(n), Base(s)) if ty == ValueType::WORD => {
                    Base(s.offset(n)?)
                }
                (Base(s), Index(n)) | (Index(n), Base(s)) if ty == ValueType::WORD => {
                    Indexed(s.offset(n)?)
                }
                (Index(bias), Constant(n)) | (Constant(n), Index(bias)) => {
                    // A byte subscript can wrap before it widens to a word.
                    // Only fold a bias whose last index fits at this width.
                    let next = bias.checked_add(n)?;
                    let last = counter?.last.checked_add(next)?;
                    match ty {
                        ValueType::BYTE if last <= u32::from(u8::MAX) => Index(next),
                        ValueType::WORD if last <= u32::from(u16::MAX) => Index(next),
                        _ => return None,
                    }
                }
                _ => return None,
            },
            _ => return None,
        };
        facts.insert(dst, expr);
    }
    // A fixed MMIO destination gets one store per iteration, never an
    // indexed, combined or read-modify-write access. No volatile loads.
    let dest = match (*facts.get(&address)?, volatile) {
        (expr, false) => Destination::Bytes(slice(expr)?.named()?),
        (Constant(a), true) if f.values[address] == ValueType::WORD => {
            Destination::Port(u16::try_from(a).ok()?)
        }
        _ => return None,
    };
    if let Some(second) = exchange {
        let (first, saved) = reads[0];
        let second = second.named()?;
        return (src == saved && matches!(dest,Destination::Bytes(s) if s==second))
            .then_some((Source::Bytes(first.named()?), Destination::Exchange(second)));
    }
    let source = match *facts.get(&src)? {
        Byte(buffer) if reads.as_slice() == [(buffer, src)] => match buffer {
            Buffer::Named(s) => Source::Bytes(s),
            Buffer::Parameter(id) if matches!(dest, Destination::Bytes(_)) => Source::Parameter(id),
            _ => return None,
        },
        Constant(n) if reads.is_empty() => Source::Fill(u8::try_from(n).ok()?),
        _ => return None,
    };
    Some((source, dest))
}

fn recognize<'a>(
    program: &Program,
    f: &'a Function,
    start: usize,
    bounded_read: &mut impl FnMut(usize) -> bool,
) -> Option<Plan<'a>> {
    use Inst::{Address as Addr, Binary as Bin, Branch, Const, Jump, Label as Mark, Load, Store};
    let code = &f.instructions;
    // The initialization must dominate every iteration, and the increment
    // must visit each byte exactly once without wrapping the loop counter.
    let [Addr {
        dst: init_ptr,
        address: Address::Local(index),
    }, Const {
        dst: initial,
        value: lo,
    }, Store {
        address: store_ptr,
        src: stored,
        volatile: false,
    }, Mark(head), Addr {
        dst: test_ptr,
        address: Address::Local(test),
    }, Load {
        dst: tested,
        address: read_ptr,
        volatile: false,
    }, Const {
        dst: limit,
        value: hi,
    }, Bin {
        dst: cond,
        op: Binary::Lt,
        lhs,
        rhs,
    }, Branch { condition, yes, no }, Mark(body)] = code.get(start..start + 10)?
    else {
        return None;
    };
    if init_ptr != store_ptr
        || initial != stored
        || index != test
        || test_ptr != read_ptr
        || tested != lhs
        || limit != rhs
        || cond != condition
        || body != yes
        || lo >= hi
        || *hi > 255
        || f.locals[*index].volatile
        || f.locals[*index].size != 1
        || [initial, tested, limit]
            .iter()
            .any(|&&id| f.values[id] != ValueType::BYTE)
    {
        return None;
    }
    let first = start + 10;
    let latch = first
        + code[first..]
            .iter()
            .take(64)
            .position(|i| matches!(i, Mark(_)))?;
    let [Mark(step), Addr {
        dst: step_ptr,
        address: Address::Local(update),
    }, Load {
        dst: counter,
        address: load_ptr,
        volatile: false,
    }, Const { dst: one, value: 1 }, Bin {
        dst: next,
        op: Binary::Add,
        lhs: addend,
        rhs: increment,
    }, Store {
        address: updated_ptr,
        src: written,
        volatile: false,
    }, Jump(back), Mark(exit)] = code.get(latch..latch + 8)?
    else {
        return None;
    };
    if back != head
        || exit != no
        || update != index
        || step_ptr != load_ptr
        || step_ptr != updated_ptr
        || counter != addend
        || one != increment
        || next != written
        || [counter, one, next]
            .iter()
            .any(|&&id| f.values[id] != ValueType::BYTE)
    {
        return None;
    }
    let counter = Counter {
        local: *index,
        last: *hi - 1,
    };
    let (source, dest) = transfer(f, Some(counter), &code[first..latch], |at| {
        bounded_read(first + at)
    })?;
    // The single pointer load may move to the preheader only if the
    // index starts at zero and no iteration can modify its backing slot.
    if matches!(source, Source::Parameter(_))
        && (*lo != 0 || !program.is_private(f) || !super::copy::direct_locals(f))
    {
        return None;
    }
    let end = latch + 7;
    let inside = start..end;
    let mut defined = HashSet::new();
    for inst in &code[inside.clone()] {
        if let Some(v) = verify::destination(inst) {
            if !defined.insert(v) {
                return None;
            }
        }
    }
    // Do not strand incoming jumps, address-taken values or snapshots
    // consumed outside this region. Retain a live final counter value.
    let internal = |l: &Label| l == head || l == body || l == step;
    let mut write_back = None;
    for (i, inst) in code.iter().enumerate() {
        if inside.contains(&i) {
            continue;
        }
        if verify::uses(inst).iter().any(|v| defined.contains(v)) {
            return None;
        }
        match inst {
            Jump(l) if internal(l) => return None,
            Branch { yes, no, .. } if internal(yes) || internal(no) => return None,
            Addr {
                address: Address::Value(id),
                ..
            } if defined.contains(id) => return None,
            Addr {
                address: Address::Local(id),
                ..
            } if id == index => write_back = Some((*index, *hi as u8)),
            _ => {}
        }
    }
    let len = (*hi - *lo) as u8;
    let range = |mut s: Slice<'a>, write: bool| {
        let obj = program.objects.iter().find(|o| o.name == s.name)?;
        s.offset = s.offset.checked_add(*lo as usize)?;
        (s.offset.checked_add(usize::from(len))? <= obj.data.len() && !(write && obj.read_only))
            .then_some(s)
    };
    let dest = match dest {
        Destination::Bytes(s) => Destination::Bytes(range(s, true)?),
        Destination::Exchange(s) => Destination::Exchange(range(s, true)?),
        Destination::Port(_) => {
            if super::opt::escaping_locals(f).0.contains(index) {
                return None;
            }
            dest
        }
    };
    let source = match source {
        Source::Bytes(s) => Source::Bytes(range(s, matches!(dest, Destination::Exchange(_)))?),
        fill => fill,
    };
    Some(Plan {
        end,
        source,
        dest,
        len,
        write_back,
    })
}

pub(crate) type Plans<'a> = BTreeMap<usize, Plan<'a>>;

pub(crate) fn plans<'a>(
    program: &Program,
    f: &'a Function,
    mut bounded_read: impl FnMut(usize) -> bool,
) -> Plans<'a> {
    let mut result = BTreeMap::new();
    for (i, inst) in f.instructions.iter().enumerate() {
        if matches!(inst, Inst::Label(_)) && i >= 3 {
            if let Some(plan) = recognize(program, f, i - 3, &mut bounded_read) {
                result.insert(i - 3, plan);
            }
        }
    }
    exchanges::fuse(program, f, &mut result);
    result
}

mod exchanges;

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = include_str!("../../tests/fixtures/parameter_copy.c");

    fn copies_parameter(source: &str, private: bool) -> bool {
        let mut p = crate::c99::compile(source, &[], &["move_bytes".into()], true).unwrap();
        if !private {
            p.roots.push("transfer".into());
        }
        let f = p.functions.iter().find(|f| f.name == "transfer").unwrap();
        let mut proofs = crate::c99::copy::ProofCache::default();
        let reads = proofs.bounded_loads(&p).get(&f.name);
        plans(&p, f, |at| reads.is_some_and(|set| set.contains(&at)))
            .values()
            .any(|plan| matches!(plan.source, Source::Parameter(_)))
    }

    #[test]
    fn pointer_copy_requires_the_whole_read_window_and_an_unwrapped_destination() {
        assert!(copies_parameter(SOURCE, true));
        assert!(!copies_parameter(SOURCE, false));
        // The last read for start == 255 is at index 302.
        assert!(copies_parameter(&SOURCE.replace("[512]", "[303]"), true));
        assert!(!copies_parameter(&SOURCE.replace("[512]", "[302]"), true));
        for change in [
            SOURCE.replace("193u + i", "(uint8_t)(209u + i)"),
            SOURCE.replace("i = 0;", "i = 1;"),
            SOURCE.replace("const uint8_t *src", "const volatile uint8_t *src"),
            SOURCE.replace("uint8_t i;", "volatile uint8_t i;"),
        ] {
            assert!(!copies_parameter(&change, true), "{change}");
        }
    }
}
