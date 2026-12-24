//! Structural and control-flow checks for the memory-aware IR. Values are
//! mutable temporaries, not SSA: a join may assign the same destination on
//! several edges. Address-taken temporaries additionally behave as objects.
use super::ir::*;
use std::collections::{HashMap, HashSet, VecDeque};

pub(crate) fn destination(inst: &Inst) -> Option<ValueId> {
    match inst {
        Inst::Const { dst, .. }
        | Inst::Address { dst, .. }
        | Inst::Copy { dst, .. }
        | Inst::Cast { dst, .. }
        | Inst::Load { dst, .. }
        | Inst::FarLoad { dst, .. }
        | Inst::Unary { dst, .. }
        | Inst::Rotate { dst, .. }
        | Inst::Binary { dst, .. }
        | Inst::WideningMul { dst, .. }
        | Inst::BcdAdd { dst, .. } => Some(*dst),
        Inst::Call { dst, .. } => *dst,
        _ => None,
    }
}

pub(crate) fn uses(inst: &Inst) -> Vec<ValueId> {
    match inst {
        Inst::Copy { src, .. }
        | Inst::Cast { src, .. }
        | Inst::Unary { src, .. }
        | Inst::Rotate { src, .. } => vec![*src],
        Inst::Load { address, .. } => vec![*address],
        Inst::Store { address, src, .. } => vec![*address, *src],
        Inst::FarLoad { bank, offset, .. } => vec![*bank, *offset],
        Inst::FarStore { bank, offset, src } => vec![*bank, *offset, *src],
        Inst::Fill {
            address,
            value,
            count,
        } => vec![*address, *value, *count],
        Inst::Binary { lhs, rhs, .. }
        | Inst::WideningMul { lhs, rhs, .. }
        | Inst::BcdAdd { lhs, rhs, .. } => vec![*lhs, *rhs],
        Inst::Branch { condition, .. }
        | Inst::Contract { condition, .. }
        | Inst::Guard { condition, .. } => vec![*condition],
        Inst::Vram { args, .. } => args.to_vec(),
        Inst::Call { args, .. } => args.clone(),
        Inst::Return(Some(value)) | Inst::Refine { value, .. } => vec![*value],
        // Taking an address does not read the object's contents.
        _ => vec![],
    }
}

pub(crate) fn escaped_values(function: &Function) -> HashSet<ValueId> {
    function
        .instructions
        .iter()
        .filter_map(|inst| match inst {
            Inst::Address {
                address: Address::Value(value),
                ..
            } => Some(*value),
            _ => None,
        })
        .collect()
}

/// (Definitions, uses) of each private value. An exposed address excludes
/// the slot from every exact positive count, including multi-way definitions.
pub(super) fn private_value_counts(function: &Function) -> Vec<(usize, usize)> {
    count_private_values(function, &function.instructions)
}

/// Instruction selection can disregard range metadata. IR rewrites still
/// need to account for references in Refine, including ones they might move.
pub(super) fn emitted_value_counts(function: &Function) -> Vec<(usize, usize)> {
    count_private_values(
        function,
        function
            .instructions
            .iter()
            .filter(|i| !matches!(i, Inst::Refine { .. })),
    )
}

fn count_private_values<'a>(
    function: &Function,
    instructions: impl IntoIterator<Item = &'a Inst>,
) -> Vec<(usize, usize)> {
    let mut counts = vec![(0usize, 0usize); function.values.len()];
    for inst in instructions {
        if let Some(v) = destination(inst) {
            counts[v].0 += 1;
        }
        for v in uses(inst) {
            counts[v].1 += 1;
        }
    }
    for v in escaped_values(function) {
        counts[v] = (0, 0);
    }
    counts
}

/// Values with exactly one definition, one use, and no exposed address.
/// Clients folding expression trees must additionally check that the
/// definition and its use both belong to the region being replaced.
pub(crate) fn single_use_values(function: &Function) -> Vec<bool> {
    private_value_counts(function)
        .into_iter()
        .map(|count| count == (1, 1))
        .collect()
}

