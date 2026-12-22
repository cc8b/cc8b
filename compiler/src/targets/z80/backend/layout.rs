//! Target-neutral static storage facts used by the initial Z80 emitter.
use crate::c99::ir::*;
use crate::c99::verify::{destination, escaped_values, successors, uses};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Known {
    Constant(u32),
    Address(String, i16),
}
#[derive(Default)]
pub(super) struct Frame {
    pub locals: Vec<usize>,
    pub values: Vec<Option<usize>>,
    pub known: Vec<Option<Known>>,
    pub result: usize,
    pub size: usize,
    pub base: usize,
}
pub(super) fn align(value: usize, alignment: usize) -> usize {
    (value + alignment - 1) & !(alignment - 1)
}
pub(super) fn local(f: &Function, id: usize) -> String {
    format!("__eb_local_{}_{id}", f.name)
}
pub(super) fn value(f: &Function, id: usize) -> String {
    format!("__eb_value_{}_{id}", f.name)
}
pub(super) fn global(program: &Program, name: &str) -> String {
    if program.functions.iter().any(|f| f.name == name) {
        format!("__eb_fn_{name}")
    } else {
        format!("__eb_obj_{name}")
    }
}
fn mask(size: u16) -> u32 {
    if size >= 4 {
        u32::MAX
    } else {
        (1u32 << (size * 8)) - 1
    }
}
fn known(f: &Function, p: &Program) -> Vec<Option<Known>> {
    let mut defs = vec![0; f.values.len()];
    for i in &f.instructions {
        if let Some(v) = destination(i) {
            defs[v] += 1;
        }
    }
    let escaped = escaped_values(f);
    let mut result = vec![None; f.values.len()];
    for _ in 0..f.values.len().min(256) {
        let mut changed = false;
        for i in &f.instructions {
            let Some(dst) = destination(i) else { continue };
            if defs[dst] != 1 || escaped.contains(&dst) || result[dst].is_some() {
                continue;
            }
            let k = match i {
                Inst::Const { value, .. } if f.values[dst].size <= 4 => {
                    Some(Known::Constant(*value & mask(f.values[dst].size)))
                }
                Inst::Address { address, .. } => Some(Known::Address(
                    match address {
                        Address::Global(name) => global(p, name),
                        Address::Local(id) => local(f, *id),
                        Address::Value(id) => value(f, *id),
                    },
                    0,
                )),
                Inst::Copy { src, .. } => result[*src].clone(),
                Inst::Cast { src, boolean, .. } => match &result[*src] {
                    Some(Known::Constant(value)) => {
                        let mut value = *value;
                        if *boolean {
                            value = u32::from(value != 0);
                        } else if f.values[*src].signed
                            && f.values[*src].size < 4
                            && value & (1 << (f.values[*src].size * 8 - 1)) != 0
                        {
                            value |= !mask(f.values[*src].size);
                        }
                        Some(Known::Constant(value & mask(f.values[dst].size)))
                    }
                    Some(Known::Address(..))
                        if !boolean && f.values[*src].size == f.values[dst].size =>
                    {
                        result[*src].clone()
                    }
                    _ => None,
                },
                // A constant array subscript can include a cast followed by
                // an element-size multiply. Keep the entire offset immediate
                // even when the frontend leaves these instructions intact.
                Inst::Binary { op, lhs, rhs, .. } if f.values[dst].size == 2 => {
                    match (&result[*lhs], &result[*rhs]) {
                        (Some(Known::Constant(a)), Some(Known::Constant(b))) => {
                            let value = match op {
                                Binary::Add => a.wrapping_add(*b),
                                Binary::Sub => a.wrapping_sub(*b),
                                Binary::Mul => a.wrapping_mul(*b),
                                _ => continue,
                            };
                            Some(Known::Constant(value & 0xffff))
                        }
                        (Some(Known::Address(name, offset)), Some(Known::Constant(b))) => {
                            let displacement = match op {
                                Binary::Add => offset.wrapping_add(*b as i16),
                                Binary::Sub => offset.wrapping_sub(*b as i16),
                                _ => continue,
                            };
                            Some(Known::Address(name.clone(), displacement))
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            if k.is_some() {
                result[dst] = k;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    result
}
fn frame(f: &Function, p: &Program, isolate_aggregates: bool) -> Result<Frame, String> {
    let known = known(f, p);
    let n = f.values.len();
    let mut result = Frame {
        known,
        values: vec![None; n],
        ..Frame::default()
    };
    for l in &f.locals {
        result.size = align(result.size, usize::from(l.alignment));
        result.locals.push(result.size);
        result.size += usize::from(l.size);
    }
    result.result = result.size;
    result.size += f.return_type.map_or(1, |ty| usize::from(ty.size));
    let temp_base = result.size;
    let edges = successors(f)?;
    let mut live = vec![BTreeSet::new(); f.instructions.len()];
    let mut changed = true;
    let mut rounds = 0;
    while changed {
        changed = false;
        rounds += 1;
        if rounds > f.instructions.len().saturating_add(1) {
            return Err(format!("{}: Z80 liveness budget exhausted", f.name));
        }
        for at in (0..f.instructions.len()).rev() {
            let mut next = BTreeSet::new();
            for &s in &edges[at] {
                next.extend(live[s].iter().copied());
            }
            if let Some(dst) = destination(&f.instructions[at]) {
                next.remove(&dst);
            }
            next.extend(uses(&f.instructions[at]));
            if next != live[at] {
                live[at] = next;
                changed = true;
            }
        }
    }
    let mut conflicts = vec![BTreeSet::new(); n];
    let mut connect = |values: &BTreeSet<usize>| {
        for &a in values {
            for &b in values {
                if a != b {
                    conflicts[a].insert(b);
                }
            }
        }
    };
    for (at, inst) in f.instructions.iter().enumerate() {
        connect(&live[at]);
        let mut next = BTreeSet::new();
        for &s in &edges[at] {
            next.extend(live[s].iter().copied());
        }
        next.extend(uses(inst));
        if let Some(dst) = destination(inst) {
            next.insert(dst);
        }
        connect(&next);
    }
    for escaped in escaped_values(f) {
        for other in 0..n {
            if escaped != other {
                conflicts[escaped].insert(other);
                conflicts[other].insert(escaped);
            }
        }
    }
    if isolate_aggregates {
        // Bulk snapshots acquire an address internally for LDIR, even when C
        // never takes their address. The machine pass correctly pins every
        // physical byte they occupy. Keeping unrelated scalar snapshots out
        // of those bytes lets their ordinary loads/stores be forwarded again.
        // Aggregate snapshots can still overlay one another when lifetimes do
        // not overlap. Actual address escapes retain the stronger rule above.
        let mut mentioned = BTreeSet::new();
        for inst in &f.instructions {
            mentioned.extend(destination(inst));
            mentioned.extend(uses(inst));
        }
        for aggregate in mentioned.iter().copied().filter(|&v| f.values[v].size > 4) {
            for scalar in mentioned.iter().copied().filter(|&v| f.values[v].size <= 4) {
                conflicts[aggregate].insert(scalar);
                conflicts[scalar].insert(aggregate);
            }
        }
    }
    let mut order: Vec<usize> = (0..n).filter(|&v| result.known[v].is_none()).collect();
    order.sort_by_key(|&v| {
        (
            std::cmp::Reverse(f.values[v].size),
            std::cmp::Reverse(conflicts[v].len()),
            v,
        )
    });
    let mut extent = 0;
    for v in order {
        let size = usize::from(f.values[v].size);
        let mut offset = 0;
        loop {
            let collision = conflicts[v]
                .iter()
                .filter_map(|&other| {
                    result.values[other]
                        .map(|at| (at - temp_base, usize::from(f.values[other].size)))
                })
                .any(|(at, width)| offset < at + width && at < offset + size);
            if !collision {
                break;
            }
            offset += 1;
        }
        result.values[v] = Some(temp_base + offset);
        extent = extent.max(offset + size);
    }
    result.size += extent;
    Ok(result)
}
pub(super) fn arena_alignment(program: &Program) -> usize {
    program
        .functions
        .iter()
        .flat_map(|f| &f.locals)
        .map(|l| usize::from(l.alignment))
        .max()
        .unwrap_or(1)
}
pub(super) fn call_order(program: &Program) -> Result<(Vec<Vec<usize>>, Vec<usize>), String> {
    let names: HashMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut graph = vec![vec![]; program.functions.len()];
    for (i, f) in program.functions.iter().enumerate() {
        for inst in &f.instructions {
            if let Inst::Call { function, .. } = inst {
                graph[i].push(*names.get(function.as_str()).ok_or("unknown Z80 callee")?);
            }
        }
    }
    fn visit(
        id: usize,
        graph: &[Vec<usize>],
        state: &mut [u8],
        order: &mut Vec<usize>,
    ) -> Result<(), String> {
        if state[id] == 1 {
            return Err("Z80 static ABI does not support recursion".into());
        }
        if state[id] == 2 {
            return Ok(());
        }
        state[id] = 1;
        for &to in &graph[id] {
            visit(to, graph, state, order)?;
        }
        state[id] = 2;
        order.push(id);
        Ok(())
    }
    let mut state = vec![0; graph.len()];
    let mut order = Vec::new();
    for i in 0..graph.len() {
        visit(i, &graph, &mut state, &mut order)?;
    }
    Ok((graph, order))
}

fn place_frames(frames: &mut [Frame], graph: &[Vec<usize>], order: &[usize]) {
    for frame in frames.iter_mut() {
        frame.base = 0;
    }
    for &id in order.iter().rev() {
        let end = frames[id].base + frames[id].size;
        for &callee in &graph[id] {
            frames[callee].base = frames[callee].base.max(end);
        }
    }
}

fn extent(frames: &[Frame]) -> usize {
    frames
        .iter()
        .map(|frame| frame.base + frame.size)
        .max()
        .unwrap_or(0)
}

/// Largest simultaneous frame footprint on a call path through each function.
/// A shared callee can have a different amount of space above it on each path.
/// Combine the deepest caller chain with the deepest chain below this function.
pub(super) fn frame_path_sizes(
    program: &Program,
    sizes: &BTreeMap<String, usize>,
) -> Result<Vec<usize>, String> {
    let (graph, order) = call_order(program)?;
    let mut frames = program
        .functions
        .iter()
        .map(|f| Frame {
            size: sizes[&f.name],
            ..Frame::default()
        })
        .collect::<Vec<_>>();
    place_frames(&mut frames, &graph, &order);
    let mut paths = vec![0; frames.len()];
    for id in order {
        let below = graph[id]
            .iter()
            .map(|&child| paths[child])
            .max()
            .unwrap_or(0);
        paths[id] = frames[id].size + below;
    }
    for (path, frame) in paths.iter_mut().zip(frames) {
        *path += frame.base;
    }
    Ok(paths)
}

fn allocate_frames(
    program: &Program,
    isolate_aggregates: bool,
    graph: &[Vec<usize>],
    order: &[usize],
) -> Result<Vec<Frame>, String> {
    let mut result = program
        .functions
        .iter()
        .map(|f| frame(f, program, isolate_aggregates))
        .collect::<Result<Vec<_>, _>>()?;
    for frame in &mut result {
        frame.size = align(frame.size, arena_alignment(program));
    }
    place_frames(&mut result, graph, order);
    Ok(result)
}

pub(super) fn frames(program: &Program) -> Result<Vec<Frame>, String> {
    let (graph, order) = call_order(program)?;
    allocate_frames(program, false, &graph, &order)
}

/// Separate compiler-owned bulk buffers from scalar snapshots only where the
/// existing activation arena has room. This is a layout/code-quality tradeoff,
/// never a request for more RAM. Try the complete partition first; otherwise
/// prioritize functions with the most scalar traffic currently overlapping a
/// bulk buffer and retain each candidate only if the full call-graph placement
/// still fits the original extent. Recompute descendant bases after every try.
pub(super) fn frames_with_aggregate_isolation(
    program: &Program,
    enabled: bool,
) -> Result<Vec<Frame>, String> {
    if !enabled {
        return frames(program);
    }
    let (graph, order) = call_order(program)?;
    let mut baseline = allocate_frames(program, false, &graph, &order)?;
    let budget = extent(&baseline);
    let mut candidates = allocate_frames(program, true, &graph, &order)?;
    if extent(&candidates) <= budget {
        return Ok(candidates);
    }
    let mut priority = Vec::new();
    for (id, (function, frame)) in program.functions.iter().zip(&baseline).enumerate() {
        let aggregate_bytes: BTreeSet<_> = function
            .values
            .iter()
            .enumerate()
            .filter(|(_, ty)| ty.size > 4)
            .filter_map(|(v, ty)| frame.values[v].map(|at| at..at + usize::from(ty.size)))
            .flatten()
            .collect();
        let traffic = function
            .instructions
            .iter()
            .flat_map(|inst| destination(inst).into_iter().chain(uses(inst)))
            .filter(|&v| {
                function.values[v].size <= 4
                    && frame.values[v].is_some_and(|at| {
                        (at..at + usize::from(function.values[v].size))
                            .any(|byte| aggregate_bytes.contains(&byte))
                    })
            })
            .count();
        if traffic != 0 {
            priority.push((std::cmp::Reverse(traffic), id));
        }
    }
    priority.sort_unstable();
    for (_, id) in priority {
        std::mem::swap(&mut baseline[id], &mut candidates[id]);
        place_frames(&mut baseline, &graph, &order);
        if extent(&baseline) > budget {
            std::mem::swap(&mut baseline[id], &mut candidates[id]);
            place_frames(&mut baseline, &graph, &order);
        }
    }
    debug_assert!(extent(&baseline) <= budget);
    Ok(baseline)
}

/// Include the external entry return address, every internal CALL and the
/// arithmetic helper's return address. No emitter instruction uses PUSH.
/// Reserve another sixteen bytes for the surrounding caller/interrupt system.
pub(super) fn stack_required(program: &Program) -> Result<usize, String> {
    let names: HashMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    fn visit(
        id: usize,
        p: &Program,
        names: &HashMap<&str, usize>,
        state: &mut [u8],
        depths: &mut [usize],
    ) -> Result<usize, String> {
        if state[id] == 1 {
            return Err("Z80 static ABI does not support recursion".into());
        }
        if state[id] == 2 {
            return Ok(depths[id]);
        }
        state[id] = 1;
        let mut children = 0;
        for inst in &p.functions[id].instructions {
            match inst {
                Inst::Call { function, .. } => {
                    children = children.max(visit(
                        *names.get(function.as_str()).ok_or("unknown Z80 callee")?,
                        p,
                        names,
                        state,
                        depths,
                    )?)
                }
                Inst::WideningMul { .. }
                | Inst::Binary {
                    op: Binary::Mul | Binary::Div | Binary::Mod,
                    ..
                } => children = children.max(1),
                _ => {}
            }
        }
        depths[id] = children + 1;
        state[id] = 2;
        Ok(depths[id])
    }
    let mut state = vec![0; program.functions.len()];
    let mut depths = vec![0; program.functions.len()];
    let mut deepest = 0;
    for id in 0..program.functions.len() {
        deepest = deepest.max(visit(id, program, &names, &mut state, &mut depths)?);
    }
    let bytes = deepest * 2 + 16;
    if bytes > 256 {
        return Err(format!("Z80 call chain needs {bytes} stack bytes including 16 bytes caller allowance; reserved stack is 256 bytes"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn function(name: &str, instructions: Vec<Inst>) -> Function {
        Function {
            name: name.into(),
            params: vec![],
            return_type: None,
            locals: vec![],
            values: vec![],
            instructions,
        }
    }

    #[test]
    fn frame_pressure_counts_both_sides_of_a_shared_callee() {
        let call = |name: &str| Inst::Call {
            dst: None,
            function: name.into(),
            args: vec![],
        };
        let p = Program {
            functions: vec![
                function("small", vec![call("shared"), Inst::Return(None)]),
                function("large", vec![call("shared"), Inst::Return(None)]),
                function("shared", vec![call("leaf"), Inst::Return(None)]),
                function("leaf", vec![Inst::Return(None)]),
                function("other", vec![Inst::Return(None)]),
            ],
            ..Program::default()
        };
        let sizes = p
            .functions
            .iter()
            .map(|f| f.name.clone())
            .zip([2, 8, 4, 1, 6])
            .collect();
        assert_eq!(frame_path_sizes(&p, &sizes).unwrap(), [7, 13, 13, 13, 6]);
    }

    #[test]
    fn sibling_frames_overlay_but_live_callers_do_not() {
        let call = |name: &str| Inst::Call {
            dst: None,
            function: name.into(),
            args: vec![],
        };
        let p = Program {
            functions: vec![
                function(
                    "root",
                    vec![call("left"), call("right"), Inst::Return(None)],
                ),
                function("left", vec![call("leaf"), Inst::Return(None)]),
                function("right", vec![Inst::Return(None)]),
                function("leaf", vec![Inst::Return(None)]),
            ],
            ..Program::default()
        };
        let f = frames(&p).unwrap();
        assert_eq!(f[1].base, f[2].base);
        assert!(f[1].base >= f[0].base + f[0].size);
        assert!(f[3].base >= f[1].base + f[1].size);
        assert_eq!(stack_required(&p).unwrap(), 22);
    }

    #[test]
    fn call_stack_limit_counts_entry_and_arithmetic_helper() {
        let chain = |length: usize| Program {
            functions: (0..length)
                .map(|id| {
                    function(
                        &format!("f{id}"),
                        if id + 1 < length {
                            vec![
                                Inst::Call {
                                    dst: None,
                                    function: format!("f{}", id + 1),
                                    args: vec![],
                                },
                                Inst::Return(None),
                            ]
                        } else {
                            vec![Inst::Return(None)]
                        },
                    )
                })
                .collect(),
            ..Program::default()
        };
        assert_eq!(stack_required(&chain(120)).unwrap(), 256);
        assert!(stack_required(&chain(121))
            .unwrap_err()
            .contains("258 stack bytes"));
        let mut p = chain(120);
        p.functions[119].instructions.insert(
            0,
            Inst::Binary {
                dst: 0,
                op: Binary::Mul,
                lhs: 1,
                rhs: 2,
            },
        );
        assert!(stack_required(&p).unwrap_err().contains("258 stack bytes"));
        p.functions[119].instructions = vec![
            Inst::Call {
                dst: None,
                function: "f0".into(),
                args: vec![],
            },
            Inst::Return(None),
        ];
        assert!(stack_required(&p).unwrap_err().contains("recursion"));
        assert!(frames(&p).err().unwrap().contains("recursion"));
    }

    #[test]
    fn alignment_is_preserved_when_frames_overlay() {
        let mut p = Program {
            functions: vec![
                function(
                    "root",
                    vec![
                        Inst::Call {
                            dst: None,
                            function: "leaf".into(),
                            args: vec![],
                        },
                        Inst::Return(None),
                    ],
                ),
                function("leaf", vec![Inst::Return(None)]),
            ],
            ..Program::default()
        };
        p.functions[0].locals.push(Local {
            name: "odd".into(),
            size: 3,
            alignment: 1,
            volatile: false,
        });
        p.functions[1].locals.push(Local {
            name: "aligned".into(),
            size: 3,
            alignment: 16,
            volatile: false,
        });
        let frames = frames(&p).unwrap();
        assert_eq!(arena_alignment(&p), 16);
        assert_eq!((frames[1].base + frames[1].locals[0]) % 16, 0);
    }

    #[test]
    fn fixed_element_offsets_wrap_in_a_word_and_require_immutable_operands() {
        let mut f = function(
            "offset",
            vec![
                Inst::Const {
                    dst: 0,
                    value: 0x8001,
                },
                Inst::Const { dst: 1, value: 4 },
                Inst::Binary {
                    dst: 2,
                    op: Binary::Mul,
                    lhs: 0,
                    rhs: 1,
                },
                Inst::Return(Some(2)),
            ],
        );
        f.values = vec![ValueType::WORD; 4];
        f.return_type = Some(ValueType::WORD);
        let program = Program::default();
        assert_eq!(known(&f, &program)[2], Some(Known::Constant(4)));
        f.instructions.insert(2, Inst::Const { dst: 0, value: 7 });
        assert_eq!(known(&f, &program)[2], None);
        f.instructions[2] = Inst::Address {
            dst: 3,
            address: Address::Value(1),
        };
        assert_eq!(known(&f, &program)[2], None);
        f.instructions[2] = Inst::Address {
            dst: 3,
            address: Address::Value(2),
        };
        assert_eq!(known(&f, &program)[2], None);
    }

    #[test]
    fn escaped_snapshots_cannot_rematerialize_or_share_storage() {
        let mut f = function(
            "f",
            vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Address {
                    dst: 1,
                    address: Address::Value(0),
                },
                Inst::Load {
                    dst: 2,
                    address: 1,
                    volatile: false,
                },
                Inst::Return(Some(2)),
            ],
        );
        f.values = vec![ValueType::WORD; 3];
        f.return_type = Some(ValueType::WORD);
        let p = Program {
            functions: vec![f],
            ..Program::default()
        };
        let f = frames(&p).unwrap();
        assert_eq!(f[0].known[0], None);
        assert_ne!(f[0].values[0], f[0].values[2]);
    }

    #[test]
    fn mutable_join_values_cannot_rematerialize() {
        let mut f = function(
            "f",
            vec![
                Inst::Const { dst: 0, value: 7 },
                Inst::Const { dst: 0, value: 9 },
                Inst::Return(Some(0)),
            ],
        );
        f.values = vec![ValueType::BYTE];
        f.return_type = Some(ValueType::BYTE);
        let p = Program {
            functions: vec![f],
            ..Program::default()
        };
        assert_eq!(frames(&p).unwrap()[0].known[0], None);
    }

    fn aggregate_fixture() -> Program {
        let mut f = function(
            "bulk",
            vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Global("g".into()),
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Store {
                    address: 0,
                    src: 1,
                    volatile: false,
                },
                Inst::Load {
                    dst: 2,
                    address: 0,
                    volatile: false,
                },
                Inst::Unary {
                    dst: 3,
                    op: Unary::Neg,
                    src: 2,
                },
                Inst::Return(Some(3)),
            ],
        );
        f.values = vec![
            ValueType::WORD,
            ValueType {
                size: 8,
                signed: false,
            },
            ValueType::BYTE,
            ValueType::BYTE,
        ];
        f.return_type = Some(ValueType::BYTE);
        Program {
            functions: vec![f],
            objects: vec![Object {
                placement: Default::default(),
                name: "g".into(),
                data: vec![0; 8],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            roots: vec!["bulk".into()],
        }
    }

    #[test]
    fn aggregate_isolation_uses_existing_arena_slack_and_preserves_the_ram_bound() {
        let mut p = aggregate_fixture();
        let tight = frames(&p).unwrap();
        let refused = frames_with_aggregate_isolation(&p, true).unwrap();
        assert_eq!(extent(&tight), extent(&refused));
        assert_eq!(tight[0].values, refused[0].values);
        let mut padding = function("other_root", vec![Inst::Return(None)]);
        padding.locals.push(Local {
            name: "large".into(),
            size: 64,
            alignment: 1,
            volatile: false,
        });
        p.functions.push(padding);
        let old = frames(&p).unwrap();
        let new = frames_with_aggregate_isolation(&p, true).unwrap();
        let aggregate = new[0].values[1].unwrap();
        for scalar in [2, 3] {
            let at = new[0].values[scalar].unwrap();
            assert!(at < aggregate || at >= aggregate + 8);
        }
        assert!(new[0].size > old[0].size);
        assert_eq!(extent(&new), extent(&old));
    }

    #[test]
    fn aggregate_isolation_rebases_callees_and_keeps_real_escaped_values_separate() {
        let mut p = aggregate_fixture();
        p.functions[0].values.push(ValueType::WORD);
        p.functions[0].instructions.insert(
            4,
            Inst::Address {
                dst: 4,
                address: Address::Value(2),
            },
        );
        p.functions[0].instructions.insert(
            5,
            Inst::Call {
                dst: None,
                function: "leaf".into(),
                args: vec![],
            },
        );
        p.functions.push(function("leaf", vec![Inst::Return(None)]));
        let mut padding = function("other_root", vec![Inst::Return(None)]);
        padding.locals.push(Local {
            name: "large".into(),
            size: 64,
            alignment: 1,
            volatile: false,
        });
        p.functions.push(padding);
        let old = frames(&p).unwrap();
        let new = frames_with_aggregate_isolation(&p, true).unwrap();
        assert!(new[1].base >= new[0].base + new[0].size);
        let escaped = new[0].values[2].unwrap();
        for (id, location) in new[0].values.iter().enumerate() {
            if id != 2 {
                if let Some(at) = location {
                    assert!(
                        !(escaped >= *at
                            && escaped < *at + usize::from(p.functions[0].values[id].size))
                    );
                }
            }
        }
        assert!(extent(&new) <= extent(&old));
    }
}
