//! Target-level loop rotation, strided pointer strength reduction, and
//! countdown (`DJNZ`) conversion for counted Z80 loops.
//!
//! IR temporaries (`ValueId`) in `cc8b` are mutable and reused across blocks,
//! so all checks use exact CFG liveness and Reaching-Address dataflow rather
//! than assuming SSA single-definition IDs. Every candidate function is
//! checked by `c99::verify` and guarded by `Lowering::select_rewrites`.

mod header;

use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet};

fn mask(size: u16) -> u32 {
    match size {
        1 => 0xff,
        2 => 0xffff,
        _ => u32::MAX,
    }
}

fn sign_extend(bits: u32, size: u16) -> i64 {
    match size {
        1 => i64::from((bits as u8) as i8),
        2 => i64::from((bits as u16) as i16),
        _ => i64::from(bits as i32),
    }
}

fn eval_cast(val: u32, from: ValueType, to: ValueType, boolean: bool) -> Option<u32> {
    if !matches!(from.size, 1 | 2 | 4) || !matches!(to.size, 1 | 2 | 4) {
        return None;
    }
    let raw = val & mask(from.size);
    if boolean {
        return Some(u32::from(raw != 0));
    }
    if to.size <= from.size {
        return Some(raw & mask(to.size));
    }
    if from.signed {
        Some((sign_extend(raw, from.size) as u32) & mask(to.size))
    } else {
        Some(raw & mask(to.size))
    }
}

