//! NMOS 6502 backend for the typed scalar IR.
//!
//! ABI: parameters occupy consecutive little-endian bytes at $20..$3f;
//! an 8-bit result is returned in A, a 16-bit result in A (low), X (high).
//! A, X, Y, flags other than D, and $40..$ef are caller-clobbered. C calls are
//! inlined; specialized output can call the external character-output hook.
//! The caller must enter with D clear. Compiled routines return in binary mode;
//! platform startup and adapters to decimal-mode code establish this invariant.
use crate::ir::{BinOp, Function, InstKind, Program, Type, UnaryOp, ValueId};
use crate::machine::{self, Directive, Instruction as MachineInstruction, Node, Opcode, Operand};

mod arrays;
mod branching;
mod control_flow;
mod counted;
mod pointers;
mod ranges;
mod selection;

const ARG_BASE: u8 = 0x20;
const ARG_LIMIT: usize = 0x40;
const TEMP_BASE: u8 = 0x40;
const TEMP_BYTES: usize = 0xb0;

/// Native 6502 word order; semantic high/low bus helpers retain this target
/// property explicitly rather than inheriting the compiler host's byte order.
pub const BYTE_ORDER: crate::cfg::ByteOrder = crate::cfg::ByteOrder::Little;

#[derive(Debug, Clone)]
pub struct FunctionStats {
    pub name: String,
    /// Exact instruction bytes, excluding comments and assembler directives.
    pub code_bytes: u32,
    /// Static instructions after final assembly cleanup.
    pub instructions: usize,
    /// Bytes selected before the separate assembly optimization pass.
    pub selected_code_bytes: u32,
    pub assembly_instructions_removed: u32,
    /// Exact cycles for branch-free code (including RTS), otherwise None.
    pub cycles: Option<u32>,
    pub argument_bytes: u16,
    /// Highest scratch byte used minus $40 plus one, not total allocation churn.
    pub scratch_bytes: u16,
    /// Argument bytes plus scratch address extent; the intervening gap is unused.
    pub zero_page_bytes: u16,
    /// Bounded whole-function lowering alternatives considered (generic is 0).
    pub selection_candidates: usize,
    pub selected_candidate: usize,
    pub selection_name: String,
}

/// Instruction selection is independent of both IR and assembly optimization.
/// Best ranks final bytes, known static cycles, scratch, then construction order.
/// Fastest ranks known cycles first; unknown timings lose to any known timing.
/// When all timings are unknown, Fastest falls back to bytes and scratch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionPolicy {
    Best,
    Fastest,
    Generic,
    Candidate(usize),
}

#[derive(Debug, Clone)]
pub struct Output {
    pub assembly: String,
    pub functions: Vec<FunctionStats>,
    /// Initialized RODATA/DATA bytes, excluding function instructions.
    pub data_bytes: u32,
}

#[derive(Clone, Copy)]
enum Location {
    Immediate(u16),
    Address(u8),
}

#[derive(Default)]
struct Assembly {
    nodes: Vec<Node>,
}

impl Assembly {
    fn new() -> Self {
        Self::default()
    }
    fn emit(&mut self, opcode: Opcode, operand: Operand) {
        self.nodes
            .push(Node::Instruction(MachineInstruction { opcode, operand }));
    }
    fn implied(&mut self, op: &str, _cycles: u32) {
        self.emit(opcode(op), Operand::Implied);
    }
    fn accumulator(&mut self, op: &str) {
        self.emit(opcode(op), Operand::Accumulator);
    }
    fn immediate(&mut self, op: &str, value: u8) {
        self.emit(opcode(op), Operand::Immediate(value));
    }
    fn zp(&mut self, op: &str, address: u8) {
        self.emit(opcode(op), Operand::ZeroPage(address));
    }
    fn branch(&mut self, op: &str, label: &str) {
        self.emit(opcode(op), Operand::Label(label.to_owned()));
    }
    fn label(&mut self, label: &str) {
        self.nodes.push(Node::Label(label.to_owned()));
    }
    fn comment(&mut self, text: String) {
        self.nodes.push(Node::Comment(text));
    }
    fn directive(&mut self, directive: Directive) {
        self.nodes.push(Node::Directive(directive));
    }
    // Return lowering keeps the final result in registers. This is restricted
    // to a final private scratch store: memory and flags are caller-clobbered.
    fn take_last_store(&mut self, address: u8) -> bool {
        if !(TEMP_BASE..=0xef).contains(&address) {
            return false;
        }
        if matches!(self.nodes.last(), Some(Node::Instruction(MachineInstruction {
            opcode: Opcode::Sta, operand: Operand::ZeroPage(stored),
        })) if *stored == address)
        {
            self.nodes.pop();
            return true;
        }
        false
    }
}

