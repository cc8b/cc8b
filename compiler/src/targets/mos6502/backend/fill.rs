//! Project private intrinsic wrappers onto their callers' argument snapshots.
//! For fills, select an ordered loop where a byte index covers the range.
use super::*;

#[derive(Clone, Copy)]
enum Operation {
    Fill {
        address: usize,
        count: usize,
        value: usize,
    },
    Square(usize),
}

/// Recognize a pure projection of parameters to one operation. A leading
/// guard is redundant only when it skips a fill for a zero length.
/// No calls, parameter changes, volatile observations or other exits.
fn wrapper(f: &Function) -> Option<Operation> {
    let (Inst::Return(returned), body) = f.instructions.split_last()? else {
        return None;
    };
    if f.locals.iter().any(|l| l.volatile)
        || !body
            .iter()
            .any(|i| matches!(i, Inst::Fill { .. } | Inst::WideningMul { .. }))
    {
        return None;
    }
    let mut defined = BTreeSet::new();
    let mut locals = BTreeMap::new();
    let mut params = BTreeMap::new();
    let mut zeros = BTreeSet::new();
    let mut conditions = BTreeMap::new();
    let mut guard = None;
    let mut result = None;
    for (at, inst) in body.iter().enumerate() {
        if destination(inst).is_some_and(|id| !defined.insert(id)) {
            return None;
        }
        match *inst {
            Inst::Label(_) => {}
            Inst::Address {
                dst,
                address: Address::Local(slot),
            } => {
                locals.insert(dst, f.params.iter().position(|&p| p == slot)?);
            }
            Inst::Load {
                dst,
                address,
                volatile: false,
            } => {
                let arg = *locals.get(&address)?;
                if f.values[dst].size != f.locals[f.params[arg]].size {
                    return None;
                }
                params.insert(dst, arg);
            }
            Inst::Const { dst, value: 0 } => {
                zeros.insert(dst);
            }
            Inst::Binary {
                dst,
                op: op @ (Binary::Ne | Binary::Eq),
                lhs,
                rhs,
            } if zeros.contains(&rhs) => {
                conditions.insert(dst, (*params.get(&lhs)?, op == Binary::Ne));
            }
            Inst::Branch { condition, yes, no } if guard.is_none() && result.is_none() => {
                let (param, nonzero) = conditions
                    .get(&condition)
                    .copied()
                    .or_else(|| params.get(&condition).map(|&index| (index, true)))?;
                let (take, skip) = if nonzero { (yes, no) } else { (no, yes) };
                if !matches!(body.get(at+1), Some(Inst::Label(label)) if *label == take)
                    || !matches!(body.last(), Some(Inst::Label(label)) if *label == skip)
                {
                    return None;
                }
                guard = Some(param);
            }
            Inst::Fill {
                address,
                value,
                count,
            } if result.is_none() && returned.is_none() => {
                let count = *params.get(&count)?;
                if guard.is_some_and(|g| g != count) {
                    return None;
                }
                result = Some(Operation::Fill {
                    address: *params.get(&address)?,
                    count,
                    value: *params.get(&value)?,
                });
            }
            // Only a square has a bounded lookup sequence in speed mode.
            // Match the same captured value, never two similar expressions.
            Inst::WideningMul { dst, lhs, rhs }
                if result.is_none()
                    && guard.is_none()
                    && *returned == Some(dst)
                    && lhs == rhs
                    && at + 1 == body.len() =>
            {
                result = Some(Operation::Square(*params.get(&lhs)?));
            }
            _ => return None,
        }
    }
    result
}

