//! Native control-flow lowering. Locals have stable storage; SSA temporaries
//! share storage only when CFG liveness proves their lifetimes do not overlap.
//! No CPU emulation or runtime format parser is part of generated programs.
use super::*;
use crate::cfg::{Body, CompareOp, Inst, MemoryKind, NumberFormat, Terminator};
use crate::ir::Instruction;
use crate::Span;
use std::collections::BTreeSet;

mod aliases;
mod expressions;
mod loops;

struct Allocation {
    locals: Vec<u8>,
    values: Vec<Option<Location>>,
    extent: usize,
    argument_bytes: u16,
    /// These pure snapshots already occupy their source's stable storage.
    copies: BTreeSet<ValueId>,
}

// Only a final read whose sole use is this block's return can remain in the
// ABI registers. In particular, casts and other volatile operations are not
// crossed: a narrowed word read must still perform both byte transactions.
fn terminal_peeks(body: &Body) -> BTreeSet<ValueId> {
    let mut uses = vec![0usize; body.value_types.len()];
    for block in &body.blocks {
        for value in block
            .instructions
            .iter()
            .flat_map(Inst::operands)
            .chain(block.terminator.operands())
        {
            if let Some(count) = uses.get_mut(value) {
                *count += 1;
            }
        }
    }
    body.blocks
        .iter()
        .filter_map(
            |block| match (block.instructions.last(), &block.terminator) {
                (
                    Some(Inst::Peek { dest, .. } | Inst::ArrayLoad { dest, .. }),
                    Terminator::Return(value),
                ) if dest == value && uses.get(*dest) == Some(&1) => Some(*dest),
                _ => None,
            },
        )
        .collect()
}

fn optimized_index_maxima(body: &Body) -> Vec<u16> {
    let mut maxima = super::ranges::maxima(body);
    if body
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|inst| matches!(inst, Inst::Contract { .. } | Inst::Refine { .. }))
    {
        // The shared contract analysis also follows explicit local stores and
        // CFG joins. Intersect conservative bounds; never rewrite the original
        // value or infer a pre-guard fact from a later Refine snapshot.
        for (maximum, facts) in maxima
            .iter_mut()
            .zip(crate::contracts::value_facts(body, &[]))
        {
            *maximum = (*maximum).min(facts.max_bound());
        }
    }
    maxima
}

fn allocation(
    function: &Function,
    body: &Body,
    register_returns: &BTreeSet<ValueId>,
    optimize: bool,
) -> Result<Allocation, String> {
    let count = body.value_types.len();
    if body.blocks.is_empty() || body.entry >= body.blocks.len() {
        return Err("CFG has no valid entry block".into());
    }
    let mut arguments = Vec::new();
    let mut next = usize::from(ARG_BASE);
    for parameter in &function.params {
        if next + width(parameter.ty) > ARG_LIMIT {
            return Err("parameters exceed $20..$3f (32 bytes)".into());
        }
        arguments.push(next as u8);
        next += width(parameter.ty);
    }
    let argument_bytes = (next - usize::from(ARG_BASE)) as u16;
    let mut locations = vec![None; count];
    let mut definitions = vec![false; count];
    let mut needs_slot = vec![true; count];
    let mut copy_sources = vec![None; count];
    let mut copies = BTreeSet::new();
    for value in register_returns {
        needs_slot[*value] = false;
    }
    let blocks = body.blocks.len();
    let mut uses = vec![BTreeSet::new(); blocks];
    let mut defs = vec![BTreeSet::new(); blocks];
    for (block_id, block) in body.blocks.iter().enumerate() {
        for successor in block.terminator.successors() {
            if successor >= blocks {
                return Err("CFG branch target is out of range".into());
            }
        }
        for inst in &block.instructions {
            for value in inst.operands() {
                if value >= count {
                    return Err("CFG operand value is out of range".into());
                }
                if !defs[block_id].contains(&value) {
                    uses[block_id].insert(value);
                }
            }
            if let Some(dest) = inst.dest() {
                if dest >= count || definitions[dest] {
                    return Err("CFG values must have one definition and valid dense IDs".into());
                }
                definitions[dest] = true;
                defs[block_id].insert(dest);
            }
            match inst {
                Inst::Value(instruction) => {
                    if instruction.ty != body.value_types[instruction.dest] {
                        return Err("CFG value type table disagrees with definition".into());
                    }
                    match instruction.kind {
                        InstKind::Param(index) => {
                            let address = *arguments
                                .get(index)
                                .ok_or("CFG parameter index is out of range")?;
                            if instruction.ty != function.params[index].ty {
                                return Err("CFG parameter type disagrees with function ABI".into());
                            }
                            locations[instruction.dest] = Some(Location::Address(address));
                            needs_slot[instruction.dest] = false;
                        }
                        InstKind::Const(value) => {
                            locations[instruction.dest] =
                                Some(Location::Immediate(value & instruction.ty.mask()));
                            needs_slot[instruction.dest] = false;
                        }
                        InstKind::Cast(value)
                            if instruction.ty != Type::BytePtr
                                && body.value_types[value] != Type::BytePtr
                                && width(instruction.ty) <= width(body.value_types[value]) =>
                        {
                            copy_sources[instruction.dest] = Some(value);
                        }
                        _ => {}
                    }
                }
                Inst::Load { local, .. } | Inst::Store { local, .. }
                    if *local >= body.locals.len() =>
                {
                    return Err("CFG local index is out of range".into())
                }
                Inst::Call { .. } => {
                    return Err("CFG calls must be inlined before 6502 lowering".into())
                }
                Inst::Printf { .. } => {
                    return Err("printf must be specialized before 6502 lowering".into())
                }
                Inst::Contract { .. } => {
                    return Err("contracts must be resolved before 6502 lowering".into())
                }
                Inst::Refine { dest, value, .. }
                    if body.value_types[*dest] == body.value_types[*value] =>
                {
                    copy_sources[*dest] = Some(*value);
                }
                _ => {}
            }
        }
        for value in block.terminator.operands() {
            if value >= count {
                return Err("CFG terminator operand is out of range".into());
            }
            if !defs[block_id].contains(&value) {
                uses[block_id].insert(value);
            }
        }
    }
    if definitions.iter().any(|defined| !defined) {
        return Err("CFG value type table contains undefined values".into());
    }
    if optimize {
        // Before coloring, only arguments and constants have locations. Their
        // bits remain stable for the entire call, so sharing them does not
        // extend a mutable temporary's lifetime or require interference unions.
        // Resolve chains independently of block order and memoize failed roots
        // too, keeping a long chain rooted in computed storage linear-time.
        let mut resolved = vec![false; count];
        for start in 0..count {
            if resolved[start] {
                continue;
            }
            let mut path = Vec::new();
            let mut current = start;
            while !resolved[current] {
                if path.len() == count {
                    return Err("cyclic CFG refinement aliases".into());
                }
                path.push(current);
                if locations[current].is_some() {
                    break;
                }
                let Some(source) = copy_sources[current] else {
                    break;
                };
                current = source;
            }
            let stable = locations[current].filter(|location| match location {
                Location::Immediate(_) => true,
                Location::Address(address) => {
                    (usize::from(ARG_BASE)..ARG_LIMIT).contains(&usize::from(*address))
                }
            });
            for value in path {
                resolved[value] = true;
                if let Some(location) = stable {
                    locations[value] = Some(match location {
                        Location::Immediate(v) => {
                            Location::Immediate(v & body.value_types[value].mask())
                        }
                        other => other,
                    });
                    needs_slot[value] = false;
                    if copy_sources[value].is_some() {
                        copies.insert(value);
                    }
                }
            }
        }
    }
    let mut live_in = vec![BTreeSet::new(); blocks];
    let mut live_out = vec![BTreeSet::new(); blocks];
    loop {
        let mut changed = false;
        for block_id in (0..blocks).rev() {
            let mut output = BTreeSet::new();
            for successor in body.blocks[block_id].terminator.successors() {
                output.extend(live_in[successor].iter().copied());
            }
            let mut input = uses[block_id].clone();
            input.extend(output.difference(&defs[block_id]).copied());
            changed |= input != live_in[block_id] || output != live_out[block_id];
            live_in[block_id] = input;
            live_out[block_id] = output;
        }
        if !changed {
            break;
        }
    }
    let mut interference = vec![BTreeSet::new(); count];
    for (block_id, block) in body.blocks.iter().enumerate() {
        let mut live = live_out[block_id].clone();
        live.extend(block.terminator.operands());
        for inst in block.instructions.iter().rev() {
            if let Some(dest) = inst.dest() {
                // Selection may read either operand after writing part of the
                // result. Keep source storage distinct even at its last use.
                let mut simultaneous = live.clone();
                simultaneous.extend(inst.operands());
                for other in simultaneous {
                    if other != dest {
                        interference[dest].insert(other);
                        interference[other].insert(dest);
                    }
                }
                live.remove(&dest);
            }
            live.extend(inst.operands());
        }
    }
    let mut local_extent = 0usize;
    let mut locals = Vec::new();
    for local in &body.locals {
        if local_extent + width(local.ty) > TEMP_BYTES {
            return Err("CFG locals exceed the 176-byte scratch window".into());
        }
        locals.push(TEMP_BASE + local_extent as u8);
        local_extent += width(local.ty);
    }
    if optimize {
        for (value, local) in aliases::local_sources(body, &live_out, &copy_sources)
            .into_iter()
            .enumerate()
        {
            if let Some(local) = local {
                if !register_returns.contains(&value) {
                    locations[value] = Some(Location::Address(locals[local]));
                    needs_slot[value] = false;
                    copies.insert(value);
                }
            }
        }
    }
    // Highest degree first, then width and value ID: deterministic greedy
    // coloring, not a claim that every colorable graph will fit this ABI.
    let mut order: Vec<_> = (0..count).filter(|id| needs_slot[*id]).collect();
    order.sort_by_key(|id| {
        (
            std::cmp::Reverse(interference[*id].len()),
            std::cmp::Reverse(width(body.value_types[*id])),
            *id,
        )
    });
    let mut extent = local_extent;
    for value in order {
        let size = width(body.value_types[value]);
        let available = (local_extent..=TEMP_BYTES.saturating_sub(size))
            .find(|start| {
                interference[value]
                    .iter()
                    .all(|other| match locations[*other] {
                        Some(Location::Address(address)) if address >= TEMP_BASE => {
                            let other_start = usize::from(address - TEMP_BASE);
                            start + size <= other_start
                                || other_start + width(body.value_types[*other]) <= *start
                        }
                        _ => true,
                    })
            })
            .ok_or("CFG live values exceed the 176-byte scratch window")?;
        locations[value] = Some(Location::Address(TEMP_BASE + available as u8));
        extent = extent.max(available + size);
    }
    Ok(Allocation {
        locals,
        values: locations,
        extent,
        argument_bytes,
        copies,
    })
}