// Mnemonics here are compiler-internal selectors, never parsed assembly text.
// The stored representation always consists of typed opcodes and operands.
fn opcode(mnemonic: &str) -> Opcode {
    match mnemonic {
        "lda" => Opcode::Lda,
        "ldx" => Opcode::Ldx,
        "sta" => Opcode::Sta,
        "adc" => Opcode::Adc,
        "sbc" => Opcode::Sbc,
        "and" => Opcode::And,
        "ora" => Opcode::Ora,
        "eor" => Opcode::Eor,
        "cmp" => Opcode::Cmp,
        "asl" => Opcode::Asl,
        "lsr" => Opcode::Lsr,
        "rol" => Opcode::Rol,
        "ror" => Opcode::Ror,
        "clc" => Opcode::Clc,
        "sec" => Opcode::Sec,
        "cld" => Opcode::Cld,
        "tax" => Opcode::Tax,
        "dex" => Opcode::Dex,
        "bcc" => Opcode::Bcc,
        "bne" => Opcode::Bne,
        "beq" => Opcode::Beq,
        "rts" => Opcode::Rts,
        _ => unreachable!("unknown internal instruction selector: {mnemonic}"),
    }
}

fn finish_assembly(
    mut assembly: Assembly,
    function: &Function,
    argument_bytes: u16,
    scratch_bytes: u16,
    optimize_assembly: bool,
) -> Result<(String, FunctionStats), String> {
    assembly.directive(Directive::EndProc);
    assembly.nodes.push(Node::Blank);
    let selected = machine::cost(&assembly.nodes)?;
    let removed = if optimize_assembly {
        machine::optimize(&mut assembly.nodes).removed_instructions as u32
    } else {
        0
    };
    let final_cost = machine::cost(&assembly.nodes)?;
    let stats = FunctionStats {
        name: function.name.clone(),
        code_bytes: final_cost.bytes,
        instructions: assembly
            .nodes
            .iter()
            .filter(|n| matches!(n, Node::Instruction(_)))
            .count(),
        selected_code_bytes: selected.bytes,
        assembly_instructions_removed: removed,
        cycles: final_cost.cycles,
        argument_bytes,
        scratch_bytes,
        zero_page_bytes: argument_bytes + scratch_bytes,
        selection_candidates: 1,
        selected_candidate: 0,
        selection_name: "generic".into(),
    };
    Ok((machine::serialize(&assembly.nodes), stats))
}

#[derive(Clone)]
struct Scratch {
    occupied: [bool; TEMP_BYTES],
    extent: usize,
}

impl Scratch {
    fn new() -> Self {
        Self {
            occupied: [false; TEMP_BYTES],
            extent: 0,
        }
    }
    fn alloc(&mut self, count: usize) -> Result<u8, String> {
        for start in 0..=TEMP_BYTES - count {
            if self.occupied[start..start + count].iter().all(|used| !used) {
                self.occupied[start..start + count].fill(true);
                self.extent = self.extent.max(start + count);
                return Ok(TEMP_BASE + start as u8);
            }
        }
        Err(format!(
            "6502 scratch storage exceeds ${TEMP_BASE:02x}..$ef ({TEMP_BYTES} bytes)"
        ))
    }
    fn free(&mut self, address: u8, count: usize) {
        let start = (address - TEMP_BASE) as usize;
        self.occupied[start..start + count].fill(false);
    }
}

fn width(ty: Type) -> usize {
    usize::from(ty.bits() / 8)
}

struct Emitter<'a> {
    function: &'a Function,
    locations: Vec<Option<Location>>,
    scratch: Scratch,
    assembly: Assembly,
}

