//! Conservative whole-program simplification. Memory stays explicit: neither
//! calls nor pointer stores are treated as pure, and address-taken temporaries
//! are objects whose contents may change through aliases.
use super::ir::*;
use super::verify::{destination, escaped_values, reachable_indices, successors, uses, verify};
use std::collections::{HashMap, HashSet, VecDeque};

#[path = "field_args.rs"]
mod field_args;
pub(crate) use field_args::deferred_fields;
#[path = "inline.rs"]
pub(crate) mod inline;
#[path = "local_tests.rs"]
mod local_tests;
#[path = "loops.rs"]
mod loops;
#[path = "narrow.rs"]
mod narrow;
#[path = "rotate.rs"]
mod rotate;
#[path = "selected_tests.rs"]
mod selected_tests;
#[path = "snapshots.rs"]
mod snapshots;
pub(crate) use snapshots::forwarded_locals;
pub(super) use snapshots::initialized_locals;
#[path = "static_calls.rs"]
pub(crate) mod static_calls;

fn mask(ty: ValueType) -> u32 {
    match ty.size {
        1 => 0xff,
        2 => 0xffff,
        _ => u32::MAX,
    }
}
fn signed(value: u32, ty: ValueType) -> i64 {
    let bits = u32::from(ty.size) * 8;
    let value = i64::from(value & mask(ty));
    if ty.signed && value & (1i64 << (bits - 1)) != 0 {
        value - (1i64 << bits)
    } else {
        value
    }
}
fn fit(value: i64, ty: ValueType) -> Option<u32> {
    let bits = u32::from(ty.size) * 8;
    if ty.signed && !(-(1i64 << (bits - 1))..(1i64 << (bits - 1))).contains(&value) {
        None
    } else {
        Some(value as u32 & mask(ty))
    }
}

fn binary(op: Binary, a: u32, b: u32, lhs: ValueType, rhs: ValueType) -> Option<u32> {
    use Binary::*;
    let a = a & mask(lhs);
    let b = b & mask(rhs);
    let x = signed(a, lhs);
    let y = signed(b, rhs);
    Some(match op {
        Eq => u32::from(a == b),
        Ne => u32::from(a != b),
        Lt => u32::from(x < y),
        Le => u32::from(x <= y),
        Gt => u32::from(x > y),
        Ge => u32::from(x >= y),
        Add if lhs.signed => fit(x + y, lhs)?,
        Sub if lhs.signed => fit(x - y, lhs)?,
        Mul if lhs.signed => fit(x * y, lhs)?,
        Add => a.wrapping_add(b) & mask(lhs),
        Sub => a.wrapping_sub(b) & mask(lhs),
        Mul => a.wrapping_mul(b) & mask(lhs),
        Div | Mod => {
            if b == 0 {
                return None;
            }
            if lhs.signed {
                // The MIN/-1 pair is undefined for both quotient and remainder.
                fit(x / y, lhs)?;
                (if op == Div { x / y } else { x % y }) as u32 & mask(lhs)
            } else if op == Div {
                a / b
            } else {
                a % b
            }
        }
        And => a & b,
        Or => a | b,
        Xor => a ^ b,
        Shl | Shr => {
            if y < 0 || y >= i64::from(lhs.size) * 8 {
                return None;
            }
            if op == Shl {
                if lhs.signed {
                    if x < 0 {
                        return None;
                    }
                    fit(x << y, lhs)?
                } else {
                    a.wrapping_shl(y as u32) & mask(lhs)
                }
            } else if lhs.signed {
                (x >> y) as u32 & mask(lhs)
            } else {
                a >> y
            }
        }
    })
}

#[derive(Clone, PartialEq, Eq)]
enum Expression {
    Unary(Unary, ValueId),
    Rotate(ValueId, u8),
    Binary(Binary, ValueId, ValueId),
    WideningMul(ValueId, ValueId),
    BcdAdd(ValueId, ValueId, u8),
    Cast(ValueId, ValueType, bool),
}

pub(super) fn rotate_value(value: u32, ty: ValueType, left: u8) -> u32 {
    let value = value & mask(ty);
    (value.wrapping_shl(u32::from(left)) | (value >> (ty.size * 8 - u16::from(left)))) & mask(ty)
}

/// Compile-time form of the BCD instruction contract. Correction decisions
/// both inspect the unadjusted sum; invalid nibbles remain observable.
pub(super) fn bcd_add(left: u32, right: u32, bytes: u8) -> u32 {
    let mut carry = 0u16;
    let mut result = 0u32;
    for byte in 0..bytes {
        let shift = u32::from(byte) * 8;
        let a = ((left >> shift) & 255) as u16;
        let b = ((right >> shift) & 255) as u16;
        let sum = a + b + carry;
        let raw = sum & 255;
        let low_adjust = (a & 15) + (b & 15) + carry > 9;
        carry = u16::from(sum > 255 || raw > 0x99);
        let adjusted = raw + if low_adjust { 6 } else { 0 } + carry * 0x60;
        result |= u32::from(adjusted & 255) << shift;
    }
    result
}
impl Expression {
    fn contains(&self, value: ValueId) -> bool {
        match self {
            Self::Unary(_, a) | Self::Cast(a, _, _) | Self::Rotate(a, _) => *a == value,
            Self::Binary(_, a, b) | Self::WideningMul(a, b) | Self::BcdAdd(a, b, _) => {
                *a == value || *b == value
            }
        }
    }
}

/// A reused value ID is constant only when every definition agrees. This is
/// deliberately independent of textual order and loop iteration count.
fn constant_values(function: &Function) -> Vec<Option<u32>> {
    let mut definitions = vec![None; function.values.len()];
    for inst in &function.instructions {
        if let Some(dst) = destination(inst) {
            let value = match inst {
                Inst::Const { value, .. } => Some(*value & mask(function.values[dst])),
                _ => None,
            };
            definitions[dst] = Some(match definitions[dst] {
                None => value,
                Some(previous) if previous == value => value,
                _ => None,
            });
        }
    }
    // A store through a captured address can change even a single definition.
    for id in escaped_values(function) {
        definitions[id] = Some(None);
    }
    definitions.into_iter().map(Option::flatten).collect()
}

/// A single definition can execute repeatedly in a loop. Consumers must
/// still check that it supplies the particular use they want to rewrite.
fn unique_values(f: &Function) -> Vec<bool> {
    let mut unique = vec![false; f.values.len()];
    let mut seen = escaped_values(f);
    for dst in f.instructions.iter().filter_map(destination) {
        unique[dst] = seen.insert(dst);
    }
    unique
}

