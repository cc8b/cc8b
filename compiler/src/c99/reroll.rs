//! Recover counted loops over ordinary global arrays from straight-line IR.
//!
//! Each assignment is a closed expression tree, with exactly one read and
//! one write. Require the complete read set to be disjoint from all writes,
//! and each destination byte to be written once. That lets the backends
//! split parallel streams or count backwards without changing a dependency.
//! Control-flow entries, volatile accesses and unproved ranges end a run.

use super::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Byte<'a> {
    pub object: &'a str,
    pub offset: usize,
}

impl Byte<'_> {
    fn plus(self, n: usize) -> Self {
        Self {
            offset: self.offset + n,
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    Not,
    Add(u8),
    Or(u8),
    Xor(u8),
    And(u8),
    Rotate(u8),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Lane<'a> {
    pub from: Byte<'a>,
    pub to: Byte<'a>,
    pub ops: Vec<Op>,
}

pub(crate) struct Plan<'a> {
    pub lanes: Vec<Lane<'a>>,
    pub count: usize,
    pub stride: usize,
    pub end: usize,
}

struct Assignment<'a> {
    start: usize,
    end: usize,
    lanes: Vec<Lane<'a>>,
}

enum Expr<'a> {
    Address(Byte<'a>),
    Constant(u32),
    Load(Byte<'a>, Vec<Op>),
}

fn assignment<'a>(
    f: &'a Function,
    start: usize,
    end: usize,
    sizes: &HashMap<&str, &Object>,
) -> Option<Assignment<'a>> {
    let mut values = HashMap::new();
    for inst in &f.instructions[start..end] {
        let expr = match *inst {
            Inst::Address {
                address: Address::Global(ref name),
                ..
            } => Expr::Address(Byte {
                object: name,
                offset: 0,
            }),
            Inst::Const { value, .. } => Expr::Constant(value),
            Inst::Binary { dst, op, lhs, rhs } => {
                let Expr::Constant(n) = values.remove(&rhs)? else {
                    return None;
                };
                match values.remove(&lhs)? {
                    Expr::Address(base)
                        if op == Binary::Add && f.values[dst] == ValueType::WORD && n <= 65535 =>
                    {
                        Expr::Address(base.plus(n as usize))
                    }
                    Expr::Load(from, mut ops) if f.values[dst] == ValueType::BYTE && n <= 255 => {
                        ops.push(match op {
                            Binary::Add => Op::Add(n as u8),
                            Binary::Or => Op::Or(n as u8),
                            Binary::Xor => Op::Xor(n as u8),
                            Binary::And => Op::And(n as u8),
                            _ => return None,
                        });
                        Expr::Load(from, ops)
                    }
                    _ => return None,
                }
            }
            Inst::Load {
                address,
                volatile: false,
                ..
            } => {
                let Expr::Address(from) = values.remove(&address)? else {
                    return None;
                };
                Expr::Load(from, vec![])
            }
            Inst::Rotate { dst, src, .. }
            | Inst::Unary {
                dst,
                src,
                op: Unary::Not,
            } if f.values[dst] == ValueType::BYTE => {
                let Expr::Load(from, mut ops) = values.remove(&src)? else {
                    return None;
                };
                ops.push(if let Inst::Rotate { left, .. } = inst {
                    Op::Rotate(*left)
                } else {
                    Op::Not
                });
                Expr::Load(from, ops)
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                let Expr::Address(to) = values.remove(&address)? else {
                    return None;
                };
                let Expr::Load(from, ops) = values.remove(&src)? else {
                    return None;
                };
                let width = usize::from(f.values[src].size);
                if !values.is_empty()
                    || !matches!(width, 1 | 2)
                    || (width != 1 && !ops.is_empty())
                    || sizes.get(to.object)?.read_only
                    || to.offset + width > sizes.get(to.object)?.data.len()
                    || from.offset + width > sizes.get(from.object)?.data.len()
                {
                    return None;
                }
                let lanes = (0..width)
                    .map(|i| Lane {
                        from: from.plus(i),
                        to: to.plus(i),
                        ops: ops.clone(),
                    })
                    .collect();
                return Some(Assignment { start, end, lanes });
            }
            _ => return None,
        };
        values.insert(verify::destination(inst)?, expr);
    }
    None
}

