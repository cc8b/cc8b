//! Competing register plans for a deliberately small class of counted CFGs.
//! Recognition follows typed values, mutable-local snapshots and ordered memory
//! events; source names, block numbers and parameter order are irrelevant.
use super::*;
use crate::cfg::{Body, CompareOp, Inst, Terminator};
use std::collections::BTreeSet;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Atom {
    Constant(u16),
    Parameter(usize, Type),
    Local(usize, Type),
}
impl Atom {
    fn maximum(self) -> u16 {
        match self {
            Self::Constant(value) => value,
            Self::Parameter(_, ty) | Self::Local(_, ty) => ty.mask(),
        }
    }
}
#[derive(Clone)]
struct Value {
    ty: Type,
    expression: Rc<Expression>,
}
enum Expression {
    Atom(Atom),
    Cast(Value),
    Add(Value, Value),
    ArrayByte(usize),
}
fn atom(value: &Value) -> Option<Atom> {
    let mut value = value;
    let mut mask = u16::MAX;
    for _ in 0..64 {
        mask &= value.ty.mask();
        match value.expression.as_ref() {
            Expression::Atom(Atom::Constant(number)) => return Some(Atom::Constant(number & mask)),
            Expression::Atom(atom) => return (atom.maximum() <= mask).then_some(*atom),
            Expression::Cast(source) => value = source,
            _ => return None,
        }
    }
    None
}
fn byte_read(value: &Value) -> Option<usize> {
    let mut value = value;
    for _ in 0..64 {
        match value.expression.as_ref() {
            Expression::ArrayByte(event) => return Some(*event),
            Expression::Cast(source) => value = source,
            _ => return None,
        }
    }
    None
}
fn add(value: &Value, preserve_word: bool) -> Option<(&Value, &Value)> {
    let mut value = value;
    for _ in 0..64 {
        if preserve_word && width(value.ty) != 2 {
            return None;
        }
        match value.expression.as_ref() {
            Expression::Add(left, right) => return Some((left, right)),
            Expression::Cast(source) => value = source,
            _ => return None,
        }
    }
    None
}
fn plain(ty: Type, atom: Atom) -> Value {
    Value {
        ty,
        expression: Rc::new(Expression::Atom(atom)),
    }
}

enum Event {
    Read(String, Value),
    Write(String, Value, Value),
    Local(usize, Value),
}
struct Symbols {
    values: Vec<Option<Value>>,
    locals: Vec<Option<Value>>,
    events: Vec<Event>,
}
impl Symbols {
    fn get(&self, value: ValueId) -> Option<Value> {
        self.values.get(value)?.clone()
    }
    fn run(&mut self, instruction: &Inst, memory: bool) -> Option<()> {
        match instruction {
            Inst::Value(value) => {
                let expression = match value.kind {
                    InstKind::Param(index) => Expression::Atom(Atom::Parameter(index, value.ty)),
                    InstKind::Const(number) => {
                        Expression::Atom(Atom::Constant(number & value.ty.mask()))
                    }
                    InstKind::Cast(source) => Expression::Cast(self.get(source)?),
                    InstKind::Binary {
                        op: BinOp::Add,
                        lhs,
                        rhs,
                    } if memory => Expression::Add(self.get(lhs)?, self.get(rhs)?),
                    _ => return None,
                };
                self.values[value.dest] = Some(Value {
                    ty: value.ty,
                    expression: Rc::new(expression),
                });
            }
            Inst::Load { dest, local, .. } => {
                self.values[*dest] = Some(self.locals[*local].clone()?)
            }
            Inst::Store { local, value, .. } => {
                let value = self.get(*value)?;
                self.locals[*local] = Some(value.clone());
                self.events.push(Event::Local(*local, value));
            }
            Inst::ArrayLoad {
                dest,
                array,
                index,
                element_type: Type::U8,
                ..
            } if memory => {
                let index = self.get(*index)?;
                let event = self.events.len();
                self.events.push(Event::Read(array.clone(), index));
                self.values[*dest] = Some(Value {
                    ty: Type::U8,
                    expression: Rc::new(Expression::ArrayByte(event)),
                });
            }
            Inst::ArrayStore {
                array,
                index,
                value,
                element_type: Type::U8,
                ..
            } if memory => {
                self.events.push(Event::Write(
                    array.clone(),
                    self.get(*index)?,
                    self.get(*value)?,
                ));
            }
            _ => return None,
        }
        Some(())
    }
}