fn eval_binary(
    op: Binary,
    a: u32,
    b: u32,
    operand_ty: ValueType,
    dst_ty: ValueType,
) -> Option<u32> {
    if !matches!(operand_ty.size, 1 | 2 | 4) || !matches!(dst_ty.size, 1 | 2 | 4) {
        return None;
    }
    let m = mask(operand_ty.size);
    let ua = a & m;
    let ub = b & m;
    let sa = sign_extend(ua, operand_ty.size);
    let sb = sign_extend(ub, operand_ty.size);
    let out = match op {
        Binary::Add => ua.wrapping_add(ub),
        Binary::Sub => ua.wrapping_sub(ub),
        Binary::Mul => ua.wrapping_mul(ub),
        Binary::And => ua & ub,
        Binary::Or => ua | ub,
        Binary::Xor => ua ^ ub,
        Binary::Shl if ub < u32::from(operand_ty.size * 8) => ua << ub,
        Binary::Shr if ub < u32::from(operand_ty.size * 8) => {
            if operand_ty.signed {
                (sa >> ub) as u32
            } else {
                ua >> ub
            }
        }
        Binary::Eq => u32::from(ua == ub),
        Binary::Ne => u32::from(ua != ub),
        Binary::Lt => u32::from(if operand_ty.signed { sa < sb } else { ua < ub }),
        Binary::Le => u32::from(if operand_ty.signed {
            sa <= sb
        } else {
            ua <= ub
        }),
        Binary::Gt => u32::from(if operand_ty.signed { sa > sb } else { ua > ub }),
        Binary::Ge => u32::from(if operand_ty.signed {
            sa >= sb
        } else {
            ua >= ub
        }),
        _ => return None,
    };
    Some(out & mask(dst_ty.size))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AddrTag {
    Unset,
    Local(LocalId),
    Other,
}

/// Forward dataflow resolving which `Inst::Load` / `Inst::Store` instructions
/// access an unescaped, non-volatile 1- or 2-byte scalar `LocalId`, even when
/// temporary `ValueId`s are reused across blocks.
fn analyze_local_accesses(
    f: &Function,
    edges: &[Vec<usize>],
) -> (BTreeSet<LocalId>, Vec<Option<LocalId>>) {
    let n = f.instructions.len();
    let vlen = f.values.len();
    let escaped = verify::escaped_values(f);
    let mut bad = BTreeSet::new();
    for (id, loc) in f.locals.iter().enumerate() {
        if loc.volatile || !matches!(loc.size, 1 | 2) {
            bad.insert(id);
        }
    }
    if n == 0 || vlen == 0 {
        return (BTreeSet::new(), vec![None; n]);
    }

    // Track both `exact` local tag and `may` set of locals per ValueId so any
    // ambiguous or non-direct use of a local's address invalidates that local.
    let mut preds = vec![Vec::new(); n];
    for (from, next) in edges.iter().enumerate() {
        for &to in next {
            preds[to].push(from);
        }
    }
    let mut in_tag = vec![vec![AddrTag::Unset; vlen]; n];
    let mut out_tag = vec![vec![AddrTag::Unset; vlen]; n];
    let mut in_may = vec![vec![BTreeSet::<LocalId>::new(); vlen]; n];
    let mut out_may = vec![vec![BTreeSet::<LocalId>::new(); vlen]; n];

    for _ in 0..=n {
        let mut changed = false;
        for at in 0..n {
            let mut cur_tag = vec![AddrTag::Unset; vlen];
            let mut cur_may = vec![BTreeSet::<LocalId>::new(); vlen];
            if at == 0 {
                cur_tag.fill(AddrTag::Other);
            }
            for &p in &preds[at] {
                for v in 0..vlen {
                    cur_tag[v] = match (cur_tag[v], out_tag[p][v]) {
                        (AddrTag::Unset, t) => t,
                        (t, AddrTag::Unset) => t,
                        (AddrTag::Local(a), AddrTag::Local(b)) if a == b => AddrTag::Local(a),
                        _ => AddrTag::Other,
                    };
                    for &id in &out_may[p][v] {
                        cur_may[v].insert(id);
                    }
                }
            }
            let mut nxt_tag = cur_tag.clone();
            let mut nxt_may = cur_may.clone();
            match &f.instructions[at] {
                Inst::Address {
                    dst,
                    address: Address::Local(id),
                } => {
                    nxt_tag[*dst] = AddrTag::Local(*id);
                    nxt_may[*dst].clear();
                    nxt_may[*dst].insert(*id);
                    if escaped.contains(dst) {
                        bad.insert(*id);
                    }
                }
                Inst::Copy { dst, src } => {
                    nxt_tag[*dst] = cur_tag[*src];
                    nxt_may[*dst] = cur_may[*src].clone();
                    if escaped.contains(dst) {
                        bad.extend(nxt_may[*dst].iter().copied());
                    }
                }
                inst => {
                    if let Some(d) = verify::destination(inst) {
                        nxt_tag[d] = AddrTag::Other;
                        nxt_may[d].clear();
                    }
                }
            }
            if cur_tag != in_tag[at]
                || nxt_tag != out_tag[at]
                || cur_may != in_may[at]
                || nxt_may != out_may[at]
            {
                in_tag[at] = cur_tag;
                out_tag[at] = nxt_tag;
                in_may[at] = cur_may;
                out_may[at] = nxt_may;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut inst_local = vec![None; n];
    for (at, inst) in f.instructions.iter().enumerate() {
        match inst {
            Inst::Address {
                address: Address::Local(_),
                ..
            }
            | Inst::Copy { .. } => {}
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                if let AddrTag::Local(id) = in_tag[at][*address] {
                    if in_may[at][*address].len() == 1 && f.values[*dst].size == f.locals[id].size {
                        inst_local[at] = Some(id);
                    } else {
                        bad.extend(in_may[at][*address].iter().copied());
                    }
                } else {
                    bad.extend(in_may[at][*address].iter().copied());
                }
            }
            Inst::Store {
                address,
                src,
                volatile: false,
            } => {
                bad.extend(in_may[at][*src].iter().copied());
                if let AddrTag::Local(id) = in_tag[at][*address] {
                    if in_may[at][*address].len() == 1 && f.values[*src].size == f.locals[id].size {
                        inst_local[at] = Some(id);
                    } else {
                        bad.extend(in_may[at][*address].iter().copied());
                    }
                } else {
                    bad.extend(in_may[at][*address].iter().copied());
                }
            }
            _ => {
                for u in verify::uses(inst) {
                    bad.extend(in_may[at][u].iter().copied());
                }
            }
        }
    }

    let safe: BTreeSet<LocalId> = (0..f.locals.len()).filter(|id| !bad.contains(id)).collect();
    for slot in &mut inst_local {
        if slot.is_some_and(|id| !safe.contains(&id)) {
            *slot = None;
        }
    }
    (safe, inst_local)
}

fn value_liveness(f: &Function, edges: &[Vec<usize>]) -> Vec<Vec<u64>> {
    let n = f.instructions.len();
    let words = f.values.len().div_ceil(64);
    let mut live = vec![vec![0u64; words]; n];
    if n == 0 || words == 0 {
        return live;
    }
    let uses: Vec<Vec<ValueId>> = f.instructions.iter().map(verify::uses).collect();
    let defs: Vec<Option<ValueId>> = f.instructions.iter().map(verify::destination).collect();
    loop {
        let mut changed = false;
        for at in (0..n).rev() {
            let mut bits = vec![0u64; words];
            for &to in &edges[at] {
                for (w, &src) in bits.iter_mut().zip(&live[to]) {
                    *w |= src;
                }
            }
            if let Some(d) = defs[at] {
                bits[d / 64] &= !(1u64 << (d % 64));
            }
            for &u in &uses[at] {
                bits[u / 64] |= 1u64 << (u % 64);
            }
            if bits != live[at] {
                live[at] = bits;
                changed = true;
            }
        }
        if !changed {
            return live;
        }
    }
}

fn val_live(live: &[Vec<u64>], at: usize, v: ValueId) -> bool {
    live.get(at)
        .and_then(|bits| bits.get(v / 64))
        .is_some_and(|w| w & (1u64 << (v % 64)) != 0)
}

fn local_live_at(
    f: &Function,
    edges: &[Vec<usize>],
    inst_local: &[Option<LocalId>],
    target: LocalId,
    entry: usize,
) -> bool {
    let n = f.instructions.len();
    if entry >= n {
        return false;
    }
    let mut live = vec![false; n];
    loop {
        let mut changed = false;
        for at in (0..n).rev() {
            let after = edges[at].iter().any(|&to| live[to]);
            let before = match &f.instructions[at] {
                Inst::Load { .. } if inst_local[at] == Some(target) => true,
                Inst::Store { .. } if inst_local[at] == Some(target) => false,
                _ => after,
            };
            if before != live[at] {
                live[at] = before;
                changed = true;
            }
        }
        if !changed {
            return live[entry];
        }
    }
}

fn prune_dead_pure(f: &mut Function) {
    let escaped = verify::escaped_values(f);
    loop {
        let Ok(edges) = verify::successors(f) else {
            break;
        };
        let (_, inst_local) = analyze_local_accesses(f, &edges);
        let live = value_liveness(f, &edges);
        let old = f.instructions.len();
        let mut keep = vec![true; old];
        for (at, inst) in f.instructions.iter().enumerate() {
            let pure = matches!(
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
            ) || (matches!(
                inst,
                Inst::Load {
                    volatile: false,
                    ..
                }
            ) && inst_local[at].is_some());
            if pure {
                if let Some(d) = verify::destination(inst) {
                    if !escaped.contains(&d) && edges[at].iter().all(|&to| !val_live(&live, to, d))
                    {
                        keep[at] = false;
                    }
                }
            }
        }
        let mut idx = 0;
        f.instructions.retain(|_| {
            let k = keep[idx];
            idx += 1;
            k
        });
        if f.instructions.len() == old {
            break;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum BaseKey {
    Global(String),
    LocalPtr(LocalId),
}

struct PtrSite {
    at: usize,
    dst: ValueId,
    offset: i32,
}

fn new_val(f: &mut Function, ty: ValueType) -> ValueId {
    let id = f.values.len();
    f.values.push(ty);
    id
}

fn emit_base_plus(f: &mut Function, out: &mut Vec<Inst>, base: &BaseKey, offset: i32) -> ValueId {
    let base_val = match base {
        BaseKey::Global(name) => {
            let v = new_val(f, ValueType::WORD);
            out.push(Inst::Address {
                dst: v,
                address: Address::Global(name.clone()),
            });
            v
        }
        BaseKey::LocalPtr(id) => {
            let addr = new_val(f, ValueType::WORD);
            out.push(Inst::Address {
                dst: addr,
                address: Address::Local(*id),
            });
            let val = new_val(f, ValueType::WORD);
            out.push(Inst::Load {
                dst: val,
                address: addr,
                volatile: false,
            });
            val
        }
    };
    if offset == 0 {
        base_val
    } else {
        let off_u16 = (offset as i16) as u16;
        let c = new_val(f, ValueType::WORD);
        out.push(Inst::Const {
            dst: c,
            value: u32::from(off_u16),
        });
        let sum = new_val(f, ValueType::WORD);
        out.push(Inst::Binary {
            dst: sum,
            op: Binary::Add,
            lhs: base_val,
            rhs: c,
        });
        sum
    }
}

fn transform_one(
    f: &mut Function,
    rotated_set: &mut BTreeSet<Label>,
    allow_new_locals: bool,
) -> bool {
    let Ok(edges) = verify::successors(f) else {
        return false;
    };
    let n = f.instructions.len();
    if n < 6 {
        return false;
    }
    let mut predecessors = vec![Vec::new(); n];
    for (from, next) in edges.iter().enumerate() {
        for &to in next {
            predecessors[to].push(from);
        }
    }
    let facts = std::cell::OnceCell::new();

    for latch in 0..n {
        let Inst::Jump(head_label) = f.instructions[latch] else {
            continue;
        };
        if rotated_set.contains(&head_label) {
            continue;
        }
        let &[head] = edges[latch].as_slice() else {
            continue;
        };
        if head == 0 || head >= latch || latch + 1 >= n {
            continue;
        }
        let Inst::Label(actual_head) = f.instructions[head] else {
            continue;
        };
        let Inst::Label(exit_label) = f.instructions[latch + 1] else {
            continue;
        };
        if actual_head != head_label || edges[head - 1].as_slice() != [head] {
            continue;
        }
        let closed_entry = predecessors.iter().enumerate().all(|(to, preds)| {
            if !(head..=latch).contains(&to) {
                return true;
            }
            preds
                .iter()
                .all(|&from| (from == head - 1 && to == head) || (head..=latch).contains(&from))
        });
        if !closed_entry {
            continue;
        }
        let Some(rel_branch) = f.instructions[head + 1..latch]
            .iter()
            .position(|inst| matches!(inst, Inst::Branch { .. } | Inst::Jump(_) | Inst::Return(_)))
        else {
            continue;
        };
        let branch_idx = head + 1 + rel_branch;
        let Inst::Branch {
            condition,
            yes: body_label,
            no: branch_no,
        } = f.instructions[branch_idx]
        else {
            continue;
        };
        let body_idx = branch_idx + 1;
        if branch_no != exit_label
            || body_idx >= latch
            || f.instructions[body_idx] != Inst::Label(body_label)
            || !(head..branch_idx).all(|k| edges[k].as_slice() == [k + 1])
        {
            continue;
        }

        // Find the start of the straight-line preheader block ending at `head - 1`.
        let mut pre_start = head - 1;
        while pre_start > 0
            && !matches!(
                f.instructions[pre_start],
                Inst::Label(_)
                    | Inst::Branch { .. }
                    | Inst::Jump(_)
                    | Inst::Return(_)
                    | Inst::Call { .. }
                    | Inst::Guard { .. }
                    | Inst::Trap { .. }
            )
            && predecessors[pre_start].as_slice() == [pre_start - 1]
            && edges[pre_start - 1].as_slice() == [pre_start]
            && !matches!(
                f.instructions[pre_start - 1],
                Inst::Branch { .. }
                    | Inst::Jump(_)
                    | Inst::Return(_)
                    | Inst::Call { .. }
                    | Inst::Guard { .. }
                    | Inst::Trap { .. }
            )
        {
            pre_start -= 1;
        }

        // Only a structurally viable loop needs address and liveness
        // data. All candidates for this unmodified function share it.
        let ((safe_locals, inst_local), val_live_in, escaped) = facts.get_or_init(|| {
            (
                analyze_local_accesses(f, &edges),
                value_liveness(f, &edges),
                verify::escaped_values(f),
            )
        });

        // An indirect store can overwrite an addressed temporary before
        // it initializes the counter. Never propagate it, even via a copy.
        let mut pre_consts = BTreeMap::<ValueId, u32>::new();
        let mut local_init = BTreeMap::<LocalId, (usize, u32)>::new();
        let accesses_in = |range: std::ops::Range<usize>| {
            range.map(|at| (at, &f.instructions[at], inst_local[at]))
        };
        for (at, inst, local) in accesses_in(pre_start..head) {
            match inst {
                Inst::Const { dst, value } if !escaped.contains(dst) => {
                    pre_consts.insert(*dst, *value & mask(f.values[*dst].size));
                }
                Inst::Copy { dst, src } if !escaped.contains(dst) => {
                    if let Some(&c) = pre_consts.get(src) {
                        pre_consts.insert(*dst, c & mask(f.values[*dst].size));
                    } else {
                        pre_consts.remove(dst);
                    }
                }
                Inst::Store {
                    src,
                    volatile: false,
                    ..
                } => {
                    if let Some(id) = local {
                        if let Some(&c) = pre_consts.get(src) {
                            local_init.insert(id, (at, c & mask(f.locals[id].size)));
                        } else {
                            local_init.remove(&id);
                        }
                    }
                }
                Inst::Call { .. }
                | Inst::Store { volatile: true, .. }
                | Inst::Load { volatile: true, .. } => {
                    local_init.clear();
                    if let Some(d) = verify::destination(inst) {
                        pre_consts.remove(&d);
                    }
                }
                _ => {
                    if let Some(d) = verify::destination(inst) {
                        pre_consts.remove(&d);
                    }
                }
            }
        }

        // Check header instructions: must only read one initialized safe `counter`
        // and constants/pure ops. Any pure Const or Local Address live into `body_idx`
        // (and not live at `latch + 1` or redefined in the body) is duplicated into
        // the preheader so rotation preserves SSA/mutable temporary dominance.
        let mut header_preheader_clones = Vec::<Inst>::new();
        let mut counter_opt = None;
        let mut header_ok = true;
        for (_, inst, local) in accesses_in(head + 1..branch_idx) {
            if let Some(d) = verify::destination(inst) {
                if escaped.contains(&d) || val_live(val_live_in, latch + 1, d) {
                    header_ok = false;
                    break;
                }
                if val_live(val_live_in, body_idx, d) {
                    let can_clone = matches!(
                        inst,
                        Inst::Const { .. }
                            | Inst::Address {
                                address: Address::Local(_),
                                ..
                            }
                    ) && !(body_idx..=latch)
                        .any(|m| verify::destination(&f.instructions[m]) == Some(d));
                    if can_clone {
                        header_preheader_clones.push(inst.clone());
                    } else {
                        header_ok = false;
                        break;
                    }
                }
            }
            match inst {
                Inst::Address {
                    address: Address::Local(id),
                    ..
                } if safe_locals.contains(id) => {}
                Inst::Const { .. }
                | Inst::Copy { .. }
                | Inst::Cast { .. }
                | Inst::Binary { .. }
                | Inst::Refine { .. } => {}
                Inst::Load {
                    volatile: false, ..
                } => {
                    let Some(id) = local else {
                        header_ok = false;
                        break;
                    };
                    if counter_opt.is_some_and(|prev| prev != id) {
                        header_ok = false;
                        break;
                    }
                    counter_opt = Some(id);
                }
                _ => {
                    header_ok = false;
                    break;
                }
            }
        }
        let Some(counter) = counter_opt.filter(|_| header_ok) else {
            continue;
        };
        let Some(&(_init_idx, c0)) = local_init.get(&counter) else {
            continue;
        };
        let counter_size = f.locals[counter].size;

        let modified: BTreeSet<_> = f.instructions[head..=latch]
            .iter()
            .filter_map(verify::destination)
            .collect();
        let constants = pre_consts
            .into_iter()
            .filter(|(v, _)| !modified.contains(v));
        let Some(entry) = header::evaluate(
            f,
            &f.instructions[head + 1..branch_idx],
            constants,
            c0,
            condition,
        ) else {
            continue;
        };

        // Check if the loop has a single `counter = counter + step` (`1..=127`) in a
        // straight-line tail block ending at `latch`, with no 8-bit wrap!
        let mut counted_step: Option<(usize, u32, u32, u32)> = None; // (adv_idx, step, trips, last_counter)
        if counter_size == 1 {
            if let Some((bound_op, c1)) = entry.bound {
                let counter_stores: Vec<usize> = (body_idx..latch)
                    .filter(|&i| {
                        matches!(f.instructions[i], Inst::Store { .. })
                            && inst_local[i] == Some(counter)
                    })
                    .collect();
                if let &[store_at] = counter_stores.as_slice() {
                    // Walk backwards from `store_at` to find the start of the
                    // straight-line step tail block (stopping at any Label/branch).
                    let mut tail_start = store_at;
                    while tail_start > body_idx + 1
                        && !matches!(
                            f.instructions[tail_start],
                            Inst::Label(_)
                                | Inst::Branch { .. }
                                | Inst::Jump(_)
                                | Inst::Call { .. }
                        )
                        && predecessors[tail_start].as_slice() == [tail_start - 1]
                        && edges[tail_start - 1].as_slice() == [tail_start]
                        && !matches!(
                            f.instructions[tail_start - 1],
                            Inst::Branch { .. } | Inst::Jump(_) | Inst::Call { .. }
                        )
                    {
                        tail_start -= 1;
                    }
                    // Simulate `tail_start..=store_at` locally to recognize `counter = counter + step`.
                    let mut tail_consts = BTreeMap::<ValueId, u32>::new();
                    let mut is_cur_counter = BTreeSet::<ValueId>::new();
                    let mut inc_step_val = BTreeMap::<ValueId, u32>::new();
                    let mut step_read_at = None;
                    let mut detected_step = None;
                    let mut tail_pure_ok =
                        (store_at..latch).all(|k| edges[k].as_slice() == [k + 1]);
                    for (k, inst, local) in accesses_in(tail_start..store_at + 1) {
                        match inst {
                            Inst::Label(_) | Inst::Refine { .. } => {}
                            Inst::Address { dst, .. } => {
                                tail_consts.remove(dst);
                                is_cur_counter.remove(dst);
                                inc_step_val.remove(dst);
                            }
                            Inst::Const { dst, value } => {
                                tail_consts.insert(*dst, *value & mask(f.values[*dst].size));
                                is_cur_counter.remove(dst);
                                inc_step_val.remove(dst);
                            }
                            Inst::Copy { dst, src } => {
                                if let Some(&c) = tail_consts.get(src) {
                                    tail_consts.insert(*dst, c & mask(f.values[*dst].size));
                                } else {
                                    tail_consts.remove(dst);
                                }
                                if is_cur_counter.contains(src) && f.values[*dst] == ValueType::BYTE
                                {
                                    is_cur_counter.insert(*dst);
                                } else {
                                    is_cur_counter.remove(dst);
                                }
                                if let Some(&st) = inc_step_val.get(src) {
                                    if f.values[*dst] == ValueType::BYTE {
                                        inc_step_val.insert(*dst, st);
                                    } else {
                                        inc_step_val.remove(dst);
                                    }
                                } else {
                                    inc_step_val.remove(dst);
                                }
                            }
                            Inst::Load { dst, .. } if local == Some(counter) => {
                                tail_consts.remove(dst);
                                if step_read_at.is_none() && f.values[*dst] == ValueType::BYTE {
                                    step_read_at = Some(k);
                                    is_cur_counter.insert(*dst);
                                    inc_step_val.remove(dst);
                                } else {
                                    tail_pure_ok = false;
                                }
                            }
                            Inst::Binary {
                                dst,
                                op: Binary::Add,
                                lhs,
                                rhs,
                            } if f.values[*dst] == ValueType::BYTE => {
                                let step_c = if is_cur_counter.contains(lhs) {
                                    tail_consts.get(rhs).copied()
                                } else if is_cur_counter.contains(rhs) {
                                    tail_consts.get(lhs).copied()
                                } else {
                                    None
                                };
                                tail_consts.remove(dst);
                                is_cur_counter.remove(dst);
                                if let Some(st) = step_c.filter(|&s| (1..=127).contains(&s)) {
                                    inc_step_val.insert(*dst, st);
                                } else {
                                    inc_step_val.remove(dst);
                                }
                            }
                            Inst::Store { src, .. } if k == store_at => {
                                if let Some(&st) = inc_step_val.get(src) {
                                    detected_step = Some(st);
                                } else {
                                    tail_pure_ok = false;
                                }
                            }
                            _ => {
                                tail_pure_ok = false;
                            }
                        }
                    }
                    if let (Some(read_at), Some(step)) =
                        (step_read_at.filter(|_| tail_pure_ok), detected_step)
                    {
                        let mut start_step = read_at;
                        if start_step > tail_start
                            && matches!(
                                f.instructions[start_step - 1],
                                Inst::Address {
                                    address: Address::Local(id),
                                    ..
                                } if id == counter
                            )
                        {
                            start_step -= 1;
                        }
                        let adv_idx = if start_step > tail_start
                            && matches!(f.instructions[start_step - 1], Inst::Label(_))
                        {
                            start_step - 1
                        } else if matches!(f.instructions[tail_start], Inst::Label(_))
                            && start_step == tail_start + 1
                        {
                            tail_start
                        } else {
                            start_step
                        };
                        let step_closed = (adv_idx..latch).all(|k| edges[k].as_slice() == [k + 1])
                            && (body_idx..adv_idx).all(|from| !edges[from].contains(&head))
                            && predecessors[(adv_idx + 1)..=latch].iter().enumerate().all(
                                |(off, preds)| {
                                    let to = adv_idx + 1 + off;
                                    preds.as_slice() == [to - 1]
                                },
                            );
                        let span = c1.saturating_sub(c0);
                        let ne_ok = bound_op != Binary::Ne || span % step == 0;
                        if step_closed && c0 < c1 && ne_ok {
                            let trips = span.div_ceil(step);
                            let last_counter = c0 + (trips - 1) * step;
                            if (1..=255).contains(&trips)
                                && last_counter < c1
                                && last_counter + step <= 255
                            {
                                counted_step = Some((adv_idx, step, trips, last_counter));
                            }
                        }
                    }
                }
            }
        }

        // Step A: Stride Strength Reduction across basic blocks of `body_idx..adv_idx`!
        let mut preheader_inserts = header_preheader_clones;
        let mut advance_inserts = Vec::<Inst>::new();
        let mut body_replacements = BTreeMap::<usize, Vec<Inst>>::new();
        let mut removed_body_insts = BTreeSet::<usize>::new();

        if let Some((adv_idx, step, trips, last_counter)) = counted_step {
            let immutable_ptr_locals: BTreeSet<LocalId> = safe_locals
                .iter()
                .copied()
                .filter(|&id| {
                    id != counter
                        && f.locals[id].size == 2
                        && !(head..=latch).any(|k| {
                            matches!(f.instructions[k], Inst::Store { .. })
                                && inst_local[k] == Some(id)
                        })
                })
                .collect();

            // Block-local forward simulation inside `body_idx + 1..adv_idx`:
            // - `byte_linear[v] = (scale, bias)` means `v == counter * scale + bias` in u8 without wrap.
            // - `word_linear[v] = (scale, bias)` means `v == counter * scale + bias` in 16-bit.
            let mut blk_const = BTreeMap::<ValueId, u32>::new();
            let mut byte_linear = BTreeMap::<ValueId, (u8, u8)>::new();
            let mut word_linear = BTreeMap::<ValueId, (u16, i32)>::new();
            let mut base_offset = BTreeMap::<ValueId, (BaseKey, i32)>::new();
            let mut ptr_sites = BTreeMap::<(BaseKey, u16), Vec<PtrSite>>::new();

            // Definite assignment guarantees a unique definition reaches each
            // use. A second definition on either arm of a join invalidates
            // the base, even if both arms precede the loop in source order.
            let mut definitions = vec![0usize; f.values.len()];
            for dst in f.instructions.iter().filter_map(verify::destination) {
                definitions[dst] += 1;
            }
            let mut loop_invariant_bases = BTreeMap::<ValueId, (BaseKey, i32)>::new();
            for at in 0..head {
                if let Inst::Address {
                    dst,
                    address: Address::Global(name),
                } = &f.instructions[at]
                {
                    if definitions[*dst] == 1
                        && !escaped.contains(dst)
                        && f.values[*dst] == ValueType::WORD
                    {
                        loop_invariant_bases.insert(*dst, (BaseKey::Global(name.clone()), 0));
                    }
                }
            }

            base_offset.extend(loop_invariant_bases.clone());

            for (at, inst, local) in accesses_in(body_idx + 1..adv_idx) {
                if matches!(
                    inst,
                    Inst::Label(_) | Inst::Branch { .. } | Inst::Jump(_) | Inst::Return(_)
                ) {
                    blk_const.clear();
                    byte_linear.clear();
                    word_linear.clear();
                    base_offset = loop_invariant_bases.clone();
                    continue;
                }
                let Some(d) = verify::destination(inst) else {
                    continue;
                };
                let mut new_const = None;
                let mut new_byte_lin = None;
                let mut new_word_lin = None;
                let mut new_base = None;
                let mut matched_site = None;

                if !escaped.contains(&d) {
                    match inst {
                        Inst::Const { value, .. } => {
                            new_const = Some(*value & mask(f.values[d].size));
                        }
                        Inst::Address {
                            address: Address::Global(name),
                            ..
                        } if f.values[d].size == 2 => {
                            new_base = Some((BaseKey::Global(name.clone()), 0));
                        }
                        Inst::Load {
                            volatile: false, ..
                        } => {
                            if local == Some(counter) && f.values[d] == ValueType::BYTE {
                                new_byte_lin = Some((1u8, 0u8));
                            } else if let Some(id) =
                                local.filter(|id| immutable_ptr_locals.contains(id))
                            {
                                if f.values[d].size == 2 {
                                    new_base = Some((BaseKey::LocalPtr(id), 0));
                                }
                            }
                        }
                        Inst::Copy { src, .. } => {
                            new_const = blk_const.get(src).copied();
                            if f.values[d].size == 1 && !f.values[d].signed {
                                new_byte_lin = byte_linear.get(src).copied();
                            }
                            if f.values[d].size == 2 {
                                new_word_lin = word_linear.get(src).copied();
                                new_base = base_offset.get(src).cloned();
                            }
                        }
                        Inst::Cast {
                            src,
                            boolean: false,
                            ..
                        } if f.values[d].size == 2 && f.values[*src].size == 1 => {
                            if let Some(&(sc, bi)) = byte_linear.get(src) {
                                let max_val = last_counter * u32::from(sc) + u32::from(bi);
                                if !f.values[*src].signed || max_val <= 127 {
                                    new_word_lin = Some((u16::from(sc), i32::from(bi)));
                                }
                            }
                        }
                        Inst::WideningMul { lhs, rhs, .. } if f.values[d].size == 2 => {
                            let pair = if let Some(&lin) = byte_linear.get(lhs) {
                                blk_const.get(rhs).map(|&c| (lin, c & 0xff))
                            } else if let Some(&lin) = byte_linear.get(rhs) {
                                blk_const.get(lhs).map(|&c| (lin, c & 0xff))
                            } else {
                                None
                            };
                            if let Some(((sc, bi), m)) = pair {
                                let ws = u32::from(sc) * m;
                                let max_lhs = last_counter * u32::from(sc) + u32::from(bi);
                                let signed_ok = (!f.values[*lhs].signed && !f.values[*rhs].signed)
                                    || (max_lhs <= 127 && m <= 127);
                                if signed_ok
                                    && (1..=255).contains(&ws)
                                    && last_counter * ws <= 32767
                                {
                                    let wb = i32::from(bi) * (m as i32);
                                    if (-16384..=16384).contains(&wb) {
                                        new_word_lin = Some((ws as u16, wb));
                                    }
                                }
                            }
                        }
                        Inst::Binary { op, lhs, rhs, .. }
                            if f.values[d].size == 1 && !f.values[d].signed =>
                        {
                            match op {
                                Binary::Add => {
                                    let pair = if let Some(&lin) = byte_linear.get(lhs) {
                                        blk_const.get(rhs).map(|&c| (lin, c & 0xff))
                                    } else if let Some(&lin) = byte_linear.get(rhs) {
                                        blk_const.get(lhs).map(|&c| (lin, c & 0xff))
                                    } else {
                                        None
                                    };
                                    if let Some(((sc, bi), k)) = pair {
                                        if last_counter * u32::from(sc) + u32::from(bi) + k <= 255 {
                                            new_byte_lin = Some((sc, bi + (k as u8)));
                                        }
                                    }
                                }
                                Binary::Mul => {
                                    let pair = if let Some(&lin) = byte_linear.get(lhs) {
                                        blk_const.get(rhs).map(|&c| (lin, c & 0xff))
                                    } else if let Some(&lin) = byte_linear.get(rhs) {
                                        blk_const.get(lhs).map(|&c| (lin, c & 0xff))
                                    } else {
                                        None
                                    };
                                    if let Some(((sc, bi), m)) = pair {
                                        if m >= 1
                                            && (last_counter * u32::from(sc) + u32::from(bi)) * m
                                                <= 255
                                        {
                                            new_byte_lin = Some((sc * (m as u8), bi * (m as u8)));
                                        }
                                    }
                                }
                                Binary::Shl => {
                                    if let (Some(&(sc, bi)), Some(&k)) =
                                        (byte_linear.get(lhs), blk_const.get(rhs))
                                    {
                                        if (1..=7).contains(&k) {
                                            let m = 1u32 << k;
                                            if (last_counter * u32::from(sc) + u32::from(bi)) * m
                                                <= 255
                                            {
                                                new_byte_lin =
                                                    Some((sc * (m as u8), bi * (m as u8)));
                                            }
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        Inst::Binary { op, lhs, rhs, .. } if f.values[d].size == 2 => match op {
                            Binary::Shl => {
                                if let (Some(&(sc, bi)), Some(&k)) =
                                    (word_linear.get(lhs), blk_const.get(rhs))
                                {
                                    if (1..=7).contains(&k) {
                                        let ws = u32::from(sc) << k;
                                        let wb = bi * (1i32 << k);
                                        if ws <= 255
                                            && last_counter * ws <= 32767
                                            && (-16384..=16384).contains(&wb)
                                        {
                                            new_word_lin = Some((ws as u16, wb));
                                        }
                                    }
                                }
                            }
                            Binary::Mul => {
                                let pair = if let Some(&lin) = word_linear.get(lhs) {
                                    blk_const.get(rhs).map(|&c| (lin, c & 0xffff))
                                } else if let Some(&lin) = word_linear.get(rhs) {
                                    blk_const.get(lhs).map(|&c| (lin, c & 0xffff))
                                } else {
                                    None
                                };
                                if let Some(((sc, bi), m)) = pair {
                                    let ws = u32::from(sc) * m;
                                    if (1..=255).contains(&ws) && last_counter * ws <= 32767 {
                                        if let Some(wb) = bi.checked_mul(m as i32) {
                                            if (-16384..=16384).contains(&wb) {
                                                new_word_lin = Some((ws as u16, wb));
                                            }
                                        }
                                    }
                                }
                            }
                            Binary::Add => {
                                if let (Some(&(s1, b1)), Some(&(s2, b2))) =
                                    (word_linear.get(lhs), word_linear.get(rhs))
                                {
                                    let ws = u32::from(s1) + u32::from(s2);
                                    let wb = b1 + b2;
                                    if (1..=255).contains(&ws)
                                        && last_counter * ws <= 32767
                                        && (-16384..=16384).contains(&wb)
                                    {
                                        new_word_lin = Some((ws as u16, wb));
                                    }
                                } else if let (Some(&(sc, bi)), Some(&c)) =
                                    (word_linear.get(lhs), blk_const.get(rhs))
                                {
                                    let delta = i32::from((c as u16) as i16);
                                    if let Some(wb) = bi.checked_add(delta) {
                                        if (-16384..=16384).contains(&wb) {
                                            new_word_lin = Some((sc, wb));
                                        }
                                    }
                                } else if let (Some(&c), Some(&(sc, bi))) =
                                    (blk_const.get(lhs), word_linear.get(rhs))
                                {
                                    let delta = i32::from((c as u16) as i16);
                                    if let Some(wb) = bi.checked_add(delta) {
                                        if (-16384..=16384).contains(&wb) {
                                            new_word_lin = Some((sc, wb));
                                        }
                                    }
                                } else if let (Some((base, off)), Some(&c)) =
                                    (base_offset.get(lhs).cloned(), blk_const.get(rhs))
                                {
                                    let delta = i32::from((c as u16) as i16);
                                    if let Some(sum) = off.checked_add(delta) {
                                        if (-32768..=32767).contains(&sum) {
                                            new_base = Some((base, sum));
                                        }
                                    }
                                } else if let (Some(&c), Some((base, off))) =
                                    (blk_const.get(lhs), base_offset.get(rhs).cloned())
                                {
                                    let delta = i32::from((c as u16) as i16);
                                    if let Some(sum) = off.checked_add(delta) {
                                        if (-32768..=32767).contains(&sum) {
                                            new_base = Some((base, sum));
                                        }
                                    }
                                } else if let (Some((base, off)), Some(&(sc, bi))) =
                                    (base_offset.get(lhs).cloned(), word_linear.get(rhs))
                                {
                                    if let Some(sum) = off.checked_add(bi) {
                                        if (-32768..=32767).contains(&sum) {
                                            matched_site = Some((
                                                (base, sc),
                                                PtrSite {
                                                    at,
                                                    dst: d,
                                                    offset: sum,
                                                },
                                            ));
                                        }
                                    }
                                } else if let (Some(&(sc, bi)), Some((base, off))) =
                                    (word_linear.get(lhs), base_offset.get(rhs).cloned())
                                {
                                    if let Some(sum) = off.checked_add(bi) {
                                        if (-32768..=32767).contains(&sum) {
                                            matched_site = Some((
                                                (base, sc),
                                                PtrSite {
                                                    at,
                                                    dst: d,
                                                    offset: sum,
                                                },
                                            ));
                                        }
                                    }
                                }
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }

                // Update `d` in block maps.
                blk_const.remove(&d);
                byte_linear.remove(&d);
                word_linear.remove(&d);
                base_offset.remove(&d);
                if let Some(c) = new_const {
                    blk_const.insert(d, c);
                }
                if let Some(lin) = new_byte_lin {
                    byte_linear.insert(d, lin);
                }
                if let Some(lin) = new_word_lin {
                    word_linear.insert(d, lin);
                }
                if let Some(b) = new_base {
                    base_offset.insert(d, b);
                }
                if let Some((key, site)) = matched_site {
                    ptr_sites.entry(key).or_default().push(site);
                }
            }

            let total_body_counter_loads = (body_idx + 1..adv_idx)
                .filter(|&k| {
                    matches!(f.instructions[k], Inst::Load { .. }) && inst_local[k] == Some(counter)
                })
                .count();
            let counter_dead_at_exit = !local_live_at(f, &edges, inst_local, counter, latch + 1);

            for ((base, scale), sites) in ptr_sites {
                if sites.is_empty() {
                    continue;
                }
                let ptr_step = step * u32::from(scale);
                if !(1..=16384).contains(&ptr_step) {
                    continue;
                }
                let min_off = sites.iter().map(|s| s.offset).min().unwrap();
                let max_off = sites.iter().map(|s| s.offset).max().unwrap();
                if max_off - min_off > 16384 {
                    continue;
                }
                let Some(init_off) =
                    min_off.checked_add(i32::try_from(c0 * u32::from(scale)).unwrap_or(99999))
                else {
                    continue;
                };
                if !(-32768..=32767).contains(&init_off) {
                    continue;
                }

                let first = &sites[0];
                let mut reusable_local: Option<(LocalId, usize, bool)> = None;
                if first.offset == min_off
                    && (body_idx + 1..=first.at).all(|k| {
                        !matches!(
                            f.instructions[k],
                            Inst::Label(_)
                                | Inst::Branch { .. }
                                | Inst::Jump(_)
                                | Inst::Call { .. }
                        )
                    })
                {
                    if let Some(Inst::Store {
                        src,
                        volatile: false,
                        ..
                    }) = f.instructions.get(first.at + 1)
                    {
                        if *src == first.dst {
                            if let Some(p_id) = inst_local[first.at + 1].filter(|&id| {
                                id != counter
                                    && !f.params.contains(&id)
                                    && f.locals[id].size == 2
                                    && !immutable_ptr_locals.contains(&id)
                            }) {
                                let read_before_store =
                                    (body_idx + 1..=first.at).any(|k| inst_local[k] == Some(p_id));
                                let other_writes = (head..=latch).any(|k| {
                                    k != first.at + 1
                                        && matches!(f.instructions[k], Inst::Store { .. })
                                        && inst_local[k] == Some(p_id)
                                });
                                if !read_before_store
                                    && !other_writes
                                    && !local_live_at(f, &edges, inst_local, p_id, latch + 1)
                                {
                                    let dst_still_live =
                                        val_live(val_live_in, first.at + 2, first.dst);
                                    reusable_local = Some((p_id, first.at + 1, dst_still_live));
                                }
                            }
                        }
                    }
                }

                if reusable_local.is_none() && (!allow_new_locals || !counter_dead_at_exit) {
                    continue;
                }
                let may_unlock_djnz = total_body_counter_loads <= 4 && trips >= 8;
                if reusable_local.is_none() && sites.len() < 2 && scale <= 2 && !may_unlock_djnz {
                    continue;
                }

                let (cursor_id, skip_first_site) =
                    if let Some((p_id, store_idx, dst_still_live)) = reusable_local {
                        removed_body_insts.insert(store_idx);
                        if !dst_still_live {
                            removed_body_insts.insert(first.at);
                        }
                        (p_id, !dst_still_live)
                    } else {
                        let id = f.locals.len();
                        f.locals.push(Local {
                            name: format!("__loop_ptr_{id}"),
                            size: 2,
                            alignment: 1,
                            volatile: false,
                        });
                        (id, false)
                    };

                let init_ptr = emit_base_plus(f, &mut preheader_inserts, &base, init_off);
                let init_addr = new_val(f, ValueType::WORD);
                preheader_inserts.push(Inst::Address {
                    dst: init_addr,
                    address: Address::Local(cursor_id),
                });
                preheader_inserts.push(Inst::Store {
                    address: init_addr,
                    src: init_ptr,
                    volatile: false,
                });

                for (idx, site) in sites.iter().enumerate() {
                    if idx == 0 && skip_first_site {
                        continue;
                    }
                    let mut seq = Vec::new();
                    let cur_addr = new_val(f, ValueType::WORD);
                    seq.push(Inst::Address {
                        dst: cur_addr,
                        address: Address::Local(cursor_id),
                    });
                    let delta = site.offset - min_off;
                    if delta == 0 {
                        seq.push(Inst::Load {
                            dst: site.dst,
                            address: cur_addr,
                            volatile: false,
                        });
                    } else {
                        let loaded = new_val(f, ValueType::WORD);
                        seq.push(Inst::Load {
                            dst: loaded,
                            address: cur_addr,
                            volatile: false,
                        });
                        let c_delta = new_val(f, ValueType::WORD);
                        seq.push(Inst::Const {
                            dst: c_delta,
                            value: u32::from((delta as i16) as u16),
                        });
                        seq.push(Inst::Binary {
                            dst: site.dst,
                            op: Binary::Add,
                            lhs: loaded,
                            rhs: c_delta,
                        });
                    }
                    body_replacements.insert(site.at, seq);
                }

                let adv_addr1 = new_val(f, ValueType::WORD);
                advance_inserts.push(Inst::Address {
                    dst: adv_addr1,
                    address: Address::Local(cursor_id),
                });
                let adv_cur = new_val(f, ValueType::WORD);
                advance_inserts.push(Inst::Load {
                    dst: adv_cur,
                    address: adv_addr1,
                    volatile: false,
                });
                let adv_stride = new_val(f, ValueType::WORD);
                advance_inserts.push(Inst::Const {
                    dst: adv_stride,
                    value: ptr_step,
                });
                let adv_next = new_val(f, ValueType::WORD);
                advance_inserts.push(Inst::Binary {
                    dst: adv_next,
                    op: Binary::Add,
                    lhs: adv_cur,
                    rhs: adv_stride,
                });
                let adv_addr2 = new_val(f, ValueType::WORD);
                advance_inserts.push(Inst::Address {
                    dst: adv_addr2,
                    address: Address::Local(cursor_id),
                });
                advance_inserts.push(Inst::Store {
                    address: adv_addr2,
                    src: adv_next,
                    volatile: false,
                });
            }
        }

        let adv_insert_point = counted_step.map(|(adv_idx, ..)| {
            if matches!(f.instructions[adv_idx], Inst::Label(_)) {
                adv_idx + 1
            } else {
                adv_idx
            }
        });

        let mut new_code = Vec::with_capacity(f.instructions.len() + 16);
        new_code.extend_from_slice(&f.instructions[..head]);
        new_code.extend(preheader_inserts);

        if let Some(insert_at) = adv_insert_point {
            for at in body_idx..insert_at {
                if removed_body_insts.contains(&at) {
                    continue;
                }
                if let Some(rep) = body_replacements.remove(&at) {
                    new_code.extend(rep);
                } else {
                    new_code.push(f.instructions[at].clone());
                }
            }
            new_code.extend(advance_inserts);
            for at in insert_at..latch {
                if removed_body_insts.contains(&at) {
                    continue;
                }
                if let Some(rep) = body_replacements.remove(&at) {
                    new_code.extend(rep);
                } else {
                    new_code.push(f.instructions[at].clone());
                }
            }
        } else {
            for at in body_idx..latch {
                new_code.push(f.instructions[at].clone());
            }
        }

        new_code.extend_from_slice(&f.instructions[head..=branch_idx]);
        new_code.extend_from_slice(&f.instructions[latch + 1..]);

        f.instructions = new_code;
        rotated_set.insert(head_label);
        prune_dead_pure(f);

        // Step C: Countdown (`DJNZ`) conversion when `counter` is now a pure
        // dead-at-exit byte trip counter (`1..=255` trips)!
        if let Some((_, _step, trips, _)) = counted_step {
            if (1..=255).contains(&trips) {
                if let Ok(edges2) = verify::successors(f) {
                    let (safe2, inst_local2) = analyze_local_accesses(f, &edges2);
                    if safe2.contains(&counter) {
                        let pos_body = f
                            .instructions
                            .iter()
                            .position(|i| *i == Inst::Label(body_label));
                        let pos_head = f
                            .instructions
                            .iter()
                            .position(|i| *i == Inst::Label(head_label));
                        let pos_exit = f
                            .instructions
                            .iter()
                            .position(|i| *i == Inst::Label(exit_label));
                        if let (Some(pb), Some(ph), Some(pe)) = (pos_body, pos_head, pos_exit) {
                            if pb > 0
                                && pb < ph
                                && ph < pe
                                && !local_live_at(f, &edges2, &inst_local2, counter, pe)
                            {
                                let accesses_in_body: Vec<usize> = (pb..ph)
                                    .filter(|&k| inst_local2[k] == Some(counter))
                                    .collect();
                                let mut pre_store = None;
                                let mut scan = pb;
                                while scan > 0 {
                                    scan -= 1;
                                    match &f.instructions[scan] {
                                        Inst::Label(_)
                                        | Inst::Branch { .. }
                                        | Inst::Jump(_)
                                        | Inst::Return(_)
                                        | Inst::Call { .. }
                                        | Inst::Guard { .. }
                                        | Inst::Trap { .. } => break,
                                        Inst::Store {
                                            volatile: false, ..
                                        } if inst_local2[scan] == Some(counter) => {
                                            pre_store = Some(scan);
                                            break;
                                        }
                                        _ => {}
                                    }
                                }
                                if let (Some(init_st), &[load_inc, store_inc]) =
                                    (pre_store, accesses_in_body.as_slice())
                                {
                                    if matches!(f.instructions[load_inc], Inst::Load { .. })
                                        && matches!(f.instructions[store_inc], Inst::Store { .. })
                                        && store_inc + 1 == ph
                                        && load_inc < store_inc
                                    {
                                        let head_referenced =
                                            f.instructions.iter().any(|inst| match inst {
                                                Inst::Jump(l) => *l == head_label,
                                                Inst::Branch { yes, no, .. } => {
                                                    *yes == head_label || *no == head_label
                                                }
                                                _ => false,
                                            });
                                        if !head_referenced {
                                            let v_trips = new_val(f, ValueType::BYTE);
                                            let v_init_addr = new_val(f, ValueType::WORD);
                                            let v_addr1 = new_val(f, ValueType::WORD);
                                            let v_old = new_val(f, ValueType::BYTE);
                                            let v_one = new_val(f, ValueType::BYTE);
                                            let v_dec = new_val(f, ValueType::BYTE);
                                            let v_addr2 = new_val(f, ValueType::WORD);
                                            let v_zero = new_val(f, ValueType::BYTE);
                                            let v_nz = new_val(f, ValueType::BYTE);

                                            let countdown_tail = [
                                                Inst::Address {
                                                    dst: v_addr1,
                                                    address: Address::Local(counter),
                                                },
                                                Inst::Load {
                                                    dst: v_old,
                                                    address: v_addr1,
                                                    volatile: false,
                                                },
                                                Inst::Const {
                                                    dst: v_one,
                                                    value: 1,
                                                },
                                                Inst::Binary {
                                                    dst: v_dec,
                                                    op: Binary::Sub,
                                                    lhs: v_old,
                                                    rhs: v_one,
                                                },
                                                Inst::Address {
                                                    dst: v_addr2,
                                                    address: Address::Local(counter),
                                                },
                                                Inst::Store {
                                                    address: v_addr2,
                                                    src: v_dec,
                                                    volatile: false,
                                                },
                                                Inst::Const {
                                                    dst: v_zero,
                                                    value: 0,
                                                },
                                                Inst::Binary {
                                                    dst: v_nz,
                                                    op: Binary::Ne,
                                                    lhs: v_dec,
                                                    rhs: v_zero,
                                                },
                                                Inst::Branch {
                                                    condition: v_nz,
                                                    yes: body_label,
                                                    no: exit_label,
                                                },
                                            ];
                                            f.instructions.splice(load_inc..pe, countdown_tail);
                                            f.instructions.splice(
                                                init_st..=init_st,
                                                [
                                                    Inst::Address {
                                                        dst: v_init_addr,
                                                        address: Address::Local(counter),
                                                    },
                                                    Inst::Const {
                                                        dst: v_trips,
                                                        value: trips,
                                                    },
                                                    Inst::Store {
                                                        address: v_init_addr,
                                                        src: v_trips,
                                                        volatile: false,
                                                    },
                                                ],
                                            );
                                            prune_dead_pure(f);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return true;
    }
    false
}

pub(super) fn optimize(program: &Program, allow_new_locals: bool) -> Program {
    let mut result = program.clone();
    for idx in 0..result.functions.len() {
        let mut rotated = BTreeSet::new();
        for _ in 0..16 {
            let snapshot = result.functions[idx].clone();
            if !transform_one(&mut result.functions[idx], &mut rotated, allow_new_locals) {
                break;
            }
            if verify::verify(&result).is_err() {
                result.functions[idx] = snapshot;
                break;
            }
        }
    }
    result
}