fn recognize<'a>(run: &[Assignment<'a>], period: usize) -> Option<Plan<'a>> {
    let second = run.get(period)?;
    let stride = second.lanes[0]
        .from
        .offset
        .checked_sub(run[0].lanes[0].from.offset)?;
    if !matches!(stride, 1 | 2) {
        return None;
    }
    let mut reads = BTreeSet::new();
    let mut writes = BTreeSet::new();
    let mut count = 0;
    for (i, chunk) in run.chunks_exact(period).enumerate() {
        let offset = i * stride;
        if offset >= 128
            || !chunk.iter().zip(run).all(|(next, first)| {
                next.lanes.len() == first.lanes.len()
                    && next.lanes.iter().zip(&first.lanes).all(|(b, a)| {
                        b.ops == a.ops && b.from == a.from.plus(offset) && b.to == a.to.plus(offset)
                    })
            })
        {
            break;
        }
        let independent = chunk.iter().flat_map(|a| &a.lanes).all(|lane| {
            reads.insert(lane.from);
            !writes.contains(&lane.from) && !reads.contains(&lane.to) && writes.insert(lane.to)
        });
        if !independent {
            break;
        }
        count += 1;
    }
    if count < 3 {
        return None;
    }
    let lanes: Vec<_> = run[..period]
        .iter()
        .flat_map(|a| a.lanes.iter().cloned())
        .collect();
    // The largest per-lane addressing cost is six bytes. A 6502
    // rotate takes ASL A / ADC #0 per bit. Reserve space for the
    // two decrements and the signed branch back to the first load.
    let bytes: usize = lanes
        .iter()
        .map(|l| {
            6 + l
                .ops
                .iter()
                .map(|op| match op {
                    Op::Rotate(n) => 3 * usize::from(*n),
                    _ => 3,
                })
                .sum::<usize>()
        })
        .sum();
    if lanes.len() > 4 || bytes + stride + 2 > 128 {
        return None;
    }
    Some(Plan {
        end: run[count * period - 1].end,
        lanes,
        count,
        stride,
    })
}

fn finish<'a>(run: &mut Vec<Assignment<'a>>, result: &mut BTreeMap<usize, Plan<'a>>) {
    let mut at = 0;
    while at < run.len() {
        let best = (1..=4)
            .filter_map(|period| recognize(&run[at..], period).map(|plan| (period, plan)))
            .max_by_key(|(_, plan)| plan.end);
        if let Some((period, plan)) = best {
            let next = at + period * plan.count;
            result.insert(run[at].start, plan);
            at = next;
        } else {
            at += 1;
        }
    }
    run.clear();
}

pub(crate) fn plans<'a>(program: &Program, f: &'a Function) -> BTreeMap<usize, Plan<'a>> {
    let mut result = BTreeMap::new();
    if f.instructions
        .iter()
        .filter(|i| matches!(i, Inst::Store { .. }))
        .count()
        < 3
    {
        return result;
    }
    let sizes = program
        .objects
        .iter()
        .map(|o| (o.name.as_str(), o))
        .collect();
    let private = verify::single_use_values(f);
    let mut targets = BTreeSet::new();
    for inst in &f.instructions {
        match inst {
            Inst::Jump(l) => {
                targets.insert(*l);
            }
            Inst::Branch { yes, no, .. } => {
                targets.extend([*yes, *no]);
            }
            _ => {}
        }
    }
    let mut start = 0;
    let mut run = vec![];
    for (i, inst) in f.instructions.iter().enumerate() {
        if verify::destination(inst).is_some_and(|v| private[v]) {
            continue;
        }
        if matches!(inst,Inst::Label(l) if !targets.contains(l)) && start == i {
            start = i + 1;
            continue;
        }
        if matches!(
            inst,
            Inst::Store {
                volatile: false,
                ..
            }
        ) {
            if let Some(item) = assignment(f, start, i + 1, &sizes) {
                run.push(item);
                start = i + 1;
                continue;
            }
        }
        finish(&mut run, &mut result);
        start = i + 1;
    }
    finish(&mut run, &mut result);
    result
}