enum Kernel {
    Fill {
        destination: String,
        value: Atom,
    },
    Copy {
        destination: String,
        source: String,
    },
    Sum {
        source: Option<String>,
    },
    /// A full-width, loop-invariant item. This is distinct from index/table
    /// sums so the earlier candidate family and its indices remain unchanged.
    InvariantSum {
        increment: Atom,
    },
}
struct Counted {
    bound: Atom,
    kernel: Kernel,
}

fn recognize(function: &Function, body: &Body, arrays: &arrays::ArrayMap) -> Option<Counted> {
    if body.blocks.len() != 4
        || body.value_types.len() > 512
        || !matches!(function.return_type, Type::U16 | Type::I16)
    {
        return None;
    }
    let entry = body.entry;
    let Terminator::Jump(header) = body.blocks[entry].terminator else {
        return None;
    };
    let Terminator::Branch {
        condition,
        then_block: work,
        else_block: exit,
    } = body.blocks[header].terminator
    else {
        return None;
    };
    if BTreeSet::from([entry, header, work, exit]).len() != 4
        || body.blocks[work].terminator != Terminator::Jump(header)
    {
        return None;
    }
    let Terminator::Return(returned) = body.blocks[exit].terminator else {
        return None;
    };
    let writes: BTreeSet<_> = body.blocks[work]
        .instructions
        .iter()
        .filter_map(|inst| match inst {
            Inst::Store { local, .. } => Some(*local),
            _ => None,
        })
        .collect();
    let mut symbols = Symbols {
        values: vec![None; body.value_types.len()],
        locals: vec![None; body.locals.len()],
        events: vec![],
    };
    for instruction in &body.blocks[entry].instructions {
        symbols.run(instruction, false)?;
    }
    let initialized = symbols.locals.clone();
    for &local in &writes {
        let ty = body.locals[local].ty;
        symbols.locals[local] = Some(plain(ty, Atom::Local(local, ty)));
    }
    symbols.events.clear();
    let mut comparison = None;
    for instruction in &body.blocks[header].instructions {
        if let Inst::Compare {
            dest, op, lhs, rhs, ..
        } = instruction
        {
            if comparison.is_some() || *dest != condition {
                return None;
            }
            comparison = Some((*op, symbols.get(*lhs)?, symbols.get(*rhs)?));
        } else {
            symbols.run(instruction, false)?;
        }
    }
    if !symbols.events.is_empty() {
        return None;
    }
    let (op, mut left, mut right) = comparison?;
    if op == CompareOp::Gt {
        std::mem::swap(&mut left, &mut right);
    } else if op != CompareOp::Lt {
        return None;
    }
    let Atom::Local(counter, Type::U8) = atom(&left)? else {
        return None;
    };
    let bound = atom(&right)?;
    if !matches!(
        bound,
        Atom::Parameter(_, Type::U8) | Atom::Constant(0..=255)
    ) || atom(initialized[counter].as_ref()?) != Some(Atom::Constant(0))
    {
        return None;
    }
    for instruction in &body.blocks[work].instructions {
        symbols.run(instruction, true)?;
    }
    let Event::Local(updated, increment) = symbols.events.last()? else {
        return None;
    };
    let (a, b) = add(increment, false)?;
    let index = Atom::Local(counter, Type::U8);
    if *updated != counter
        || !((atom(a) == Some(index) && atom(b) == Some(Atom::Constant(1)))
            || (atom(b) == Some(index) && atom(a) == Some(Atom::Constant(1))))
    {
        return None;
    }
    let events = &symbols.events[..symbols.events.len() - 1];
    let is_index = |value: &Value| atom(value) == Some(index);
    let mut accumulator = None;
    let kernel = match events {
        [Event::Write(destination, at, value)] if is_index(at) => {
            let value = atom(value)?;
            if !matches!(
                value,
                Atom::Parameter(_, Type::U8) | Atom::Constant(0..=255)
            ) {
                return None;
            }
            Kernel::Fill {
                destination: destination.clone(),
                value,
            }
        }
        [Event::Read(source, from), Event::Write(destination, to, value)]
            if is_index(from) && is_index(to) && byte_read(value) == Some(0) =>
        {
            Kernel::Copy {
                destination: destination.clone(),
                source: source.clone(),
            }
        }
        [Event::Local(local, value)] | [Event::Read(_, _), Event::Local(local, value)] => {
            if *local == counter
                || body.locals[*local].ty != Type::U16
                || atom(initialized[*local].as_ref()?) != Some(Atom::Constant(0))
            {
                return None;
            }
            let (a, b) = add(value, true)?;
            let sum = Atom::Local(*local, Type::U16);
            let item = if atom(a) == Some(sum) {
                b
            } else if atom(b) == Some(sum) {
                a
            } else {
                return None;
            };
            let kernel = match events {
                [Event::Local(_, _)] if is_index(item) => Kernel::Sum { source: None },
                [Event::Local(_, _)] => {
                    let increment = atom(item)?;
                    if !matches!(
                        increment,
                        Atom::Constant(_) | Atom::Parameter(_, Type::U8 | Type::U16 | Type::I16)
                    ) {
                        return None;
                    }
                    Kernel::InvariantSum { increment }
                }
                [Event::Read(source, at), Event::Local(_, _)]
                    if is_index(at) && byte_read(item) == Some(0) =>
                {
                    Kernel::Sum {
                        source: Some(source.clone()),
                    }
                }
                _ => return None,
            };
            accumulator = Some(*local);
            kernel
        }
        _ => return None,
    };
    let array = |name: &str, write: bool| -> Option<()> {
        let array = arrays.get(name)?;
        (array.element_type == Type::U8 && (!write || !array.read_only)).then_some(())
    };
    match &kernel {
        Kernel::Fill { destination, .. } => array(destination, true)?,
        Kernel::Copy {
            destination,
            source,
        } => {
            array(source, false)?;
            array(destination, true)?;
        }
        Kernel::Sum {
            source: Some(source),
        } => array(source, false)?,
        Kernel::Sum { source: None } | Kernel::InvariantSum { .. } => {}
    }
    // The false header edge is reached with counter == bound; the byte bound
    // is at most255, so the loop never wraps the counter before this exit.
    symbols.locals[counter] = Some(plain(Type::U8, bound));
    if let Some(local) = accumulator {
        symbols.locals[local] = Some(plain(Type::U16, Atom::Local(local, Type::U16)));
    }
    symbols.events.clear();
    for instruction in &body.blocks[exit].instructions {
        symbols.run(instruction, false)?;
    }
    if !symbols.events.is_empty() {
        return None;
    }
    let actual = atom(&symbols.get(returned)?)?;
    let expected = accumulator.map_or(bound, |local| Atom::Local(local, Type::U16));
    if actual != expected && !(accumulator.is_none() && actual == index) {
        return None;
    }
    Some(Counted { bound, kernel })
}

