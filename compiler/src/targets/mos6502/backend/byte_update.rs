//! Direct ordinary-object scalar updates. NMOS RMW instructions perform a dummy
//! write, so neither volatile accesses nor arbitrary numeric/pointer addresses
//! may use this lowering.
use super::*;

impl Emitter<'_> {
    // A postfix update can need the old scalar after the store. Its
    // snapshot is already saved. A direct load with only rematerialized
    // constants in between also proves the current home still matches.
    fn just_loaded(&self, position: usize, source: ValueId, storage: &str, width: usize) -> bool {
        for inst in self.function.instructions[..position].iter().rev() {
            match *inst {
                Inst::Const { dst, .. }
                    if matches!(self.frame.known[dst], Some(Known::Constant(_))) => {}
                Inst::Load {
                    dst,
                    address,
                    volatile: false,
                } if dst == source => {
                    return self.placement_store(address, width).as_deref() == Some(storage)
                }
                _ => return false,
            }
        }
        false
    }

    /// When only a single byte changes, an ordinary unsigned word needs
    /// neither a shifted temporary nor a read and write of every other byte.
    pub(super) fn lane_update(
        &mut self,
        at: usize,
        uses: &[usize],
        shifts: &BTreeMap<usize, conditional_shift::Shift>,
    ) -> Option<usize> {
        let code = &self.function.instructions;
        let Inst::Cast {
            dst: wide,
            src,
            boolean: false,
        } = code[at]
        else {
            return None;
        };
        let ty = self.ty(wide);
        if self.ty(src) != ValueType::BYTE
            || ty.signed
            || !matches!(ty.size, 2 | 4)
            || uses[wide] != 1
        {
            return None;
        }
        let mut i = at + 1;
        while let Some(&Inst::Const { dst, .. }) = code.get(i) {
            if !matches!(self.frame.known[dst], Some(Known::Constant(_))) {
                return None;
            }
            i += 1;
        }
        let mut input = wide;
        let mut lane = 0;
        if let Some(&Inst::Binary {
            op: Binary::Shl,
            lhs,
            rhs,
            dst,
        }) = code.get(i)
        {
            let Some(Known::Constant(bits)) = self.frame.known[rhs] else {
                return None;
            };
            if lhs != wide || uses[dst] != 1 || bits % 8 != 0 || bits / 8 >= u32::from(ty.size) {
                return None;
            }
            input = dst;
            lane = bits / 8;
            i += 1;
        }
        let Inst::Binary { op, dst, lhs, rhs } = *code.get(i)? else {
            return None;
        };
        let old = if input == rhs {
            lhs
        } else if input == lhs && op != Binary::Sub {
            rhs
        } else {
            return None;
        };
        let top = lane + 1 == u32::from(ty.size);
        let mnemonic = match op {
            Binary::Xor => "eor",
            Binary::Or => "ora",
            Binary::Add if top => "adc",
            Binary::Sub if top => "sbc",
            _ => return None,
        };
        let Inst::Store {
            address,
            src: value,
            volatile: false,
        } = *code.get(i + 1)?
        else {
            return None;
        };
        if value != dst || self.ty(old) != ty || self.ty(dst) != ty {
            return None;
        }
        if uses[dst] != 1 {
            // An immediately following carry-based shift re-reads this
            // exact object and does not need a separate copy of the word.
            let next = (i + 2..code.len())
                .find(|&n| !matches!(code[n], Inst::Const { .. } | Inst::Address { .. }))?;
            if uses[dst] != 2
                || !shifts.contains_key(&next)
                || !matches!(code[next], Inst::Binary { op: Binary::And, lhs, rhs, .. } if lhs == dst || rhs == dst)
            {
                return None;
            }
        }
        let home = self.placement_store(address, ty.size.into())?;
        if !matches!(&self.frame.known[old], Some(Known::Storage(s)) if *s == home) {
            return None;
        }
        let target = format!("{home}+{lane}");
        let byte = self.byte(src, 0);
        if op == Binary::Sub {
            self.line("sec", "");
            self.line("lda", &target);
            self.line(mnemonic, byte);
        } else {
            if op == Binary::Add {
                self.line("clc", "");
            }
            self.line("lda", byte);
            self.line(mnemonic, &target);
        }
        self.line("sta", target);
        Some(i + 2)
    }

    pub(super) fn byte_update(&mut self, position: usize, uses: &[usize]) -> Option<usize> {
        let Inst::Binary { dst, op, lhs, rhs } = &self.function.instructions[position] else {
            return None;
        };
        let Some(Inst::Store {
            address,
            src,
            volatile: false,
        }) = self.function.instructions.get(position + 1)
        else {
            return None;
        };
        let width = usize::from(self.ty(*dst).size);
        if src != dst || !matches!(width, 1 | 2 | 4) || (width != 1 && self.ty(*dst).signed) {
            return None;
        }
        // The store may have one adjacent observer. INC, DEC, ASL and
        // LSR already set Z from their byte result. A wider step followed
        // by truncation only needs the low byte from the updated slot.
        // The use count includes address-taking and rules out a later use.
        let observer = match (uses[*dst], self.function.instructions.get(position + 2)) {
            (1, _) => None,
            (2, Some(Inst::Branch { condition, yes, no })) if width == 1 && condition == dst => {
                Some((*yes, *no))
            }
            (
                2,
                Some(Inst::Cast {
                    dst: byte,
                    src,
                    boolean: false,
                }),
            ) if width > 1 && src == dst && self.ty(*byte).size == 1 => None,
            _ => return None,
        };
        let (source, step, opcode) = match op {
            Binary::Add if matches!(self.frame.known[*lhs], Some(Known::Constant(_))) => {
                (*rhs, *lhs, "inc")
            }
            Binary::Add => (*lhs, *rhs, "inc"),
            Binary::Sub => (*lhs, *rhs, "dec"),
            Binary::Shl => (*lhs, *rhs, "asl"),
            Binary::Shr if !self.ty(*lhs).signed => (*lhs, *rhs, "lsr"),
            _ => return None,
        };
        let Some(Known::Constant(amount)) = self.frame.known[step] else {
            return None;
        };
        if usize::from(self.ty(source).size) != width {
            return None;
        }
        let shift = matches!(op, Binary::Shl | Binary::Shr);
        let top_step = width > 1 && amount == 1 << ((width - 1) * 8);
        if shift {
            // C promotes shift operands independently. Only the value's
            // representation matters for a single-bit shift.
            if amount != 1 {
                return None;
            }
        } else if usize::from(self.ty(step).size) != width
            || (width != 1 && (self.ty(source).signed || self.ty(step).signed))
            || !(top_step || amount == 1 || width == 2 && (2..=255).contains(&amount))
        {
            return None;
        }
        let storage = self.placement_store(*address, width)?;
        // Known::Storage exists only for a nonvolatile load whose snapshot
        // remains unchanged through this store. Requiring the same exact
        // object/addend also excludes alias writes. A just-saved postfix
        // value remains available in its original snapshot.
        if (self.frame.known[source] != Some(Known::Storage(storage.clone()))
            && !self.just_loaded(position, source, &storage, width))
            // Branches consume flags directly. A second data read is private.
            || (uses[*dst] == 2 && observer.is_none() && self.frame_byte(&storage).is_none())
        {
            return None;
        }
        // Scalar IR has no live processor-flags contract:
        // comparisons and carry chains establish their own flags, and the
        // memory-result ABI promises neither A nor flags across entries.
        if width == 1 {
            self.line(opcode, &storage);
        } else if top_step {
            // A unit in the most significant lane cannot carry into
            // any lower lane, including on modular overflow.
            self.line(opcode, format!("{storage}+{}", width - 1));
        } else if shift {
            // Start at the end that supplies zero and propagate carry
            // towards the other end. No temporary or carry setup is needed.
            let left = *op == Binary::Shl;
            let rotate = if left { "rol" } else { "ror" };
            for i in 0..width {
                let byte = if left { i } else { width - i - 1 };
                self.line(
                    if i == 0 { opcode } else { rotate },
                    format!("{storage}+{byte}"),
                );
            }
        } else if amount != 1 {
            // A byte stride changes the high byte of a word by at most
            // one. STA preserves the carry or inverted borrow from A.
            let add = *op == Binary::Add;
            let done = self.fresh();
            self.line(if add { "clc" } else { "sec" }, "");
            self.line("lda", &storage);
            self.line(if add { "adc" } else { "sbc" }, format!("#{amount}"));
            self.line("sta", &storage);
            self.line(if add { "bcc" } else { "bcs" }, &done);
            self.line(opcode, format!("{storage}+1"));
            self.label(&done);
        } else if opcode == "inc" {
            // For an immediate *p++ byte read, the old pointer is already
            // in a private zero-page pair. It cannot be observed by the
            // read. Carry the byte through INC/BNE in A and save it only
            // after the pointer update, in case its slot reuses p.
            let post_read = match self.function.instructions.get(position + 2) {
                Some(&Inst::Load {
                    dst: byte,
                    address: p,
                    volatile: false,
                }) if width == 2
                    && p == source
                    && uses[source] == 2
                    && uses[*dst] == 1
                    && self.ty(byte).size == 1
                    && self.frame.known[byte].is_none() =>
                {
                    self.frame_byte(&storage)
                        .filter(|low| {
                            self.frame.indirect_bytes.contains(low)
                                && self.frame.indirect_bytes.contains(&(low + 1))
                        })
                        .map(|low| (low, byte))
                }
                _ => None,
            };
            if let Some((low, _)) = post_read {
                self.line("ldy", "#0");
                self.line("lda", format!("(__eb_frames+{low}),y"));
            }
            let done = self.fresh();
            for byte in 0..width {
                self.line("inc", format!("{storage}+{byte}"));
                if byte + 1 < width {
                    self.line("bne", &done);
                }
            }
            self.label(&done);
            if let Some((_, byte)) = post_read {
                self.line("sta", self.slot(byte, 0));
                return Some(position + 3);
            }
        } else {
            // Borrow is needed exactly while lower original bytes are zero.
            // Test them before changing them, then decrement the affected
            // suffix from high to low. Intermediate order is unobservable for
            // these bounded ordinary objects; volatile/device paths never enter.
            let labels: Vec<_> = (0..width - 1).map(|_| self.fresh()).collect();
            for (byte, label) in labels.iter().enumerate() {
                self.line("lda", format!("{storage}+{byte}"));
                self.line("bne", label);
            }
            self.line("dec", format!("{storage}+{}", width - 1));
            for (byte, label) in labels.iter().enumerate().rev() {
                self.label(label);
                self.line("dec", format!("{storage}+{byte}"));
            }
        }
        if let Some((yes, no)) = observer {
            self.branch_flags("beq", &self.block(yes), &self.block(no));
            return Some(position + 3);
        }
        if uses[*dst] == 2 {
            self.line("lda", storage);
            self.line("sta", self.slot(*dst, 0));
        }
        Some(position + 2)
    }
}