impl Emitter<'_> {
    fn operand(&mut self, op: &str, id: ValueId, byte: usize) {
        if byte >= width(self.function.value_type(id)) {
            self.assembly.immediate(op, 0);
            return;
        }
        match self.locations[id].expect("validated earlier definition") {
            Location::Immediate(value) => self.assembly.immediate(op, (value >> (byte * 8)) as u8),
            Location::Address(address) => self.assembly.zp(op, address + byte as u8),
        }
    }
    fn copy(&mut self, id: ValueId, destination: u8, ty: Type) {
        for byte in 0..width(ty) {
            self.operand("lda", id, byte);
            self.assembly.zp("sta", destination + byte as u8);
        }
    }
    fn unary(&mut self, op: UnaryOp, source: ValueId, destination: u8, ty: Type) {
        if matches!(op, UnaryOp::Neg) {
            self.assembly.implied("sec", 2);
        }
        for byte in 0..width(ty) {
            match op {
                UnaryOp::Neg => {
                    self.assembly.immediate("lda", 0);
                    self.operand("sbc", source, byte);
                }
                UnaryOp::Not => {
                    self.operand("lda", source, byte);
                    self.assembly.immediate("eor", 0xff);
                }
            }
            self.assembly.zp("sta", destination + byte as u8);
        }
    }
    fn binary(
        &mut self,
        op: BinOp,
        lhs: ValueId,
        rhs: ValueId,
        destination: u8,
        ty: Type,
        id: ValueId,
    ) -> Result<(), String> {
        match op {
            BinOp::Mul => return self.multiply(lhs, rhs, destination, ty, id),
            BinOp::Shl | BinOp::Shr => return self.shift(op, lhs, rhs, destination, ty, id),
            _ => {}
        }
        match op {
            BinOp::Add => self.assembly.implied("clc", 2),
            BinOp::Sub => self.assembly.implied("sec", 2),
            _ => {}
        }
        let opcode = match op {
            BinOp::Add => "adc",
            BinOp::Sub => "sbc",
            BinOp::And => "and",
            BinOp::Or => "ora",
            BinOp::Xor => "eor",
            _ => unreachable!(),
        };
        for byte in 0..width(ty) {
            self.operand("lda", lhs, byte);
            self.operand(opcode, rhs, byte);
            self.assembly.zp("sta", destination + byte as u8);
        }
        Ok(())
    }
    fn multiply(
        &mut self,
        lhs: ValueId,
        rhs: ValueId,
        destination: u8,
        ty: Type,
        id: ValueId,
    ) -> Result<(), String> {
        let size = width(ty);
        let left = self.scratch.alloc(size)?;
        let right = self.scratch.alloc(size)?;
        self.copy(lhs, left, ty);
        self.copy(rhs, right, ty);
        self.assembly.immediate("lda", 0);
        for byte in 0..size {
            self.assembly.zp("sta", destination + byte as u8);
        }
        self.assembly.immediate("ldx", ty.bits());
        let top = format!("@mul_{id}");
        let skip = format!("@mul_skip_{id}");
        self.assembly.label(&top);
        if size == 2 {
            self.assembly.zp("lsr", right + 1);
            self.assembly.zp("ror", right);
        } else {
            self.assembly.zp("lsr", right);
        }
        self.assembly.branch("bcc", &skip);
        self.assembly.implied("clc", 2);
        for byte in 0..size {
            self.assembly.zp("lda", destination + byte as u8);
            self.assembly.zp("adc", left + byte as u8);
            self.assembly.zp("sta", destination + byte as u8);
        }
        self.assembly.label(&skip);
        self.assembly.zp("asl", left);
        if size == 2 {
            self.assembly.zp("rol", left + 1);
        }
        self.assembly.implied("dex", 2);
        self.assembly.branch("bne", &top);
        self.scratch.free(left, size);
        self.scratch.free(right, size);
        Ok(())
    }
    fn shift_one(&mut self, op: BinOp, destination: u8, ty: Type) {
        let size = width(ty);
        if matches!(op, BinOp::Shl) {
            self.assembly.zp("asl", destination);
            if size == 2 {
                self.assembly.zp("rol", destination + 1);
            }
        } else {
            let high = destination + size as u8 - 1;
            if ty.is_signed() {
                self.assembly.zp("lda", high);
                self.assembly.immediate("cmp", 0x80);
                self.assembly.zp("ror", high);
            } else {
                self.assembly.zp("lsr", high);
            }
            if size == 2 {
                self.assembly.zp("ror", destination);
            }
        }
    }
    fn shift(
        &mut self,
        op: BinOp,
        lhs: ValueId,
        rhs: ValueId,
        destination: u8,
        ty: Type,
        id: ValueId,
    ) -> Result<(), String> {
        self.copy(lhs, destination, ty);
        if let Some(Location::Immediate(count)) = self.locations[rhs] {
            // The frontend diagnoses undefined constant shifts. Clamping also
            // keeps a hand-built IR from producing an unbounded output file.
            for _ in 0..count.min(u16::from(ty.bits())) {
                self.shift_one(op, destination, ty);
            }
            return Ok(());
        }
        // Out-of-range runtime counts have undefined C behavior. This backend
        // deliberately saturates them at the operand width (0 or sign-fill).
        let clamp = format!("@shift_clamp_{id}");
        let ready = format!("@shift_ready_{id}");
        let top = format!("@shift_{id}");
        let done = format!("@shift_done_{id}");
        if width(self.function.value_type(rhs)) == 2 {
            self.operand("lda", rhs, 1);
            self.assembly.branch("bne", &clamp);
        }
        self.operand("lda", rhs, 0);
        self.assembly.immediate("cmp", ty.bits());
        self.assembly.branch("bcc", &ready);
        self.assembly.label(&clamp);
        self.assembly.immediate("lda", ty.bits());
        self.assembly.label(&ready);
        self.assembly.implied("tax", 2);
        self.assembly.branch("beq", &done);
        self.assembly.label(&top);
        self.shift_one(op, destination, ty);
        self.assembly.implied("dex", 2);
        self.assembly.branch("bne", &top);
        self.assembly.label(&done);
        Ok(())
    }
}