pub(super) fn propagate(program: &Program, profile: &crate::profile::Profile) -> Option<Program> {
    if program.roots.is_empty() {
        return None;
    }
    let wrappers: BTreeMap<_, _> = program
        .functions
        .iter()
        .filter_map(|f| {
            let args = wrapper(f)?;
            (program.is_private(f) && !profile.protects(&f.name)).then_some((&f.name, args))
        })
        .collect();
    if wrappers.is_empty() {
        return None;
    }
    let mut trial = program.clone();
    let mut retained = BTreeSet::new();
    for f in &mut trial.functions {
        // An absolute-address square sequence costs at most 27 bytes in
        // place of a three-byte call. Cap growth even in a generated caller
        // with many sites. Never enumerate subsets of sites.
        let mut room = SPEED_EXPANSION_BYTES;
        for inst in &mut f.instructions {
            let Inst::Call {
                dst,
                function,
                args,
            } = inst
            else {
                continue;
            };
            if let Some(&operation) = wrappers.get(function) {
                *inst = match (operation, *dst) {
                    (
                        Operation::Fill {
                            address,
                            value,
                            count,
                        },
                        None,
                    ) => Inst::Fill {
                        address: *args.get(address)?,
                        value: *args.get(value)?,
                        count: *args.get(count)?,
                    },
                    (Operation::Square(index), Some(dst))
                        if room >= 24 && f.values[*args.get(index)?] == ValueType::BYTE =>
                    {
                        room -= 24;
                        Inst::WideningMul {
                            dst,
                            lhs: args[index],
                            rhs: args[index],
                        }
                    }
                    _ => {
                        retained.insert(function.clone());
                        continue;
                    }
                };
            }
        }
    }
    trial
        .functions
        .retain(|f| !wrappers.contains_key(&f.name) || retained.contains(&f.name));
    crate::c99::verify::verify(&trial).ok()?;
    Some(trial)
}

