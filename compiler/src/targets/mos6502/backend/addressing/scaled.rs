//! Retain the low byte of a scaled array subscript in Y across a group
//! of field accesses. A ninth bit in carry selects the next page of the
//! same object, independently of the low byte of its link address.
use super::*;

#[derive(Clone)]
pub(in super::super) struct ScaledAccess {
    pub(in super::super) end: usize,
    source: ValueId,
    scale: u32,
    name: String,
    page: Option<i32>,
    fields: Vec<Access>,
}

impl AddressFacts<'_> {
    fn product(&self, at: usize) -> Option<(ValueId, ValueId, u32)> {
        let (dst, lhs, rhs) = match self.function.instructions[at] {
            Inst::Binary {
                dst,
                op: Binary::Mul,
                lhs,
                rhs,
            }
            | Inst::WideningMul { dst, lhs, rhs } => (dst, lhs, rhs),
            _ => return None,
        };
        match (&self.known[lhs], &self.known[rhs]) {
            (_, Some(Known::Constant(n))) => Some((dst, lhs, *n)),
            (Some(Known::Constant(n)), _) => Some((dst, rhs, *n)),
            _ => None,
        }
    }

    // Byte narrowing can leave casts on either side of a unit scale.
    // Follow only a single-use chain that represents the full index
    // throughout. Every step advances to a later instruction.
    fn base_add(
        &self,
        start: usize,
        mut index: ValueId,
        maximum: u64,
    ) -> Option<(usize, ValueId, ValueId)> {
        let code = &self.function.instructions;
        let mut previous = start;
        loop {
            let ty = self.function.values[index];
            let limit = match (ty.size, ty.signed) {
                (1, true) => 127,
                (1, false) => 255,
                (2, true) => i16::MAX as u64,
                (2, false) => u16::MAX as u64,
                _ => return None,
            };
            let [at] = self.uses[index][..] else {
                return None;
            };
            if maximum > limit
                || self.count[index] != 1
                || self.address_taken[index]
                || at <= previous
                || !self.rematerialized(&code[previous + 1..at])
            {
                return None;
            }
            index = match code[at] {
                Inst::Binary {
                    dst,
                    op: Binary::Add,
                    lhs,
                    rhs,
                } if ty.size == 2 => {
                    let base = if index == lhs { rhs } else { lhs };
                    return Some((at, dst, base));
                }
                Inst::Cast {
                    dst,
                    boolean: false,
                    ..
                }
                | Inst::Copy { dst, .. } => dst,
                _ => match self.product(at)? {
                    (dst, src, 1) if src == index => dst,
                    _ => return None,
                },
            };
            previous = at;
        }
    }

    fn rematerialized(&self, instructions: &[Inst]) -> bool {
        instructions
            .iter()
            .all(|i| destination(i).is_some_and(|v| self.known[v].is_some()))
    }

    /// A word subscript such as 256 + i can itself exceed a byte. Only i
    /// reaches the register. Require the complete displaced access to fit
    /// the object, even when the write follows a conditional expression.
    fn displaced_word(
        &self,
        at: usize,
        address: ValueId,
        fixed: ValueId,
        source: ValueId,
        bias: u16,
        maximum: u8,
    ) -> Option<Known> {
        let Some(Known::Address(name, base)) = &self.known[fixed] else {
            return None;
        };
        if *base < 0
            || self.function.values[address].size != 2
            || self.count[address] != 1
            || self.address_taken[address]
            || self.uses[address].iter().any(|&i| {
                !matches!(
                    self.function.instructions[i],
                    Inst::Load { .. } | Inst::Store { .. }
                )
            })
        {
            return None;
        }
        let offset = base.checked_add(i32::from(bias))?;
        let accesses = self.bounded_accesses(at, address, name, offset, u16::from(maximum))?;
        self.stable_index(at, accesses.iter().map(|a| a.at).max()?, |_| false)?;
        Some(Known::Indexed(name.clone(), offset, source))
    }

    /// Turn a constant part of a subscript into a linker displacement.
    /// Use bounds at the sum, before any narrowing or zero extension.
    /// An upper bound on the final byte alone would also admit wraparound.
    pub(super) fn fold_index_offsets(&self, changes: &mut BTreeMap<ValueId, Known>) -> bool {
        let f = self.function;
        let mut folded = false;
        for (at, inst) in f.instructions.iter().enumerate() {
            let Inst::Binary {
                dst,
                op: Binary::Add,
                lhs,
                rhs,
            } = *inst
            else {
                continue;
            };
            let (source, bias) = match (&self.known[lhs], &self.known[rhs]) {
                (_, Some(Known::Constant(n))) => (lhs, *n),
                (Some(Known::Constant(n)), _) => (rhs, *n),
                _ => continue,
            };
            if !(1..=u16::MAX.into()).contains(&bias)
                || self.count[source] != 1
                || self.address_taken[source]
                || !matches!(self.known[source], None | Some(Known::Storage(_)))
                || self.known[dst].is_some()
            {
                continue;
            }
            let Some([Some(a), Some(b)]) = self.operand_maxima.get(at) else {
                continue;
            };
            let (variable, constant) = if source == lhs { (*a, *b) } else { (*b, *a) };
            if constant != bias || variable > 255 {
                continue;
            }
            let maximum = u64::from(variable) + u64::from(bias);
            let Some((end, address, fixed)) = self.base_add(at, dst, maximum) else {
                continue;
            };
            match self.known[address] {
                // Indexed already proved every leaf and the entire lifetime.
                Some(Known::Indexed(_, _, i))
                    if self.uses[i] == [end]
                        && self.known[i].is_none()
                        && matches!(self.known[fixed], Some(Known::Address(..))) => {}
                None if maximum > 255 => {
                    let Some(plan) = self.displaced_word(
                        end,
                        address,
                        fixed,
                        source,
                        bias as u16,
                        variable as u8,
                    ) else {
                        continue;
                    };
                    changes.insert(address, plan);
                }
                _ => continue,
            }
            // Only the sum and its identity conversions lack a recipe in
            // this interval. base_add checked every intervening definition.
            for value in f.instructions[at..end].iter().filter_map(destination) {
                if self.known[value].is_none() {
                    changes.insert(value, Known::Offset(source, bias as u16));
                }
            }
            folded = true;
        }
        folded
    }

    fn scaled_access(&self, at: usize) -> Option<ScaledAccess> {
        let (product, source, scale) = self.product(at)?;
        let maximum = crate::c99::range::product_maximum(self.operand_maxima, at)?;
        if !arithmetic::shift_add_supported(scale, maximum) {
            return None;
        }

        let (add, dst, fixed) = self.base_add(at, product, maximum)?;
        let Some(Known::Address(name, offset)) = &self.known[fixed] else {
            return None;
        };
        if self.function.values[dst].size != 2
            || self.count[dst] != 1
            || self.address_taken[dst]
            || matches!(self.known[dst], Some(Known::Indexed(..)))
        {
            return None;
        }
        let mut fields = self.bounded_accesses(add, dst, name, *offset, maximum as u16)?;
        fields.sort_unstable_by_key(|f| f.at);
        let end = fields.last()?.at + 1;

        // Only consume the address calculation, rematerialized values
        // and the exact accesses proved above. In particular, do not move
        // loads around stores or strand a materialized temporary.
        let mut start = add + 1;
        for field in &fields {
            if field.size > 4
                || !field.write && self.known[field.value].is_some()
                || field.at < start
                || !self.rematerialized(&self.function.instructions[start..field.at])
            {
                return None;
            }
            start = field.at + 1;
        }
        let page = if maximum > 255 {
            Some(page_offset(&fields, scale)?)
        } else {
            None
        };
        Some(ScaledAccess {
            end,
            source,
            scale,
            name: name.clone(),
            page,
            fields,
        })
    }

    pub(in super::super) fn scaled_accesses(&self) -> BTreeMap<usize, ScaledAccess> {
        (0..self
            .operand_maxima
            .len()
            .min(self.function.instructions.len()))
            .filter_map(|at| Some((at, self.scaled_access(at)?)))
            .collect()
    }
}