fn operands(kind: &InstKind) -> Vec<ValueId> {
    match kind {
        InstKind::Cast(value) | InstKind::Unary { value, .. } => vec![*value],
        InstKind::Binary { lhs, rhs, .. } => vec![*lhs, *rhs],
        _ => Vec::new(),
    }
}

// A byte average needs the carry from a 9-bit sum, not a complete 16-bit
// temporary. Recognize only an exact typed pattern with zero-extended byte
// parameters; a word sum can wrap, and a different shift needs more bits.
fn byte_average_parameters(function: &Function, uses: &[usize]) -> Option<(usize, usize)> {
    if function.return_type != Type::U8 {
        return None;
    }
    let InstKind::Cast(shift) = function.instructions[function.return_value].kind else {
        return None;
    };
    let shift_inst = &function.instructions[shift];
    let InstKind::Binary {
        op: BinOp::Shr,
        lhs: sum,
        rhs: count,
    } = shift_inst.kind
    else {
        return None;
    };
    if shift_inst.ty != Type::I16
        || uses[shift] != 1
        || !matches!(function.instructions[count].kind, InstKind::Const(1))
    {
        return None;
    }
    let sum_inst = &function.instructions[sum];
    let InstKind::Binary {
        op: BinOp::Add,
        lhs,
        rhs,
    } = sum_inst.kind
    else {
        return None;
    };
    if sum_inst.ty != Type::I16 || uses[sum] != 1 {
        return None;
    }
    let byte_parameter = |value: ValueId| {
        let inst = &function.instructions[value];
        let InstKind::Cast(source) = inst.kind else {
            return None;
        };
        if inst.ty != Type::I16 || function.value_type(source) != Type::U8 {
            return None;
        }
        let InstKind::Param(index) = function.instructions[source].kind else {
            return None;
        };
        (function.params.get(index)?.ty == Type::U8).then_some(index)
    };
    Some((byte_parameter(lhs)?, byte_parameter(rhs)?))
}

fn emit_generic_function(
    function: &Function,
    optimize_assembly: bool,
) -> Result<(String, FunctionStats), String> {
    let mut argument_addresses = Vec::new();
    let mut next_argument = usize::from(ARG_BASE);
    for param in &function.params {
        if next_argument + width(param.ty) > ARG_LIMIT {
            return Err(format!(
                "function '{}': parameters exceed $20..$3f (32 bytes)",
                function.name
            ));
        }
        argument_addresses.push(next_argument as u8);
        next_argument += width(param.ty);
    }
    let count = function.instructions.len();
    if function.return_value >= count {
        return Err(format!(
            "function '{}': invalid return value",
            function.name
        ));
    }
    let mut uses = vec![0usize; count];
    for (index, instruction) in function.instructions.iter().enumerate() {
        if instruction.dest != index {
            return Err("6502 backend requires dense ordered IR value IDs".into());
        }
        for source in operands(&instruction.kind) {
            if source >= index {
                return Err("6502 backend requires definitions before uses".into());
            }
            uses[source] += 1;
        }
    }
    uses[function.return_value] += 1;
    let mut emitter = Emitter {
        function,
        locations: vec![None; count],
        scratch: Scratch::new(),
        assembly: Assembly::new(),
    };
    emitter.assembly.comment(format!(
        "{}: result {} bits in {}",
        function.name,
        function.return_type.bits(),
        if width(function.return_type) == 1 {
            "A"
        } else {
            "A/X"
        }
    ));
    for (index, param) in function.params.iter().enumerate() {
        emitter.assembly.comment(format!(
            "  {}: {} bits at ${:02x}",
            param.name,
            param.ty.bits(),
            argument_addresses[index]
        ));
    }
    emitter
        .assembly
        .directive(Directive::Export(format!("_{}", function.name)));
    emitter
        .assembly
        .directive(Directive::Proc(format!("_{}", function.name)));
    for instruction in &function.instructions {
        let id = instruction.dest;
        let size = width(instruction.ty);
        // Dead instructions are pure; still consume their source-use counts.
        if uses[id] != 0 {
            let location = match instruction.kind {
                InstKind::Param(index) => {
                    let address = *argument_addresses
                        .get(index)
                        .ok_or_else(|| "IR parameter index out of range".to_string())?;
                    Location::Address(address)
                }
                InstKind::Const(value) => {
                    Location::Immediate(if size == 1 { value & 255 } else { value })
                }
                _ => Location::Address(emitter.scratch.alloc(size)?),
            };
            emitter.locations[id] = Some(location);
            if let Location::Address(destination) = location {
                match instruction.kind {
                    InstKind::Cast(value) => emitter.copy(value, destination, instruction.ty),
                    InstKind::Unary { op, value } => {
                        emitter.unary(op, value, destination, instruction.ty)
                    }
                    InstKind::Binary { op, lhs, rhs } => {
                        emitter.binary(op, lhs, rhs, destination, instruction.ty, id)?
                    }
                    _ => {}
                }
            }
        }
        for source in operands(&instruction.kind) {
            uses[source] -= 1;
            if uses[source] == 0 {
                if let Some(Location::Address(address)) = emitter.locations[source] {
                    if address >= TEMP_BASE {
                        emitter
                            .scratch
                            .free(address, width(function.value_type(source)));
                    }
                }
            }
        }
    }
    let result = emitter.locations[function.return_value].unwrap();
    match (result, width(function.return_type)) {
        (Location::Address(address), 1) if emitter.assembly.take_last_store(address) => {}
        (Location::Address(address), 2) if emitter.assembly.take_last_store(address + 1) => {
            emitter.assembly.implied("tax", 2);
            emitter.operand("lda", function.return_value, 0);
        }
        _ => {
            emitter.operand("lda", function.return_value, 0);
            if width(function.return_type) == 2 {
                emitter.operand("ldx", function.return_value, 1);
            }
        }
    }
    emitter.assembly.implied("rts", 6);
    let argument_bytes = (next_argument - usize::from(ARG_BASE)) as u16;
    let scratch_bytes = emitter.scratch.extent as u16;
    finish_assembly(
        emitter.assembly,
        function,
        argument_bytes,
        scratch_bytes,
        optimize_assembly,
    )
}

