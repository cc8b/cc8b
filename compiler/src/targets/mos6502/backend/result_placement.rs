//! Put a sole arithmetic result in its final ordinary object or ABI result.
//! The bytewise operation must not overwrite a source byte still to be read.
use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlacementByte {
    Frame(usize),
    Object(usize, usize),
}

impl Emitter<'_> {
    /// Resolve only bounded allocated storage, with physical frame aliases
    /// normalized. Numeric addresses and unknown/out-of-object expressions
    /// deliberately remain ambiguous.
    pub(super) fn placement_byte(&self, operand: &str) -> Option<PlacementByte> {
        let split = operand.find(['+', '-']).unwrap_or(operand.len());
        let (name, mut suffix) = operand.split_at(split);
        let mut offset = 0i64;
        while !suffix.is_empty() {
            let sign = suffix.as_bytes()[0];
            suffix = &suffix[1..];
            let end = suffix.find(['+', '-']).unwrap_or(suffix.len());
            let amount = suffix[..end].parse::<i64>().ok()?;
            offset = match sign {
                b'+' => offset.checked_add(amount)?,
                b'-' => offset.checked_sub(amount)?,
                _ => return None,
            };
            suffix = &suffix[end..];
        }
        let offset = usize::try_from(offset).ok()?;
        if let Some((id, object)) = self
            .program
            .objects
            .iter()
            .enumerate()
            .find(|(_, object)| name == global_symbol(self.program, &object.name))
        {
            return (offset < object.data.len()).then_some(PlacementByte::Object(id, offset));
        }
        if name == "__eb_frames" {
            return (self.frame.base..self.frame.base + self.frame.size)
                .contains(&offset)
                .then_some(PlacementByte::Frame(offset));
        }
        let alias = name.strip_prefix(&format!("{}__", self.function.name))?;
        let extent = if let Some(id) = alias.strip_prefix("local") {
            usize::from(self.function.locals.get(id.parse::<usize>().ok()?)?.size)
        } else if let Some(id) = alias.strip_prefix("arg") {
            let local = *self.function.params.get(id.parse::<usize>().ok()?)?;
            usize::from(self.function.locals[local].size)
        } else if let Some(id) = alias.strip_prefix("value") {
            usize::from(self.function.values.get(id.parse::<usize>().ok()?)?.size)
        } else if alias == "result" {
            usize::from(self.function.return_type?.size)
        } else {
            return None;
        };
        (offset < extent)
            .then(|| self.frame_byte(operand).map(PlacementByte::Frame))
            .flatten()
    }

    pub(super) fn placement_store(&self, address: ValueId, width: usize) -> Option<String> {
        let Some(Known::Address(name, offset)) = &self.frame.known[address] else {
            return None;
        };
        let end = usize::try_from(*offset).ok()?.checked_add(width)?;
        let ordinary = self.program.objects.iter().any(|object| {
            !object.read_only
                && *name == global_symbol(self.program, &object.name)
                && end <= object.data.len()
        }) || self.function.locals.iter().enumerate().any(|(id, local)| {
            !local.volatile
                && *name == local_symbol(self.function, id)
                && end <= usize::from(local.size)
        });
        ordinary.then(|| self.direct_address(address)).flatten()
    }

    /// Equal offsets permit in-place updates. Earlier writes must miss all
    /// higher input bytes, including aliases of colored frame slots.
    pub(super) fn ascending_safe<T: PartialEq>(
        &self,
        output: &str,
        width: usize,
        inputs: [ValueId; 2],
        resolve: impl Fn(&str) -> Option<T>,
    ) -> bool {
        (0..width - 1).all(|written| {
            let Some(target) = resolve(&format!("{output}+{written}")) else {
                return false;
            };
            (written + 1..width).all(|later| {
                inputs.iter().all(|&id| {
                    let operand = self.byte(id, later);
                    operand.starts_with('#') || resolve(&operand).is_some_and(|byte| byte != target)
                })
            })
        })
    }

    pub(super) fn result_placement(&mut self, position: usize, uses: &[usize]) -> bool {
        let inst = &self.function.instructions[position];
        let dst = match *inst {
            Inst::Rotate { dst, .. } | Inst::BcdAdd { dst, .. } => dst,
            Inst::Binary {
                dst,
                op: Binary::Add | Binary::Sub | Binary::And | Binary::Or | Binary::Xor | Binary::Mul,
                ..
            } if self.frame.known[dst].is_none() => dst,
            _ => return false,
        };
        if uses[dst] != 1 {
            return false;
        }
        let width = usize::from(self.ty(dst).size);
        let (output, returning) = match self.function.instructions.get(position + 1) {
            Some(Inst::Return(Some(value))) if *value == dst => {
                if self.register_result().is_some()
                    || self.function.return_type.map(|ty| ty.size) != Some(self.ty(dst).size)
                    || matches!(inst, Inst::Rotate { .. })
                {
                    return false;
                }
                (format!("{}__result", self.function.name), true)
            }
            Some(Inst::Store {
                address,
                src,
                volatile: false,
            }) if *src == dst => {
                let Some(output) = self.placement_store(*address, width) else {
                    return false;
                };
                (output, false)
            }
            _ => return false,
        };
        match *inst {
            Inst::Rotate { src, left, .. } => {
                self.rotate_into(
                    src,
                    left,
                    (0..width).map(|b| format!("{output}+{b}")).collect(),
                );
            }
            Inst::BcdAdd {
                lhs, rhs, bytes, ..
            } => self.bcd_add(&output, lhs, rhs, bytes),
            Inst::Binary { op, lhs, rhs, .. } => {
                if !matches!(width, 1 | 2 | 4)
                    || self.ty(lhs).size != self.ty(dst).size
                    || self.ty(rhs).size != self.ty(dst).size
                {
                    return false;
                }
                // Unit updates have their own physical RMW proof.
                if !returning
                    && matches!(op, Binary::Add | Binary::Sub)
                    && (self.frame.known[rhs] == Some(Known::Constant(1))
                        || (op == Binary::Add && self.frame.known[lhs] == Some(Known::Constant(1))))
                {
                    return false;
                }
                if op == Binary::Mul {
                    // Preserve the existing zero/one/power-of-two reductions. The
                    // remaining supported constant plans capture their whole input
                    // before either output byte, including arbitrary colored overlap.
                    let coefficient = self
                        .scalar_constant(rhs)
                        .or_else(|| self.scalar_constant(lhs));
                    if !returning
                        || coefficient.is_none_or(|n| n == 0 || n.is_power_of_two())
                        || !self.constant_multiply(dst, lhs, rhs, Some(&output))
                    {
                        return false;
                    }
                } else {
                    if !self.ascending_safe(&output, width, [lhs, rhs], |operand| {
                        self.placement_byte(operand)
                    }) {
                        return false;
                    }
                    self.accumulator_into(dst, op, lhs, rhs, Some(&output));
                }
            }
            _ => unreachable!(),
        }

        if returning {
            self.line("rts", "");
        }
        true
    }
}