/// The low product is a multiple of the largest power of two dividing
/// the scale. Fit the whole run in that alignment, including the final
/// byte of each word. Compare Y setup and inter-field moves with a
/// materialized pointer. Steps within a field cost the same either way.
fn page_offset(fields: &[Access], scale: u32) -> Option<i32> {
    let base = fields.iter().map(|f| f.offset).min()?;
    let width = 1 << scale.trailing_zeros();
    let mut y = 0;
    let mut walk_bytes = 1; // TAY keeps the low product.
    let mut pointer_bytes = 0;
    for (i, field) in fields.iter().enumerate() {
        let offset = field.offset - base;
        let end = offset + i32::from(field.size);
        if end > width {
            return None;
        }
        let distance = offset.abs_diff(y);
        walk_bytes += distance;
        // A fixed offset can use LDY #imm, or reuse/step a previous Y.
        // The product in Y can only move by INY or DEY.
        pointer_bytes += if i == 0 { 2 } else { distance.min(2) };
        y = end - 1;
    }
    (walk_bytes <= pointer_bytes).then_some(base)
}

impl Emitter<'_> {
    pub(in super::super) fn scaled_access(&mut self, plan: &ScaledAccess) -> bool {
        if !self.shift_add_product(plan.source, plan.scale, plan.page.is_some()) {
            return false;
        }
        self.line("tay", "");
        if let Some(offset) = plan.page {
            // TAY, LDA and STA preserve the carry left by the final ASL.
            let base = expression(&plan.name, offset);
            self.line("lda", format!("#<{base}"));
            self.line("sta", "__eb_dst+0");
            self.line("lda", format!("#>{base}"));
            self.line("adc", "#0");
            self.line("sta", "__eb_dst+1");
        }
        let mut y = 0;
        for field in &plan.fields {
            self.global_write = self.global_writes.get(field.at).copied().unwrap_or(false);
            for byte in 0..field.size {
                let offset = field.offset + i32::from(byte);
                let address = if let Some(base) = plan.page {
                    let target = offset - base;
                    for _ in 0..target.abs_diff(y) {
                        self.line(if target > y { "iny" } else { "dey" }, "");
                    }
                    y = target;
                    "(__eb_dst),y".into()
                } else {
                    format!("{}{offset:+},y", plan.name)
                };
                let data = self.byte(field.value, usize::from(byte));
                if field.write {
                    self.line("lda", data);
                    self.line("sta", address);
                } else {
                    self.line("lda", address);
                    self.line("sta", data);
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selected(size: usize, index: &str, body: &str) -> bool {
        let source = format!(
            "#include <stdint.h>\nuint8_t data[{size}];\n\
             uint8_t entry(uint8_t i) {{ uint8_t *p = &data[{index}]; {body} }}"
        );
        let program = crate::c99::compile(&source, &[], &["entry".into()], true).unwrap();
        !frames(&program).unwrap()[0].scaled.is_empty()
    }

    #[test]
    fn both_product_and_last_field_must_fit() {
        let contiguous = "p[0] = i; p[1] = i; return p[1];";
        let index = "(uint16_t)(i & 127u) * 4u";
        assert!(selected(510, index, contiguous));
        assert!(!selected(509, index, contiguous));
        assert!(!selected(1024, "(uint16_t)i * 4u", contiguous));
        assert!(!selected(512, "(uint16_t)(i & 127u) * 3u", contiguous));
        // At 127*2 the third byte wraps Y, despite fitting in the object.
        let wide = "p[0] = i; p[1] = i; return p[2];";
        assert!(!selected(513, "(uint16_t)i * 2u", wide));
        assert!(selected(512, index, wide));
    }

    #[test]
    fn price_field_gaps_in_access_order() {
        let index = "(uint16_t)(i & 127u) * 4u";
        // TAY and six steps tie three LDYs and one step. Keeping Y avoids
        // adding the low product to the pointer.
        let mixed = "uint8_t old = p[0]; p[3] = i; p[1] = old; p[2] = i; return old;";
        assert!(selected(512, index, mixed));
        assert!(!selected(511, index, mixed));
        // Both fields fit the alignment, but crossing the gap twice costs
        // more than reloading constant offsets.
        assert!(!selected(512, index, "p[0] = i; p[3] = i; return p[0];"));
    }

    #[test]
    fn escaped_addresses_effects_and_lossy_products_keep_the_pointer() {
        let index = "(uint16_t)(i & 127u) * 4u";
        for body in [
            "p[0] = i; return *(volatile uint8_t *)(p + 1u);",
            "p[0] = i; if (i & 1u) p[1] = i; return p[2];",
            "p[0] = i; data[7] = i; return p[1];",
            "p[0] = i; return p == data;",
        ] {
            assert!(!selected(512, index, body), "{body}");
        }
        assert!(!selected(
            512,
            "(uint8_t)((uint16_t)i * 4u)",
            "p[0] = i; return p[1];"
        ));
    }
}