struct ControlEmitter<'a> {
    scalar: Emitter<'a>,
    serial: usize,
    optimize_memory: bool,
    arrays: &'a arrays::ArrayMap,
    index_maxima: Vec<u16>,
}

#[derive(Clone, Copy)]
enum ExpressionObjective {
    Size,
    Speed,
}

impl ExpressionObjective {
    fn rank(self, cost: machine::Cost, scratch: usize) -> (u32, u32, usize) {
        let cycles = cost.cycles.unwrap_or(u32::MAX);
        match self {
            Self::Size => (cost.bytes, cycles, scratch),
            Self::Speed => (cycles, cost.bytes, scratch),
        }
    }
}

/// Generic lowering is also the independent baseline for each expression.
/// Trials own their scratch allocator and nodes; a rejected plan cannot affect
/// the real emitter's storage, instruction stream or later label generation.
fn scalar_instruction(
    emitter: &mut Emitter<'_>,
    instruction: &Instruction,
    destination: u8,
) -> Result<(), String> {
    match instruction.kind {
        InstKind::Cast(value) => emitter.copy(value, destination, instruction.ty),
        InstKind::Unary { op, value } => emitter.unary(op, value, destination, instruction.ty),
        InstKind::Binary { op, lhs, rhs } => {
            emitter.binary(op, lhs, rhs, destination, instruction.ty, instruction.dest)?
        }
        _ => unreachable!("parameters and constants do not emit instructions"),
    }
    Ok(())
}