impl Emitter<'_> {
    pub(super) fn fixed_fill(&mut self, address: ValueId, value: ValueId, count: ValueId) -> bool {
        let Some(Known::Constant(n @ 1..=1024)) = self.frame.known[count] else {
            return false;
        };
        // Retain the snapshot even for pointers that could be modified
        // through an alias. Only a complete, writable object range admits
        // additional indexed bases. Never stripe writes across pages.
        let bounded = matches!(&self.frame.known[address], Some(Known::Address(name, offset))
        if *offset >= 0 && self.program.objects.iter().any(|object| {
            !object.read_only && global_symbol(self.program, &object.name) == *name
                && (*offset as usize + n as usize) <= object.data.len()
        }));
        let pages = n / 256;
        let tail = n % 256;
        let mut group = if tail % 4 == 0 {
            4
        } else if tail % 2 == 0 {
            2
        } else {
            1
        };
        if n > 256 {
            if !bounded {
                return false;
            }
            // LDY and one 18-byte loop per full page replace four
            // immediate-to-ZP copies and a call. Reserve the tail's
            // CPY/BNE and fit its unroll in the remaining allowance.
            let base = 2 + 18 * pages - 19;
            if tail != 0 && base + 4 + group * 4 > u32::from(self.expansion_budget) {
                group = 1;
            }
            let cost = base + if tail != 0 { 4 + group * 4 } else { 0 };
            if !self.spend_expansion(cost as u8) {
                return false;
            }
        }
        let base = if bounded {
            self.direct_address(address).unwrap()
        } else {
            self.pointer(address, "__eb_dst");
            "(__eb_dst)".to_owned()
        };
        self.line("lda", self.byte(value, 0));
        self.line("ldy", "#0");
        let mut saved = false;
        for offset in (0..n).step_by(256) {
            let width = (n - offset).min(256);
            // For a proved object, consecutive absolute bases let one
            // addition step past eight ordered stores. The loop is 32
            // bytes instead of 18 (+CPY in either tail). Save the byte
            // once, including when the source aliases the destination.
            if bounded
                && width >= 32
                && width % 8 == 0
                && self.spend_expansion(14 + u8::from(!saved))
            {
                if !saved {
                    self.line("tax", "");
                    saved = true;
                }
                self.line("clc", "");
                let repeat = self.fresh();
                self.label(&repeat);
                for i in offset..offset + 8 {
                    self.line("sta", format!("{base}+{i},y"));
                }
                self.line("tya", "");
                self.line("adc", "#8");
                self.line("tay", "");
                self.line("txa", "");
                // Carry is clear on every backedge. For a full page it
                // comes from ADC, with Y already zero for the next page.
                if width != 256 {
                    self.line("cpy", format!("#{width}"));
                }
                self.line("bcc", repeat);
                continue;
            }
            let dest = if offset == 0 {
                format!("{base},y")
            } else {
                format!("{base}+{offset},y")
            };
            let page = n - offset >= 256;
            let repeat = self.fresh();
            self.label(&repeat);
            for _ in 0..if page { 4 } else { group } {
                self.line("sta", &dest);
                self.line("iny", "");
            }
            // Y wraps back to zero for the next page.
            if !page {
                self.line("cpy", format!("#{tail}"));
            }
            self.line("bne", repeat);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn square_projection_respects_observations_exports_and_bounded_growth() {
        let source = "#include <stdint.h>\nvolatile uint8_t port;\n\
            uint16_t square(uint8_t n){return (uint16_t)n*n;}\n\
            uint16_t entry(uint8_t a){return square(a) + square(port);}";
        let parse = |s: &str| crate::c99::compile(s, &[], &["entry".into()], true).unwrap();
        let profile = crate::profile::Profile::default();
        let mut program = parse(source);
        let trial = propagate(&program, &profile).unwrap();
        assert_eq!(trial.functions.len(), 1);
        let body = &trial.functions[0].instructions;
        assert_eq!(
            body.iter()
                .filter(|i| matches!(i, Inst::WideningMul { lhs,rhs,.. } if lhs==rhs))
                .count(),
            2
        );
        assert_eq!(
            body.iter()
                .filter(|i| matches!(i, Inst::Load { volatile: true, .. }))
                .count(),
            1
        );
        program.roots.push("square".into());
        assert!(propagate(&program, &profile).is_none());
        for expr in [
            "(uint16_t)n*port",
            "(uint16_t)n*(uint8_t)(n+1u)",
            "(uint16_t)n*n+1u",
        ] {
            assert!(
                propagate(&parse(&source.replace("(uint16_t)n*n", expr)), &profile).is_none(),
                "{expr}"
            );
        }
        let many =
            parse(&source.replace("square(a) + square(port)", &["square(port)"; 16].join("+")));
        let limited = propagate(&many, &profile).unwrap();
        assert_eq!(limited.functions.len(), 2);
        let entry = limited
            .functions
            .iter()
            .find(|f| f.name == "entry")
            .unwrap();
        assert_eq!(
            entry
                .instructions
                .iter()
                .filter(|i| matches!(i, Inst::Call { .. }))
                .count(),
            14
        );
    }

    #[test]
    fn only_project_a_private_fill_without_additional_effects() {
        let source = "#include <stdint.h>\n\
            uint8_t data[48]; volatile uint8_t obs;\n\
            void paint(uint8_t color, uint8_t *p, uint16_t len) {\n\
                while (len) { *p++=color; --len; }\n\
            }\n\
            void entry(void){paint(2u,data,48u);}";
        let parse = |s: &str| crate::c99::compile(s, &[], &["entry".into()], true).unwrap();
        let mut program = parse(source);
        let profile = crate::profile::Profile::default();
        let trial = propagate(&program, &profile).unwrap();
        assert_eq!(trial.functions.len(), 1);
        assert!(trial.functions[0]
            .instructions
            .iter()
            .any(|inst| matches!(inst, Inst::Fill { .. })));
        program.roots.push("paint".into());
        assert!(propagate(&program, &profile).is_none());
        for prefix in [
            "obs=1u;",
            "if(color==2u)return;",
            "++len;",
            "if(!len)obs=3u;",
        ] {
            let body = parse(&source.replace("while (len)", &format!("{prefix} while (len)")));
            assert!(propagate(&body, &profile).is_none(), "{prefix}");
        }
    }
}
