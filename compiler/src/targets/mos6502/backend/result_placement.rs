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

    pub(super) fn result_placement(&mut self, position: usize, uses: &[usize]) -> bool {
        if let Inst::Rotate { dst, src, left } = self.function.instructions[position] {
            if uses[dst] != 1 {
                return false;
            }
            let Some(Inst::Store {
                address,
                src: stored,
                volatile: false,
            }) = self.function.instructions.get(position + 1)
            else {
                return false;
            };
            if *stored != dst {
                return false;
            }
            let width = usize::from(self.ty(dst).size);
            let Some(output) = self.placement_store(*address, width) else {
                return false;
            };
            // Capture overlapping input before any write. An exact in-place
            // snapshot can use memory ROL/ROR directly.
            self.rotate_into(
                src,
                left,
                (0..width).map(|b| format!("{output}+{b}")).collect(),
            );
            return true;
        }
        let Inst::Binary { dst, op, lhs, rhs } = self.function.instructions[position] else {
            return false;
        };
        let width = usize::from(self.ty(dst).size);
        // A folded address already includes its displacement. Lowering
        // its original ADD here would redo the linker's work at runtime.
        if self.frame.known[dst].is_some()
            || uses[dst] != 1
            || !matches!(width, 1 | 2 | 4)
            || self.ty(lhs).size != self.ty(dst).size
            || self.ty(rhs).size != self.ty(dst).size
            || !matches!(
                op,
                Binary::Add | Binary::Sub | Binary::And | Binary::Or | Binary::Xor | Binary::Mul
            )
        {
            return false;
        }
        let (output, returning) = match self.function.instructions.get(position + 1) {
            Some(Inst::Return(Some(value))) if *value == dst => {
                if abi::register_result(self.program, self.function).is_some()
                    || self.function.return_type.map(|ty| ty.size) != Some(self.ty(dst).size)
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
                // Unit updates have their own RMW proof and lowering. Keep
                // that path independent, including its unsupported cases.
                if matches!(op, Binary::Add | Binary::Sub)
                    && (self.frame.known[rhs] == Some(Known::Constant(1))
                        || (op == Binary::Add && self.frame.known[lhs] == Some(Known::Constant(1))))
                {
                    return false;
                }
                let Some(output) = self.placement_store(*address, width) else {
                    return false;
                };
                (output, false)
            }
            _ => return false,
        };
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
            self.line("rts", "");
            return true;
        }
        // Each output byte is written after both corresponding input bytes
        // are read. Equal-offset in-place arithmetic is safe; shifted overlap
        // is safe only if no earlier write destroys a later input snapshot.
        for written in 0..width - 1 {
            let Some(target) = self.placement_byte(&format!("{output}+{written}")) else {
                return false;
            };
            for later in written + 1..width {
                for source in [lhs, rhs] {
                    let operand = self.byte(source, later);
                    if operand.starts_with('#') {
                        continue;
                    }
                    if self
                        .placement_byte(&operand)
                        .is_none_or(|byte| byte == target)
                    {
                        return false;
                    }
                }
            }
        }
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
        for byte in 0..width {
            self.line("lda", self.byte(lhs, byte));
            self.line(opcode, self.byte(rhs, byte));
            self.line("sta", format!("{output}+{byte}"));
        }
        if returning {
            self.line("rts", "");
        }
        true
    }
}