fn emit_function(
    function: &Function,
    optimize_assembly: bool,
    policy: SelectionPolicy,
    arrays: &arrays::ArrayMap,
) -> Result<(String, FunctionStats), String> {
    let lowered = pointers::lower(function)?;
    let function = lowered.as_ref().unwrap_or(function);
    if let Some(body) = &function.cfg {
        let generic = control_flow::emit_function(function, body, optimize_assembly, arrays)?;
        if policy == SelectionPolicy::Generic {
            return Ok(generic);
        }
        let alternatives = if optimize_assembly {
            counted::alternatives(function, body, arrays)
        } else {
            Vec::new()
        };
        let mut expressions = if optimize_assembly {
            control_flow::expression_alternatives(function, body, arrays)?
        } else {
            Vec::new()
        };
        if optimize_assembly {
            // Append after existing variants so forced candidate indices remain
            // stable. New register plans compete on final emitted costs too.
            for plan in branching::alternatives(function, body)
                .into_iter()
                .chain(counted::invariant_alternatives(function, body, arrays))
            {
                expressions.push(finish_plan(
                    function,
                    plan,
                    generic.1.argument_bytes,
                    optimize_assembly,
                )?);
            }
        }
        return select_candidates(
            function,
            optimize_assembly,
            policy,
            generic,
            alternatives,
            expressions,
        );
    }
    // The baseline also validates dense IDs, argument storage and scratch bounds.
    let generic = emit_generic_function(function, optimize_assembly)?;
    if policy == SelectionPolicy::Generic {
        return Ok(generic);
    }
    let mut alternatives = Vec::new();
    let mut uses = vec![0; function.instructions.len()];
    for instruction in &function.instructions {
        for operand in operands(&instruction.kind) {
            uses[operand] += 1;
        }
    }
    uses[function.return_value] += 1;
    if let Some((left, right)) = byte_average_parameters(function, &uses) {
        let argument = |index: usize| {
            ARG_BASE
                + function.params[..index]
                    .iter()
                    .map(|p| width(p.ty) as u8)
                    .sum::<u8>()
        };
        let mut assembly = Assembly::new();
        assembly.zp("lda", argument(left));
        assembly.implied("clc", 2);
        assembly.zp("adc", argument(right));
        assembly.accumulator("ror");
        alternatives.push(selection::Plan {
            nodes: assembly.nodes,
            scratch: 0,
            name: "byte-average-carry",
        });
    }
    alternatives.extend(selection::alternatives(function));
    select_candidates(
        function,
        optimize_assembly,
        policy,
        generic,
        alternatives,
        Vec::new(),
    )
}

/// All structured plans share the same ABI wrapper and final machine passes.
fn finish_plan(
    function: &Function,
    plan: selection::Plan,
    argument_bytes: u16,
    optimize_assembly: bool,
) -> Result<(String, FunctionStats), String> {
    let mut assembly = Assembly::new();
    assembly.comment(format!("{}: {} candidate", function.name, plan.name));
    assembly.directive(Directive::Export(format!("_{}", function.name)));
    assembly.directive(Directive::Proc(format!("_{}", function.name)));
    assembly.nodes.extend(plan.nodes);
    assembly.implied("rts", 6);
    let mut candidate = finish_assembly(
        assembly,
        function,
        argument_bytes,
        plan.scratch,
        optimize_assembly,
    )?;
    candidate.1.selection_name = plan.name.into();
    Ok(candidate)
}