pub(crate) fn successors(function: &Function) -> Result<Vec<Vec<usize>>, String> {
    let mut labels = HashMap::new();
    for (index, inst) in function.instructions.iter().enumerate() {
        if let Inst::Label(label) = inst {
            if labels.insert(*label, index).is_some() {
                return Err(format!("{}: duplicate label {label}", function.name));
            }
        }
    }
    let target = |label: &Label| {
        labels
            .get(label)
            .copied()
            .ok_or_else(|| format!("{}: unknown label {label}", function.name))
    };
    function
        .instructions
        .iter()
        .enumerate()
        .map(|(index, inst)| {
            Ok(match inst {
                Inst::Jump(label) => vec![target(label)?],
                Inst::Branch { yes, no, .. } => vec![target(yes)?, target(no)?],
                Inst::Return(_) | Inst::Trap { .. } => vec![],
                _ if index + 1 < function.instructions.len() => vec![index + 1],
                _ => vec![],
            })
        })
        .collect()
}

pub(crate) fn reachable_indices(edges: &[Vec<usize>]) -> Vec<bool> {
    let mut seen = vec![false; edges.len()];
    let mut pending = VecDeque::new();
    if !edges.is_empty() {
        pending.push_back(0);
    }
    while let Some(index) = pending.pop_front() {
        if seen[index] {
            continue;
        }
        seen[index] = true;
        pending.extend(edges[index].iter().copied());
    }
    seen
}

fn valid_type(ty: ValueType) -> bool {
    ty.size != 0 && (!ty.signed || matches!(ty.size, 1 | 2 | 4))
}
fn scalar(ty: ValueType) -> bool {
    matches!(ty.size, 1 | 2 | 4)
}
fn alignment(value: u8) -> bool {
    value != 0 && value.is_power_of_two()
}

