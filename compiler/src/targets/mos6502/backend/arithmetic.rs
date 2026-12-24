use super::*;

/// Byte operations with a memory operand and an optional carry input.
fn accumulator_op(op: Binary) -> Option<(&'static str, Option<&'static str>)> {
    match op {
        Binary::Add => Some(("adc", Some("clc"))),
        Binary::Sub => Some(("sbc", Some("sec"))),
        Binary::And => Some(("and", None)),
        Binary::Or => Some(("ora", None)),
        Binary::Xor => Some(("eor", None)),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum ByteMultiplyStep {
    Shift,
    Add,
    Subtract,
}

const BYTE_CHAIN_BUDGET: u8 = 9;

/// Only the final shift may produce a ninth bit. An odd multiplier
/// would need an addition after that shift and could lose its carry.
pub(super) fn shift_add_supported(scale: u32, maximum: u64) -> bool {
    (2..=255).contains(&scale) && (maximum <= 255 || maximum <= 511 && scale & 1 == 0)
}

impl ByteMultiplyStep {
    fn bytes(self) -> u8 {
        match self {
            Self::Shift => 1,
            Self::Add | Self::Subtract => 3,
        }
    }
}

/// Search the 256 possible coefficients at compile time. A remains a multiple
/// of the original byte modulo 256; each edge doubles it, adds it or subtracts
/// it. Costs are actual NMOS instruction bytes, then cycles, with the original
/// operand saved in zero page. Keep only chains no larger than the helper's
/// 17-byte call sequence, even if another multiplication still needs the helper.
fn byte_multiply_plan(coefficient: u8) -> Option<&'static [ByteMultiplyStep]> {
    use ByteMultiplyStep::{Add, Shift, Subtract};
    static PLANS: std::sync::OnceLock<[Option<Vec<ByteMultiplyStep>>; 256]> =
        std::sync::OnceLock::new();
    let plans = PLANS.get_or_init(|| {
        let mut cost = [None; 256];
        let mut previous = [None; 256];
        let mut visited = [false; 256];
        cost[1] = Some((0u8, 0u8));
        while let Some(current) = (0..256)
            .filter(|&index| !visited[index] && cost[index].is_some())
            .min_by_key(|&index| cost[index].unwrap())
        {
            visited[current] = true;
            let (bytes, cycles) = cost[current].unwrap();
            for (next, step, time) in [
                ((current * 2) & 255, Shift, 2),
                ((current + 1) & 255, Add, 5),
                (current.wrapping_sub(1) & 255, Subtract, 5),
            ] {
                let candidate = (bytes + step.bytes(), cycles + time);
                // LDA source; STA saved; ...; STA destination costs eight
                // bytes outside the chain. Both operands are read only once.
                if candidate.0 <= BYTE_CHAIN_BUDGET && cost[next].is_none_or(|old| candidate < old)
                {
                    cost[next] = Some(candidate);
                    previous[next] = Some((current, step));
                }
            }
        }
        std::array::from_fn(|target| {
            cost[target]?;
            let mut path = Vec::new();
            let mut cursor = target;
            while cursor != 1 {
                let (parent, step) = previous[cursor].unwrap();
                path.push(step);
                cursor = parent;
            }
            path.reverse();
            Some(path)
        })
    });
    plans[usize::from(coefficient)].as_deref()
}

impl Emitter<'_> {
    /// Rotate a fixed-width snapshot. Whole bytes are permuted first; the
    /// remaining (at most four) bits use native carry-fed rotates. Physical
    /// slot addresses, rather than value IDs, decide whether streaming writes
    /// can overwrite an unread input. Unknown overlap stages all input bytes.
    pub(super) fn rotate(&mut self, dst: Option<ValueId>, src: ValueId, left: u8) {
        let width = usize::from(self.ty(src).size);
        let output: Vec<_> = (0..width)
            .map(|byte| {
                dst.map_or_else(
                    || format!("{}__result+{byte}", self.function.name),
                    |value| self.slot(value, byte),
                )
            })
            .collect();
        self.rotate_into(src, left, output);
    }

    pub(super) fn rotate_into(&mut self, src: ValueId, left: u8, output: Vec<String>) {
        let width = usize::from(self.ty(src).size);
        let mut byte_left = usize::from(left / 8);
        let mut bits = left % 8;
        let right = bits > 4;
        if right {
            byte_left = (byte_left + 1) % width;
            bits = 8 - bits;
        }
        let mut input: Vec<_> = (0..width)
            .map(|byte| self.byte(src, (byte + width - byte_left) % width))
            .collect();
        let in_place = input.iter().zip(&output).all(|(input, output)| {
            self.placement_byte(input)
                .zip(self.placement_byte(output))
                .is_some_and(|(a, b)| a == b)
        });
        if width == 1 && !(in_place && bits == 1) {
            self.line("lda", &input[0]);
            for _ in 0..bits {
                if right {
                    // Preserve the original A while its low bit seeds carry.
                    self.line("tax", "");
                    self.line("lsr", "a");
                    self.line("txa", "");
                    self.line("ror", "a");
                } else {
                    self.line("cmp", "#$80");
                    self.line("rol", "a");
                }
            }
            self.line("sta", &output[0]);
            return;
        }
        let order: Vec<_> = if right {
            (0..width).rev().collect()
        } else {
            (0..width).collect()
        };
        // Compare physical allocated bytes, including global destinations.
        // A numeric address or out-of-object addend may alias any output.
        let direct = order.iter().enumerate().all(|(position, &byte)| {
            let Some(address) = self.placement_byte(&output[byte]) else {
                return false;
            };
            order[position + 1..].iter().all(|&later| {
                input[later].starts_with('#')
                    || self
                        .placement_byte(&input[later])
                        .is_some_and(|source| source != address)
            })
        });
        if !in_place && !direct {
            for (byte, operand) in input.iter_mut().enumerate() {
                self.line("lda", &*operand);
                self.line("sta", format!("__eb_a+{byte}"));
                *operand = format!("__eb_a+{byte}");
            }
        }
        if bits == 0 {
            if !in_place {
                for byte in order {
                    self.line("lda", &input[byte]);
                    self.line("sta", &output[byte]);
                }
            }
            return;
        }
        let seed = if right { 0 } else { width - 1 };
        let seed_op = if right { "lsr" } else { "asl" };
        let rotate_op = if right { "ror" } else { "rol" };
        for step in 0..bits {
            self.line(
                "lda",
                if step == 0 {
                    &input[seed]
                } else {
                    &output[seed]
                },
            );
            self.line(seed_op, "a");
            for &byte in &order {
                if step == 0 && !in_place {
                    self.line("lda", &input[byte]);
                    self.line(rotate_op, "a");
                    self.line("sta", &output[byte]);
                } else {
                    self.line(rotate_op, &output[byte]);
                }
            }
        }
    }

    /// Each width shares the small exact byte-adjust kernel. Stream into the
    /// destination only when no write can destroy a later input byte. Otherwise
    /// stage the full result: colored slots can overlap at arbitrary offsets.
    pub(super) fn bcd_add(&mut self, output: &str, lhs: ValueId, rhs: ValueId, bytes: u8) {
        let width = usize::from(bytes);
        // Explicit IR can name storage across adjacent frame slots.
        // Only bounded object references may stream directly into globals.
        let direct = if self.frame_byte(output).is_some() {
            self.ascending_safe(output, width, [lhs, rhs], |op| self.frame_byte(op))
        } else {
            self.ascending_safe(output, width, [lhs, rhs], |op| self.placement_byte(op))
        };

        // Only the low byte has a known carry-in. A literal 1 on either
        // side can also share the kernel's immediate operand setup.
        let one = |v| self.scalar_constant(v).is_some_and(|n| n as u8 == 1);
        let increment = if one(rhs) {
            Some(lhs)
        } else if one(lhs) {
            Some(rhs)
        } else {
            None
        };
        for byte in 0..usize::from(bytes) {
            if let (0, Some(value)) = (byte, increment) {
                self.line("lda", self.byte(value, 0));
                self.helper("bcd_increment");
            } else {
                let left = self.byte(lhs, byte);
                let right = self.byte(rhs, byte);
                self.line("lda", &left);
                // A multi-byte variable addition has already paid for
                // the low-byte helper. Only stable snapshot operands
                // can be reread during the decimal correction.
                if byte > 0
                    && byte + 1 == width
                    && increment.is_none()
                    // Keep the shared decimal kernel in multi-entry images.
                    // There is no single hot entry, and a local budget in
                    // every root would duplicate this entire helper.
                    && self.program.roots.len() == 1
                    && self.placement_byte(&left).is_some()
                    && self.placement_byte(&right).is_some()
                    && self.spend_expansion(40)
                {
                    let prefix = self.fresh();
                    helpers::bcd_adjust(&mut self.text, &prefix, &left, &right);
                    // Match the helper's decimal carry for an unsigned
                    // wrap comparison. The final ADC has binary carry.
                    self.line("cpx", "#$60");
                    self.pointers = [None, None];
                } else {
                    self.line("ldx", right);
                    self.helper(if byte == 0 {
                        "bcd_start"
                    } else {
                        "bcd_add_byte"
                    });
                }
            }
            self.line(
                "sta",
                if direct {
                    format!("{output}+{byte}")
                } else {
                    format!("__eb_r+{byte}")
                },
            );
        }
        if !direct {
            for byte in 0..usize::from(bytes) {
                self.line("lda", format!("__eb_r+{byte}"));
                self.line("sta", format!("{output}+{byte}"));
            }
        }
        if bytes == 3 {
            self.line("lda", "#0");
            self.line("sta", format!("{output}+3"));
        }
    }

    /// A checked subscript can leave at most one bit in the high byte.
    /// Only use facts at this multiply, never a bound from a later use.
    fn bounded_product(
        &mut self,
        position: usize,
        lhs: ValueId,
        rhs: ValueId,
        low: &str,
        high: &str,
    ) -> bool {
        let Some(maximum) =
            crate::c99::range::product_maximum(&self.frame.operand_maxima, position)
        else {
            return false;
        };
        let Some((source, scale)) = self.constant_factor(lhs, rhs) else {
            return false;
        };
        let ninth_bit = maximum > 255;
        if !shift_add_supported(scale, maximum) {
            return false;
        }
        if !self.shift_add_product(source, scale, ninth_bit) {
            return false;
        }
        self.line("sta", low);
        self.line("lda", "#0");
        if ninth_bit {
            self.line("rol", "a");
        }
        self.line("sta", high);
        true
    }

    /// In an accumulator-only chain the original frame byte is already
    /// the snapshot. Keep a single read for external addresses, including
    /// numeric addresses that might refer to a device.
    fn load_factor(&mut self, source: ValueId, reused: bool) -> String {
        let operand = self.byte(source, 0);
        self.line("lda", &operand);
        // Materialized temporaries can lose their store entirely after
        // forwarding. If such a slot would live outside zero page, use
        // the shorter scratch operand instead of extending its lifetime.
        if !reused
            || operand.starts_with('#')
            || self.frame_byte(&operand).is_some_and(|slot| {
                slot < self.frame.base + self.frame.fixed_size
                    || self.frame.indirect_bytes.contains(&slot)
            })
        {
            operand
        } else {
            self.line("sta", "__eb_tmp");
            "__eb_tmp".to_owned()
        }
    }

    /// For a nine-bit product an even multiplier ends in ASL. Every
    /// earlier prefix is at most half the result, so every ASL feeding
    /// an ADC clears carry. Modular subtraction chains lack that proof.
    pub(super) fn shift_add_product(
        &mut self,
        source: ValueId,
        scale: u32,
        ninth_bit: bool,
    ) -> bool {
        let shifts = scale.ilog2();
        let adds = scale.count_ones() - 1;
        if adds != 0 {
            let cost = shifts + 2 * adds;
            let alternative = byte_multiply_plan(scale as u8).map_or(BYTE_CHAIN_BUDGET, |plan| {
                plan.iter().map(|step| step.bytes()).sum()
            });
            if cost > u32::from(alternative) {
                return !ninth_bit && self.byte_product(source, scale as u8);
            }
        }
        let factor = self.load_factor(source, adds != 0);
        for bit in (0..shifts).rev() {
            self.line("asl", "a");
            if scale & (1 << bit) != 0 {
                self.line("adc", &factor);
            }
        }
        true
    }

    /// Eight rounds suffice because both inputs are unsigned bytes. The
    /// nine-bit ADC carry rotates into A, so even 255*255 retains every bit.
    /// Delay both destination writes until all operand reads are finished:
    /// register coloring may reuse either last-use input's backing slot.
    pub(super) fn widening_mul(
        &mut self,
        position: usize,
        dst: Option<ValueId>,
        lhs: ValueId,
        rhs: ValueId,
    ) {
        // A sole immediate return can store straight into the ABI result.
        let output = |byte| {
            dst.map_or_else(
                || format!("{}__result+{byte}", self.function.name),
                |value| self.slot(value, byte),
            )
        };
        let low = output(0);
        let high = output(1);
        if self.bounded_product(position, lhs, rhs, &low, &high) {
            return;
        }
        if self.constant_widening_multiply(dst, lhs, rhs) {
            return;
        }
        // Match one value, not just two loads from the same address.
        // For x = r + 128*b the correction to r*r is b*(r+64) << 8.
        if self.frame.speed && lhs == rhs {
            self.helpers.insert("square8".into());
            let lookup = self.fresh();
            self.line("lda", self.byte(lhs, 0));
            self.line("tay", "");
            self.line("lda", "#0");
            self.line("cpy", "#128");
            self.line("bcc", &lookup);
            self.line("tya", "");
            self.line("and", "#127");
            self.line("tay", "");
            // CPY supplied the extra one. The sum is at most 191, so
            // carry is clear at the lookup along both paths.
            self.line("adc", "#63");
            self.label(&lookup);
            self.line("adc", "__eb_square_hi,y");
            self.line("sta", high);
            self.line("lda", "__eb_square_lo,y");
            self.line("sta", low);
            return;
        }
        // A round costs at most nine bytes. Choose the trip count once
        // from the remaining allowance. No trial listings are emitted.
        let rounds = if self.spend_expansion(27) {
            4
        } else if self.spend_expansion(9) {
            2
        } else {
            1
        };
        let repeat = self.fresh();
        self.line("lda", self.byte(rhs, 0));
        // Shift before the store. STA, LDA and LDX preserve bit zero
        // in carry, as do DEX and BNE for every later trip.
        self.line("lsr", "a");
        self.line("sta", "__eb_r");
        self.line("lda", "#0");
        self.line("ldx", format!("#{}", 8 / rounds));
        self.label(&repeat);
        for _ in 0..rounds {
            let shift = self.fresh();
            self.line("bcc", &shift);
            self.line("clc", "");
            self.line("adc", self.byte(lhs, 0));
            self.label(&shift);
            self.line("ror", "a");
            self.line("ror", "__eb_r");
        }
        self.line("dex", "");
        self.line("bne", &repeat);
        self.line("sta", high);
        self.line("lda", "__eb_r");
        self.line("sta", low);
    }

    /// Exact byte x3/x6 products used by small-record indexing. Capture the
    /// original byte once. X counts both ninth-bit carries in 2*x + x; one
    /// optional word shift gives 6*x. Inputs are exhausted before any output
    /// write, including a direct ABI return and partially overlapping slots.
    fn constant_widening_multiply(
        &mut self,
        dst: Option<ValueId>,
        lhs: ValueId,
        rhs: ValueId,
    ) -> bool {
        let candidate = self
            .scalar_constant(rhs)
            .map(|n| (lhs, n))
            .filter(|&(_, n)| matches!(n, 3 | 6))
            .or_else(|| {
                self.scalar_constant(lhs)
                    .map(|n| (rhs, n))
                    .filter(|&(_, n)| matches!(n, 3 | 6))
            });
        let Some((source, coefficient)) = candidate else {
            return false;
        };
        let output = |byte| {
            dst.map_or_else(
                || format!("{}__result+{byte}", self.function.name),
                |value| self.slot(value, byte),
            )
        };
        let low = output(0);
        let high = output(1);
        let doubled = self.fresh();
        let tripled = self.fresh();
        let factor = self.load_factor(source, true);
        self.line("asl", "a");
        self.line("ldx", "#0");
        self.line("bcc", &doubled);
        self.line("inx", "");
        self.label(&doubled);
        self.line("clc", "");
        self.line("adc", &factor);
        self.line("bcc", &tripled);
        self.line("inx", "");
        self.label(&tripled);
        if coefficient == 6 {
            self.line("asl", "a");
            self.line("sta", low);
            self.line("txa", "");
            self.line("rol", "a");
            self.line("sta", high);
        } else {
            self.line("sta", low);
            self.line("stx", high);
        }
        true
    }

    pub(super) fn branch_value(&mut self, value: ValueId, yes: &str, no: &str) {
        self.line("lda", self.byte(value, 0));
        for byte in 1..usize::from(self.ty(value).size) {
            self.line("ora", self.byte(value, byte));
        }
        self.branch_flags("beq", yes, no);
    }
    pub(super) fn compare_branch(
        &mut self,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
        yes: &str,
        no: &str,
    ) {
        if matches!(op, Binary::Eq | Binary::Ne) {
            let zero = if matches!(self.frame.known[rhs], Some(Known::Constant(0))) {
                Some(lhs)
            } else if matches!(self.frame.known[lhs], Some(Known::Constant(0))) {
                Some(rhs)
            } else {
                None
            };
            if let Some(value) = zero {
                if op == Binary::Ne {
                    self.branch_value(value, yes, no);
                } else {
                    self.branch_value(value, no, yes);
                }
                return;
            }
            let unequal = self.fresh();
            for byte in 0..usize::from(self.ty(lhs).size) {
                self.line("lda", self.byte(lhs, byte));
                self.line("cmp", self.byte(rhs, byte));
                self.line("bne", &unequal);
            }
            self.line("jmp", if op == Binary::Eq { yes } else { no });
            self.label(&unequal);
            self.line("jmp", if op == Binary::Eq { no } else { yes });
            return;
        }
        let less = self.order_carry(op, lhs, rhs);
        self.branch_flags(if less { "bcs" } else { "bcc" }, yes, no);
    }

    // Keep distant targets behind absolute jumps until branch cleanup
    // has the final layout.
    pub(super) fn branch_flags(&mut self, when_false: &str, yes: &str, no: &str) {
        let other = self.fresh();
        self.line(when_false, &other);
        self.line("jmp", yes);
        self.label(&other);
        self.line("jmp", no);
    }

    /// Form a relocated destination before computing the byte to store.
    /// Otherwise pointer setup clobbers A between the ALU op and STA.
    /// Only the address calculation moves. Keep both input reads in their
    /// original order and reject any operand that could name scratch.
    pub(super) fn indirect_byte_result(&mut self, at: usize, uses: &[usize]) -> Option<()> {
        let &Inst::Store {
            address,
            src,
            volatile: false,
        } = self.function.instructions.get(at + 1)?
        else {
            return None;
        };
        if uses[src] != 1
            || self.ty(src).size != 1
            || self.frame.known[src].is_some()
            || !matches!(self.frame.known[address], Some(Known::Relocated(..)))
            || !self.frame.bounded_accesses.contains(&address)
        {
            return None;
        }
        let operand = |value| {
            let byte = self.byte(value, 0);
            (self.ty(value).size == 1
                && (byte.starts_with('#') || self.placement_byte(&byte).is_some()))
            .then_some(byte)
        };
        let (load, op, argument, carry) = match self.function.instructions[at] {
            Inst::Binary { dst, lhs, op, rhs } if dst == src => {
                let (instruction, carry) = accumulator_op(op)?;
                (operand(lhs)?, instruction, operand(rhs)?, carry)
            }
            Inst::Unary {
                dst,
                op,
                src: value,
            } if dst == src => match op {
                Unary::Not => (operand(value)?, "eor", "#$ff".into(), None),
                Unary::Neg => ("#0".into(), "sbc", operand(value)?, Some("sec")),
                Unary::LogicalNot => return None,
            },
            _ => return None,
        };
        let pointer = self.prepare_indirect(address, 1, "__eb_dst", None);
        if let Some(set) = carry {
            self.line(set, "");
        }
        self.line("lda", load);
        self.line(op, argument);
        self.global_write = self.global_writes.get(at + 1) == Some(&true);
        self.line("sta", format!("({pointer}),y"));
        Some(())
    }

    /// A variable left shift of a single set bit is a byte lookup only
    /// while every possible index remains in the table at this operation.
    fn mask_operand(&mut self, at: usize) -> Option<(String, ValueId)> {
        let Inst::Binary {
            dst,
            op: Binary::Shl,
            lhs,
            rhs,
        } = self.function.instructions[at]
        else {
            return None;
        };
        if !self.frame.speed || self.ty(dst).size != 1 || self.scalar_constant(rhs).is_some() {
            return None;
        }
        let mask = self.scalar_constant(lhs)?;
        let bit = mask.trailing_zeros();
        let limit = self.frame.operand_maxima.get(at)?[1]?;
        if !mask.is_power_of_two() || bit >= 8 || limit >= 8 - bit {
            return None;
        }
        self.helpers.insert("bit_masks".into());
        Some((format!("__eb_bit_masks+{bit},y"), rhs))
    }

    /// An adjacent, single-use byte read can be the ALU memory operand.
    /// Keep the addressing mode and issue exactly one read. For a direct
    /// operand (possibly volatile), only move a frame read ahead of it.
    pub(super) fn memory_operand(&mut self, at: usize, uses: &[usize]) -> Option<usize> {
        use super::result_placement::PlacementByte;
        let code = &self.function.instructions;
        let value = destination(&code[at])?;
        let Inst::Binary { dst, op, lhs, rhs } = *code.get(at + 1)? else {
            return None;
        };
        if rhs != value
            || uses[value] != 1
            || self.ty(rhs).size != 1
            || self.ty(lhs).size != 1
            || self.frame.known[value].is_some()
            || self.frame.known[dst].is_some()
            || self.scalar_constant(lhs).is_some()
        {
            return None;
        }
        let left = self.byte(lhs, 0);
        let (operand, index) = if let Inst::Load {
            address, volatile, ..
        } = code[at]
        {
            if let Some((base, index)) = self.absolute_index(address) {
                if volatile || !self.indexed_global(&base) {
                    return None;
                }
                (format!("{base}+0,y ; cc8b:global-load"), Some(index))
            } else {
                let base = self.direct_address(address)?;
                if !matches!(self.placement_byte(&base), Some(PlacementByte::Object(..)))
                    || !matches!(self.placement_byte(&left), Some(PlacementByte::Frame(_)))
                {
                    return None;
                }
                (Self::direct_byte(&base, 0), None)
            }
        } else {
            let (operand, index) = self.mask_operand(at)?;
            (operand, Some(index))
        };
        if let Some((opcode, carry)) = accumulator_op(op) {
            if self.ty(dst).size != 1 {
                return None;
            }
            if let Some(index) = index {
                self.line("ldy", self.byte(index, 0));
            }
            if let Some(set) = carry {
                self.line(set, "");
            }
            self.line("lda", left);
            self.line(opcode, operand);
            self.line("sta", self.slot(dst, 0));
            return Some(at + 2);
        }
        let Inst::Branch { condition, yes, no } = *code.get(at + 2)? else {
            return None;
        };
        if uses[dst] != 1 || dst != condition {
            return None;
        }
        let when_false = match op {
            Binary::Eq => "bne",
            Binary::Ne => "beq",
            Binary::Lt if !self.ty(lhs).signed => "bcs",
            Binary::Ge if !self.ty(lhs).signed => "bcc",
            _ => return None,
        };
        if let Some(index) = index {
            self.line("ldy", self.byte(index, 0));
        }
        self.line("lda", left);
        self.line("cmp", operand);
        self.branch_flags(when_false, &self.block(yes), &self.block(no));
        Some(at + 3)
    }

    /// Compare most-significant bytes first. The first unequal CMP (or the
    /// final low-byte CMP) leaves C = lhs >= rhs. Bias the signed high bytes
    /// only; lower bytes still compare as unsigned digits of the same word.
    pub(super) fn order_carry(&mut self, op: Binary, lhs: ValueId, rhs: ValueId) -> bool {
        let ty = self.ty(lhs);
        let order = crate::c99::ordering::order(op, lhs, rhs, ty, |v| self.scalar_constant(v));
        let size = usize::from(ty.size);
        let done = (size > order.low + 1).then(|| self.fresh());
        for byte in (order.low..size).rev() {
            let signed = byte + 1 == size && ty.signed;
            let operand = if let Some(k) = order.constant {
                let value = (k >> (8 * byte)) as u8;
                format!("#{}", if signed { value ^ 128 } else { value })
            } else if signed {
                self.line("lda", self.byte(order.rhs, byte));
                self.line("eor", "#$80");
                self.line("sta", "__eb_tmp");
                "__eb_tmp".into()
            } else {
                self.byte(order.rhs, byte)
            };
            self.line("lda", self.byte(order.lhs, byte));
            if signed {
                self.line("eor", "#$80");
            }
            self.line("cmp", operand);
            if byte != order.low {
                self.line("bne", done.as_ref().unwrap());
            }
        }
        if let Some(done) = done {
            self.label(&done);
        }
        order.less
    }
    pub(super) fn scalar_constant(&self, value: ValueId) -> Option<u32> {
        let mask = match self.ty(value).size {
            1 => 0xff,
            2 => 0xffff,
            4 => u32::MAX,
            _ => return None,
        };
        match self.frame.known[value] {
            Some(Known::Constant(n)) => Some(n & mask),
            _ => None,
        }
    }

    fn zero_result(&mut self, dst: ValueId) {
        self.line("lda", "#0");
        for byte in 0..usize::from(self.ty(dst).size) {
            self.line("sta", self.slot(dst, byte));
        }
    }

    /// Perform one target shift, without introducing a signed-left-shift C
    /// expression. Constant multiplication is valid for every defined input.
    fn shift_step(
        &mut self,
        dst: ValueId,
        op: Binary,
        signed: bool,
        start: usize,
        width: usize,
        accumulator: bool,
    ) {
        let edge = if op == Binary::Shl {
            start
        } else {
            start + width - 1
        };
        let first = if accumulator {
            "a".to_owned()
        } else {
            self.slot(dst, edge)
        };
        if op == Binary::Shl {
            self.line("asl", first);
            for byte in start + 1..start + width {
                self.line("rol", self.slot(dst, byte));
            }
        } else {
            let high = start + width - 1;
            if signed {
                debug_assert!(accumulator);
                self.line("cmp", "#$80");
                self.line("ror", first);
            } else {
                self.line("lsr", first);
            }
            for byte in (start..high).rev() {
                self.line("ror", self.slot(dst, byte));
            }
        }
    }

    /// The byte moves have already established zero/sign-filled bytes outside
    /// this active slice. Do not rotate those unchanged bytes in each iteration.
    fn shift_bits(
        &mut self,
        dst: ValueId,
        op: Binary,
        signed: bool,
        start: usize,
        width: usize,
        count: Option<usize>,
    ) {
        // Keep the first byte in A across consecutive shifts. The rotate
        // chain leaves A intact. Signed right shifts then need no per-pass
        // reload to reproduce the sign in carry. A third word step can
        // also stay inline when the expansion fits the function budget.
        let word_steps =
            width == 2 && (count == Some(2) || count == Some(3) && self.spend_expansion(8));
        let accumulator = width == 1 || (signed && op == Binary::Shr) || word_steps;
        let edge = if op == Binary::Shl {
            start
        } else {
            start + width - 1
        };
        if accumulator {
            self.line("lda", self.slot(dst, edge));
        }
        // Rotate one or two surviving bits through carry in the opposite
        // direction. The first shift discards the incoming carry. A mask
        // removes the stale bits after the two-bit transfer.
        if width == 1 && matches!(count, Some(6 | 7)) && (op == Binary::Shl || !signed) {
            let left = op == Binary::Shl;
            let rotate = if left { "ror" } else { "rol" };
            self.line(if left { "lsr" } else { "asl" }, "a");
            if count == Some(7) {
                self.line("lda", "#0");
                self.line(rotate, "a");
            } else {
                self.line(rotate, "a");
                self.line(rotate, "a");
                self.line("and", if left { "#$c0" } else { "#$03" });
            }
            self.line("sta", self.slot(dst, start));
            return;
        }
        // An accumulator ASL/LSR is one byte and two cycles. Four or five
        // repetitions are no larger than LDX/shift/DEX/BNE, and avoid
        // its loop cost. Signed right shifts also need CMP to seed carry;
        // retain their existing threshold rather than growing those bodies.
        if count.is_some_and(|n| {
            n == 1
                || word_steps
                || (width == 1 && (n <= 3 || (n <= 5 && (op == Binary::Shl || !signed))))
        }) {
            for _ in 0..count.unwrap() {
                self.shift_step(dst, op, signed, start, width, accumulator);
            }
        } else {
            let done = self.fresh();
            let repeat = self.fresh();
            if let Some(count) = count {
                self.line("ldx", format!("#{count}"));
            } else {
                self.line("cpx", "#0");
                self.line("beq", &done);
            }
            self.label(&repeat);
            self.shift_step(dst, op, signed, start, width, accumulator);
            self.line("dex", "");
            self.line("bne", &repeat);
            self.label(&done);
        }
        if accumulator {
            self.line("sta", self.slot(dst, edge));
        }
    }

    pub(super) fn shifted_sum(&mut self, at: usize, uses: &[usize]) -> Option<usize> {
        use crate::c99::extract::Addition;
        let plan = crate::c99::extract::shifted_sum(
            self.function,
            at,
            &self.frame.operand_maxima,
            |v| uses[v] == 1 && self.frame.known[v].is_none(),
            |v| self.scalar_constant(v),
        )?;
        if self.frame.known[plan.dst].is_some() {
            return None;
        }
        match plan.input {
            Addition::Rounded(src) => {
                self.line("lda", self.byte(src, 0));
                if plan.bits == 8 {
                    self.line("asl", "a");
                    self.line("lda", "#0");
                    self.line("rol", "a");
                } else {
                    // The last discarded bit is the rounding increment.
                    for _ in 0..plan.bits {
                        self.line("lsr", "a");
                    }
                    self.line("adc", "#0");
                }
            }
            Addition::Bytes(a, b) => {
                self.line("clc", "");
                self.line("lda", self.byte(a, 0));
                self.line("adc", self.byte(b, 0));
                if plan.bits == 8 {
                    self.line("lda", "#0");
                    self.line("rol", "a");
                } else {
                    self.line("ror", "a");
                    for _ in 1..plan.bits {
                        self.line("lsr", "a");
                    }
                }
            }
        }
        self.line("sta", self.slot(plan.dst, 0));
        Some(plan.end)
    }

    /// Select a widened byte scaled by 128, or by 2 or 4 with an optional
    /// constant base and another zero-extended byte.
    /// Only consume adjacent single-use producers. A call, store, label or
    /// even an unrelated load ends the chain before it can affect an input.
    pub(super) fn widening_shift(&mut self, at: usize, uses: &[usize]) -> Option<usize> {
        let instructions = &self.function.instructions;
        let widen = |i| match instructions.get(i) {
            Some(&Inst::Cast {
                dst,
                src,
                boolean: false,
            }) if self.ty(src) == ValueType::BYTE
                && self.ty(dst) == ValueType::WORD
                && uses[dst] == 1
                && self.frame.known[dst].is_none() =>
            {
                Some((dst, src))
            }
            _ => None,
        };
        let (word, index) = widen(at)?;
        let mut end = at + 1;
        // Only rematerialized constants have no code or storage to preserve.
        while let Some(&Inst::Const { dst, .. }) = instructions.get(end) {
            self.scalar_constant(dst)?;
            end += 1;
        }
        let &Inst::Binary {
            dst,
            op: Binary::Shl,
            lhs,
            rhs,
        } = instructions.get(end)?
        else {
            return None;
        };
        let bits = self.scalar_constant(rhs)?;
        if lhs != word
            || !matches!(bits, 1 | 2 | 7)
            || self.ty(dst) != ValueType::WORD
            || self.frame.known[dst].is_some()
        {
            return None;
        }
        end += 1;
        if bits == 7 {
            // The zero extension supplies a clear top bit. LSR leaves the
            // high result in A and the one surviving low bit in carry.
            self.line("lda", self.byte(index, 0));
            self.line("lsr", "a");
            self.line("sta", self.slot(dst, 1));
            self.line("lda", "#0");
            self.line("ror", "a");
            self.line("sta", self.slot(dst, 0));
            return Some(end);
        }
        let addend = |i, value| match instructions.get(i) {
            Some(&Inst::Binary {
                dst,
                op: Binary::Add,
                lhs,
                rhs,
            }) if uses[value] == 1
                && (lhs == value || rhs == value)
                && self.ty(dst) == ValueType::WORD
                && self.frame.known[dst].is_none() =>
            {
                Some((dst, if lhs == value { rhs } else { lhs }))
            }
            _ => None,
        };
        let mut result = dst;
        let mut base = 0u16;
        let mut offset = None;
        if let Some((sum, other)) = addend(end, result) {
            if let Some(n) = self.scalar_constant(other) {
                base = n as u16;
                result = sum;
                end += 1;
            }
        }
        if let Some((extra, byte)) = widen(end) {
            if let Some((sum, other)) = addend(end + 1, result) {
                if other == extra {
                    offset = Some(byte);
                    result = sum;
                    end += 2;
                }
            }
        }
        let returning = uses[result] == 1
            && matches!(instructions.get(end), Some(Inst::Return(Some(v))) if *v == result)
            && self.function.return_type == Some(ValueType::WORD);
        // A shifted-out bit contributes 2^remaining to the high byte.
        // Load the high part of the base once, then accumulate each carry
        // independently. INX wraps just like the high byte of a word add.
        self.line("lda", self.byte(index, 0));
        self.line("ldx", format!("#${:02x}", base >> 8));
        for remaining in (0..bits).rev() {
            self.line("asl", "a");
            self.add_carry_to_x(1 << remaining);
        }
        if base & 255 != 0 {
            self.line("clc", "");
            self.line("adc", format!("#${:02x}", base & 255));
            self.add_carry_to_x(1);
        }
        if let Some(byte) = offset {
            self.line("clc", "");
            self.line("adc", self.byte(byte, 0));
            self.add_carry_to_x(1);
        }
        if returning {
            if self.register_result().is_none() {
                self.line("sta", format!("{}__result+0", self.function.name));
                self.line("stx", format!("{}__result+1", self.function.name));
            }
            self.line("rts", "");
            end += 1;
        } else {
            self.line("sta", self.slot(result, 0));
            self.line("stx", self.slot(result, 1));
        }
        Some(end)
    }

    fn add_carry_to_x(&mut self, weight: usize) {
        let done = self.fresh();
        self.line("bcc", &done);
        for _ in 0..weight {
            self.line("inx", "");
        }
        self.label(&done);
    }

    /// Only the two adjacent source bytes can contribute. For a shift
    /// above four, move the same bits left into the upper byte instead.
    /// The temporary holds a private copy, never a user memory operand.
    pub(super) fn shifted_byte(&mut self, at: usize, uses: &[usize]) -> bool {
        let Some(window) = crate::c99::extract::shifted_byte(
            self.function,
            at,
            |v| uses[v] == 1,
            |v| self.scalar_constant(v),
        ) else {
            return false;
        };
        if self.frame.known[window.dst].is_some() {
            return false;
        }
        let low = self.byte(window.src, window.byte);
        let bits = window.bits;
        if bits == 0 {
            self.line("lda", low);
        } else if bits == 4 {
            // Shifting two nibbles in A avoids three memory shifts.
            self.line("lda", self.byte(window.src, window.byte + 1));
            for _ in 0..4 {
                self.line("asl", "a");
            }
            self.line("sta", "__eb_tmp");
            self.line("lda", low);
            for _ in 0..4 {
                self.line("lsr", "a");
            }
            self.line("ora", "__eb_tmp");
        } else {
            let high = self.byte(window.src, window.byte + 1);
            let (first, second, shift, rotate, count) = if bits < 4 {
                (high, low, "lsr", "ror", bits)
            } else {
                (low, high, "asl", "rol", 8 - bits)
            };
            self.line("lda", first);
            self.line(shift, "a");
            if count > 1 {
                self.line("sta", "__eb_tmp");
            }
            self.line("lda", second);
            self.line(rotate, "a");
            for _ in 1..count {
                self.line(shift, "__eb_tmp");
                self.line(rotate, "a");
            }
        }
        self.line("sta", self.slot(window.dst, 0));
        true
    }

    fn constant_shift(
        &mut self,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        count: usize,
        signed: bool,
    ) {
        let size = usize::from(self.ty(dst).size);
        // Shifting a word by seven moves one byte across the boundary
        // and leaves a single bit in the other byte. Rotate in the opposite
        // direction through carry instead of making seven trips around a
        // loop. Read both input bytes before writing either colored slot.
        // Arithmetic right shifts still need sign extension.
        if size == 2 && count == 7 && (op == Binary::Shl || !signed) {
            let (first, shift, rotate) = if op == Binary::Shl {
                (1, "lsr", "ror")
            } else {
                (0, "asl", "rol")
            };
            self.line("lda", self.byte(lhs, first));
            self.line(shift, "a");
            self.line("lda", self.byte(lhs, 1 - first));
            self.line(rotate, "a");
            self.line("sta", self.slot(dst, first));
            self.line("lda", "#0");
            self.line(rotate, "a");
            self.line("sta", self.slot(dst, 1 - first));
            return;
        }
        let bytes = (count / 8).min(size);
        if op == Binary::Shr && signed && bytes > 0 {
            let positive = self.fresh();
            let done = self.fresh();
            self.line("lda", self.byte(lhs, size - 1));
            self.line("bpl", &positive);
            self.line("lda", "#$ff");
            self.line("jmp", &done);
            self.label(&positive);
            self.line("lda", "#0");
            self.label(&done);
            self.line("sta", "__eb_tmp");
        }
        // A colored result may share lhs. Move toward the vacated end so the
        // original bytes survive until consumed, and capture sign first.
        let order: Vec<_> = if op == Binary::Shl {
            (0..size).rev().collect()
        } else {
            (0..size).collect()
        };
        for byte in order {
            let source = if op == Binary::Shl {
                byte.checked_sub(bytes)
            } else {
                byte.checked_add(bytes).filter(|&n| n < size)
            };
            let operand = source.map(|n| self.byte(lhs, n)).unwrap_or_else(|| {
                if op == Binary::Shr && signed {
                    "__eb_tmp".into()
                } else {
                    "#0".into()
                }
            });
            self.line("lda", operand);
            self.line("sta", self.slot(dst, byte));
        }
        if !count.is_multiple_of(8) && bytes < size {
            let start = if op == Binary::Shl { bytes } else { 0 };
            self.shift_bits(dst, op, signed, start, size - bytes, Some(count % 8));
        }
    }

    fn shift(&mut self, at: usize, dst: ValueId, op: Binary, lhs: ValueId, rhs: ValueId) {
        if let Some(count) = self.scalar_constant(rhs) {
            self.constant_shift(dst, op, lhs, count as usize, self.ty(lhs).signed);
        } else if let Some((operand, index)) = self.mask_operand(at) {
            self.line("ldy", self.byte(index, 0));
            self.line("lda", operand);
            self.line("sta", self.slot(dst, 0));
        } else {
            // Capture count before a colored destination can overwrite rhs.
            self.line("ldx", self.byte(rhs, 0));
            self.copy_value(dst, lhs);
            self.shift_bits(
                dst,
                op,
                self.ty(lhs).signed,
                0,
                usize::from(self.ty(dst).size),
                None,
            );
        }
    }

    fn power_mask(&mut self, dst: ValueId, lhs: ValueId, mask: u32) {
        for byte in 0..usize::from(self.ty(dst).size) {
            let part = (mask >> (byte * 8)) & 255;
            if part == 0 {
                self.line("lda", "#0");
            } else {
                self.line("lda", self.byte(lhs, byte));
                if part != 255 {
                    self.line("and", format!("#{part}"));
                }
            }
            self.line("sta", self.slot(dst, byte));
        }
    }

    fn power_divide(&mut self, dst: ValueId, lhs: ValueId, divisor: u32) {
        if divisor == 1 {
            self.copy_value(dst, lhs);
            return;
        }
        let count = divisor.trailing_zeros() as usize;
        if !self.ty(lhs).signed {
            self.constant_shift(dst, Binary::Shr, lhs, count, false);
            return;
        }
        // Arithmetic right shift rounds down. Adding divisor-1 to a negative
        // dividend first yields C's quotient rounded toward zero, even at MIN.
        self.copy_value(dst, lhs);
        let ready = self.fresh();
        let size = usize::from(self.ty(dst).size);
        self.line("lda", self.slot(dst, size - 1));
        self.line("bpl", &ready);
        self.line("clc", "");
        for byte in 0..size {
            self.line("lda", self.slot(dst, byte));
            self.line("adc", format!("#{}", ((divisor - 1) >> (byte * 8)) & 255));
            self.line("sta", self.slot(dst, byte));
        }
        self.label(&ready);
        self.constant_shift(dst, Binary::Shr, dst, count, true);
    }

    fn power_remainder(&mut self, dst: ValueId, lhs: ValueId, divisor: u32) {
        if divisor == 1 {
            self.zero_result(dst);
            return;
        }
        let signed = self.ty(lhs).signed;
        if signed {
            // The result may reuse lhs; save its original sign before masking.
            self.line("lda", self.byte(lhs, usize::from(self.ty(lhs).size) - 1));
            self.line("sta", "__eb_sign");
        }
        self.power_mask(dst, lhs, divisor - 1);
        if !signed {
            return;
        }
        let done = self.fresh();
        let count = divisor.trailing_zeros() as usize;
        self.line("lda", "__eb_sign");
        self.line("bpl", &done);
        self.line("lda", self.slot(dst, 0));
        for byte in 1..count.div_ceil(8) {
            self.line("ora", self.slot(dst, byte));
        }
        self.line("beq", &done);
        // For a nonzero masked negative dividend, remainder = mask - divisor.
        // Lower whole bytes do not change. This byte necessarily borrows, so
        // all higher bytes become $ff without a full-width subtraction chain.
        let byte = count / 8;
        self.line("sec", "");
        self.line("lda", self.slot(dst, byte));
        self.line("sbc", format!("#{}", 1u16 << (count % 8)));
        self.line("sta", self.slot(dst, byte));
        if byte + 1 < usize::from(self.ty(dst).size) {
            self.line("lda", "#$ff");
            for higher in byte + 1..usize::from(self.ty(dst).size) {
                self.line("sta", self.slot(dst, higher));
            }
        }
        self.label(&done);
    }

    fn power_arithmetic(&mut self, dst: ValueId, op: Binary, lhs: ValueId, rhs: ValueId) -> bool {
        let eligible = |source, constant: u32| {
            let bits = u32::from(self.ty(source).size) * 8;
            (op == Binary::Mul && constant == 0)
                || (constant.is_power_of_two()
                    && (!self.ty(source).signed || constant & (1u32 << (bits - 1)) == 0))
        };
        let candidate = if op == Binary::Mul {
            self.scalar_constant(rhs)
                .map(|n| (lhs, n))
                .filter(|&(source, n)| eligible(source, n))
                .or_else(|| {
                    self.scalar_constant(lhs)
                        .map(|n| (rhs, n))
                        .filter(|&(source, n)| eligible(source, n))
                })
        } else {
            self.scalar_constant(rhs)
                .map(|n| (lhs, n))
                .filter(|&(source, n)| eligible(source, n))
        };
        let Some((source, constant)) = candidate else {
            return false;
        };
        if op == Binary::Mul && constant == 0 {
            self.zero_result(dst);
            return true;
        }
        match op {
            Binary::Mul if constant == 1 => self.copy_value(dst, source),
            Binary::Mul => self.constant_shift(
                dst,
                Binary::Shl,
                source,
                constant.trailing_zeros() as usize,
                false,
            ),
            Binary::Div => self.power_divide(dst, source, constant),
            Binary::Mod => self.power_remainder(dst, source, constant),
            _ => return false,
        }
        true
    }

    fn constant_factor(&self, lhs: ValueId, rhs: ValueId) -> Option<(ValueId, u32)> {
        self.scalar_constant(rhs)
            .map(|n| (lhs, n))
            .or_else(|| self.scalar_constant(lhs).map(|n| (rhs, n)))
    }

    /// Leave the low product in A. Capture the input before overwriting any
    /// result storage, including partially overlapping colored frame slots.
    fn byte_product(&mut self, source: ValueId, coefficient: u8) -> bool {
        let Some(plan) = byte_multiply_plan(coefficient) else {
            return false;
        };
        let factor = self.load_factor(source, !coefficient.is_power_of_two());
        for step in plan {
            match step {
                ByteMultiplyStep::Shift => self.line("asl", "a"),
                ByteMultiplyStep::Add => {
                    self.line("clc", "");
                    self.line("adc", &factor);
                }
                ByteMultiplyStep::Subtract => {
                    self.line("sec", "");
                    self.line("sbc", &factor);
                }
            }
        }
        true
    }

    pub(super) fn constant_multiply(
        &mut self,
        dst: ValueId,
        lhs: ValueId,
        rhs: ValueId,
        output: Option<&str>,
    ) -> bool {
        let Some((source, coefficient)) = self.constant_factor(lhs, rhs) else {
            return false;
        };
        let output: Vec<_> = (0..usize::from(self.ty(dst).size))
            .map(|byte| {
                output.map_or_else(|| self.slot(dst, byte), |base| format!("{base}+{byte}"))
            })
            .collect();
        match self.ty(source).size {
            1 if self.byte_product(source, coefficient as u8) => {
                self.line("sta", &output[0]);
            }
            2 if matches!(coefficient, 3 | 5) => {
                // Word x3/x5: shift a register/scratch pair, then add the
                // saved original. Y preserves the original high byte, X the
                // completed low result. Both input bytes are captured before
                // either destination byte is written. The body is 27/30 bytes
                // versus the general helper's 31-byte call sequence.
                self.line("lda", self.byte(source, 1));
                self.line("tay", "");
                self.line("sta", "__eb_tmp");
                self.line("lda", self.byte(source, 0));
                self.line("sta", "__eb_a");
                for _ in 0..(coefficient - 1).trailing_zeros() {
                    self.line("asl", "a");
                    self.line("rol", "__eb_tmp");
                }
                self.line("clc", "");
                self.line("adc", "__eb_a");
                self.line("tax", "");
                self.line("tya", "");
                self.line("adc", "__eb_tmp");
                self.line("sta", &output[1]);
                self.line("stx", &output[0]);
            }
            _ => return false,
        }
        true
    }

    /// Apply the same operand order to temporaries, final stores and ABI
    /// results. Loading the variable leaves an immediate ALU operand and
    /// lets allocation reuse a value already in A. Subtraction keeps its
    /// original order. The caller proves any overlap with an explicit home.
    pub(super) fn accumulator_into(
        &mut self,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
        home: Option<&str>,
    ) {
        let (opcode, carry) = accumulator_op(op).expect("not an accumulator operation");
        if let Some(set) = carry {
            self.line(set, "");
        }
        let (load, argument) = if op != Binary::Sub
            && matches!(
                self.frame.known[lhs],
                Some(Known::Constant(_) | Known::Address(..))
            ) {
            (rhs, lhs)
        } else {
            (lhs, rhs)
        };
        // A zero low part neither changes the input nor produces a
        // carry/borrow. LDA and STA preserve the incoming CLC or SEC.
        // Keep the complete chain once the first nonzero lane is reached.
        let unchanged = if carry.is_some() {
            self.scalar_constant(argument)
                .map_or(0, |n| n.trailing_zeros() as usize / 8)
        } else {
            0
        };
        for byte in 0..usize::from(self.ty(dst).size) {
            self.line("lda", self.byte(load, byte));
            if byte >= unchanged {
                self.line(opcode, self.byte(argument, byte));
            }
            let output = home.map_or_else(|| self.slot(dst, byte), |name| format!("{name}+{byte}"));
            self.line("sta", output);
        }
    }

    pub(super) fn binary(
        &mut self,
        position: usize,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
    ) -> Result<(), String> {
        let size = usize::from(self.ty(lhs).size);
        if !matches!(size, 1 | 2 | 4) {
            return Err("arithmetic requires byte, word or 32-bit integer".into());
        }
        match op {
            Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge => {
                self.compare(position, dst, op, lhs, rhs)
            }
            Binary::Shl | Binary::Shr => self.shift(position, dst, op, lhs, rhs),
            Binary::Mul | Binary::Div | Binary::Mod => {
                if op == Binary::Mul
                    && size == 2
                    && self.bounded_product(
                        position,
                        lhs,
                        rhs,
                        &self.slot(dst, 0),
                        &self.slot(dst, 1),
                    )
                {
                    return Ok(());
                }
                if self.power_arithmetic(dst, op, lhs, rhs) {
                    return Ok(());
                }
                if op == Binary::Mul && self.constant_multiply(dst, lhs, rhs, None) {
                    return Ok(());
                }
                for b in 0..size {
                    self.line("lda", self.byte(lhs, b));
                    self.line("sta", format!("__eb_a+{b}"));
                    self.line("lda", self.byte(rhs, b));
                    self.line("sta", format!("__eb_b+{b}"));
                }
                let prefix = if op == Binary::Mul {
                    "mul"
                } else if self.ty(lhs).signed {
                    "sdiv"
                } else {
                    "div"
                };
                self.helper(&format!("{prefix}{size}"));
                let result = if op == Binary::Div {
                    "__eb_a"
                } else {
                    "__eb_r"
                };
                for b in 0..size {
                    self.line("lda", format!("{result}+{b}"));
                    self.line("sta", self.slot(dst, b));
                }
            }
            _ => self.accumulator_into(dst, op, lhs, rhs, None),
        }
        Ok(())
    }
}