impl ControlEmitter<'_> {
    fn value(
        &mut self,
        instruction: &Instruction,
        types: &[Type],
        objective: Option<ExpressionObjective>,
    ) -> Result<bool, String> {
        let destination = self.destination(instruction.dest);
        let Some(objective) = objective else {
            scalar_instruction(&mut self.scalar, instruction, destination)?;
            return Ok(false);
        };
        // All CFG locations stay reserved. Only the free contiguous tail is
        // available to a fragment, and no fragment scratch survives its stores.
        let base = self
            .scalar
            .scratch
            .occupied
            .iter()
            .rposition(|occupied| *occupied)
            .map_or(0, |last| last + 1);
        let plans = expressions::alternatives(
            instruction,
            types,
            &self.scalar.locations,
            TEMP_BASE + base as u8,
            TEMP_BYTES - base,
            &format!("@cfg_expr_{}", instruction.dest),
        );
        if plans.is_empty() {
            scalar_instruction(&mut self.scalar, instruction, destination)?;
            return Ok(false);
        }
        let mut generic = Emitter {
            function: self.scalar.function,
            locations: self.scalar.locations.clone(),
            scratch: self.scalar.scratch.clone(),
            assembly: Assembly::new(),
        };
        scalar_instruction(&mut generic, instruction, destination)?;
        let mut measured = generic.assembly.nodes.clone();
        machine::optimize(&mut measured);
        let mut best = objective.rank(machine::cost(&measured)?, generic.scratch.extent);
        let mut selected = None;
        for plan in plans {
            let mut nodes = plan.nodes;
            nodes.push(Node::Instruction(MachineInstruction {
                opcode: Opcode::Sta,
                operand: Operand::ZeroPage(destination),
            }));
            if width(instruction.ty) == 2 {
                nodes.push(Node::Instruction(MachineInstruction {
                    opcode: Opcode::Stx,
                    operand: Operand::ZeroPage(destination + 1),
                }));
            }
            // A fragment enters with unknown registers/flags and completes its
            // destination before any following operation. Local optimization
            // needs no facts from outside this instruction's evaluation.
            machine::optimize(&mut nodes);
            let extent = self
                .scalar
                .scratch
                .extent
                .max(base + usize::from(plan.scratch));
            let rank = objective.rank(machine::cost(&nodes)?, extent);
            if rank < best {
                best = rank;
                selected = Some((nodes, extent));
            }
        }
        if let Some((nodes, extent)) = selected {
            self.scalar.assembly.nodes.extend(nodes);
            self.scalar.scratch.extent = extent;
            Ok(true)
        } else {
            self.scalar.assembly.nodes.extend(generic.assembly.nodes);
            self.scalar.scratch = generic.scratch;
            Ok(false)
        }
    }

    fn label(&mut self, purpose: &str) -> String {
        let label = format!("@cfg_{purpose}_{}", self.serial);
        self.serial += 1;
        label
    }
    fn emit(&mut self, opcode: Opcode, operand: Operand) {
        self.scalar.assembly.emit(opcode, operand);
    }
    fn implied(&mut self, opcode: Opcode) {
        self.emit(opcode, Operand::Implied);
    }
    fn immediate(&mut self, opcode: Opcode, value: u8) {
        self.emit(opcode, Operand::Immediate(value));
    }
    fn zp(&mut self, opcode: Opcode, address: u8) {
        self.emit(opcode, Operand::ZeroPage(address));
    }
    fn mark(&mut self, label: &str) {
        self.scalar.assembly.label(label);
    }
    fn jump(&mut self, label: &str) {
        self.emit(Opcode::Jmp, Operand::Label(label.into()));
    }
    // No CFG edge depends on the assembler accepting an out-of-range branch.
    fn conditional(&mut self, condition: Opcode, target: &str) {
        let inverse = match condition {
            Opcode::Bcc => Opcode::Bcs,
            Opcode::Bcs => Opcode::Bcc,
            Opcode::Beq => Opcode::Bne,
            Opcode::Bne => Opcode::Beq,
            Opcode::Bmi => Opcode::Bpl,
            Opcode::Bpl => Opcode::Bmi,
            Opcode::Bvc => Opcode::Bvs,
            Opcode::Bvs => Opcode::Bvc,
            _ => unreachable!(),
        };
        let skip = self.label("near");
        self.emit(inverse, Operand::Label(skip.clone()));
        self.jump(target);
        self.mark(&skip);
    }
    fn destination(&self, value: ValueId) -> u8 {
        match self.scalar.locations[value].expect("allocated CFG value") {
            Location::Address(address) => address,
            Location::Immediate(_) => unreachable!(),
        }
    }
    fn compare(
        &mut self,
        dest: ValueId,
        op: CompareOp,
        ty: Type,
        lhs: ValueId,
        rhs: ValueId,
    ) -> Result<(), String> {
        let yes = self.label("compare_true");
        let no = self.label("compare_false");
        let done = self.label("compare_done");
        if matches!(op, CompareOp::Eq | CompareOp::Ne) {
            for byte in 0..width(ty) {
                self.scalar.operand("lda", lhs, byte);
                self.scalar.operand("cmp", rhs, byte);
                self.conditional(Opcode::Bne, if op == CompareOp::Eq { &no } else { &yes });
            }
            self.jump(if op == CompareOp::Eq { &yes } else { &no });
        } else {
            let less = if matches!(op, CompareOp::Lt | CompareOp::Le) {
                &yes
            } else {
                &no
            };
            let greater = if matches!(op, CompareOp::Gt | CompareOp::Ge) {
                &yes
            } else {
                &no
            };
            if width(ty) == 2 {
                if ty.is_signed() {
                    let biased = self.scalar.scratch.alloc(1)?;
                    self.scalar.operand("lda", rhs, 1);
                    self.immediate(Opcode::Eor, 0x80);
                    self.zp(Opcode::Sta, biased);
                    self.scalar.operand("lda", lhs, 1);
                    self.immediate(Opcode::Eor, 0x80);
                    self.zp(Opcode::Cmp, biased);
                    self.scalar.scratch.free(biased, 1);
                } else {
                    self.scalar.operand("lda", lhs, 1);
                    self.scalar.operand("cmp", rhs, 1);
                }
                self.conditional(Opcode::Bcc, less);
                self.conditional(Opcode::Bne, greater);
            }
            self.scalar.operand("lda", lhs, 0);
            self.scalar.operand("cmp", rhs, 0);
            self.conditional(Opcode::Bcc, less);
            self.conditional(Opcode::Bne, greater);
            self.jump(if matches!(op, CompareOp::Le | CompareOp::Ge) {
                &yes
            } else {
                &no
            });
        }
        self.mark(&yes);
        self.immediate(Opcode::Lda, 1);
        self.jump(&done);
        self.mark(&no);
        self.immediate(Opcode::Lda, 0);
        self.mark(&done);
        let address = self.destination(dest);
        self.zp(Opcode::Sta, address);
        if width(self.scalar.function.value_type(dest)) == 2 {
            self.immediate(Opcode::Lda, 0);
            self.zp(Opcode::Sta, address + 1);
        }
        Ok(())
    }
    fn putchar(&mut self) {
        self.emit(Opcode::Jsr, Operand::Label("__eightbit_putchar".into()));
        // This external platform hook may clobber D. Restore the compiled-code
        // ABI here, rather than clearing decimal mode at every routine entry.
        self.implied(Opcode::Cld);
    }

    fn assert_condition(&mut self, condition: ValueId, site: u16) {
        let passed = self.label("assert_passed");
        self.scalar.operand("lda", condition, 0);
        if width(self.scalar.function.value_type(condition)) == 2 {
            self.scalar.operand("ora", condition, 1);
        }
        self.conditional(Opcode::Bne, &passed);
        self.immediate(Opcode::Lda, site as u8);
        self.immediate(Opcode::Ldx, (site >> 8) as u8);
        // This is a nonreturning platform boundary, not a subroutine call.
        // No refinement or subsequent memory access runs on the failed path.
        self.jump("__eightbit_assert_fail");
        self.mark(&passed);
    }

    fn memory_pointer(&mut self, address: ValueId) -> Result<(u8, bool), String> {
        if self.optimize_memory {
            // The allocator keeps each U16 slot contiguous and disjoint from
            // a read's destination. User memory cannot overwrite the reserved
            // argument/scratch ABI, so the original slot is a stable pointer.
            return Ok((self.destination(address), false));
        }
        let pointer = self.scalar.scratch.alloc(2)?;
        self.scalar.copy(address, pointer, Type::U16);
        Ok((pointer, true))
    }

    fn peek_return(&mut self, address: ValueId, kind: MemoryKind) {
        let offset = kind.address(0, BYTE_ORDER);
        match self.scalar.locations[address].expect("allocated address value") {
            Location::Immediate(base) => {
                self.emit(Opcode::Lda, Operand::Absolute(base.wrapping_add(offset)));
                if kind == MemoryKind::Word {
                    self.emit(Opcode::Ldx, Operand::Absolute(base.wrapping_add(1)));
                }
            }
            Location::Address(pointer) => {
                self.immediate(Opcode::Ldy, offset as u8);
                self.emit(Opcode::Lda, Operand::IndirectY(pointer));
                if kind == MemoryKind::Word {
                    // Preserve low-before-high volatile order while returning
                    // A/X. One balanced hardware-stack byte replaces a ZP slot.
                    self.implied(Opcode::Pha);
                    self.implied(Opcode::Iny);
                    self.emit(Opcode::Lda, Operand::IndirectY(pointer));
                    self.implied(Opcode::Tax);
                    self.implied(Opcode::Pla);
                }
            }
        }
    }

    fn peek(&mut self, dest: ValueId, address: ValueId, kind: MemoryKind) -> Result<(), String> {
        let destination = self.destination(dest);
        let bytes = if kind == MemoryKind::Word { 2 } else { 1 };
        let offset = kind.address(0, BYTE_ORDER);
        match self.scalar.locations[address].expect("allocated address value") {
            Location::Immediate(base) => {
                for byte in 0..bytes {
                    // Absolute intentionally bypasses private-ZP peepholes,
                    // even if the public address happens to be in page zero.
                    self.emit(
                        Opcode::Lda,
                        Operand::Absolute(base.wrapping_add(offset).wrapping_add(byte)),
                    );
                    self.zp(Opcode::Sta, destination + byte as u8);
                }
            }
            Location::Address(_) => {
                let (pointer, temporary) = self.memory_pointer(address)?;
                self.immediate(Opcode::Ldy, offset as u8);
                for byte in 0..bytes {
                    if byte != 0 {
                        self.implied(Opcode::Iny);
                    }
                    self.emit(Opcode::Lda, Operand::IndirectY(pointer));
                    self.zp(Opcode::Sta, destination + byte as u8);
                }
                if temporary {
                    self.scalar.scratch.free(pointer, 2);
                }
            }
        }
        Ok(())
    }

    fn poke(&mut self, address: ValueId, value: ValueId, kind: MemoryKind) -> Result<(), String> {
        let bytes = if kind == MemoryKind::Word { 2 } else { 1 };
        let offset = kind.address(0, BYTE_ORDER);
        match self.scalar.locations[address].expect("allocated address value") {
            Location::Immediate(base) => {
                for byte in 0..bytes {
                    self.scalar.operand("lda", value, byte);
                    self.emit(
                        Opcode::Sta,
                        Operand::Absolute(base.wrapping_add(offset).wrapping_add(byte as u16)),
                    );
                }
            }
            Location::Address(_) => {
                let (pointer, temporary) = self.memory_pointer(address)?;
                self.immediate(Opcode::Ldy, offset as u8);
                for byte in 0..bytes {
                    if byte != 0 {
                        self.implied(Opcode::Iny);
                    }
                    self.scalar.operand("lda", value, byte);
                    self.emit(Opcode::Sta, Operand::IndirectY(pointer));
                }
                if temporary {
                    self.scalar.scratch.free(pointer, 2);
                }
            }
        }
        Ok(())
    }

    fn array_address(
        &mut self,
        array: &str,
        index: ValueId,
        element_type: Type,
        store: bool,
    ) -> Result<Operand, String> {
        let info = self
            .arrays
            .get(array)
            .ok_or_else(|| format!("unknown array '{array}'"))?
            .clone();
        if info.element_type != element_type {
            return Err(format!("array '{array}' access has the wrong element type"));
        }
        if store && info.read_only {
            return Err(format!("cannot store into read-only array '{array}'"));
        }
        if let Some(Location::Immediate(constant)) = self.scalar.locations[index] {
            if (self.scalar.function.value_type(index).is_signed() && constant >= 0x8000)
                || usize::from(constant) >= info.length
            {
                return Err(format!("constant index is outside array '{array}'"));
            }
            let offset = constant.wrapping_mul(width(element_type) as u16);
            return Ok(Operand::AbsoluteLabel(info.label, offset));
        }
        let element_bytes = width(element_type);
        if self.optimize_memory
            && usize::from(self.index_maxima[index]).min(info.length - 1) <= 255 / element_bytes
        {
            // Defined C array accesses are in bounds. Either the object extent
            // or a conservative value bound proves the complete byte offset
            // fits Y; no linker alignment or high-byte truncation is assumed.
            if element_bytes == 1 {
                self.zp(Opcode::Ldy, self.destination(index));
            } else {
                self.scalar.operand("lda", index, 0);
                self.emit(Opcode::Asl, Operand::Accumulator);
                self.implied(Opcode::Tay);
            }
            return Ok(Operand::AbsoluteLabelY(info.label, 0));
        }
        let pointer = self.scalar.scratch.alloc(2)?;
        if self.optimize_memory {
            if element_bytes == 2 {
                self.scalar.operand("lda", index, 0);
                self.emit(Opcode::Asl, Operand::Accumulator);
                self.implied(Opcode::Tay);
                self.scalar.operand("lda", index, 1);
                self.emit(Opcode::Rol, Operand::Accumulator);
                self.implied(Opcode::Tax);
                self.implied(Opcode::Tya);
                self.implied(Opcode::Clc);
                self.emit(Opcode::Adc, Operand::LowByte(info.label.clone(), 0));
                self.zp(Opcode::Sta, pointer);
                self.implied(Opcode::Txa);
            } else {
                self.implied(Opcode::Clc);
                self.scalar.operand("lda", index, 0);
                self.emit(Opcode::Adc, Operand::LowByte(info.label.clone(), 0));
                self.zp(Opcode::Sta, pointer);
                self.scalar.operand("lda", index, 1);
            }
            // The high shifted index is in A and low-base addition's carry
            // survives STA/TXA/LDA. Only the final pointer is stored in ZP.
            self.emit(Opcode::Adc, Operand::HighByte(info.label, 0));
            self.zp(Opcode::Sta, pointer + 1);
            self.immediate(Opcode::Ldy, 0);
            return Ok(Operand::IndirectY(pointer));
        }
        self.scalar.operand("lda", index, 0);
        if width(element_type) == 2 {
            self.emit(Opcode::Asl, Operand::Accumulator);
        }
        self.zp(Opcode::Sta, pointer);
        self.scalar.operand("lda", index, 1);
        if width(element_type) == 2 {
            // LDA/STA preserve carry from the low-byte index shift.
            self.emit(Opcode::Rol, Operand::Accumulator);
        }
        self.zp(Opcode::Sta, pointer + 1);
        self.implied(Opcode::Clc);
        self.zp(Opcode::Lda, pointer);
        self.emit(Opcode::Adc, Operand::LowByte(info.label.clone(), 0));
        self.zp(Opcode::Sta, pointer);
        self.zp(Opcode::Lda, pointer + 1);
        self.emit(Opcode::Adc, Operand::HighByte(info.label, 0));
        self.zp(Opcode::Sta, pointer + 1);
        self.immediate(Opcode::Ldy, 0);
        Ok(Operand::IndirectY(pointer))
    }

    fn array_load(
        &mut self,
        dest: ValueId,
        array: &str,
        index: ValueId,
        element_type: Type,
        terminal: bool,
    ) -> Result<(), String> {
        let address = self.array_address(array, index, element_type, false)?;
        let destination = (!terminal).then(|| self.destination(dest));
        let word = width(element_type) == 2;
        match address {
            Operand::AbsoluteLabel(label, offset) => {
                self.emit(Opcode::Lda, Operand::AbsoluteLabel(label.clone(), offset));
                if let Some(destination) = destination {
                    self.zp(Opcode::Sta, destination);
                }
                if word {
                    self.emit(
                        if terminal { Opcode::Ldx } else { Opcode::Lda },
                        Operand::AbsoluteLabel(label, offset.wrapping_add(1)),
                    );
                    if let Some(destination) = destination {
                        self.zp(Opcode::Sta, destination + 1);
                    }
                }
            }
            Operand::AbsoluteLabelY(label, offset) => {
                self.emit(Opcode::Lda, Operand::AbsoluteLabelY(label.clone(), offset));
                if let Some(destination) = destination {
                    self.zp(Opcode::Sta, destination);
                }
                if word {
                    // Keep Y fixed. Incrementing Y would wrap at $ff; using a
                    // relocated base+1 preserves full native address carry.
                    self.emit(
                        if terminal { Opcode::Ldx } else { Opcode::Lda },
                        Operand::AbsoluteLabelY(label, offset.wrapping_add(1)),
                    );
                    if let Some(destination) = destination {
                        self.zp(Opcode::Sta, destination + 1);
                    }
                }
            }
            Operand::IndirectY(pointer) => {
                self.emit(Opcode::Lda, Operand::IndirectY(pointer));
                if let Some(destination) = destination {
                    self.zp(Opcode::Sta, destination);
                } else if word {
                    self.implied(Opcode::Pha);
                }
                if word {
                    self.implied(Opcode::Iny);
                    self.emit(Opcode::Lda, Operand::IndirectY(pointer));
                    if let Some(destination) = destination {
                        self.zp(Opcode::Sta, destination + 1);
                    } else {
                        self.implied(Opcode::Tax);
                        self.implied(Opcode::Pla);
                    }
                }
                self.scalar.scratch.free(pointer, 2);
            }
            _ => unreachable!("array address is absolute or indirect"),
        }
        Ok(())
    }

    fn array_store(
        &mut self,
        array: &str,
        index: ValueId,
        value: ValueId,
        element_type: Type,
    ) -> Result<(), String> {
        let address = self.array_address(array, index, element_type, true)?;
        for byte in 0..width(element_type) {
            let operand = match &address {
                Operand::AbsoluteLabel(label, offset) => {
                    Operand::AbsoluteLabel(label.clone(), offset.wrapping_add(byte as u16))
                }
                Operand::AbsoluteLabelY(label, offset) => {
                    Operand::AbsoluteLabelY(label.clone(), offset.wrapping_add(byte as u16))
                }
                Operand::IndirectY(pointer) => {
                    if byte != 0 {
                        self.implied(Opcode::Iny);
                    }
                    Operand::IndirectY(*pointer)
                }
                _ => unreachable!("array address is absolute or indirect"),
            };
            self.scalar.operand("lda", value, byte);
            self.emit(Opcode::Sta, operand);
        }
        if let Operand::IndirectY(pointer) = address {
            self.scalar.scratch.free(pointer, 2);
        }
        Ok(())
    }

    fn padding(&mut self, address: u8, character: u8) {
        let top = self.label("padding");
        let done = self.label("padding_done");
        self.mark(&top);
        self.zp(Opcode::Lda, address);
        self.conditional(Opcode::Beq, &done);
        self.immediate(Opcode::Lda, character);
        self.putchar();
        self.zp(Opcode::Dec, address);
        self.jump(&top);
        self.mark(&done);
    }

    fn print_number(&mut self, value: ValueId, format: &NumberFormat) -> Result<(), String> {
        if !matches!(format.radix, 10 | 16) {
            return Err("number output supports only decimal and hexadecimal".into());
        }
        let digits: u8 = if format.radix == 10 { 5 } else { 4 };
        // remainder(2), negative, significant digit count, padding count,
        // and the five/four raw digits. Nothing stays live in A/X/Y at a call.
        let size = 5 + usize::from(digits);
        let base = self.scalar.scratch.alloc(size)?;
        let negative = base + 2;
        let count = base + 3;
        let padding = base + 4;
        let buffer = base + 5;
        self.scalar.copy(value, base, Type::U16);
        self.immediate(Opcode::Lda, 0);
        self.zp(Opcode::Sta, negative);
        if format.signed {
            let positive = self.label("positive");
            self.zp(Opcode::Lda, base + 1);
            self.conditional(Opcode::Bpl, &positive);
            self.immediate(Opcode::Lda, 1);
            self.zp(Opcode::Sta, negative);
            // Unsigned two's-complement magnitude also handles -32768.
            self.implied(Opcode::Sec);
            self.immediate(Opcode::Lda, 0);
            self.zp(Opcode::Sbc, base);
            self.zp(Opcode::Sta, base);
            self.immediate(Opcode::Lda, 0);
            self.zp(Opcode::Sbc, base + 1);
            self.zp(Opcode::Sta, base + 1);
            self.mark(&positive);
        }
        if format.radix == 10 {
            // Fixed decimal place values specialize the conversion to 16 bits;
            // each loop performs at most nine subtractions, with no division.
            for (index, place) in [10000u16, 1000, 100, 10, 1].into_iter().enumerate() {
                let digit = buffer + index as u8;
                let top = self.label("decimal_digit");
                let subtract = self.label("decimal_subtract");
                let done = self.label("decimal_done");
                self.immediate(Opcode::Lda, 0);
                self.zp(Opcode::Sta, digit);
                self.mark(&top);
                self.zp(Opcode::Lda, base + 1);
                self.immediate(Opcode::Cmp, (place >> 8) as u8);
                self.conditional(Opcode::Bcc, &done);
                self.conditional(Opcode::Bne, &subtract);
                self.zp(Opcode::Lda, base);
                self.immediate(Opcode::Cmp, place as u8);
                self.conditional(Opcode::Bcc, &done);
                self.mark(&subtract);
                self.implied(Opcode::Sec);
                self.zp(Opcode::Lda, base);
                self.immediate(Opcode::Sbc, place as u8);
                self.zp(Opcode::Sta, base);
                self.zp(Opcode::Lda, base + 1);
                self.immediate(Opcode::Sbc, (place >> 8) as u8);
                self.zp(Opcode::Sta, base + 1);
                self.zp(Opcode::Inc, digit);
                self.jump(&top);
                self.mark(&done);
            }
        } else {
            for index in 0..4 {
                self.zp(Opcode::Lda, base + u8::from(index < 2));
                if index % 2 == 0 {
                    for _ in 0..4 {
                        self.emit(Opcode::Lsr, Operand::Accumulator);
                    }
                }
                self.immediate(Opcode::And, 15);
                self.zp(Opcode::Sta, buffer + index);
            }
        }
        self.immediate(Opcode::Lda, 1);
        self.zp(Opcode::Sta, count);
        let counted = self.label("digits_counted");
        for index in 0..digits - 1 {
            let next = self.label("leading_zero");
            self.zp(Opcode::Lda, buffer + index);
            self.conditional(Opcode::Beq, &next);
            self.immediate(Opcode::Lda, digits - index);
            self.zp(Opcode::Sta, count);
            self.jump(&counted);
            self.mark(&next);
        }
        self.mark(&counted);
        if format.min_width != 0 {
            let no_padding = self.label("no_padding");
            let padding_ready = self.label("padding_ready");
            self.zp(Opcode::Lda, count);
            self.implied(Opcode::Clc);
            self.zp(Opcode::Adc, negative);
            self.zp(Opcode::Sta, padding);
            self.immediate(Opcode::Cmp, format.min_width);
            self.conditional(Opcode::Bcs, &no_padding);
            self.immediate(Opcode::Lda, format.min_width);
            self.implied(Opcode::Sec);
            self.zp(Opcode::Sbc, padding);
            self.zp(Opcode::Sta, padding);
            self.jump(&padding_ready);
            self.mark(&no_padding);
            self.immediate(Opcode::Lda, 0);
            self.zp(Opcode::Sta, padding);
            self.mark(&padding_ready);
            if !format.zero_pad {
                self.padding(padding, b' ');
            }
        }
        if format.signed {
            let no_sign = self.label("no_sign");
            self.zp(Opcode::Lda, negative);
            self.conditional(Opcode::Beq, &no_sign);
            self.immediate(Opcode::Lda, b'-');
            self.putchar();
            self.mark(&no_sign);
        }
        if format.min_width != 0 && format.zero_pad {
            self.padding(padding, b'0');
        }
        for index in 0..digits {
            let skip = self.label("skip_digit");
            self.zp(Opcode::Lda, count);
            self.immediate(Opcode::Cmp, digits - index);
            self.conditional(Opcode::Bcc, &skip);
            self.zp(Opcode::Lda, buffer + index);
            if format.radix == 16 {
                let decimal = self.label("hex_decimal");
                let ready = self.label("hex_ready");
                self.immediate(Opcode::Cmp, 10);
                self.conditional(Opcode::Bcc, &decimal);
                self.implied(Opcode::Clc);
                self.immediate(
                    Opcode::Adc,
                    if format.uppercase {
                        b'A' - 10
                    } else {
                        b'a' - 10
                    },
                );
                self.jump(&ready);
                self.mark(&decimal);
                self.implied(Opcode::Clc);
                self.immediate(Opcode::Adc, b'0');
                self.mark(&ready);
            } else {
                self.implied(Opcode::Clc);
                self.immediate(Opcode::Adc, b'0');
            }
            self.putchar();
            self.mark(&skip);
        }
        self.scalar.scratch.free(base, size);
        Ok(())
    }
}