/// Scalar and supported CFG plans compete under the same measured ranking.
/// Candidate zero always remains the ordinary lowering for differential tests.
fn select_candidates(
    function: &Function,
    optimize_assembly: bool,
    policy: SelectionPolicy,
    generic: (String, FunctionStats),
    alternatives: Vec<selection::Plan>,
    compiled: Vec<(String, FunctionStats)>,
) -> Result<(String, FunctionStats), String> {
    let argument_bytes = generic.1.argument_bytes;
    let mut candidates = vec![generic];
    for plan in alternatives {
        let mut candidate = finish_plan(function, plan, argument_bytes, optimize_assembly)?;
        candidate.1.selected_candidate = candidates.len();
        candidates.push(candidate);
    }
    // Existing whole-loop candidate indices stay stable. General CFG variants
    // already contain their own branches, returns and procedure directives.
    for mut candidate in compiled {
        if candidates.iter().any(|prior| prior.0 == candidate.0) {
            continue;
        }
        candidate.1.selected_candidate = candidates.len();
        candidates.push(candidate);
    }
    let count = candidates.len();
    let index = match policy {
        SelectionPolicy::Best => (0..count)
            .min_by_key(|index| {
                let stats = &candidates[*index].1;
                (
                    stats.code_bytes,
                    stats.cycles.unwrap_or(u32::MAX),
                    stats.scratch_bytes,
                )
            })
            .expect("generic candidate always exists"),
        SelectionPolicy::Fastest => (0..count)
            .min_by_key(|index| {
                let stats = &candidates[*index].1;
                (
                    stats.cycles.unwrap_or(u32::MAX),
                    stats.code_bytes,
                    stats.scratch_bytes,
                )
            })
            .expect("generic candidate always exists"),
        SelectionPolicy::Candidate(index) if index < count => index,
        SelectionPolicy::Candidate(index) => {
            return Err(format!(
                "selection candidate {index} is unavailable; this function has {count} candidates"
            ))
        }
        SelectionPolicy::Generic => unreachable!(),
    };
    let mut selected = candidates.swap_remove(index);
    selected.1.selection_candidates = count;
    Ok(selected)
}

/// Select native instructions, optimize their structured representation, then
/// serialize ca65 assembly. The target-independent optimizer is a prior stage.
pub fn emit_program(program: &Program) -> Result<Output, String> {
    emit_program_with_options(program, true)
}

/// Control the independent assembly pass for differential tests and -O0.
pub fn emit_program_with_options(
    program: &Program,
    optimize_assembly: bool,
) -> Result<Output, String> {
    emit_program_with_selection(program, optimize_assembly, SelectionPolicy::Best)
}

