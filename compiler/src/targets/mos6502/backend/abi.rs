//! Internal register results and profitable argument passing. Public
//! roots and address-escaped functions keep the static memory interface.
use super::*;
use crate::machine::StateSet;

/// Physical inputs are part of the selected native ABI, not properties that
/// can be inferred from a JSR opcode. Helpers omitted from this map retain the
/// machine model's conservative all-register input contract.
pub(in crate::targets) fn call_inputs(program: &Program) -> BTreeMap<String, StateSet> {
    program
        .functions
        .iter()
        .map(|function| {
            // Every native routine assumes binary arithmetic at entry.
            let mut inputs = StateSet::D;
            if let Some(argument) = register_argument(program, function) {
                for register in [StateSet::A, StateSet::X, StateSet::Y]
                    .into_iter()
                    .take(argument.count)
                {
                    inputs |= register;
                }
            }
            (format!("__eb_fn_{}", function.name), inputs)
        })
        .collect()
}

pub(in crate::targets) fn return_live(program: &Program, function: &Function) -> StateSet {
    // Binary mode must also survive return to the caller.
    StateSet::D
        | match register_result(program, function) {
            Some(1) => StateSet::A,
            Some(2) => StateSet::A | StateSet::X,
            _ => StateSet::EMPTY,
        }
}

pub(super) fn private_function(program: &Program, function: &Function) -> bool {
    !(program.roots.contains(&function.name)
        || program.objects.iter().any(|object| {
            object
                .relocations
                .iter()
                .any(|relocation| relocation.symbol == function.name)
        })
        || program.functions.iter().any(|caller| {
            caller.instructions.iter().any(|instruction| {
                matches!(instruction,
                    Inst::Address { address: Address::Global(name), .. }
                    if name == &function.name)
            })
        }))
}

pub(super) fn register_result(program: &Program, function: &Function) -> Option<u16> {
    let width = function.return_type?.size;
    (matches!(width, 1 | 2) && private_function(program, function)).then_some(width)
}

#[derive(Clone, Copy)]
pub(super) struct RegisterArgument {
    pub first_parameter: usize,
    /// Argument bytes in A, X, Y order; inactive entries are unused.
    pub bytes: [(usize, u16); 3],
    pub count: usize,
}

pub(super) fn register_argument(
    program: &Program,
    function: &Function,
) -> Option<RegisterArgument> {
    let parameter = function.params.len().checked_sub(1)?;
    if !private_function(program, function)
        || function.params.iter().any(|&p| function.locals[p].volatile)
    {
        return None;
    }
    let calls = program
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .filter(|i| matches!(i, Inst::Call { function: name, .. } if name == &function.name))
        .take(4)
        .count();
    let total: usize = function
        .params
        .iter()
        .map(|&p| usize::from(function.locals[p].size))
        .sum();
    if function.params.len() >= 2 && matches!(total, 2 | 3) && calls >= 4 {
        // Compare with the existing last-parameter convention, not with an
        // entirely memory-based ABI. Repeated equal constants can share LDA
        // across old stores: the worst two-byte tuple saves only one byte per
        // call and adds three prologue bytes. Three-byte tuples save at least
        // one byte per call with three extra prologue bytes, or two with six.
        // Four static sites therefore guarantee a strict size improvement.
        let mut bytes = [(0, 0); 3];
        let mut count = 0;
        for (parameter, &local) in function.params.iter().enumerate() {
            for byte in 0..function.locals[local].size {
                bytes[count] = (parameter, byte);
                count += 1;
            }
        }
        return Some(RegisterArgument {
            first_parameter: 0,
            bytes,
            count,
        });
    }
    let width = function.locals[function.params[parameter]].size;
    if !matches!(width, 1 | 2) {
        return None;
    }
    // One prologue store replaces each call site's argument stores. Two sites
    // are profitable even for a word constant with identical high/low bytes:
    // that old path needs eight bytes per site, versus four plus six once.
    (calls > 1).then_some(RegisterArgument {
        first_parameter: parameter,
        bytes: [(parameter, 0), (parameter, 1), (0, 0)],
        count: usize::from(width),
    })
}

impl Emitter<'_> {
    pub(super) fn receive_register_argument(&mut self) {
        if let Some(argument) = register_argument(self.program, self.function) {
            for (register, &(parameter, byte)) in
                argument.bytes[..argument.count].iter().enumerate()
            {
                let name = local_symbol(self.function, self.function.params[parameter]);
                self.line(["sta", "stx", "sty"][register], format!("{name}+{byte}"));
            }
        }
    }

    pub(super) fn pass_register_argument(&mut self, args: &[ValueId], argument: RegisterArgument) {
        // Ordinary argument objects are initialized in their original order.
        // The selected suffix is captured after all earlier memory copies.
        // LDX/LDY preserve A, and LDY also preserves X. With a packed tuple,
        // every byte is captured before any callee parameter is written.
        for (register, &(parameter, byte)) in argument.bytes[..argument.count].iter().enumerate() {
            self.line(
                ["lda", "ldx", "ldy"][register],
                self.byte(args[parameter], usize::from(byte)),
            );
        }
    }

    pub(super) fn return_in_registers(&mut self, value: ValueId) -> bool {
        let Some(width) = register_result(self.program, self.function) else {
            return false;
        };
        // Values already capture any volatile source access. LDX preserves A;
        // neither instruction writes memory or changes the binary-mode flag.
        self.line("lda", self.byte(value, 0));
        if width == 2 {
            self.line("ldx", self.byte(value, 1));
        }
        true
    }

    pub(super) fn capture_register_result(&mut self, callee: &Function, value: ValueId) -> bool {
        let Some(width) = register_result(self.program, callee) else {
            return false;
        };
        // Both bytes have been captured by the callee before either caller
        // destination write. Physical destination overlap is therefore safe.
        self.line("sta", self.slot(value, 0));
        if width == 2 {
            self.line("stx", self.slot(value, 1));
        }
        true
    }
}