#[derive(Clone, Copy)]
struct LocalAddress {
    local: LocalId,
    offset: u16,
}

#[derive(Clone, Copy)]
struct SavedLocal {
    address: LocalAddress,
    size: u16,
    value: ValueId,
}

pub(crate) fn escaping_locals(function: &Function) -> (HashSet<LocalId>, Vec<HashSet<LocalId>>) {
    let mut origins = vec![HashSet::new(); function.values.len()];
    // Union all definitions, including mutable join temporaries. A local is
    // private only when every use of every derived address remains accounted
    // for; uncertainty makes it escape rather than authorizing forwarding.
    loop {
        let mut changed = false;
        for inst in &function.instructions {
            let Some(dst) = destination(inst) else {
                continue;
            };
            let propagated: HashSet<_> = match inst {
                Inst::Address {
                    address: Address::Local(local),
                    ..
                } => [*local].into_iter().collect(),
                Inst::Copy { src, .. }
                | Inst::Cast {
                    src,
                    boolean: false,
                    ..
                } => origins[*src].clone(),
                Inst::Binary {
                    op: Binary::Add | Binary::Sub,
                    lhs,
                    rhs,
                    ..
                } => origins[*lhs].union(&origins[*rhs]).copied().collect(),
                _ => HashSet::new(),
            };
            for local in propagated {
                changed |= origins[dst].insert(local);
            }
        }
        if !changed {
            break;
        }
    }
    let mut escaped = HashSet::new();
    for inst in &function.instructions {
        let observed = match inst {
            Inst::Address {
                address: Address::Value(value),
                ..
            } => vec![*value],
            Inst::Store { src, .. } => vec![*src],
            Inst::Load { .. }
            | Inst::Const { .. }
            | Inst::Address { .. }
            | Inst::Copy { .. }
            | Inst::Cast { boolean: false, .. }
            | Inst::Binary {
                op: Binary::Add | Binary::Sub,
                ..
            } => vec![],
            _ => uses(inst),
        };
        for value in observed {
            escaped.extend(origins[value].iter().copied());
        }
    }
    (escaped, origins)
}

fn forward_locals(function: &mut Function) {
    let escaped = escaped_values(function);
    let (local_escapes, local_origins) = escaping_locals(function);
    let mut addresses: Vec<Option<LocalAddress>> = vec![None; function.values.len()];
    let mut constants: Vec<Option<u32>> = vec![None; function.values.len()];
    let mut saved: Vec<SavedLocal> = vec![];
    for inst in &mut function.instructions {
        if matches!(inst, Inst::Label(_)) {
            addresses.fill(None);
            constants.fill(None);
            saved.clear();
        }
        if matches!(inst, Inst::Call { .. }) {
            saved.retain(|prior| !local_escapes.contains(&prior.address.local));
        }
        let mut address_result = None;
        let mut constant_result = None;
        match inst {
            Inst::Address {
                address: Address::Local(local),
                ..
            } => {
                address_result = Some(LocalAddress {
                    local: *local,
                    offset: 0,
                })
            }
            Inst::Const { dst, value } if matches!(function.values[*dst].size, 1 | 2 | 4) => {
                constant_result = Some(*value & mask(function.values[*dst]))
            }
            Inst::Copy { src, .. } => {
                address_result = addresses[*src];
                constant_result = constants[*src];
            }
            Inst::Cast {
                dst,
                src,
                boolean: false,
            } if function.values[*dst].size == function.values[*src].size => {
                address_result = addresses[*src];
                constant_result = constants[*src];
            }
            Inst::Binary { dst, op, lhs, rhs }
                if function.values[*dst] == ValueType::WORD
                    && matches!(op, Binary::Add | Binary::Sub) =>
            {
                if let (Some(base), Some(offset)) = (addresses[*lhs], constants[*rhs]) {
                    address_result = Some(LocalAddress {
                        local: base.local,
                        offset: if *op == Binary::Add {
                            base.offset.wrapping_add(offset as u16)
                        } else {
                            base.offset.wrapping_sub(offset as u16)
                        },
                    });
                } else if *op == Binary::Add {
                    if let (Some(offset), Some(base)) = (constants[*lhs], addresses[*rhs]) {
                        address_result = Some(LocalAddress {
                            local: base.local,
                            offset: base.offset.wrapping_add(offset as u16),
                        });
                    }
                }
            }
            _ => {}
        }
        let range = |address: ValueId, size: u16| {
            addresses[address].filter(|base| {
                u32::from(base.offset) + u32::from(size)
                    <= u32::from(function.locals[base.local].size)
            })
        };
        let mut remember = None;
        match *inst {
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                let size = function.values[dst].size;
                if let Some(base) = range(address, size) {
                    if let Some(prior) = saved.iter().find(|prior| {
                        prior.address.local == base.local
                            && prior.address.offset == base.offset
                            && prior.size == size
                    }) {
                        *inst = Inst::Copy {
                            dst,
                            src: prior.value,
                        };
                        address_result = addresses[prior.value];
                        constant_result = constants[prior.value];
                    }
                    if !escaped.contains(&dst) {
                        remember = Some(SavedLocal {
                            address: base,
                            size,
                            value: dst,
                        });
                    }
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                let size = function.values[src].size;
                if let Some(base) = range(address, size) {
                    saved.retain(|prior| {
                        prior.address.local != base.local
                            || u32::from(prior.address.offset) + u32::from(prior.size)
                                <= u32::from(base.offset)
                            || u32::from(base.offset) + u32::from(size)
                                <= u32::from(prior.address.offset)
                    });
                    if !escaped.contains(&src) {
                        remember = Some(SavedLocal {
                            address: base,
                            size,
                            value: src,
                        });
                    }
                } else {
                    // An arbitrary C pointer cannot designate an automatic
                    // object whose address never escapes its accounted uses.
                    saved.retain(|prior| {
                        !local_escapes.contains(&prior.address.local)
                            && !local_origins[address].contains(&prior.address.local)
                    });
                }
            }
            Inst::Load { volatile: true, .. }
            | Inst::Store { volatile: true, .. }
            | Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Vram { .. }
            | Inst::Fill { .. } => saved.clear(),
            _ => {}
        }
        if matches!(
            inst,
            Inst::Store { .. }
                | Inst::Call { .. }
                | Inst::FarLoad { .. }
                | Inst::FarStore { .. }
                | Inst::Vram { .. }
                | Inst::Fill { .. }
        ) {
            for value in &escaped {
                addresses[*value] = None;
                constants[*value] = None;
            }
        }
        if let Some(dst) = destination(inst) {
            // A remembered store refers to a snapshot, not whatever a reused
            // temporary slot contains after a later explicit assignment.
            saved.retain(|prior| prior.value != dst);
            addresses[dst] = if escaped.contains(&dst) {
                None
            } else {
                address_result
            };
            constants[dst] = if escaped.contains(&dst) {
                None
            } else {
                constant_result
            };
        }
        if let Some(remember) = remember {
            saved.push(remember);
        }
        if matches!(
            inst,
            Inst::Jump(_) | Inst::Branch { .. } | Inst::Return(_) | Inst::Trap { .. }
        ) {
            addresses.fill(None);
            constants.fill(None);
            saved.clear();
        }
    }
}