pub fn verify(program: &Program) -> Result<(), String> {
    let mut symbols = HashSet::new();
    for name in program
        .objects
        .iter()
        .map(|o| &o.name)
        .chain(program.functions.iter().map(|f| &f.name))
    {
        if name.is_empty() || !symbols.insert(name.as_str()) {
            return Err(format!("duplicate or empty symbol: {name}"));
        }
    }
    let functions: HashMap<_, _> = program
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f))
        .collect();
    for root in &program.roots {
        if !functions.contains_key(root.as_str()) {
            return Err(format!("unknown root function {root}"));
        }
    }
    for object in &program.objects {
        object.validate_placement()?;
        if object.data.is_empty()
            || object.data.len() > usize::from(u16::MAX)
            || !alignment(object.alignment)
        {
            return Err(format!("{}: invalid object size/alignment", object.name));
        }
        let mut bytes = HashSet::new();
        for relocation in &object.relocations {
            let offset = usize::from(relocation.offset);
            if offset + 2 > object.data.len() || !symbols.contains(relocation.symbol.as_str()) {
                return Err(format!(
                    "{}: invalid 16-bit relocation at {offset} to {}",
                    object.name, relocation.symbol
                ));
            }
            if !bytes.insert(offset) || !bytes.insert(offset + 1) {
                return Err(format!("{}: overlapping relocations", object.name));
            }
        }
    }
    for function in &program.functions {
        let fail = |message: String| format!("{}: {message}", function.name);
        if function.return_type.is_some_and(|ty| !valid_type(ty))
            || function.values.iter().any(|ty| !valid_type(*ty))
        {
            return Err(fail("invalid value or result type".into()));
        }
        if function
            .locals
            .iter()
            .any(|local| local.size == 0 || !alignment(local.alignment))
        {
            return Err(fail("invalid local size/alignment".into()));
        }
        let mut params = HashSet::new();
        for param in &function.params {
            if *param >= function.locals.len() || !params.insert(*param) {
                return Err(fail(format!("invalid/duplicate parameter local {param}")));
            }
        }
        for (index, inst) in function.instructions.iter().enumerate() {
            let error = |text: &str| fail(format!("instruction {index}: {text}"));
            for value in destination(inst).into_iter().chain(uses(inst)) {
                if value >= function.values.len() {
                    return Err(error("value index out of bounds"));
                }
            }
            let ty = |value: ValueId| function.values[value];
            match inst {
                Inst::Const { dst, value } if !scalar(ty(*dst)) && *value != 0 => {
                    return Err(error("aggregate constants must be zero fills"))
                }
                Inst::Address { dst, address } => {
                    if ty(*dst) != ValueType::WORD {
                        return Err(error("addresses must be unsigned 16-bit values"));
                    }
                    match address {
                        Address::Global(name) if !symbols.contains(name.as_str()) => {
                            return Err(error("unknown address symbol"))
                        }
                        Address::Local(local) if *local >= function.locals.len() => {
                            return Err(error("local address index out of bounds"))
                        }
                        Address::Value(value) if *value >= function.values.len() => {
                            return Err(error("temporary address index out of bounds"))
                        }
                        _ => {}
                    }
                }
                Inst::Copy { dst, src } if ty(*dst).size != ty(*src).size => {
                    return Err(error("copy sizes differ"))
                }
                Inst::Cast { dst, src, .. } if !scalar(ty(*dst)) || !scalar(ty(*src)) => {
                    return Err(error("cast requires scalar values"))
                }
                Inst::Load { address, .. } | Inst::Store { address, .. }
                    if ty(*address) != ValueType::WORD =>
                {
                    return Err(error("memory address must be unsigned 16-bit"))
                }
                Inst::FarLoad {
                    bank,
                    offset,
                    dst: byte,
                }
                | Inst::FarStore {
                    bank,
                    offset,
                    src: byte,
                } => {
                    if ty(*bank) != ValueType::BYTE
                        || ty(*offset) != ValueType::WORD
                        || ty(*byte) != ValueType::BYTE
                    {
                        return Err(error(
                            "far memory requires an unsigned byte bank, word offset and byte value",
                        ));
                    }
                }
                Inst::Vram { args, fill } => {
                    let byte = ValueType::BYTE;
                    let word = ValueType::WORD;
                    if args.map(ty) != [byte, word, if *fill { byte } else { word }, byte] {
                        return Err(error("incorrect video transfer operand widths"));
                    }
                }
                Inst::Fill {
                    address,
                    value,
                    count,
                } => {
                    if ty(*address) != ValueType::WORD
                        || ty(*count) != ValueType::WORD
                        || ty(*value) != ValueType::BYTE
                    {
                        return Err(error("fill requires a word address/count and byte value"));
                    }
                }
                Inst::Unary { dst, op, src } => {
                    if !scalar(ty(*dst))
                        || !scalar(ty(*src))
                        || (*op != Unary::LogicalNot && ty(*dst) != ty(*src))
                    {
                        return Err(error("invalid unary operand/result types"));
                    }
                }
                Inst::Binary { dst, op, lhs, rhs } => {
                    let compare = matches!(
                        op,
                        Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge
                    );
                    let shift = matches!(op, Binary::Shl | Binary::Shr);
                    if !scalar(ty(*dst))
                        || !scalar(ty(*lhs))
                        || !scalar(ty(*rhs))
                        || (!shift && ty(*lhs) != ty(*rhs))
                        || (!compare && ty(*dst) != ty(*lhs))
                    {
                        return Err(error("invalid binary operand/result types"));
                    }
                }
                Inst::Rotate { dst, src, left } => {
                    if !scalar(ty(*src))
                        || ty(*src).signed
                        || ty(*dst) != ty(*src)
                        || *left == 0
                        || u16::from(*left) >= ty(*src).size * 8
                    {
                        return Err(error("rotate requires equal unsigned scalar types and a nonzero count below their bit width"));
                    }
                }
                Inst::WideningMul { dst, lhs, rhs } => {
                    if ty(*dst) != ValueType::WORD
                        || ty(*lhs) != ValueType::BYTE
                        || ty(*rhs) != ValueType::BYTE
                    {
                        return Err(error(
                            "widening multiply requires unsigned byte inputs and word result",
                        ));
                    }
                }
                Inst::BcdAdd {
                    dst,
                    lhs,
                    rhs,
                    bytes,
                } => {
                    let storage = match bytes {
                        1 | 2 => u16::from(*bytes),
                        3 | 4 => 4,
                        _ => return Err(error("BCD width must be one through four bytes")),
                    };
                    let expected = ValueType {
                        size: storage,
                        signed: false,
                    };
                    if ty(*dst) != expected || ty(*lhs) != expected || ty(*rhs) != expected {
                        return Err(error(
                            "BCD operands/result must have the selected unsigned storage width",
                        ));
                    }
                }
                Inst::Refine { value, lo, hi } => {
                    let ty = ty(*value);
                    let (min, max) = super::range::limits(ty);
                    if !scalar(ty) || *lo < min || *hi > max || lo > hi {
                        return Err(error("invalid scalar refinement"));
                    }
                }
                Inst::Branch { condition, .. }
                | Inst::Contract { condition, .. }
                | Inst::Guard { condition, .. }
                    if !scalar(ty(*condition)) =>
                {
                    return Err(error("branch or contract condition must be scalar"))
                }
                Inst::Contract { site, .. } | Inst::Guard { site, .. } | Inst::Trap { site }
                    if *site > u32::from(u16::MAX) =>
                {
                    return Err(error("contract site exceeds 16-bit diagnostic range"))
                }
                Inst::Call {
                    dst,
                    function: callee,
                    args,
                } => {
                    let called = functions
                        .get(callee.as_str())
                        .ok_or_else(|| error("unknown called function"))?;
                    if args.len() != called.params.len() {
                        return Err(error("call argument count differs"));
                    }
                    for (arg, local) in args.iter().zip(&called.params) {
                        let Some(local) = called.locals.get(*local) else {
                            return Err(error("callee parameter local out of bounds"));
                        };
                        if ty(*arg).size != local.size {
                            return Err(error("call argument size differs"));
                        }
                    }
                    if let Some(dst) = dst {
                        if called.return_type != Some(ty(*dst)) {
                            return Err(error("call result type differs"));
                        }
                    }
                }
                Inst::Return(value) if value.map(ty) != function.return_type => {
                    return Err(error("return type differs"))
                }
                _ => {}
            }
        }
        let edges = successors(function)?;
        let reached = reachable_indices(&edges);
        if function.instructions.is_empty() {
            return Err(fail("empty function body".into()));
        }
        for (index, inst) in function.instructions.iter().enumerate() {
            if reached[index]
                && edges[index].is_empty()
                && !matches!(inst, Inst::Return(_) | Inst::Trap { .. })
            {
                return Err(fail(format!(
                    "reachable fallthrough at instruction {index}"
                )));
            }
        }
        definite_assignment(function, &edges, &reached)?;
    }
    Ok(())
}

