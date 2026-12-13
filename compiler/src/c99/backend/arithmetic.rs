use super::*;

#[derive(Clone, Copy)]
enum ByteMultiplyStep {
    Shift,
    Add,
    Subtract,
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
            for (next, step, size, time) in [
                ((current * 2) & 255, Shift, 1, 2),
                ((current + 1) & 255, Add, 3, 5),
                (current.wrapping_sub(1) & 255, Subtract, 3, 5),
            ] {
                let candidate = (bytes + size, cycles + time);
                // LDA source; STA saved; ...; STA destination costs eight
                // bytes outside the chain. Both operands are read only once.
                if candidate.0 <= 9 && cost[next].is_none_or(|old| candidate < old) {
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
    pub(super) fn bcd_add(&mut self, dst: Option<ValueId>, lhs: ValueId, rhs: ValueId, bytes: u8) {
        let output = dst.map_or_else(
            || format!("{}__result", self.function.name),
            |value| self.slot(value, 0),
        );
        let direct = (0..usize::from(bytes)).all(|byte| {
            let Some(address) = self.frame_byte(&format!("{output}+{byte}")) else {
                return false;
            };
            (byte + 1..usize::from(bytes)).all(|later| {
                [lhs, rhs].iter().all(|&input| {
                    let operand = self.byte(input, later);
                    operand.starts_with('#')
                        || self
                            .frame_byte(&operand)
                            .is_some_and(|source| source != address)
                })
            })
        });
        self.line("clc", "");
        for byte in 0..usize::from(bytes) {
            self.line("lda", self.byte(rhs, byte));
            self.line("sta", "__eb_b");
            self.line("lda", self.byte(lhs, byte));
            self.helper("bcd_add_byte");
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

    /// Eight rounds suffice because both inputs are unsigned bytes. The
    /// nine-bit ADC carry rotates into A, so even 255*255 retains every bit.
    /// Delay both destination writes until all operand reads are finished:
    /// register coloring may reuse either last-use input's backing slot.
    pub(super) fn widening_mul(&mut self, dst: Option<ValueId>, lhs: ValueId, rhs: ValueId) {
        if self.constant_widening_multiply(dst, lhs, rhs) {
            return;
        }
        // A sole immediate return can store straight into the ABI result.
        let output = |byte| {
            dst.map_or_else(
                || format!("{}__result+{byte}", self.function.name),
                |value| self.slot(value, byte),
            )
        };
        let low = output(0);
        let high = output(1);
        let repeat = self.fresh();
        let shift = self.fresh();
        self.line("lda", self.byte(rhs, 0));
        self.line("sta", "__eb_r");
        self.line("lda", "#0");
        self.line("ldx", "#8");
        self.line("lsr", "__eb_r");
        self.label(&repeat);
        self.line("bcc", &shift);
        self.line("clc", "");
        self.line("adc", self.byte(lhs, 0));
        self.label(&shift);
        self.line("ror", "a");
        self.line("ror", "__eb_r");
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
        self.line("lda", self.byte(source, 0));
        self.line("sta", "__eb_tmp");
        self.line("asl", "a");
        self.line("ldx", "#0");
        self.line("bcc", &doubled);
        self.line("inx", "");
        self.label(&doubled);
        self.line("clc", "");
        self.line("adc", "__eb_tmp");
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

    pub(super) fn branch_value(&mut self, value: ValueId, yes: Label, no: Label) {
        self.line("lda", self.byte(value, 0));
        for byte in 1..usize::from(self.ty(value).size) {
            self.line("ora", self.byte(value, byte));
        }
        let zero = self.fresh();
        self.line("beq", &zero);
        self.line("jmp", self.block(yes));
        self.label(&zero);
        self.line("jmp", self.block(no));
    }
    pub(super) fn compare_branch(
        &mut self,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
        yes: Label,
        no: Label,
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
            self.line("jmp", self.block(if op == Binary::Eq { yes } else { no }));
            self.label(&unequal);
            self.line("jmp", self.block(if op == Binary::Eq { no } else { yes }));
            return;
        }
        let less = self.order_carry(op, lhs, rhs);
        let other = self.fresh();
        // C already answers >=. Keep distant targets behind absolute jumps
        // until branch cleanup has the final layout.
        self.line(if less { "bcs" } else { "bcc" }, &other);
        self.line("jmp", self.block(yes));
        self.label(&other);
        self.line("jmp", self.block(no));
    }

    /// Compare most-significant bytes first. The first unequal CMP (or the
    /// final low-byte CMP) leaves C = lhs >= rhs. Bias the signed high bytes
    /// only; lower bytes still compare as unsigned digits of the same word.
    fn order_carry(&mut self, op: Binary, lhs: ValueId, rhs: ValueId) -> bool {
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
    fn compare(&mut self, dst: ValueId, op: Binary, lhs: ValueId, rhs: ValueId) {
        // Equality observes only Z, even for signed operands. Do not build a
        // three-way ordering or flip the sign bit just to produce a boolean.
        if matches!(op, Binary::Eq | Binary::Ne) {
            let unequal = self.fresh();
            let done = self.fresh();
            for byte in 0..usize::from(self.ty(lhs).size) {
                self.line("lda", self.byte(lhs, byte));
                self.line("cmp", self.byte(rhs, byte));
                self.line("bne", &unequal);
            }
            self.line("lda", if op == Binary::Eq { "#1" } else { "#0" });
            self.line("jmp", &done);
            self.label(&unequal);
            self.line("lda", if op == Binary::Eq { "#0" } else { "#1" });
            self.label(&done);
            self.boolean_result(dst);
            return;
        }
        let less = self.order_carry(op, lhs, rhs);
        self.line("lda", "#0");
        self.line("rol", "a");
        if less {
            self.line("eor", "#1");
        }
        self.boolean_result(dst);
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
        if accumulator {
            if op == Binary::Shl {
                self.line("asl", "a");
            } else if signed {
                self.line("cmp", "#$80");
                self.line("ror", "a");
            } else {
                self.line("lsr", "a");
            }
        } else if op == Binary::Shl {
            self.line("asl", self.slot(dst, start));
            for byte in start + 1..start + width {
                self.line("rol", self.slot(dst, byte));
            }
        } else {
            let high = start + width - 1;
            if signed {
                self.line("lda", self.slot(dst, high));
                self.line("cmp", "#$80");
                self.line("ror", self.slot(dst, high));
            } else {
                self.line("lsr", self.slot(dst, high));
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
        let accumulator = width == 1;
        if accumulator {
            self.line("lda", self.slot(dst, start));
        }
        // Move the sole surviving bit through carry. LDA leaves C intact.
        if accumulator && count == Some(7) && (op == Binary::Shl || !signed) {
            self.line(if op == Binary::Shl { "lsr" } else { "asl" }, "a");
            self.line("lda", "#0");
            self.line(if op == Binary::Shl { "ror" } else { "rol" }, "a");
            self.line("sta", self.slot(dst, start));
            return;
        }
        // An accumulator ASL/LSR is one byte and two cycles. Four through
        // six repetitions are no larger than LDX/shift/DEX/BNE, and avoid
        // its loop cost. Signed right shifts also need CMP to seed carry;
        // retain their existing threshold rather than growing those bodies.
        if count.is_some_and(|n| {
            n == 1 || (accumulator && (n <= 3 || (n <= 6 && (op == Binary::Shl || !signed))))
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
            self.line("sta", self.slot(dst, start));
        }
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

    fn shift(&mut self, dst: ValueId, op: Binary, lhs: ValueId, rhs: ValueId) {
        if let Some(count) = self.scalar_constant(rhs) {
            self.constant_shift(dst, op, lhs, count as usize, self.ty(lhs).signed);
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

    pub(super) fn constant_multiply(
        &mut self,
        dst: ValueId,
        lhs: ValueId,
        rhs: ValueId,
        output: Option<&str>,
    ) -> bool {
        let Some((source, coefficient)) = self
            .scalar_constant(rhs)
            .map(|n| (lhs, n))
            .or_else(|| self.scalar_constant(lhs).map(|n| (rhs, n)))
        else {
            return false;
        };
        let output: Vec<_> = (0..usize::from(self.ty(dst).size))
            .map(|byte| {
                output.map_or_else(|| self.slot(dst, byte), |base| format!("{base}+{byte}"))
            })
            .collect();
        match self.ty(source).size {
            1 => {
                let Some(plan) = byte_multiply_plan(coefficient as u8) else {
                    return false;
                };
                // Save one input snapshot, including materialized volatile
                // loads. No destination write occurs until all uses finish;
                // arbitrary source/result slot overlap is therefore safe.
                self.line("lda", self.byte(source, 0));
                self.line("sta", "__eb_tmp");
                for step in plan {
                    match step {
                        ByteMultiplyStep::Shift => self.line("asl", "a"),
                        ByteMultiplyStep::Add => {
                            self.line("clc", "");
                            self.line("adc", "__eb_tmp");
                        }
                        ByteMultiplyStep::Subtract => {
                            self.line("sec", "");
                            self.line("sbc", "__eb_tmp");
                        }
                    }
                }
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

    pub(super) fn binary(
        &mut self,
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
                self.compare(dst, op, lhs, rhs)
            }
            Binary::Shl | Binary::Shr => self.shift(dst, op, lhs, rhs),
            Binary::Mul | Binary::Div | Binary::Mod => {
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
            _ => {
                let opcode = match op {
                    Binary::Add => "adc",
                    Binary::Sub => "sbc",
                    Binary::And => "and",
                    Binary::Or => "ora",
                    Binary::Xor => "eor",
                    _ => unreachable!(),
                };
                if op == Binary::Add {
                    self.line("clc", "");
                } else if op == Binary::Sub {
                    self.line("sec", "");
                }
                for b in 0..usize::from(self.ty(dst).size) {
                    self.line("lda", self.byte(lhs, b));
                    self.line(opcode, self.byte(rhs, b));
                    self.line("sta", self.slot(dst, b));
                }
            }
        }
        Ok(())
    }
}