/// Forward private scalar snapshots only while their source is still
/// current in this straight-line region. Mutable IDs are not SSA: every
/// explicit ValueId write kills aliases to its old contents. Neither alias
/// endpoint is address-taken, so memory effects cannot modify these snapshots.
/// Control/contract boundaries end the region; address-taking is never rewritten.
pub(super) fn forward_copies(function: &mut Function) {
    #[derive(Clone, Copy)]
    struct Alias {
        source: ValueId,
        truth_only: bool,
    }
    // Forwarding a copy can extend the original Load's lifetime across an
    // effect. The backend must then retain its snapshot unless its separate
    // storage proof establishes that the backing bytes stayed unchanged.
    let escaped = escaped_values(function);
    let mut aliases: Vec<Option<Alias>> = vec![None; function.values.len()];
    let mut predicate = None;
    for inst in &mut function.instructions {
        if matches!(inst, Inst::Label(_)) {
            aliases.fill(None);
        }
        let rewrite = |value: &mut ValueId| {
            if let Some(Alias {
                source,
                truth_only: false,
            }) = aliases[*value]
            {
                *value = source;
            }
        };
        match inst {
            Inst::Copy { src, .. }
            | Inst::Cast { src, .. }
            | Inst::Unary { src, .. }
            | Inst::Rotate { src, .. } => rewrite(src),
            Inst::Load { address, .. } => rewrite(address),
            Inst::FarLoad { bank, offset, .. } => {
                rewrite(bank);
                rewrite(offset);
            }
            Inst::FarStore { bank, offset, src } => {
                rewrite(bank);
                rewrite(offset);
                rewrite(src);
            }
            Inst::Fill {
                address,
                value,
                count,
            } => {
                rewrite(address);
                rewrite(value);
                rewrite(count);
            }
            Inst::Store { address, src, .. } => {
                rewrite(address);
                rewrite(src);
            }
            Inst::Binary { lhs, rhs, .. }
            | Inst::WideningMul { lhs, rhs, .. }
            | Inst::BcdAdd { lhs, rhs, .. } => {
                rewrite(lhs);
                rewrite(rhs);
            }
            Inst::Branch { condition, .. }
            | Inst::Contract { condition, .. }
            | Inst::Guard { condition, .. } => {
                // A numeric use still needs the original conversion.
                if let Some(alias) = aliases[*condition] {
                    *condition = alias.source;
                }
            }
            Inst::Vram { args, .. } => {
                for arg in args {
                    rewrite(arg);
                }
            }
            Inst::Call { args, .. } => {
                for arg in args {
                    rewrite(arg);
                }
            }
            Inst::Return(Some(value)) | Inst::Refine { value, .. } => rewrite(value),
            _ => {}
        }
        if let Some(dst) = destination(inst) {
            // Sources are flattened when recorded, so one invalidation removes
            // every alias depending on the destination's previous contents.
            for (value, source) in aliases.iter_mut().enumerate() {
                if value == dst || source.is_some_and(|alias| alias.source == dst) {
                    *source = None;
                }
            }
            if let Inst::Copy { src, .. } | Inst::Cast { src, .. } = *inst {
                let (from, to) = (function.values[src], function.values[dst]);
                // Ordinary truncation can discard the only nonzero byte.
                // A comparison or logical result is already 0 or 1, while
                // an explicit boolean conversion tests the entire input.
                let boolean = matches!(inst, Inst::Cast { boolean: true, .. });
                if dst != src
                    && (from.size <= to.size || boolean || predicate == Some(src))
                    && to.size <= 4
                    && !escaped.contains(&dst)
                    && !escaped.contains(&src)
                {
                    aliases[dst] = Some(Alias {
                        source: src,
                        truth_only: boolean || from != to,
                    });
                }
            }
        }
        predicate = match *inst {
            Inst::Binary { dst, op, .. } if super::range::is_comparison(op) => Some(dst),
            Inst::Unary {
                dst,
                op: Unary::LogicalNot,
                ..
            }
            | Inst::Cast {
                dst, boolean: true, ..
            } => Some(dst),
            _ => None,
        };
        if matches!(
            inst,
            Inst::Label(_)
                | Inst::Jump(_)
                | Inst::Branch { .. }
                | Inst::Contract { .. }
                | Inst::Guard { .. }
                | Inst::Trap { .. }
                | Inst::Return(_)
        ) {
            aliases.fill(None);
        }
    }
}