/// Direct definitions that reach an instruction on every path from entry.
/// Address-taken values are *not* seeded here. Verifying reads of those
/// values and proving the availability of a particular definition are
/// different questions.
#[derive(Default)]
pub(crate) struct DefinedValues {
    words: usize,
    before: Vec<u64>,
}

impl DefinedValues {
    pub(crate) fn analyze(function: &Function) -> Self {
        let Ok(edges) = successors(function) else {
            return Self::default();
        };
        Self::with_graph(function, &edges, &reachable_indices(&edges))
    }

    fn with_graph(function: &Function, edges: &[Vec<usize>], reached: &[bool]) -> Self {
        let words = function.values.len().div_ceil(64);
        if words == 0 || edges.is_empty() {
            return Self::default();
        }
        // Start at top everywhere except entry and unreachable instructions.
        // As facts can only be lost, pushing intersections across edges is
        // equivalent to rebuilding each join from its predecessors.
        let mut before = vec![u64::MAX; words * edges.len()];
        for (at, row) in before.chunks_exact_mut(words).enumerate() {
            if at == 0 || !reached[at] {
                row.fill(0);
            }
        }
        let mut outgoing = vec![0; words];
        loop {
            let mut changed = false;
            for (at, next) in edges.iter().enumerate() {
                if !reached[at] || next.is_empty() {
                    continue;
                }
                outgoing.copy_from_slice(&before[at * words..][..words]);
                if let Some(value) = destination(&function.instructions[at]) {
                    outgoing[value / 64] |= 1 << (value % 64);
                }
                for &to in next {
                    let incoming = &mut before[to * words..][..words];
                    for (word, &mask) in incoming.iter_mut().zip(&outgoing) {
                        let old = *word;
                        *word &= mask;
                        changed |= *word != old;
                    }
                }
            }
            if !changed {
                return Self { words, before };
            }
        }
    }