fn operand(function: &Function, atom: Atom) -> Operand {
    operand_byte(function, atom, 0)
}

/// The original parameter signature determines addresses, including preceding
/// unused word arguments. A byte item extends with zero rather than reading the
/// next parameter as its high byte. Signed word items retain their two's-
/// complement bits in the recognized unsigned 16-bit accumulation.
fn operand_byte(function: &Function, atom: Atom, byte: usize) -> Operand {
    match atom {
        Atom::Constant(value) => Operand::Immediate((value >> (byte * 8)) as u8),
        Atom::Parameter(_, ty) if byte >= width(ty) => Operand::Immediate(0),
        Atom::Parameter(index, _) => Operand::ZeroPage(
            ARG_BASE
                + function.params[..index]
                    .iter()
                    .map(|p| width(p.ty) as u8)
                    .sum::<u8>()
                + byte as u8,
        ),
        _ => unreachable!("recognition requires immutable direct operands"),
    }
}
fn emit(plan: &mut selection::Plan, opcode: Opcode, operand: Operand) {
    plan.nodes
        .push(Node::Instruction(MachineInstruction { opcode, operand }));
}
fn implied(plan: &mut selection::Plan, opcode: Opcode) {
    emit(plan, opcode, Operand::Implied);
}
fn label(plan: &mut selection::Plan, label: &str) {
    plan.nodes.push(Node::Label(label.into()));
}
fn plan(
    function: &Function,
    counted: &Counted,
    arrays: &arrays::ArrayMap,
    high_in_x: bool,
) -> selection::Plan {
    let sum = matches!(counted.kernel, Kernel::Sum { .. });
    let mut plan = selection::Plan {
        nodes: vec![],
        scratch: if sum {
            if high_in_x {
                1
            } else {
                2
            }
        } else {
            0
        },
        name: match (&counted.kernel, high_in_x) {
            (Kernel::Fill { .. }, _) => "counted-byte-fill",
            (Kernel::Copy { .. }, _) => "counted-byte-copy",
            (Kernel::Sum { source: None }, false) => "counted-index-sum",
            (Kernel::Sum { source: Some(_) }, false) => "counted-byte-sum",
            (Kernel::Sum { source: None }, true) => "counted-index-sum-register",
            (Kernel::Sum { source: Some(_) }, true) => "counted-byte-sum-register",
            (Kernel::InvariantSum { .. }, _) => unreachable!("separate invariant family"),
        },
    };
    if sum {
        emit(&mut plan, Opcode::Lda, Operand::Immediate(0));
        emit(&mut plan, Opcode::Sta, Operand::ZeroPage(TEMP_BASE));
        if high_in_x {
            emit(&mut plan, Opcode::Ldx, Operand::Immediate(0));
        } else {
            emit(&mut plan, Opcode::Sta, Operand::ZeroPage(TEMP_BASE + 1));
        }
    }
    emit(&mut plan, Opcode::Ldy, Operand::Immediate(0));
    emit(&mut plan, Opcode::Cpy, operand(function, counted.bound));
    emit(
        &mut plan,
        Opcode::Beq,
        Operand::Label("@counted_done".into()),
    );
    if let Kernel::Fill { value, .. } = counted.kernel {
        emit(&mut plan, Opcode::Lda, operand(function, value));
    }
    label(&mut plan, "@counted_loop");
    let indexed = |name: &str| Operand::AbsoluteLabelY(arrays[name].label.clone(), 0);
    match &counted.kernel {
        Kernel::Fill { destination, .. } => emit(&mut plan, Opcode::Sta, indexed(destination)),
        Kernel::Copy {
            destination,
            source,
        } => {
            emit(&mut plan, Opcode::Lda, indexed(source));
            emit(&mut plan, Opcode::Sta, indexed(destination));
        }
        Kernel::Sum { source } => {
            // At iteration i, Y=i and ($40, X/$41) is the sum of the
            // preceding items modulo65536. STA preserves low-add carry;
            // propagate it before INY/CPY overwrite the arithmetic flags.
            if let Some(source) = source {
                emit(&mut plan, Opcode::Lda, indexed(source));
            } else {
                implied(&mut plan, Opcode::Tya);
            }
            implied(&mut plan, Opcode::Clc);
            emit(&mut plan, Opcode::Adc, Operand::ZeroPage(TEMP_BASE));
            emit(&mut plan, Opcode::Sta, Operand::ZeroPage(TEMP_BASE));
            if high_in_x {
                emit(
                    &mut plan,
                    Opcode::Bcc,
                    Operand::Label("@counted_no_carry".into()),
                );
                implied(&mut plan, Opcode::Inx);
                label(&mut plan, "@counted_no_carry");
            } else {
                emit(&mut plan, Opcode::Lda, Operand::ZeroPage(TEMP_BASE + 1));
                emit(&mut plan, Opcode::Adc, Operand::Immediate(0));
                emit(&mut plan, Opcode::Sta, Operand::ZeroPage(TEMP_BASE + 1));
            }
        }
        Kernel::InvariantSum { .. } => unreachable!("separate invariant family"),
    }
    implied(&mut plan, Opcode::Iny);
    emit(&mut plan, Opcode::Cpy, operand(function, counted.bound));
    emit(
        &mut plan,
        Opcode::Bne,
        Operand::Label("@counted_loop".into()),
    );
    label(&mut plan, "@counted_done");
    if sum {
        emit(&mut plan, Opcode::Lda, Operand::ZeroPage(TEMP_BASE));
        if !high_in_x {
            emit(&mut plan, Opcode::Ldx, Operand::ZeroPage(TEMP_BASE + 1));
        }
    } else {
        emit(&mut plan, Opcode::Lda, operand(function, counted.bound));
        emit(&mut plan, Opcode::Ldx, Operand::Immediate(0));
    }
    plan
}