fn fold_block_locals(function: &mut Function) {
    let escaped = escaped_values(function);
    let mut constants = vec![None; function.values.len()];
    let mut expressions: Vec<(Expression, ValueId)> = vec![];
    let mut test = None;
    function.instructions.retain_mut(|inst| {
        if matches!(inst, Inst::Label(_)) {
            constants.fill(None);
            expressions.clear();
        }
        if matches!(
            inst,
            Inst::Call { .. }
                | Inst::Load { .. }
                | Inst::Store { .. }
                | Inst::FarLoad { .. }
                | Inst::FarStore { .. }
                | Inst::Vram { .. }
                | Inst::Fill { .. }
        ) {
            // Only address-taken IR temporaries are C-visible storage. Other
            // scalar snapshots survive calls and writes through arbitrary C
            // pointers, just as a compiler's private registers do.
            for value in &escaped {
                constants[*value] = None;
            }
            expressions.retain(|(key, result)| {
                !escaped.contains(result) && escaped.iter().all(|value| !key.contains(*value))
            });
        }
        let ty = |id: ValueId| function.values[id];
        let key = match inst {
            Inst::Unary { op, src, .. } => Some(Expression::Unary(*op, *src)),
            Inst::Rotate { src, left, .. } => Some(Expression::Rotate(*src, *left)),
            Inst::Binary { op, lhs, rhs, .. } => Some(Expression::Binary(*op, *lhs, *rhs)),
            Inst::WideningMul { lhs, rhs, .. } => Some(Expression::WideningMul(*lhs, *rhs)),
            Inst::BcdAdd {
                lhs, rhs, bytes, ..
            } => Some(Expression::BcdAdd(*lhs, *rhs, *bytes)),
            Inst::Cast { dst, src, boolean } => Some(Expression::Cast(*src, ty(*dst), *boolean)),
            _ => None,
        };
        let constant = match *inst {
            Inst::Const { dst, value } if ty(dst).size <= 4 => Some(value & mask(ty(dst))),
            Inst::Copy { dst, src } if ty(dst).size <= 4 => constants[src],
            Inst::Cast { dst, src, boolean } => constants[src].map(|value| {
                if boolean {
                    u32::from(value != 0)
                } else {
                    signed(value, ty(src)) as u32 & mask(ty(dst))
                }
            }),
            Inst::Unary { op, src, dst } => constants[src].and_then(|value| match op {
                Unary::Neg if ty(src).signed => fit(-signed(value, ty(src)), ty(dst)),
                Unary::Neg => Some(value.wrapping_neg() & mask(ty(dst))),
                Unary::Not => Some(!value & mask(ty(dst))),
                Unary::LogicalNot => Some(u32::from(value == 0)),
            }),
            Inst::Rotate { src, left, .. } => {
                constants[src].map(|value| rotate_value(value, ty(src), left))
            }
            Inst::WideningMul { lhs, rhs, .. } => constants[lhs]
                .zip(constants[rhs])
                .map(|(a, b)| (a & 255) * (b & 255)),
            Inst::BcdAdd {
                lhs, rhs, bytes, ..
            } => constants[lhs]
                .zip(constants[rhs])
                .map(|(a, b)| bcd_add(a, b, bytes)),
            Inst::Binary { op, lhs, rhs, .. } => constants[lhs]
                .zip(constants[rhs])
                .and_then(|(a, b)| binary(op, a, b, ty(lhs), ty(rhs))),
            _ => None,
        };
        if let Some(dst) = destination(inst) {
            if !escaped.contains(&dst) {
                if let Some(value) = constant {
                    *inst = Inst::Const { dst, value };
                } else if let Some(key) = &key {
                    if let Some((_, prior)) = expressions
                        .iter()
                        .find(|(prior, result)| prior == key && ty(*result) == ty(dst))
                    {
                        *inst = Inst::Copy { dst, src: *prior };
                    }
                }
            }
            // Assignment kills expressions that used the previous contents of
            // this ID, including cached results stored in that same slot.
            expressions.retain(|(key, result)| *result != dst && !key.contains(dst));
            constants[dst] = if escaped.contains(&dst) {
                None
            } else {
                constant
            };
            if let Some(key) = key {
                if !escaped.contains(&dst) && !key.contains(dst) {
                    expressions.push((key, dst));
                }
            }
        }
        if let Inst::Branch { condition, yes, no } = *inst {
            if yes == no {
                *inst = Inst::Jump(yes);
            } else if let Some(value) = constants[condition] {
                *inst = Inst::Jump(if value != 0 { yes } else { no });
            } else if let Some((dst, source, invert)) = test {
                if dst == condition && dst != source && !escaped.contains(&source) {
                    let (yes, no) = if invert { (no, yes) } else { (yes, no) };
                    *inst = Inst::Branch {
                        condition: source,
                        yes,
                        no,
                    };
                }
            }
        }
        // Forward only to the immediately following branch. Other uses
        // still observe the original boolean. No label, write, or mutable
        // redefinition can intervene between these two instructions.
        test = match *inst {
            Inst::Unary {
                op: Unary::LogicalNot,
                dst,
                src,
            } => Some((dst, src, true)),
            Inst::Binary {
                op: op @ (Binary::Eq | Binary::Ne),
                dst,
                lhs,
                rhs,
            } => {
                let source = if constants[rhs] == Some(0) {
                    Some(lhs)
                } else if constants[lhs] == Some(0) {
                    Some(rhs)
                } else {
                    None
                };
                source.map(|id| (dst, id, op == Binary::Eq))
            }
            _ => None,
        };
        // Specializing a leaf after contract resolution can make a runtime
        // guard constant. Keep failing and unknown guards at their original
        // sites. Unresolved contracts still belong to the range analysis.
        if let Inst::Guard { condition, .. } = *inst {
            return matches!(constants[condition], None | Some(0));
        }
        if matches!(
            inst,
            Inst::Jump(_) | Inst::Branch { .. } | Inst::Return(_) | Inst::Trap { .. }
        ) {
            constants.fill(None);
            expressions.clear();
        }
        true
    });
}

fn remove_unreachable(function: &mut Function) -> Result<(), String> {
    let reached = reachable_indices(&successors(function)?);
    let mut index = 0;
    function.instructions.retain(|_| {
        let keep = reached[index];
        index += 1;
        keep
    });
    Ok(())
}

fn pure(inst: &Inst) -> bool {
    matches!(
        inst,
        Inst::Const { .. }
            | Inst::Address { .. }
            | Inst::Copy { .. }
            | Inst::Cast { .. }
            | Inst::Unary { .. }
            | Inst::Rotate { .. }
            | Inst::Binary { .. }
            | Inst::WideningMul { .. }
            | Inst::BcdAdd { .. }
            | Inst::Load {
                volatile: false,
                ..
            }
    )
}

/// Discard superseded calculations and their slots after a native IR trial.
pub(crate) fn prune_values(function: &mut Function) -> Result<(), String> {
    remove_dead_values(function)?;
    compact(function);
    Ok(())
}