pub(super) fn emit_function(
    function: &Function,
    body: &Body,
    optimize_assembly: bool,
    arrays: &arrays::ArrayMap,
) -> Result<(String, FunctionStats), String> {
    emit_with_expressions(function, body, optimize_assembly, arrays, None).map(|(output, _)| output)
}

/// Evaluate two bounded local objectives, then let the ordinary whole-function
/// ranking compare their final machine code with generic and counted plans.
pub(super) fn expression_alternatives(
    function: &Function,
    body: &Body,
    arrays: &arrays::ArrayMap,
) -> Result<Vec<(String, FunctionStats)>, String> {
    let mut alternatives = Vec::new();
    for (objective, name) in [
        (ExpressionObjective::Size, "cfg-expression-size"),
        (ExpressionObjective::Speed, "cfg-expression-speed"),
    ] {
        let (mut output, replacements) =
            emit_with_expressions(function, body, true, arrays, Some(objective))?;
        if replacements != 0 {
            output.1.selection_name = name.into();
            alternatives.push(output);
        }
    }
    Ok(alternatives)
}

fn emit_with_expressions(
    function: &Function,
    body: &Body,
    optimize_assembly: bool,
    arrays: &arrays::ArrayMap,
    objective: Option<ExpressionObjective>,
) -> Result<((String, FunctionStats), usize), String> {
    let mut replacements = 0;
    let register_returns = if optimize_assembly {
        terminal_peeks(body)
    } else {
        BTreeSet::new()
    };
    let selections = if optimize_assembly {
        loops::select(body)
    } else {
        loops::Selections::default()
    };
    let no_storage = register_returns
        .union(&selections.omitted)
        .copied()
        .collect();
    let allocation = allocation(function, body, &no_storage, optimize_assembly)?;
    // Reuse scalar lowering without pretending CFG instruction order is SSA
    // order: only its type lookup and explicit allocated locations are needed.
    let mut typed = function.clone();
    typed.cfg = None;
    typed.instructions = body
        .value_types
        .iter()
        .enumerate()
        .map(|(dest, ty)| Instruction {
            dest,
            ty: *ty,
            kind: InstKind::Const(0),
            span: Span::default(),
        })
        .collect();
    let mut scratch = Scratch::new();
    scratch.occupied[..allocation.extent].fill(true);
    scratch.extent = allocation.extent;
    let mut emitter = ControlEmitter {
        scalar: Emitter {
            function: &typed,
            locations: allocation.values,
            scratch,
            assembly: Assembly::new(),
        },
        serial: 0,
        optimize_memory: optimize_assembly,
        arrays,
        index_maxima: if optimize_assembly {
            optimized_index_maxima(body)
        } else {
            vec![u16::MAX; body.value_types.len()]
        },
    };
    let output_used = body
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|inst| matches!(inst, Inst::PutChar { .. } | Inst::PrintNumber { .. }));
    if output_used {
        emitter
            .scalar
            .assembly
            .directive(Directive::Import("__eightbit_putchar".into()));
    }
    if body
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|inst| matches!(inst, Inst::Assert { .. }))
    {
        emitter
            .scalar
            .assembly
            .directive(Directive::Import("__eightbit_assert_fail".into()));
    }
    emitter.scalar.assembly.comment(format!(
        "{}: CFG lowering, {} locals",
        function.name,
        body.locals.len()
    ));
    emitter
        .scalar
        .assembly
        .directive(Directive::Export(format!("_{}", function.name)));
    emitter
        .scalar
        .assembly
        .directive(Directive::Proc(format!("_{}", function.name)));
    if !optimize_assembly || body.entry != 0 {
        emitter.jump(&format!("@block_{}", body.entry));
    }
    for (block_id, block) in body.blocks.iter().enumerate() {
        emitter.mark(&format!("@block_{block_id}"));
        for (position, inst) in block.instructions.iter().enumerate() {
            if inst.dest().is_some_and(|dest| {
                selections.omitted.contains(&dest) || allocation.copies.contains(&dest)
            }) {
                continue;
            }
            if let Some(update) = selections.updates.get(&(block_id, position)) {
                loops::emit_update(&mut emitter, *update, body, &allocation.locals);
                continue;
            }
            match inst {
                Inst::Value(instruction) => {
                    match instruction.kind {
                        InstKind::Param(_) | InstKind::Const(_) => continue,
                        _ => {}
                    }
                    replacements +=
                        usize::from(emitter.value(instruction, &body.value_types, objective)?);
                }
                Inst::Load { dest, local, .. } => {
                    let destination = emitter.destination(*dest);
                    for byte in 0..width(body.value_types[*dest]) {
                        if byte < width(body.locals[*local].ty) {
                            emitter.zp(Opcode::Lda, allocation.locals[*local] + byte as u8);
                        } else {
                            emitter.immediate(Opcode::Lda, 0);
                        }
                        emitter.zp(Opcode::Sta, destination + byte as u8);
                    }
                }
                Inst::Store { local, value, .. } => {
                    emitter
                        .scalar
                        .copy(*value, allocation.locals[*local], body.locals[*local].ty)
                }
                Inst::Refine { dest, value, .. } => {
                    let identical = match (
                        emitter.scalar.locations[*dest],
                        emitter.scalar.locations[*value],
                    ) {
                        (Some(Location::Address(a)), Some(Location::Address(b))) => a == b,
                        (Some(Location::Immediate(a)), Some(Location::Immediate(b))) => a == b,
                        _ => false,
                    };
                    if identical {
                        continue;
                    }
                    let destination = emitter.destination(*dest);
                    emitter
                        .scalar
                        .copy(*value, destination, body.value_types[*dest]);
                }
                Inst::Assert {
                    condition, site, ..
                } => emitter.assert_condition(*condition, *site),
                Inst::ArrayLoad {
                    dest,
                    array,
                    index,
                    element_type,
                    ..
                } => emitter.array_load(
                    *dest,
                    array,
                    *index,
                    *element_type,
                    register_returns.contains(dest),
                )?,
                Inst::ArrayStore {
                    array,
                    index,
                    value,
                    element_type,
                    ..
                } => emitter.array_store(array, *index, *value, *element_type)?,
                Inst::Compare {
                    dest,
                    op,
                    operand_type,
                    lhs,
                    rhs,
                    ..
                } => emitter.compare(*dest, *op, *operand_type, *lhs, *rhs)?,
                Inst::PutChar { value, .. } => {
                    emitter.scalar.operand("lda", *value, 0);
                    emitter.putchar();
                }
                Inst::PrintNumber { value, format, .. } => emitter.print_number(*value, format)?,
                Inst::Peek {
                    dest,
                    address,
                    kind,
                    ..
                } => {
                    if register_returns.contains(dest) {
                        emitter.peek_return(*address, *kind);
                    } else {
                        emitter.peek(*dest, *address, *kind)?;
                    }
                }
                Inst::Poke {
                    address,
                    value,
                    kind,
                    ..
                } => emitter.poke(*address, *value, *kind)?,
                Inst::Call { .. } | Inst::Printf { .. } | Inst::Contract { .. } => {
                    unreachable!("rejected before allocation")
                }
            }
        }
        match block.terminator {
            Terminator::Jump(target) => {
                if !optimize_assembly || target != block_id + 1 {
                    emitter.jump(&format!("@block_{target}"));
                }
            }
            Terminator::Branch {
                condition,
                then_block,
                else_block,
            } => {
                if let Some(comparison) = selections.comparisons.get(&block_id) {
                    loops::emit_comparison(
                        &mut emitter,
                        *comparison,
                        then_block,
                        else_block,
                        block_id + 1,
                    )?;
                    continue;
                }
                emitter.scalar.operand("lda", condition, 0);
                if width(body.value_types[condition]) == 2 {
                    emitter.scalar.operand("ora", condition, 1);
                }
                if optimize_assembly && then_block == block_id + 1 {
                    emitter.conditional(Opcode::Beq, &format!("@block_{else_block}"));
                } else {
                    emitter.conditional(Opcode::Bne, &format!("@block_{then_block}"));
                    if !optimize_assembly || else_block != block_id + 1 {
                        emitter.jump(&format!("@block_{else_block}"));
                    }
                }
            }
            Terminator::Return(value) => {
                if !register_returns.contains(&value) {
                    emitter.scalar.operand("lda", value, 0);
                    if width(function.return_type) == 2 {
                        emitter.scalar.operand("ldx", value, 1);
                    }
                }
                emitter.implied(Opcode::Rts);
            }
            Terminator::Unreachable => {
                let trap = emitter.label("unreachable");
                emitter.mark(&trap);
                emitter.jump(&trap);
            }
        }
    }
    let extent = emitter.scalar.scratch.extent as u16;
    let mut result = finish_assembly(
        emitter.scalar.assembly,
        function,
        allocation.argument_bytes,
        extent,
        optimize_assembly,
    )?;
    result.1.selection_name = "cfg".into();
    result.1.cycles = None;
    Ok((result, replacements))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cfg::{Block, Local};
    use crate::ir::Param;

    fn emit_function(
        function: &Function,
        body: &Body,
        optimize: bool,
    ) -> Result<(String, FunctionStats), String> {
        super::emit_function(function, body, optimize, &arrays::ArrayMap::new())
    }

    fn value(dest: usize, ty: Type, kind: InstKind) -> Inst {
        Inst::Value(Instruction {
            dest,
            ty,
            kind,
            span: Span::default(),
        })
    }
    fn function(body: Body) -> Function {
        Function {
            name: "cfg_test".into(),
            params: vec![Param {
                name: "limit".into(),
                ty: Type::U16,
                span: Span::default(),
            }],
            return_type: Type::U16,
            instructions: vec![],
            return_value: 0,
            span: Span::default(),
            cfg: Some(body),
        }
    }
    fn counter() -> Function {
        let span = Span::default();
        function(Body {
            locals: vec![Local {
                name: "counter".into(),
                ty: Type::U16,
            }],
            value_types: vec![Type::U16; 6],
            entry: 0,
            blocks: vec![
                Block {
                    instructions: vec![
                        value(0, Type::U16, InstKind::Param(0)),
                        value(1, Type::U16, InstKind::Const(0)),
                        value(2, Type::U16, InstKind::Const(1)),
                        Inst::Store {
                            local: 0,
                            value: 1,
                            span,
                        },
                    ],
                    terminator: Terminator::Jump(1),
                },
                Block {
                    instructions: vec![
                        Inst::Load {
                            dest: 3,
                            local: 0,
                            span,
                        },
                        Inst::Compare {
                            dest: 5,
                            op: CompareOp::Lt,
                            operand_type: Type::U16,
                            lhs: 3,
                            rhs: 0,
                            span,
                        },
                    ],
                    terminator: Terminator::Branch {
                        condition: 5,
                        then_block: 2,
                        else_block: 3,
                    },
                },
                Block {
                    instructions: vec![
                        value(
                            4,
                            Type::U16,
                            InstKind::Binary {
                                op: BinOp::Add,
                                lhs: 3,
                                rhs: 2,
                            },
                        ),
                        Inst::Store {
                            local: 0,
                            value: 4,
                            span,
                        },
                    ],
                    terminator: Terminator::Jump(1),
                },
                Block {
                    instructions: vec![],
                    terminator: Terminator::Return(3),
                },
            ],
        })
    }

    #[test]
    fn loop_coloring_keeps_live_operands_distinct_and_reuses_dead_values() {
        let function = counter();
        let body = function.cfg.as_ref().unwrap();
        let layout = allocation(&function, body, &BTreeSet::new(), false).unwrap();
        let address = |id: usize| match layout.values[id].unwrap() {
            Location::Address(address) => address,
            _ => panic!(),
        };
        assert_eq!(address(0), ARG_BASE);
        assert_eq!(layout.locals, vec![TEMP_BASE]);
        assert_ne!(address(3), address(4));
        assert_ne!(address(3), address(5));
        assert_eq!(address(4), address(5));
        assert_eq!(layout.extent, 6);
        let (assembly, stats) = emit_function(&function, body, true).unwrap();
        assert_eq!(stats.selection_name, "cfg");
        assert_eq!(stats.argument_bytes, 2);
        assert_eq!(stats.cycles, None);
        assert!(!assembly.contains(".import"));
        // Local update/compare branches have fixed short spans. Actual CFG
        // transfers use absolute JMP, including the backward edge.
        for line in assembly.lines().filter(|line| line.starts_with("    b")) {
            assert!(
                line.contains("@cfg_near_")
                    || line.contains("@cfg_compare_decision_")
                    || line.contains("@cfg_update_"),
                "{line}"
            );
        }
        assert!(assembly.contains("jmp @block_1"));
    }

    #[test]
    fn output_is_format_specialized_and_restores_decimal_mode_after_each_call() {
        for radix in [10, 16] {
            let mut function = counter();
            let body = function.cfg.as_mut().unwrap();
            body.blocks[3].instructions.push(Inst::PrintNumber {
                value: 3,
                format: NumberFormat {
                    radix,
                    signed: true,
                    uppercase: true,
                    min_width: 255,
                    zero_pad: true,
                },
                span: Span::default(),
            });
            let (assembly, stats) =
                emit_function(&function, function.cfg.as_ref().unwrap(), true).unwrap();
            assert!(assembly.contains(".import __eightbit_putchar"));
            assert_eq!(
                assembly.matches("jsr __eightbit_putchar").count(),
                assembly.matches("jsr __eightbit_putchar\n    cld").count()
            );
            assert_eq!(
                assembly.lines().filter(|line| line.trim() == "cld").count(),
                assembly.matches("jsr __eightbit_putchar").count()
            );
            assert_eq!(assembly.contains("@cfg_decimal_digit"), radix == 10);
            assert!(stats.scratch_bytes <= 17);
            assert!(stats.code_bytes > 127); // Long format blocks are intentional.
        }
    }

    #[test]
    fn invalid_cfg_and_unlowered_effects_fail_before_serialization() {
        let mut function = counter();
        let body = function.cfg.as_mut().unwrap();
        body.blocks[0].terminator = Terminator::Jump(99);
        assert!(allocation(
            &function,
            function.cfg.as_ref().unwrap(),
            &BTreeSet::new(),
            false
        )
        .err()
        .unwrap()
        .contains("branch target"));
        let mut function = counter();
        function.cfg.as_mut().unwrap().blocks[0]
            .instructions
            .push(Inst::Printf {
                format: "%u".into(),
                args: vec![0],
                span: Span::default(),
            });
        assert!(allocation(
            &function,
            function.cfg.as_ref().unwrap(),
            &BTreeSet::new(),
            false
        )
        .err()
        .unwrap()
        .contains("specialized"));
        let mut function = counter();
        function.cfg.as_mut().unwrap().locals = (0..89)
            .map(|i| Local {
                name: format!("local{i}"),
                ty: Type::U16,
            })
            .collect();
        assert!(allocation(
            &function,
            function.cfg.as_ref().unwrap(),
            &BTreeSet::new(),
            false
        )
        .err()
        .unwrap()
        .contains("locals exceed"));
    }

    #[test]
    fn debug_contract_guard_checks_full_condition_before_refinement_copy() {
        let span = Span::default();
        for ty in [Type::U8, Type::U16] {
            let mut function = function(Body {
                locals: vec![],
                value_types: vec![ty; 2],
                entry: 0,
                blocks: vec![Block {
                    instructions: vec![
                        value(0, ty, InstKind::Param(0)),
                        Inst::Assert {
                            condition: 0,
                            site: 0xbeef,
                            span,
                        },
                        Inst::Refine {
                            dest: 1,
                            value: 0,
                            constraint: crate::cfg::ValueConstraint {
                                intervals: vec![(1, ty.mask())],
                                known_zero: 0,
                                known_one: 0,
                            },
                            span,
                        },
                    ],
                    terminator: Terminator::Return(1),
                }],
            });
            function.params[0].ty = ty;
            function.return_type = ty;
            crate::cfg::verify(&function).unwrap();
            for optimize in [false, true] {
                let (assembly, stats) =
                    emit_function(&function, function.cfg.as_ref().unwrap(), optimize).unwrap();
                assert!(assembly.contains(".import __eightbit_assert_fail"));
                assert_eq!(assembly.contains("ora $21"), ty == Type::U16);
                let failure = assembly
                    .find("lda #$ef\n    ldx #$be\n    jmp __eightbit_assert_fail")
                    .unwrap();
                if optimize {
                    assert!(!assembly.contains("sta $40"));
                    assert!(failure < assembly.rfind("lda $20").unwrap());
                } else {
                    let copy = assembly.find("lda $20\n    sta $40").unwrap();
                    assert!(failure < copy);
                }
                assert!(!assembly.contains("jsr __eightbit_assert_fail"));
                assert_eq!(
                    stats.scratch_bytes,
                    if optimize { 0 } else { width(ty) as u16 }
                );
            }
            function.cfg.as_mut().unwrap().blocks[0]
                .instructions
                .remove(1);
            let (assembly, _) =
                emit_function(&function, function.cfg.as_ref().unwrap(), true).unwrap();
            assert!(!assembly.contains("__eightbit_assert_fail"));
        }
    }

    #[test]
    fn unresolved_contract_is_rejected_before_native_emission() {
        let mut function = counter();
        function.cfg.as_mut().unwrap().blocks[0]
            .instructions
            .push(Inst::Contract {
                condition: 0,
                kind: crate::cfg::ContractKind::Assume,
                site: 1,
                span: Span::default(),
            });
        assert!(
            emit_function(&function, function.cfg.as_ref().unwrap(), true)
                .unwrap_err()
                .contains("contracts must be resolved")
        );
    }

    #[test]
    fn stable_refinement_aliases_follow_dominance_without_rewriting_earlier_uses() {
        let span = Span::default();
        let refine = |dest, value| Inst::Refine {
            dest,
            value,
            constraint: crate::cfg::ValueConstraint {
                intervals: vec![(0, 127)],
                known_zero: 0,
                known_one: 0,
            },
            span,
        };
        let mut types = vec![Type::U16; 8];
        types[6] = Type::I16;
        let function = function(Body {
            locals: vec![],
            value_types: types,
            entry: 0,
            blocks: vec![
                Block {
                    instructions: vec![
                        value(0, Type::U16, InstKind::Param(0)),
                        value(3, Type::U16, InstKind::Const(7)),
                        value(5, Type::U16, InstKind::Const(0x4000)),
                        value(7, Type::U16, InstKind::Const(128)),
                        Inst::Poke {
                            address: 5,
                            value: 0,
                            kind: MemoryKind::Word,
                            span,
                        },
                        Inst::Compare {
                            dest: 6,
                            op: CompareOp::Lt,
                            operand_type: Type::U16,
                            lhs: 0,
                            rhs: 7,
                            span,
                        },
                        Inst::Assert {
                            condition: 6,
                            site: 1,
                            span,
                        },
                    ],
                    terminator: Terminator::Jump(2),
                },
                Block {
                    instructions: vec![refine(2, 1), refine(4, 3)],
                    terminator: Terminator::Return(2),
                },
                Block {
                    instructions: vec![refine(1, 0)],
                    terminator: Terminator::Jump(1),
                },
            ],
        });
        crate::cfg::verify(&function).unwrap();
        let body = function.cfg.as_ref().unwrap();
        let layout = allocation(&function, body, &BTreeSet::new(), true).unwrap();
        for id in [0, 1, 2] {
            assert!(matches!(
                layout.values[id],
                Some(Location::Address(ARG_BASE))
            ));
        }
        for id in [3, 4] {
            assert!(matches!(layout.values[id], Some(Location::Immediate(7))));
        }
        assert_eq!(layout.extent, 2); // Only the pre-refinement comparison needs storage.
        let maxima = optimized_index_maxima(body);
        assert_eq!(maxima[0], 65535);
        assert_eq!(maxima[1], 127);
        assert_eq!(maxima[2], 127);
        let (assembly, _) = emit_function(&function, body, true).unwrap();
        let original = assembly.find("lda $21\n    sta a:$4001").unwrap();
        let guard = assembly.find("jmp __eightbit_assert_fail").unwrap();
        assert!(original < guard);
        assert!(!assembly.contains("sta $20"));
        assert!(!assembly.contains("sta $21"));
    }

    #[test]
    fn refinements_of_computed_values_keep_distinct_scratch_storage() {
        let span = Span::default();
        let function = function(Body {
            locals: vec![],
            value_types: vec![Type::U16; 4],
            entry: 0,
            blocks: vec![Block {
                instructions: vec![
                    value(0, Type::U16, InstKind::Param(0)),
                    value(1, Type::U16, InstKind::Const(1)),
                    value(
                        2,
                        Type::U16,
                        InstKind::Binary {
                            op: BinOp::Add,
                            lhs: 0,
                            rhs: 1,
                        },
                    ),
                    Inst::Refine {
                        dest: 3,
                        value: 2,
                        constraint: crate::cfg::ValueConstraint::full(Type::U16),
                        span,
                    },
                ],
                terminator: Terminator::Return(3),
            }],
        });
        let layout = allocation(
            &function,
            function.cfg.as_ref().unwrap(),
            &BTreeSet::new(),
            true,
        )
        .unwrap();
        let (Some(Location::Address(source)), Some(Location::Address(dest))) =
            (layout.values[2], layout.values[3])
        else {
            panic!()
        };
        assert!(source >= TEMP_BASE && dest >= TEMP_BASE);
        assert_ne!(source, dest);
        assert_eq!(layout.extent, 4);
    }

    #[test]
    fn shared_index_facts_follow_local_copies_but_not_later_mutations() {
        let span = Span::default();
        let mut body = Body {
            locals: vec![Local {
                name: "index".into(),
                ty: Type::U16,
            }],
            value_types: vec![Type::U16; 3],
            entry: 0,
            blocks: vec![
                Block {
                    instructions: vec![
                        value(0, Type::U16, InstKind::Param(0)),
                        Inst::Refine {
                            dest: 1,
                            value: 0,
                            constraint: crate::cfg::ValueConstraint {
                                intervals: vec![(0, 127)],
                                known_zero: 0,
                                known_one: 0,
                            },
                            span,
                        },
                        Inst::Store {
                            local: 0,
                            value: 1,
                            span,
                        },
                    ],
                    terminator: Terminator::Jump(1),
                },
                Block {
                    instructions: vec![Inst::Load {
                        dest: 2,
                        local: 0,
                        span,
                    }],
                    terminator: Terminator::Return(2),
                },
            ],
        };
        assert_eq!(super::super::ranges::maxima(&body), vec![65535, 127, 65535]);
        assert_eq!(optimized_index_maxima(&body), vec![65535, 127, 127]);
        body.blocks[1].instructions.insert(
            0,
            Inst::Store {
                local: 0,
                value: 0,
                span,
            },
        );
        assert_eq!(optimized_index_maxima(&body), vec![65535, 127, 65535]);

        // A backedge can introduce every word value even though the initial
        // value is bounded. Do not reuse the initial assumption as an invariant.
        body.blocks[1].instructions.remove(0);
        body.value_types.extend([Type::U16, Type::U16]);
        body.blocks[0]
            .instructions
            .push(value(3, Type::U16, InstKind::Const(1)));
        body.blocks[1].instructions.extend([
            value(
                4,
                Type::U16,
                InstKind::Binary {
                    op: BinOp::Add,
                    lhs: 2,
                    rhs: 3,
                },
            ),
            Inst::Store {
                local: 0,
                value: 4,
                span,
            },
        ]);
        body.blocks[1].terminator = Terminator::Jump(1);
        assert_eq!(
            optimized_index_maxima(&body),
            vec![65535, 127, 65535, 1, 65535]
        );
    }

    #[test]
    fn word_bus_transfers_are_little_endian_and_wrap_at_ffff() {
        let span = Span::default();
        let function = function(Body {
            locals: vec![],
            value_types: vec![Type::U16; 3],
            entry: 0,
            blocks: vec![Block {
                instructions: vec![
                    value(0, Type::U16, InstKind::Const(0xffff)),
                    value(1, Type::U16, InstKind::Const(0xabcd)),
                    Inst::Poke {
                        address: 0,
                        value: 1,
                        kind: MemoryKind::Word,
                        span,
                    },
                    Inst::Peek {
                        dest: 2,
                        address: 0,
                        kind: MemoryKind::Word,
                        span,
                    },
                ],
                terminator: Terminator::Return(2),
            }],
        });
        crate::cfg::verify(&function).unwrap();
        for optimize in [false, true] {
            let (assembly, stats) =
                emit_function(&function, function.cfg.as_ref().unwrap(), optimize).unwrap();
            let low_store = assembly.find("lda #$cd\n    sta a:$ffff").unwrap();
            let high_store = assembly.find("lda #$ab\n    sta a:$0000").unwrap();
            let low_load = assembly.find("lda a:$ffff").unwrap();
            let high_load = assembly
                .find(if optimize {
                    "ldx a:$0000"
                } else {
                    "lda a:$0000"
                })
                .unwrap();
            assert!(low_store < high_store && high_store < low_load && low_load < high_load);
            assert_eq!(stats.scratch_bytes, if optimize { 0 } else { 2 });
        }
    }

    #[test]
    fn semantic_high_and_low_bytes_use_the_target_word_base() {
        let span = Span::default();
        assert_eq!(BYTE_ORDER, crate::cfg::ByteOrder::Little);
        for kind in [MemoryKind::Byte, MemoryKind::High, MemoryKind::Low] {
            for dynamic in [false, true] {
                let mut function = function(Body {
                    locals: vec![],
                    value_types: vec![Type::U16, Type::U8, Type::U8],
                    entry: 0,
                    blocks: vec![Block {
                        instructions: vec![
                            value(
                                0,
                                Type::U16,
                                if dynamic {
                                    InstKind::Param(0)
                                } else {
                                    InstKind::Const(0xffff)
                                },
                            ),
                            value(1, Type::U8, InstKind::Const(0xa5)),
                            Inst::Poke {
                                address: 0,
                                value: 1,
                                kind,
                                span,
                            },
                            Inst::Peek {
                                dest: 2,
                                address: 0,
                                kind,
                                span,
                            },
                        ],
                        terminator: Terminator::Return(2),
                    }],
                });
                function.return_type = Type::U8;
                crate::cfg::verify(&function).unwrap();
                let (assembly, stats) =
                    emit_function(&function, function.cfg.as_ref().unwrap(), true).unwrap();
                if dynamic {
                    let initial_y = if kind == MemoryKind::High {
                        "ldy #$01"
                    } else {
                        "ldy #$00"
                    };
                    assert!(assembly.contains(initial_y));
                    assert!(!assembly.contains("    iny\n"));
                    assert_eq!(stats.scratch_bytes, 0);
                } else {
                    let address = if kind == MemoryKind::High {
                        "$0000"
                    } else {
                        "$ffff"
                    };
                    assert!(assembly.contains(&format!("sta a:{address}")));
                    assert!(assembly.contains(&format!("lda a:{address}")));
                    assert_eq!(stats.scratch_bytes, 0);
                }
            }
        }
    }

    #[test]
    fn dynamic_bus_accesses_keep_the_pointer_separate_from_live_values() {
        let span = Span::default();
        let function = function(Body {
            locals: vec![],
            value_types: vec![Type::U16; 3],
            entry: 0,
            blocks: vec![Block {
                instructions: vec![
                    value(0, Type::U16, InstKind::Param(0)),
                    value(1, Type::U16, InstKind::Const(0x1234)),
                    Inst::Poke {
                        address: 0,
                        value: 1,
                        kind: MemoryKind::Word,
                        span,
                    },
                    Inst::Peek {
                        dest: 2,
                        address: 0,
                        kind: MemoryKind::Word,
                        span,
                    },
                ],
                terminator: Terminator::Return(2),
            }],
        });
        crate::cfg::verify(&function).unwrap();
        let (assembly, stats) =
            emit_function(&function, function.cfg.as_ref().unwrap(), false).unwrap();
        assert_eq!(stats.scratch_bytes, 4); // result $40..41; pointer $42..43.
        assert_eq!(assembly.matches("ldy #$00").count(), 2);
        assert_eq!(assembly.matches("iny\n").count(), 2);
        assert!(
            assembly.contains("lda #$34\n    sta ($42),y\n    iny\n    lda #$12\n    sta ($42),y")
        );
        assert!(
            assembly.contains("lda ($42),y\n    sta $40\n    iny\n    lda ($42),y\n    sta $41")
        );

        let (assembly, stats) =
            emit_function(&function, function.cfg.as_ref().unwrap(), true).unwrap();
        assert_eq!(stats.scratch_bytes, 0);
        assert!(!assembly.contains("jmp @block_0"));
        assert!(assembly.contains("sta ($20),y"));
        assert!(assembly
            .contains("lda ($20),y\n    pha\n    iny\n    lda ($20),y\n    tax\n    pla\n    rts"));
    }

    #[test]
    fn terminal_read_selection_does_not_cross_casts_or_volatile_effects() {
        let span = Span::default();
        for cast in [false, true] {
            let mut function = function(Body {
                locals: vec![],
                value_types: vec![Type::U16, Type::U16],
                entry: 0,
                blocks: vec![Block {
                    instructions: vec![
                        value(0, Type::U16, InstKind::Param(0)),
                        Inst::Peek {
                            dest: 1,
                            address: 0,
                            kind: MemoryKind::Word,
                            span,
                        },
                    ],
                    terminator: Terminator::Return(1),
                }],
            });
            let body = function.cfg.as_mut().unwrap();
            if cast {
                body.value_types.push(Type::U8);
                body.blocks[0]
                    .instructions
                    .push(value(2, Type::U8, InstKind::Cast(1)));
                body.blocks[0].terminator = Terminator::Return(2);
                function.return_type = Type::U8;
            } else {
                body.blocks[0].instructions.push(Inst::Poke {
                    address: 0,
                    value: 1,
                    kind: MemoryKind::Word,
                    span,
                });
            }
            crate::cfg::verify(&function).unwrap();
            let body = function.cfg.as_ref().unwrap();
            assert!(terminal_peeks(body).is_empty());
            let (assembly, stats) = emit_function(&function, body, true).unwrap();
            assert!(stats.scratch_bytes >= 2);
            // A word read must perform both loads, even for a byte return.
            assert_eq!(assembly.matches("lda ($20),y").count(), 2);
            assert!(!assembly.contains("    pha\n"));
        }
    }

    #[test]
    fn fallthrough_selection_retains_nonzero_entries_and_back_edges() {
        let function = function(Body {
            locals: vec![],
            value_types: vec![Type::U16],
            entry: 1,
            blocks: vec![
                Block {
                    instructions: vec![],
                    terminator: Terminator::Return(0),
                },
                Block {
                    instructions: vec![value(0, Type::U16, InstKind::Param(0))],
                    terminator: Terminator::Jump(2),
                },
                Block {
                    instructions: vec![],
                    terminator: Terminator::Jump(0),
                },
            ],
        });
        crate::cfg::verify(&function).unwrap();
        for optimize in [false, true] {
            let (assembly, _) =
                emit_function(&function, function.cfg.as_ref().unwrap(), optimize).unwrap();
            assert!(assembly.contains(".proc _cfg_test\n    jmp @block_1"));
            assert!(assembly.contains("jmp @block_0"));
            assert_eq!(assembly.contains("jmp @block_2"), !optimize);
        }
    }
}