pub(super) fn alternatives(
    function: &Function,
    body: &Body,
    arrays: &arrays::ArrayMap,
) -> Vec<selection::Plan> {
    let Some(counted) = recognize(function, body, arrays) else {
        return vec![];
    };
    if matches!(counted.kernel, Kernel::InvariantSum { .. }) {
        // New families are appended after all existing function candidates by
        // the caller; inserting them here would renumber CFG expression plans.
        return vec![];
    }
    let mut plans = vec![plan(function, &counted, arrays, false)];
    if matches!(counted.kernel, Kernel::Sum { .. }) {
        plans.push(plan(function, &counted, arrays, true));
    }
    plans
}

/// Keep the low sum in A, high sum in X, and remaining iteration count in Y.
/// The low-byte addition's carry survives either save form, TXA and TAX. After
/// restoring the low result, DEY supplies the loop condition. The unsigned
/// counter proof in recognize() permits exactly `bound` iterations, including
/// zero; discarded carry beyond the high addition implements modulo 65536.
fn invariant_plan(
    function: &Function,
    bound: Atom,
    increment: Atom,
    stack: bool,
) -> selection::Plan {
    let mut plan = selection::Plan {
        nodes: vec![],
        scratch: if stack { 0 } else { 1 },
        name: if stack {
            "counted-invariant-sum-stack"
        } else {
            "counted-invariant-sum"
        },
    };
    emit(&mut plan, Opcode::Lda, Operand::Immediate(0));
    implied(&mut plan, Opcode::Tax);
    emit(&mut plan, Opcode::Ldy, operand(function, bound));
    emit(
        &mut plan,
        Opcode::Beq,
        Operand::Label("@invariant_done".into()),
    );
    label(&mut plan, "@invariant_loop");
    implied(&mut plan, Opcode::Clc);
    emit(&mut plan, Opcode::Adc, operand_byte(function, increment, 0));
    if stack {
        // Exactly one balanced hardware-stack byte per nonzero iteration.
        implied(&mut plan, Opcode::Pha);
    } else {
        emit(&mut plan, Opcode::Sta, Operand::ZeroPage(TEMP_BASE));
    }
    implied(&mut plan, Opcode::Txa);
    emit(&mut plan, Opcode::Adc, operand_byte(function, increment, 1));
    implied(&mut plan, Opcode::Tax);
    if stack {
        implied(&mut plan, Opcode::Pla);
    } else {
        emit(&mut plan, Opcode::Lda, Operand::ZeroPage(TEMP_BASE));
    }
    implied(&mut plan, Opcode::Dey);
    emit(
        &mut plan,
        Opcode::Bne,
        Operand::Label("@invariant_loop".into()),
    );
    label(&mut plan, "@invariant_done");
    plan
}