    pub(crate) fn contains(&self, at: usize, value: ValueId) -> bool {
        self.words != 0 && self.before[at * self.words + value / 64] & (1 << (value % 64)) != 0
    }
}

fn definite_assignment(
    function: &Function,
    edges: &[Vec<usize>],
    reached: &[bool],
) -> Result<(), String> {
    let defined = DefinedValues::with_graph(function, edges, reached);
    // A memory write can initialize an escaped temporary. Checking the
    // coverage of such writes is the frontend's responsibility.
    let escaped = escaped_values(function);
    for (index, inst) in function.instructions.iter().enumerate() {
        if reached[index] {
            for value in uses(inst) {
                if !defined.contains(index, value) && !escaped.contains(&value) {
                    return Err(format!("{}: instruction {index} reads temporary {value} before definition on every path", function.name));
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn program(instructions: Vec<Inst>) -> Program {
        Program {
            functions: vec![Function {
                name: "f".into(),
                params: vec![],
                return_type: Some(ValueType::BYTE),
                locals: vec![],
                values: vec![ValueType::BYTE; 3],
                instructions,
            }],
            roots: vec!["f".into()],
            ..Program::default()
        }
    }
    #[test]
    fn mutable_join_is_valid_but_missing_edge_definition_is_not() {
        let mut p = program(vec![
            Inst::Const { dst: 0, value: 1 },
            Inst::Branch {
                condition: 0,
                yes: 1,
                no: 2,
            },
            Inst::Label(1),
            Inst::Const { dst: 1, value: 4 },
            Inst::Jump(3),
            Inst::Label(2),
            Inst::Const { dst: 1, value: 9 },
            Inst::Label(3),
            Inst::Return(Some(1)),
        ]);
        assert!(verify(&p).is_ok());
        p.functions[0].instructions.remove(6);
        assert!(verify(&p).unwrap_err().contains("before definition"));
    }
    #[test]
    fn definitions_cross_words_and_backedges_but_not_the_first_iteration() {
        let mut p = program(vec![
            Inst::Const { dst: 63, value: 1 },
            Inst::Jump(2),
            Inst::Label(1),
            Inst::Copy { dst: 128, src: 64 },
            Inst::Return(Some(128)),
            Inst::Label(2),
            Inst::Copy { dst: 64, src: 63 },
            Inst::Branch {
                condition: 63,
                yes: 1,
                no: 2,
            },
            Inst::Jump(1), // unreachable predecessor cannot kill 64
        ]);
        p.functions[0].values.resize(129, ValueType::BYTE);
        verify(&p).unwrap();
        let defined = DefinedValues::analyze(&p.functions[0]);
        assert!(defined.contains(3, 64));
        assert!(!defined.contains(3, 128));
        assert!(defined.contains(5, 63));
        assert!(!defined.contains(5, 64));
        assert!(!defined.contains(8, 63));
        p.functions[0].instructions[6] = Inst::Copy { dst: 64, src: 64 };
        assert!(verify(&p).unwrap_err().contains("before definition"));
    }

    #[test]
    fn empty_value_domain_and_invalid_edges_supply_no_definitions() {
        let mut p = program(vec![Inst::Return(None)]);
        p.functions[0].return_type = None;
        p.functions[0].values.clear();
        verify(&p).unwrap();
        assert!(!DefinedValues::analyze(&p.functions[0]).contains(0, 0));
        p.functions[0].values.push(ValueType::BYTE);
        p.functions[0].instructions = vec![Inst::Jump(99)];
        assert!(!DefinedValues::analyze(&p.functions[0]).contains(0, 0));
    }

    #[test]
    fn bad_width_label_and_pointer_are_errors() {
        let mut p = program(vec![
            Inst::Const { dst: 0, value: 1 },
            Inst::Copy { dst: 1, src: 0 },
            Inst::Return(Some(0)),
        ]);
        p.functions[0].values[1] = ValueType::WORD;
        assert!(verify(&p).unwrap_err().contains("copy sizes"));
        p.functions[0].instructions = vec![Inst::Jump(99)];
        assert!(verify(&p).unwrap_err().contains("unknown label"));
        p.functions[0].instructions = vec![
            Inst::Const { dst: 0, value: 0 },
            Inst::Load {
                dst: 2,
                address: 0,
                volatile: false,
            },
            Inst::Return(Some(2)),
        ];
        assert!(verify(&p).unwrap_err().contains("unsigned 16-bit"));
    }
    #[test]
    fn address_of_uninitialized_storage_does_not_read_it() {
        let mut p = program(vec![
            Inst::Address {
                dst: 1,
                address: Address::Value(0),
            },
            Inst::Const { dst: 2, value: 7 },
            Inst::Store {
                address: 1,
                src: 2,
                volatile: false,
            },
            Inst::Return(Some(0)),
        ]);
        p.functions[0].values[1] = ValueType::WORD;
        assert!(verify(&p).is_ok());
        assert!(!DefinedValues::analyze(&p.functions[0]).contains(3, 0));
    }
    #[test]
    fn zero_aggregate_and_relocation_boundaries() {
        let mut p = program(vec![
            Inst::Const { dst: 0, value: 0 },
            Inst::Return(Some(0)),
        ]);
        p.functions[0].values[0] = ValueType {
            size: 7,
            signed: false,
        };
        p.functions[0].return_type = Some(p.functions[0].values[0]);
        p.objects.push(Object {
            placement: Default::default(),
            name: "ptr".into(),
            data: vec![0, 0],
            relocations: vec![Relocation {
                offset: 0,
                symbol: "f".into(),
                addend: 0,
            }],
            read_only: true,
            alignment: 1,
        });
        assert!(verify(&p).is_ok());
        p.objects[0].relocations[0].offset = 1;
        assert!(verify(&p).unwrap_err().contains("relocation"));
    }

    #[test]
    fn widening_multiply_requires_exact_byte_to_word_types() {
        let mut p = program(vec![
            Inst::Const { dst: 0, value: 255 },
            Inst::Const { dst: 1, value: 255 },
            Inst::WideningMul {
                dst: 2,
                lhs: 0,
                rhs: 1,
            },
            Inst::Return(Some(2)),
        ]);
        p.functions[0].values[2] = ValueType::WORD;
        p.functions[0].return_type = Some(ValueType::WORD);
        verify(&p).unwrap();
        for (id, ty) in [
            (0, ValueType::WORD),
            (
                1,
                ValueType {
                    size: 1,
                    signed: true,
                },
            ),
            (2, ValueType::BYTE),
            (
                2,
                ValueType {
                    size: 2,
                    signed: true,
                },
            ),
        ] {
            let mut bad = p.clone();
            bad.functions[0].values[id] = ty;
            assert!(verify(&bad).unwrap_err().contains("widening multiply"));
        }
        p.functions[0].instructions.remove(0);
        assert!(verify(&p).unwrap_err().contains("before definition"));
    }
}