/// Expose candidate choice for deterministic search and differential validation.
/// Candidate indices are local to each function and include the generic baseline.
pub fn emit_program_with_selection(
    program: &Program,
    optimize_assembly: bool,
    selection: SelectionPolicy,
) -> Result<Output, String> {
    crate::cfg::verify_program(program).map_err(|error| error.to_string())?;
    let data = arrays::layout(program)?;
    let header = vec![
        Node::Comment("Generated by cc8b. NMOS 6502 native-function ABI.".into()),
        Node::Comment(
            "Arguments $20..$3f; caller-clobbered scratch $40..$ef; result A or A/X.".into(),
        ),
        Node::Comment("ABI: decimal flag D must be clear on entry and is clear on return.".into()),
        Node::Directive(Directive::Cpu6502),
        Node::Directive(Directive::Segment("CODE".into())),
        Node::Blank,
    ];
    let mut output = Output {
        assembly: machine::serialize(&header),
        functions: Vec::new(),
        data_bytes: data.bytes,
    };
    for function in &program.functions {
        if function.name.is_empty()
            || !function
                .name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Err("function name is not an assembler-safe identifier".into());
        }
        let (assembly, stats) = emit_function(function, optimize_assembly, selection, &data.arrays)
            .map_err(|error| format!("6502 code generation for '{}': {error}", function.name))?;
        output.assembly.push_str(&assembly);
        output.functions.push(stats);
    }
    output.assembly.push_str(&machine::serialize(&data.nodes));
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Instruction, Param};
    use crate::Span;

    #[test]
    fn all_lowering_paths_assume_binary_mode_without_an_entry_clear() {
        let source = "#include <stdint.h>\n
            uint8_t table[256];
            uint8_t add(uint8_t a,uint8_t b){return a+b;}
            uint16_t scale(uint16_t x,uint8_t gate){if(gate){return x*3u;}return x;}
            uint16_t fill(uint8_t n,uint8_t color){
                for(uint8_t i=0;i<n;i++){table[i]=color;}return n;
            }";
        for optimize in [false, true] {
            let program = crate::compile(source, optimize).unwrap();
            let best = emit_program_with_options(&program, optimize).unwrap();
            for (function, stats) in program.functions.iter().zip(&best.functions) {
                let single = Program {
                    functions: vec![function.clone()],
                    arrays: program.arrays.clone(),
                };
                let policies = [SelectionPolicy::Generic, SelectionPolicy::Fastest]
                    .into_iter()
                    .chain((0..stats.selection_candidates).map(SelectionPolicy::Candidate));
                for policy in policies {
                    let output = emit_program_with_selection(&single, optimize, policy).unwrap();
                    assert!(
                        output
                            .assembly
                            .lines()
                            .all(|line| { !matches!(line.trim(), "cld" | "sed") }),
                        "{} {policy:?}",
                        function.name
                    );
                    assert!(output.assembly.contains("D must be clear on entry"));
                }
            }
        }
    }

    #[test]
    fn constant_function_has_exact_static_cost() {
        let program = crate::compile("uint8_t answer() { return 42; }", true).unwrap();
        let output = emit_program(&program).unwrap();
        assert_eq!(output.functions[0].code_bytes, 3); // LDA #42, RTS; binary-mode ABI.
        assert_eq!(output.functions[0].cycles, Some(8));
        assert_eq!(output.functions[0].zero_page_bytes, 0);
        assert!(output.assembly.contains(".setcpu \"6502\""));
    }

    #[test]
    fn byte_average_uses_the_ninth_sum_bit_without_word_scratch() {
        for optimize in [false, true] {
            let program = crate::compile(
                "uint8_t average(uint8_t a, uint8_t b) { return (a + b) >> 1; }",
                optimize,
            )
            .unwrap();
            let output = emit_program(&program).unwrap();
            assert_eq!(output.functions[0].code_bytes, 7);
            assert_eq!(output.functions[0].cycles, Some(16));
            assert_eq!(output.functions[0].scratch_bytes, 0);
            assert!(output.assembly.contains("adc $21\n    ror a\n    rts"));
        }
    }

    #[test]
    fn average_combine_rejects_word_inputs_other_shifts_and_additional_uses() {
        let near_matches = [
            "uint16_t f(uint16_t a, uint16_t b) { return (a+b)>>1; }",
            "uint8_t f(uint16_t a, uint16_t b) { return (a+b)>>1; }",
            "uint8_t f(uint16_t a, uint8_t b) { return (a+b)>>1; }",
            "uint8_t f(uint8_t a, uint8_t b) { return (a+b)>>2; }",
            "uint8_t f(uint8_t a, uint8_t b) { int sum = a+b; return (sum>>1)+(sum&1); }",
            "uint8_t f(uint8_t a, uint8_t b) { return (a+256+b)>>1; }",
        ];
        for optimize in [false, true] {
            for source in near_matches {
                let program = crate::compile(source, optimize).unwrap();
                let output = emit_program(&program).unwrap();
                assert!(!output.assembly.contains("    ror a\n"), "{source}");
                assert!(output.functions[0].code_bytes > 7, "{source}");
            }
        }
    }

    #[test]
    fn competing_lowerings_close_basic_handwritten_cost_gaps() {
        for (source, bytes, cycles, scratch) in [
            ("uint8_t f(uint8_t a, uint8_t b) { return a+b; }", 6, 14, 0),
            ("uint8_t f(uint8_t a, uint8_t b) { return a-b; }", 6, 14, 0),
            ("uint8_t f(uint8_t a) { return ~a; }", 5, 11, 0),
            ("uint8_t f(uint8_t a) { return a*3; }", 7, 16, 0),
            (
                "uint8_t f(uint8_t a, uint8_t b) { return (a^b)|((a&b)>>1); }",
                14,
                26,
                1,
            ),
            (
                "uint16_t f(uint16_t a, uint16_t b) { return a+b; }",
                13,
                26,
                0,
            ),
            (
                "uint16_t f(uint16_t a, uint16_t b) { return a-b; }",
                13,
                26,
                0,
            ),
        ] {
            for optimize in [false, true] {
                let program = crate::compile(source, optimize).unwrap();
                let best = emit_program(&program).unwrap();
                let stats = &best.functions[0];
                assert_eq!(
                    (stats.code_bytes, stats.cycles, stats.scratch_bytes),
                    (bytes, Some(cycles), scratch),
                    "{source}"
                );
                assert!(stats.selection_candidates > 1);
                let generic =
                    emit_program_with_selection(&program, true, SelectionPolicy::Generic).unwrap();
                let forced =
                    emit_program_with_selection(&program, true, SelectionPolicy::Candidate(0))
                        .unwrap();
                assert_eq!(generic.assembly, forced.assembly);
                assert!(stats.code_bytes <= generic.functions[0].code_bytes);
            }
        }
    }

    #[test]
    fn selection_policies_rank_actual_candidates_and_reject_missing_indices() {
        let program = crate::compile(
            "uint8_t f(uint8_t a, uint8_t b) { return ((a*7)^b)+(a&b); }",
            true,
        )
        .unwrap();
        for assembly_opt in [false, true] {
            let best =
                emit_program_with_selection(&program, assembly_opt, SelectionPolicy::Best).unwrap();
            let fastest =
                emit_program_with_selection(&program, assembly_opt, SelectionPolicy::Fastest)
                    .unwrap();
            for index in 0..best.functions[0].selection_candidates {
                let candidate = emit_program_with_selection(
                    &program,
                    assembly_opt,
                    SelectionPolicy::Candidate(index),
                )
                .unwrap();
                assert_eq!(candidate.functions[0].selected_candidate, index);
                assert!(best.functions[0].code_bytes <= candidate.functions[0].code_bytes);
                assert!(
                    fastest.functions[0].cycles.unwrap_or(u32::MAX)
                        <= candidate.functions[0].cycles.unwrap_or(u32::MAX)
                );
            }
            assert!(emit_program_with_selection(
                &program,
                assembly_opt,
                SelectionPolicy::Candidate(usize::MAX)
            )
            .unwrap_err()
            .contains("unavailable"));
        }
    }

    #[test]
    fn byte_shift_proof_rejects_high_bits_and_shared_word_dags() {
        for source in [
            "uint8_t f(uint16_t a) { return a>>4; }",
            "uint8_t f(int a) { return a>>4; }",
            "uint8_t f(uint8_t a) { return (a+128)>>1; }",
            "uint8_t f(uint16_t a) { return (a|255u)>>1; }",
            "uint8_t f(uint16_t a) { return (a&511u)>>1; }",
        ] {
            let program = crate::compile(source, false).unwrap();
            assert_eq!(
                emit_program(&program).unwrap().functions[0].selection_candidates,
                1,
                "{source}"
            );
        }
        for source in [
            "uint8_t f(uint16_t a) { return ((uint8_t)a)>>4; }",
            "uint8_t f(uint16_t a) { return (a&255u)>>4; }",
        ] {
            let program = crate::compile(source, false).unwrap();
            assert!(emit_program(&program).unwrap().functions[0].selection_candidates > 1);
        }
        // This has only O(n) SSA values but 2^n paths through shared operands.
        let mut source = "byte f(word a) { word x=a;".to_owned();
        for _ in 0..40 {
            source.push_str(" x=x&x;");
        }
        source.push_str(" return x>>1; }");
        let program = crate::compile(&source, false).unwrap();
        assert!(program.functions[0].instructions.len() < 96);
        assert_eq!(
            emit_program(&program).unwrap().functions[0].selection_candidates,
            1
        );
    }

    #[test]
    fn parameters_cannot_overrun_the_abi_window() {
        let params = (0..17)
            .map(|i| format!("uint16_t p{i}"))
            .collect::<Vec<_>>()
            .join(",");
        let program = crate::compile(
            &format!("uint16_t too_many({params}) {{ return p0; }}"),
            true,
        )
        .unwrap();
        assert!(emit_program(&program)
            .unwrap_err()
            .contains("parameters exceed"));
    }

    #[test]
    fn simultaneously_live_values_cannot_overrun_scratch() {
        let span = Span::default();
        let mut function = Function {
            name: "pressure".into(),
            cfg: None,
            params: vec![Param {
                name: "x".into(),
                ty: Type::U16,
                span,
            }],
            return_type: Type::U16,
            instructions: vec![
                Instruction {
                    dest: 0,
                    ty: Type::U16,
                    kind: InstKind::Param(0),
                    span,
                },
                Instruction {
                    dest: 1,
                    ty: Type::U16,
                    kind: InstKind::Const(1),
                    span,
                },
            ],
            return_value: 0,
            span,
        };
        let mut held = Vec::new();
        for _ in 0..90 {
            let dest = function.instructions.len();
            function.instructions.push(Instruction {
                dest,
                ty: Type::U16,
                kind: InstKind::Binary {
                    op: BinOp::Add,
                    lhs: 0,
                    rhs: 1,
                },
                span,
            });
            held.push(dest);
        }
        let mut sum = held[0];
        for value in held.into_iter().skip(1) {
            let dest = function.instructions.len();
            function.instructions.push(Instruction {
                dest,
                ty: Type::U16,
                kind: InstKind::Binary {
                    op: BinOp::Add,
                    lhs: sum,
                    rhs: value,
                },
                span,
            });
            sum = dest;
        }
        function.return_value = sum;
        assert!(emit_program(&Program {
            functions: vec![function],
            arrays: Vec::new(),
        })
        .unwrap_err()
        .contains("scratch storage exceeds"));
    }
}