/// Appended after existing candidates so forced indices remain stable.
pub(super) fn invariant_alternatives(
    function: &Function,
    body: &Body,
    arrays: &arrays::ArrayMap,
) -> Vec<selection::Plan> {
    let Some(Counted {
        bound,
        kernel: Kernel::InvariantSum { increment },
    }) = recognize(function, body, arrays)
    else {
        return vec![];
    };
    vec![
        invariant_plan(function, bound, increment, false),
        invariant_plan(function, bound, increment, true),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compile(source: &str) -> Program {
        crate::compile(&format!("uint8_t a[256];uint8_t b[256];{source}"), true).unwrap()
    }

    #[test]
    fn typed_kernels_match_hand_sizes_with_immutable_packed_arguments() {
        for (source, expected, scratch) in [
            ("uint16_t paint(uint16_t tag,uint8_t v,uint8_t n){for(uint8_t i=0;i<n;i++){a[i]=v;}return n;}", vec![21], vec![0]),
            ("uint16_t clone(uint16_t tag,uint8_t n){for(uint8_t i=0;i<n;i++){a[i]=b[i];}return n;}", vec![22], vec![0]),
            ("uint16_t total(uint8_t tag,uint8_t n){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+b[i];}return s;}", vec![36,31], vec![2,1]),
            ("uint16_t triangular(uint8_t n,uint16_t tag){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+i;}return s;}", vec![34,29], vec![2,1]),
        ] {
            let program = compile(source);
            let arrays = arrays::layout(&program).unwrap().arrays;
            let function = &program.functions[0];
            let plans = alternatives(function, function.cfg.as_ref().unwrap(), &arrays);
            assert_eq!(plans.iter().map(|p| machine::cost(&p.nodes).unwrap().bytes+1).collect::<Vec<_>>(), expected, "{source}");
            assert_eq!(plans.iter().map(|p| p.scratch).collect::<Vec<_>>(), scratch);
            for plan in &plans {
                let text = machine::serialize(&plan.nodes);
                assert!(!text.contains("sta $20") && !text.contains("sta $21") && !text.contains("sta $22") && !text.contains("sta $23"));
                assert!(text.contains("beq @counted_done"));
                assert!(text.contains("iny"));
            }
            let selected = emit_program(&program).unwrap();
            assert!(selected.functions[0].selection_name.starts_with("counted-"));
            assert_eq!(selected.functions[0].code_bytes, *expected.iter().min().unwrap());
            let generic = emit_program_with_selection(&program, true, SelectionPolicy::Generic).unwrap();
            assert_eq!(generic.functions[0].selection_name, "cfg");
            let unoptimized = emit_program_with_selection(&program, false, SelectionPolicy::Best).unwrap();
            assert_eq!(unoptimized.functions[0].selection_name, "cfg");
        }
    }

    #[test]
    fn graph_numbers_and_identical_source_destination_do_not_define_the_pattern() {
        let mut program =
            compile("uint16_t f(uint8_t n){uint8_t i=0;while(n>i){a[i]=a[i];i++;}return n;}");
        let arrays = arrays::layout(&program).unwrap().arrays;
        let function = &mut program.functions[0];
        let before = alternatives(function, function.cfg.as_ref().unwrap(), &arrays);
        assert_eq!(before.len(), 1);
        let body = function.cfg.as_mut().unwrap();
        let map = [2, 3, 1, 0];
        let old = body.blocks.clone();
        let values: Vec<_> = (0..body.value_types.len()).collect();
        for (index, block) in old.into_iter().enumerate() {
            body.blocks[map[index]] = crate::cfg::Block {
                instructions: block.instructions,
                terminator: block.terminator.remap(&values, &map),
            };
        }
        body.entry = map[body.entry];
        crate::cfg::verify(function).unwrap();
        let after = alternatives(function, function.cfg.as_ref().unwrap(), &arrays);
        assert_eq!(before, after);
    }

    #[test]
    fn noncanonical_effects_bounds_and_accumulator_casts_keep_the_cfg_fallback() {
        for source in [
            "uint16_t f(uint8_t n,uint8_t v){for(uint8_t i=1;i<n;i++){a[i]=v;}return n;}",
            "uint16_t f(uint8_t n,uint8_t v){for(uint8_t i=0;i<n;i=i+2){a[i]=v;}return n;}",
            "uint16_t f(uint16_t n,uint8_t v){for(uint8_t i=0;i<n;i++){a[i]=v;}return n;}",
            "uint16_t f(uint8_t n,uint8_t v){for(uint16_t i=0;i<n;i++){a[i]=v;}return n;}",
            "uint16_t f(uint8_t n,uint8_t v){for(uint8_t i=0;i<n;i++){a[i]=v;a[0]=v;}return n;}",
            "uint16_t f(uint8_t n){for(uint8_t i=0;i<n;i++){a[i]=b[i+1];}return n;}",
            "uint16_t f(uint8_t n){uint16_t s=7;for(uint8_t i=0;i<n;i++){s=s+b[i];}return s;}",
            "uint16_t f(uint8_t n){uint8_t s=0;for(uint8_t i=0;i<n;i++){s=s+b[i];}return s;}",
            "uint16_t f(uint8_t n){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=(uint8_t)(s+b[i]);}return s;}",
            "uint16_t f(uint8_t n,uint8_t v){for(uint8_t i=0;i<n;i++){a[i]=v;}return v;}",
        ] {
            let program = compile(source);
            let arrays = arrays::layout(&program).unwrap().arrays;
            let function = &program.functions[0];
            if let Some(body) = &function.cfg {
                assert!(alternatives(function, body, &arrays).is_empty(), "{source}");
            }
        }
    }

    fn invariant(source: &str) -> (Program, Vec<selection::Plan>) {
        let program = compile(source);
        let arrays = arrays::layout(&program).unwrap().arrays;
        let function = &program.functions[0];
        let plans = function.cfg.as_ref().map_or_else(Vec::new, |body| {
            invariant_alternatives(function, body, &arrays)
        });
        (program, plans)
    }

    #[test]
    fn invariant_word_sums_have_register_stack_and_zero_page_tradeoffs() {
        for source in [
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=step+s;return s;}",
            "uint16_t f(uint16_t step,uint8_t n){uint16_t s=0;uint8_t i=0;while(n>i){s=s+step;i++;}return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t fixed=step;uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+fixed;return s;}",
            "uint16_t f(uint8_t n,int16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}",
        ] {
            let (program, plans) = invariant(source);
            assert_eq!(plans.len(), 2, "{source}");
            assert_eq!(plans.iter().map(|p| machine::cost(&p.nodes).unwrap().bytes + 1).collect::<Vec<_>>(), [22, 20]);
            assert_eq!(plans.iter().map(|p| p.scratch).collect::<Vec<_>>(), [1, 0]);
            let text = machine::serialize(&plans[1].nodes);
            assert!(text.starts_with("    lda #$00\n    tax\n    ldy "), "{text}");
            assert_eq!(text.matches("    pha\n").count(), 1);
            assert_eq!(text.matches("    pla\n").count(), 1);
            assert!(text.contains("    beq @invariant_done"));
            assert!(text.contains("    dey\n    bne @invariant_loop"));
            let function = &program.functions[0];
            let arrays = arrays::layout(&program).unwrap().arrays;
            // The pre-existing family is untouched; integration appends this
            // new family after any old CFG expression candidates.
            assert!(alternatives(function, function.cfg.as_ref().unwrap(), &arrays).is_empty());
        }
    }

    #[test]
    fn invariant_argument_addresses_follow_original_widths_and_order() {
        let (_, plans) = invariant("uint16_t f(uint16_t ignored,uint16_t step,uint8_t n,uint16_t trailing){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}");
        assert_eq!(plans.len(), 2);
        let text = machine::serialize(&plans[1].nodes);
        assert!(text.contains("    ldy $24\n"), "{text}");
        assert!(text.contains("    adc $22\n"), "{text}");
        assert!(text.contains("    adc $23\n"), "{text}");
        assert!(!text.contains("$20") && !text.contains("$21") && !text.contains("$25"));
    }

    #[test]
    fn invariant_byte_items_zero_extend_instead_of_reading_adjacent_arguments() {
        let (_, plans) = invariant("uint16_t f(uint16_t ignored,uint8_t step,uint16_t neighbor,uint8_t n){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}");
        assert_eq!(plans.len(), 2);
        let text = machine::serialize(&plans[1].nodes);
        assert!(text.contains("    ldy $25\n"), "{text}");
        assert!(text.contains("    adc $22\n"), "{text}");
        assert!(text.contains("    adc #$00\n"), "{text}");
        assert!(!text.contains("$23") && !text.contains("$24"));
    }

    #[test]
    fn invariant_constant_items_keep_both_bytes_and_constant_bounds() {
        for step in [1, 255, 256, 257, 32768, 65535] {
            let (_, plans) = invariant(&format!("uint16_t f(uint8_t n){{uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+{step}u;return s;}}"));
            assert_eq!(plans.len(), 2, "step {step}");
            let operands: Vec<_> = plans[1]
                .nodes
                .iter()
                .filter_map(|node| match node {
                    Node::Instruction(MachineInstruction {
                        opcode: Opcode::Adc,
                        operand,
                    }) => Some(operand.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                operands,
                [
                    Operand::Immediate(step as u8),
                    Operand::Immediate((step >> 8) as u8)
                ]
            );
        }
        let (_, plans) = invariant(
            "uint16_t f(uint16_t step){uint16_t s=0;for(uint8_t i=0;i<7;i++)s=s+step;return s;}",
        );
        assert_eq!(plans.len(), 2);
        assert!(machine::serialize(&plans[1].nodes).contains("    ldy #$07\n"));
    }

    #[test]
    fn invariant_sum_rejects_mutations_truncation_and_observable_work() {
        for source in [
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+step;step++;}return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+step;n--;}return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=7;for(uint8_t i=0;i<n;i++)s=s+step;return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=(uint8_t)(s+step);return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+(uint8_t)step;return s;}",
            "int16_t f(uint8_t n,int16_t step){int16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step+i;return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+step;poke(0xd000u,i);}return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+peekw(0xd000u);}return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i=i+2)s=s+step;return s;}",
            "uint16_t f(uint16_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}",
            "uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return n;}",
        ] {
            assert!(invariant(source).1.is_empty(), "{source}");
        }
    }

    #[test]
    fn invariant_recognition_is_independent_of_cfg_block_numbers() {
        let (mut program, before) = invariant("uint16_t f(uint8_t n,uint16_t step){uint16_t s=0;for(uint8_t i=0;i<n;i++)s=s+step;return s;}");
        let function = &mut program.functions[0];
        let body = function.cfg.as_mut().unwrap();
        let map = [3, 0, 2, 1];
        let values: Vec<_> = (0..body.value_types.len()).collect();
        for (index, block) in body.blocks.clone().into_iter().enumerate() {
            body.blocks[map[index]] = crate::cfg::Block {
                instructions: block.instructions,
                terminator: block.terminator.remap(&values, &map),
            };
        }
        body.entry = map[body.entry];
        crate::cfg::verify(function).unwrap();
        let after = invariant_alternatives(
            function,
            function.cfg.as_ref().unwrap(),
            &arrays::ArrayMap::new(),
        );
        assert_eq!(before, after);
    }
}