fn remove_dead_values(function: &mut Function) -> Result<(), String> {
    let edges = successors(function)?;
    let escaped = escaped_values(function);
    let mut live = vec![HashSet::new(); function.instructions.len()];
    loop {
        let mut changed = false;
        for (index, inst) in function.instructions.iter().enumerate().rev() {
            let mut incoming = HashSet::new();
            for successor in &edges[index] {
                incoming.extend(live[*successor].iter().copied());
            }
            // A dead pure definition must not keep its own inputs alive. This
            // removes an arbitrarily long dead expression chain in the same
            // liveness fixed point rather than one instruction per outer pass.
            if pure(inst)
                && destination(inst)
                    .is_some_and(|dst| !escaped.contains(&dst) && !incoming.contains(&dst))
            {
                if incoming != live[index] {
                    live[index] = incoming;
                    changed = true;
                }
                continue;
            }
            if let Some(dst) = destination(inst) {
                incoming.remove(&dst);
            }
            // A range on a dead snapshot must never keep its evaluation alive.
            if !matches!(inst, Inst::Refine { .. }) {
                incoming.extend(uses(inst));
            }
            if incoming != live[index] {
                live[index] = incoming;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let mut index = 0;
    function.instructions.retain_mut(|inst| {
        let needed = |dst| edges[index].iter().any(|next| live[*next].contains(&dst));
        if let Inst::Refine { value, .. } = inst {
            let keep = needed(*value);
            index += 1;
            return keep;
        }
        let dead = destination(inst).is_some_and(|dst| !escaped.contains(&dst) && !needed(dst));
        index += 1;
        // A call can have observable effects even when no successor uses
        // its result. Drop only the capture, using the same CFG liveness
        // as ordinary definitions (an ID may be reassigned on another edge).
        if dead {
            if let Inst::Call { dst, .. } = inst {
                *dst = None;
            }
        }
        !((pure(inst) && dead) || matches!(inst, Inst::Copy { dst, src } if dst == src))
    });
    Ok(())
}

fn remove_unread_local_stores(function: &mut Function) {
    let (escaped, origins) = escaping_locals(function);
    let mut observed = escaped;
    observed.extend(
        function
            .locals
            .iter()
            .enumerate()
            .filter_map(|(i, l)| l.volatile.then_some(i)),
    );
    let mut definitions = vec![0usize; function.values.len()];
    let mut direct = vec![None; function.values.len()];
    let address_taken = escaped_values(function);
    for inst in &function.instructions {
        if let Some(dst) = destination(inst) {
            definitions[dst] += 1;
        }
        if let Inst::Address {
            dst,
            address: Address::Local(local),
        } = inst
        {
            direct[*dst] = Some(*local);
        }
        if let Inst::Load { address, .. }
        | Inst::Store {
            address,
            volatile: true,
            ..
        } = inst
        {
            observed.extend(origins[*address].iter().copied());
        }
    }
    // Forwarding can leave a parameter or scalar local with writes but no
    // reads. Only wholly unobserved private objects qualify; this is not a
    // partial-overwrite or pointer-alias dead-store analysis.
    function.instructions.retain(|inst| {
        if let Inst::Store {
            address,
            volatile: false,
            ..
        } = inst
        {
            // Origins are a may-alias union, not a guarantee: a mutable value
            // could name a local on one path and a global on another. Authorize
            // removal only for a single, direct, unmodified local address.
            if definitions[*address] == 1
                && !address_taken.contains(address)
                && direct[*address].is_some_and(|local| !observed.contains(&local))
            {
                return false;
            }
        }
        true
    });
}

fn shake(program: &mut Program) {
    let functions: HashMap<_, _> = program
        .functions
        .iter()
        .map(|function| (function.name.clone(), function))
        .collect();
    let objects: HashMap<_, _> = program
        .objects
        .iter()
        .map(|object| (object.name.clone(), object))
        .collect();
    let mut pending: VecDeque<_> = if program.roots.is_empty() {
        functions.keys().cloned().collect()
    } else {
        program.roots.iter().cloned().collect()
    };
    let mut reached = HashSet::new();
    while let Some(symbol) = pending.pop_front() {
        if !reached.insert(symbol.clone()) {
            continue;
        }
        if let Some(function) = functions.get(&symbol) {
            for inst in &function.instructions {
                match inst {
                    Inst::Call { function, .. } => pending.push_back(function.clone()),
                    Inst::Address {
                        address: Address::Global(global),
                        ..
                    } => pending.push_back(global.clone()),
                    _ => {}
                }
            }
        }
        if let Some(object) = objects.get(&symbol) {
            pending.extend(
                object
                    .relocations
                    .iter()
                    .map(|relocation| relocation.symbol.clone()),
            );
        }
    }
    program
        .functions
        .retain(|function| reached.contains(&function.name));
    program
        .objects
        .retain(|object| reached.contains(&object.name));
}

/// Apply a complete renumbering without changing control flow or types.
pub(super) fn remap(inst: &mut Inst, value_map: &[usize], local_map: &[usize]) {
    match inst {
        Inst::Const { dst, .. } => *dst = value_map[*dst],
        Inst::Address { dst, address } => {
            *dst = value_map[*dst];
            match address {
                Address::Value(value) => *value = value_map[*value],
                Address::Local(local) => *local = local_map[*local],
                Address::Global(_) => {}
            }
        }
        Inst::Copy { dst, src }
        | Inst::Cast { dst, src, .. }
        | Inst::Unary { dst, src, .. }
        | Inst::Rotate { dst, src, .. } => {
            *dst = value_map[*dst];
            *src = value_map[*src];
        }
        Inst::Load { dst, address, .. } => {
            *dst = value_map[*dst];
            *address = value_map[*address];
        }
        Inst::FarLoad { dst, bank, offset }
        | Inst::FarStore {
            src: dst,
            bank,
            offset,
        } => {
            *dst = value_map[*dst];
            *bank = value_map[*bank];
            *offset = value_map[*offset];
        }
        Inst::Store { address, src, .. } => {
            *address = value_map[*address];
            *src = value_map[*src];
        }
        Inst::Fill {
            address,
            value,
            count,
        } => {
            *address = value_map[*address];
            *value = value_map[*value];
            *count = value_map[*count];
        }
        Inst::Binary { dst, lhs, rhs, .. }
        | Inst::WideningMul { dst, lhs, rhs }
        | Inst::BcdAdd { dst, lhs, rhs, .. } => {
            *dst = value_map[*dst];
            *lhs = value_map[*lhs];
            *rhs = value_map[*rhs];
        }
        Inst::Branch { condition, .. }
        | Inst::Contract { condition, .. }
        | Inst::Guard { condition, .. } => *condition = value_map[*condition],
        Inst::Vram { args, .. } => {
            for arg in args {
                *arg = value_map[*arg];
            }
        }
        Inst::Call { dst, args, .. } => {
            if let Some(dst) = dst {
                *dst = value_map[*dst];
            }
            for arg in args {
                *arg = value_map[*arg];
            }
        }
        Inst::Return(Some(value)) | Inst::Refine { value, .. } => *value = value_map[*value],
        _ => {}
    }
}

pub(super) fn compact(function: &mut Function) {
    let mut values = HashSet::new();
    let mut locals: HashSet<_> = function.params.iter().copied().collect();
    for inst in &function.instructions {
        values.extend(destination(inst));
        values.extend(uses(inst));
        match inst {
            Inst::Address {
                address: Address::Value(value),
                ..
            } => {
                values.insert(*value);
            }
            Inst::Address {
                address: Address::Local(local),
                ..
            } => {
                locals.insert(*local);
            }
            _ => {}
        }
    }
    let mut value_map = vec![0; function.values.len()];
    let mut local_map = vec![0; function.locals.len()];
    let mut index = 0;
    let mut next = 0;
    function.values.retain(|_| {
        let keep = values.contains(&index);
        if keep {
            value_map[index] = next;
            next += 1;
        }
        index += 1;
        keep
    });
    index = 0;
    next = 0;
    function.locals.retain(|_| {
        let keep = locals.contains(&index);
        if keep {
            local_map[index] = next;
            next += 1;
        }
        index += 1;
        keep
    });
    for param in &mut function.params {
        *param = local_map[*param];
    }
    for inst in &mut function.instructions {
        remap(inst, &value_map, &local_map);
    }
    // A jump to the following run of labels is just fallthrough.
    let remove: HashSet<_> = function
        .instructions
        .iter()
        .enumerate()
        .filter_map(|(index, inst)| {
            let Inst::Jump(target) = inst else {
                return None;
            };
            function.instructions[index + 1..]
                .iter()
                .take_while(|inst| matches!(inst, Inst::Label(_)))
                .any(|inst| matches!(inst, Inst::Label(label) if label == target))
                .then_some(index)
        })
        .collect();
    index = 0;
    function.instructions.retain(|_| {
        let keep = !remove.contains(&index);
        index += 1;
        keep
    });
}

/// Once all callers discard a private result, remove its construction in
/// the callee too. Repeat for wrappers that just returned the next call.
/// Each productive iteration permanently removes at least one result.
fn discard_private_results(program: &mut Program) -> Result<(), String> {
    if program.roots.is_empty() {
        return Ok(());
    }
    loop {
        let mut keep: HashSet<_> = program.roots.iter().cloned().collect();
        for object in &program.objects {
            keep.extend(object.relocations.iter().map(|r| r.symbol.clone()));
        }
        for inst in program.functions.iter().flat_map(|f| &f.instructions) {
            match inst {
                Inst::Address {
                    address: Address::Global(name),
                    ..
                }
                | Inst::Call {
                    function: name,
                    dst: Some(_),
                    ..
                } => {
                    keep.insert(name.clone());
                }
                _ => {}
            }
        }
        let mut changed = false;
        for f in &mut program.functions {
            if f.return_type.is_none() || keep.contains(&f.name) {
                continue;
            }
            f.return_type = None;
            for inst in &mut f.instructions {
                if let Inst::Return(value) = inst {
                    *value = None;
                }
            }
            remove_dead_values(f)?;
            remove_unread_local_stores(f);
            compact(f);
            changed = true;
        }
        if !changed {
            return Ok(());
        }
        shake(program);
    }
}

pub(crate) fn clean_inlined_function(function: &mut Function) -> Result<(), String> {
    for _ in 0..4 {
        forward_copies(function);
        fold_block_locals(function);
        forward_locals(function);
        rotate::recognize(function);
        remove_unreachable(function)?;
        remove_dead_values(function)?;
        remove_unread_local_stores(function);
    }
    if function.locals.len() > function.params.len() {
        let _ = snapshots::forward(function)?;
    }
    if loops::optimize(function) {
        for _ in 0..2 {
            forward_copies(function);
            fold_block_locals(function);
            forward_locals(function);
            rotate::recognize(function);
            remove_unreachable(function)?;
            remove_dead_values(function)?;
            remove_unread_local_stores(function);
        }
    }
    for _ in 0..2 {
        forward_copies(function);
        fold_block_locals(function);
        forward_locals(function);
        remove_unreachable(function)?;
        remove_dead_values(function)?;
        remove_unread_local_stores(function);
    }
    compact(function);
    Ok(())
}

fn simplify(program: &mut Program) -> Result<(), String> {
    for function in &mut program.functions {
        // A small repeated group removes chains exposed by earlier DCE without
        // assigning whole-program fixed-point cost to every compilation.
        for _ in 0..4 {
            forward_copies(function);
            fold_block_locals(function);
            forward_locals(function);
            rotate::recognize(function);
            remove_unreachable(function)?;
            remove_dead_values(function)?;
            remove_unread_local_stores(function);
        }
        if narrow::narrow(function) {
            for _ in 0..2 {
                forward_copies(function);
                fold_block_locals(function);
                forward_locals(function);
                rotate::recognize(function);
                remove_unreachable(function)?;
                remove_dead_values(function)?;
            }
        }
        if loops::optimize(function) {
            for _ in 0..2 {
                forward_copies(function);
                fold_block_locals(function);
                forward_locals(function);
                rotate::recognize(function);
                remove_unreachable(function)?;
                remove_dead_values(function)?;
            }
        }
        compact(function);
    }
    shake(program);
    discard_private_results(program)
}

pub fn optimize(program: &mut Program) -> Result<(), String> {
    verify(program)?;
    simplify(program)?;
    // Two bounded rounds handle small wrappers around small leaves without
    // flattening the entire program. Re-run existing alias-aware cleanup between
    // rounds to fold constant arguments and remove parameter/result traffic.
    for _ in 0..2 {
        if !inline::inline(program) {
            break;
        }
        simplify(program)?;
    }
    if super::range::optimize(program)? {
        for function in &mut program.functions {
            for _ in 0..4 {
                forward_copies(function);
                fold_block_locals(function);
                forward_locals(function);
                rotate::recognize(function);
                remove_unreachable(function)?;
                remove_dead_values(function)?;
            }
            if narrow::narrow(function) {
                for _ in 0..2 {
                    forward_copies(function);
                    fold_block_locals(function);
                    forward_locals(function);
                    rotate::recognize(function);
                    remove_unreachable(function)?;
                    remove_dead_values(function)?;
                }
            }
            compact(function);
        }
        shake(program);
    }
    for function in &mut program.functions {
        if local_tests::thread(function)? {
            remove_unreachable(function)?;
            remove_unread_local_stores(function);
            forward_copies(function);
            remove_dead_values(function)?;
            compact(function);
        }
        selected_tests::specialize(function)?;
    }
    verify(program)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn function(values: Vec<ValueType>, instructions: Vec<Inst>) -> Function {
        Function {
            name: "f".into(),
            params: vec![],
            return_type: Some(values[0]),
            locals: vec![],
            values,
            instructions,
        }
    }
    fn run(function: Function) -> Function {
        let mut program = Program {
            functions: vec![function],
            roots: vec!["f".into()],
            ..Program::default()
        };
        optimize(&mut program).unwrap();
        program.functions.remove(0)
    }
    #[test]
    fn folds_u32_carry_and_keeps_signed_undefined_inputs() {
        let u32_type = ValueType {
            size: 4,
            signed: false,
        };
        let optimized = run(function(
            vec![u32_type; 3],
            vec![
                Inst::Const {
                    dst: 0,
                    value: u32::MAX,
                },
                Inst::Const { dst: 1, value: 1 },
                Inst::Binary {
                    dst: 2,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 1,
                },
                Inst::Return(Some(2)),
            ],
        ));
        assert!(matches!(
            optimized.instructions.as_slice(),
            [Inst::Const { value: 0, .. }, Inst::Return(_)]
        ));
        let signed_word = ValueType {
            size: 2,
            signed: true,
        };
        assert_eq!(
            binary(Binary::Div, 0x8000, 0xffff, signed_word, signed_word),
            None
        );
        assert_eq!(
            binary(Binary::Shl, 0xffff, 1, signed_word, signed_word),
            None
        );
    }
    #[test]
    fn loop_backedge_does_not_keep_first_iteration_constants() {
        let optimized = run(function(
            vec![ValueType::WORD; 4],
            vec![
                Inst::Const { dst: 0, value: 0 },
                Inst::Const { dst: 1, value: 1 },
                Inst::Const { dst: 2, value: 3 },
                Inst::Label(0),
                Inst::Binary {
                    dst: 0,
                    op: Binary::Add,
                    lhs: 0,
                    rhs: 1,
                },
                Inst::Binary {
                    dst: 3,
                    op: Binary::Lt,
                    lhs: 0,
                    rhs: 2,
                },
                Inst::Branch {
                    condition: 3,
                    yes: 0,
                    no: 1,
                },
                Inst::Label(1),
                Inst::Return(Some(0)),
            ],
        ));
        assert!(optimized.instructions.iter().any(|inst| matches!(
            inst,
            Inst::Binary {
                op: Binary::Add,
                ..
            }
        )));
        assert!(optimized
            .instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Branch { .. })));
    }
    #[test]
    fn preserves_address_taken_storage_and_volatile_reads() {
        let optimized = run(function(
            vec![ValueType::BYTE, ValueType::WORD, ValueType::BYTE],
            vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Address {
                    dst: 1,
                    address: Address::Value(0),
                },
                Inst::Const { dst: 2, value: 9 },
                Inst::Store {
                    address: 1,
                    src: 2,
                    volatile: false,
                },
                Inst::Load {
                    dst: 2,
                    address: 1,
                    volatile: true,
                },
                Inst::Return(Some(0)),
            ],
        ));
        assert!(optimized
            .instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Const { dst: 0, value: 7 })));
        assert!(optimized
            .instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Load { volatile: true, .. })));
        assert!(matches!(
            optimized.instructions.last(),
            Some(Inst::Return(Some(0)))
        ));
    }
    #[test]
    fn relocation_reachability_follows_live_tables_only() {
        let mut program = Program {
            functions: vec![function(
                vec![ValueType::WORD],
                vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Global("table".into()),
                    },
                    Inst::Return(Some(0)),
                ],
            )],
            roots: vec!["f".into()],
            objects: ["table", "data", "dead"]
                .iter()
                .map(|name| Object {
                    placement: Default::default(),
                    name: (*name).into(),
                    data: vec![0, 0],
                    relocations: if *name == "table" {
                        vec![Relocation {
                            offset: 0,
                            symbol: "data".into(),
                            addend: 1,
                        }]
                    } else {
                        vec![]
                    },
                    read_only: true,
                    alignment: 1,
                })
                .collect(),
        };
        optimize(&mut program).unwrap();
        assert_eq!(
            program
                .objects
                .iter()
                .map(|o| o.name.as_str())
                .collect::<Vec<_>>(),
            ["table", "data"]
        );
    }

    #[test]
    fn dead_expression_chains_do_not_keep_unused_loads_or_frame_slots() {
        let mut f = function(vec![ValueType::WORD; 64], vec![]);
        f.locals.push(Local {
            name: "input".into(),
            size: 2,
            alignment: 1,
            volatile: false,
        });
        f.params.push(0);
        f.instructions.push(Inst::Address {
            dst: 0,
            address: Address::Local(0),
        });
        f.instructions.push(Inst::Load {
            dst: 1,
            address: 0,
            volatile: false,
        });
        for dst in 2..63 {
            f.instructions.push(Inst::Unary {
                dst,
                op: Unary::Not,
                src: dst - 1,
            });
        }
        f.instructions.push(Inst::Const { dst: 63, value: 7 });
        f.instructions.push(Inst::Return(Some(63)));
        let result = run(f);
        assert_eq!(result.values.len(), 1);
        assert_eq!(result.instructions.len(), 2);
        assert!(matches!(
            result.instructions[0],
            Inst::Const { value: 7, .. }
        ));
    }

    #[test]
    fn zero_tests_forward_only_the_adjacent_branch_and_preserve_numeric_uses() {
        let branch = Inst::Branch {
            condition: 2,
            yes: 10,
            no: 20,
        };
        let forwarded = |op, lhs, rhs, zero, gap: Vec<Inst>| {
            let mut code = vec![
                Inst::Const {
                    dst: 1,
                    value: zero,
                },
                Inst::Binary {
                    op,
                    dst: 2,
                    lhs,
                    rhs,
                },
            ];
            code.extend(gap);
            code.push(branch.clone());
            code.push(Inst::Label(10));
            code.push(Inst::Return(Some(2)));
            let mut f = function(vec![ValueType::WORD; 3], code);
            fold_block_locals(&mut f);
            assert_eq!(f.instructions.last(), Some(&Inst::Return(Some(2))));
            f.instructions[f.instructions.len() - 3].clone()
        };
        for (left, right) in [(0, 1), (1, 0)] {
            assert_eq!(
                forwarded(Binary::Eq, left, right, 0, vec![]),
                Inst::Branch {
                    condition: 0,
                    yes: 20,
                    no: 10
                }
            );
            assert_eq!(
                forwarded(Binary::Ne, left, right, 0, vec![]),
                Inst::Branch {
                    condition: 0,
                    yes: 10,
                    no: 20
                }
            );
            assert_eq!(forwarded(Binary::Eq, left, right, 1, vec![]), branch);
            assert_eq!(
                forwarded(
                    Binary::Eq,
                    left,
                    right,
                    0,
                    vec![Inst::Const { dst: 0, value: 1 }]
                ),
                branch
            );
        }
        assert_eq!(forwarded(Binary::Eq, 2, 1, 0, vec![]), branch);
    }

    #[test]
    fn truth_forwarding_bypasses_only_live_zero_preserving_conversions() {
        let byte = ValueType::BYTE;
        let word = ValueType::WORD;
        let signed = ValueType {
            signed: true,
            ..byte
        };
        let branch = Inst::Branch {
            condition: 1,
            yes: 1,
            no: 2,
        };
        let guard = Inst::Guard {
            condition: 1,
            site: 1,
        };
        let forwarded = |from, to, middle: Vec<Inst>, last| {
            let mut code = vec![Inst::Cast {
                dst: 1,
                src: 0,
                boolean: false,
            }];
            code.extend(middle);
            code.push(last);
            let mut f = function(vec![from, to, word], code);
            forward_copies(&mut f);
            uses(f.instructions.last().unwrap())[0]
        };
        for test in [branch, guard] {
            for ty in [byte, signed] {
                assert_eq!(forwarded(ty, word, vec![], test.clone()), 0);
            }
            assert_eq!(forwarded(signed, byte, vec![], test.clone()), 0);
            // A word with only its high byte set becomes zero after truncation.
            assert_eq!(forwarded(word, byte, vec![], test.clone()), 1);
            for change in [
                Inst::Const { dst: 0, value: 0 },
                Inst::Const { dst: 1, value: 0 },
                Inst::Address {
                    dst: 2,
                    address: Address::Value(0),
                },
                Inst::Address {
                    dst: 2,
                    address: Address::Value(1),
                },
                Inst::Label(3),
            ] {
                assert_eq!(forwarded(byte, word, vec![change], test.clone()), 1);
            }
        }
        assert_eq!(forwarded(signed, word, vec![], Inst::Return(Some(1))), 1);
    }

    #[test]
    fn boolean_conversions_and_narrowed_predicates_preserve_only_truth() {
        let byte = ValueType::BYTE;
        let word = ValueType::WORD;
        let check = |ty, op, boolean, expected| {
            let mut f = function(
                vec![ty, ty, ty, byte, word],
                vec![
                    Inst::Binary {
                        dst: 2,
                        op,
                        lhs: 0,
                        rhs: 1,
                    },
                    Inst::Cast {
                        dst: 3,
                        src: 2,
                        boolean,
                    },
                    Inst::Store {
                        address: 4,
                        src: 3,
                        volatile: true,
                    },
                    Inst::Branch {
                        condition: 3,
                        yes: 1,
                        no: 2,
                    },
                ],
            );
            forward_copies(&mut f);
            assert!(matches!(f.instructions[2], Inst::Store { src: 3, .. }));
            assert_eq!(uses(&f.instructions[3]), [expected]);
        };
        check(word, Binary::Ge, false, 2);
        check(word, Binary::Add, false, 3);
        check(word, Binary::Add, true, 2);
        check(byte, Binary::Add, true, 2);
    }

    #[test]
    fn copy_forwarding_keeps_old_snapshots_when_any_source_is_reassigned() {
        let original = function(
            vec![ValueType::WORD; 4],
            vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Copy { dst: 1, src: 0 },
                Inst::Cast {
                    dst: 2,
                    src: 1,
                    boolean: false,
                },
                Inst::Const { dst: 0, value: 9 },
                Inst::Binary {
                    dst: 3,
                    op: Binary::Add,
                    lhs: 1,
                    rhs: 2,
                },
                Inst::Return(Some(3)),
            ],
        );
        let mut forwarded = original.clone();
        forward_copies(&mut forwarded);
        assert!(matches!(
            forwarded.instructions[2],
            Inst::Cast { src: 0, .. }
        ));
        assert!(matches!(
            forwarded.instructions[4],
            Inst::Binary { lhs: 1, rhs: 2, .. }
        ));
        let optimized = run(original);
        assert!(matches!(
            optimized.instructions.as_slice(),
            [Inst::Const { value: 14, .. }, Inst::Return(_)]
        ));
    }

    #[test]
    fn copy_forwarding_preserves_addressed_storage_and_control_regions() {
        let mut f = function(
            vec![ValueType::WORD; 2],
            vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Copy { dst: 1, src: 0 },
                Inst::Label(1),
                Inst::Return(Some(1)),
            ],
        );
        forward_copies(&mut f);
        assert!(matches!(f.instructions.last(), Some(Inst::Return(Some(1)))));
        for effect in [
            Inst::Store {
                address: 2,
                src: 0,
                volatile: false,
            },
            Inst::Call {
                dst: None,
                function: "effect".into(),
                args: vec![],
            },
            Inst::Fill {
                address: 2,
                value: 0,
                count: 0,
            },
            Inst::Load {
                dst: 2,
                address: 0,
                volatile: true,
            },
        ] {
            let mut f = function(
                vec![ValueType::WORD; 3],
                vec![
                    Inst::Const { dst: 0, value: 7 },
                    Inst::Copy { dst: 1, src: 0 },
                    effect,
                    Inst::Return(Some(1)),
                ],
            );
            forward_copies(&mut f);
            assert!(matches!(f.instructions.last(), Some(Inst::Return(Some(0)))));
        }
        let mut f = function(
            vec![ValueType::WORD; 3],
            vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Copy { dst: 1, src: 0 },
                Inst::Address {
                    dst: 2,
                    address: Address::Value(1),
                },
                Inst::Return(Some(1)),
            ],
        );
        forward_copies(&mut f);
        assert!(matches!(
            f.instructions[2],
            Inst::Address {
                address: Address::Value(1),
                ..
            }
        ));
        assert!(matches!(f.instructions[3], Inst::Return(Some(1))));
    }
}
