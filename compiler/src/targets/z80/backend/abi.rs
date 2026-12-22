//! Private calls use registers without changing the exported memory interface.
//!
//! Proof boundary: roots and every function whose address occurs in code or an
//! object relocation retain the memory ABI. Every argument is an IR snapshot;
//! ordinary memory arguments are copied before register arguments are loaded.
//! Register captures happen before any C instruction, so later calls and local
//! mutations cannot overwrite an uncaptured argument. Volatile parameters keep
//! their original caller-side initialization order through the memory ABI.
//!
//! Scalar results use A, HL, or DE:HL. A tail jump is allowed only when the
//! caller can return that exact representation without a memory publication.
//! Frame overlay and hardware-stack bounds remain conservative: tail calls
//! retain the ordinary acyclic caller/callee separation and only remove CALLs.
use crate::c99::{ir::*, verify};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Default)]
pub(super) struct FunctionAbi {
    /// One physical register for each (parameter ordinal, byte offset).
    pub arguments: Vec<(usize, usize, &'static str)>,
    pub result: Option<u16>,
    /// Nonvolatile, nonescaping parameter objects may be optimized as private
    /// storage, including the initial capture and subsequent direct accesses.
    pub private_parameters: BTreeSet<usize>,
}
impl FunctionAbi {
    pub fn argument_registers(&self) -> BTreeSet<String> {
        self.arguments.iter().map(|(_, _, r)| (*r).into()).collect()
    }
    pub fn return_registers(&self) -> BTreeSet<String> {
        match self.result {
            Some(1) => ["a"].into_iter().map(str::to_owned).collect(),
            Some(2) => ["hl"].into_iter().map(str::to_owned).collect(),
            Some(4) => ["hl", "de"].into_iter().map(str::to_owned).collect(),
            Some(size @ (3 | 5 | 6 | 7)) => {
                let mut registers: BTreeSet<_> = ["hl", "de", "bc"]
                    .into_iter()
                    .take(usize::from(size / 2))
                    .map(str::to_owned)
                    .collect();
                if size & 1 != 0 {
                    registers.insert("a".into());
                }
                registers
            }
            _ => BTreeSet::new(),
        }
    }
    pub fn in_registers(&self, parameter: usize) -> bool {
        self.arguments.iter().any(|&(p, _, _)| p == parameter)
    }
}

/// An address instruction alone is not an escape: scalar C parameter reads
/// are AddressLocal followed by Load. Any use outside direct accesses, any
/// volatile access, or any address-taken address snapshot conservatively pins
/// the local. Reassigned address temporaries are also excluded.
fn private_parameter(function: &Function, local: usize) -> bool {
    if function.locals[local].volatile {
        return false;
    }
    let mut definitions = vec![0usize; function.values.len()];
    for inst in &function.instructions {
        if let Some(dst) = verify::destination(inst) {
            definitions[dst] += 1;
        }
    }
    let escaped = verify::escaped_values(function);
    for address in function.instructions.iter().filter_map(|inst| match inst {
        Inst::Address {
            dst,
            address: Address::Local(id),
        } if *id == local => Some(*dst),
        _ => None,
    }) {
        if definitions[address] != 1 || escaped.contains(&address) {
            return false;
        }
        for inst in &function.instructions {
            if !verify::uses(inst).contains(&address) {
                continue;
            }
            match inst {
                Inst::Load {
                    address: a,
                    volatile: false,
                    ..
                } if *a == address => {}
                Inst::Store {
                    address: a,
                    src,
                    volatile: false,
                } if *a == address && *src != address => {}
                _ => return false,
            }
        }
    }
    true
}

#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn plan(program: &Program, enabled: bool) -> Vec<FunctionAbi> {
    plan_with_aggregates(program, enabled, false)
}

pub(super) fn plan_with_aggregates(
    program: &Program,
    enabled: bool,
    aggregate_returns: bool,
) -> Vec<FunctionAbi> {
    let mut calls = BTreeMap::<&str, usize>::new();
    for f in &program.functions {
        for inst in &f.instructions {
            if let Inst::Call { function, .. } = inst {
                *calls.entry(function).or_default() += 1;
            }
        }
    }
    program
        .functions
        .iter()
        .map(|function| {
            let mut abi = FunctionAbi::default();
            if !enabled || !program.is_private(function) {
                return abi;
            }
            abi.result = function
                .return_type
                .filter(|ty| {
                    matches!(ty.size, 1 | 2 | 4)
                        || aggregate_returns && matches!(ty.size, 3 | 5 | 6 | 7)
                })
                .map(|ty| ty.size);
            abi.private_parameters = function
                .params
                .iter()
                .copied()
                .filter(|&p| private_parameter(function, p))
                .collect();
            if function.params.iter().any(|&p| function.locals[p].volatile) {
                return abi;
            }
            let count = calls.get(function.name.as_str()).copied().unwrap_or(0);
            let total: usize = function
                .params
                .iter()
                .map(|&p| usize::from(function.locals[p].size))
                .sum();
            const REGISTERS: [&str; 7] = ["l", "h", "e", "d", "c", "b", "a"];
            if function.params.len() > 1
                && count >= 1
                && (total <= REGISTERS.len()
                    || function
                        .params
                        .iter()
                        .all(|&p| function.locals[p].size == 1))
                && function
                    .params
                    .iter()
                    .all(|&p| matches!(function.locals[p].size, 1 | 2 | 4))
            {
                // An oversized all-byte tuple can still use every register.
                // Publish its leading arguments to the static frame first,
                // then load the suffix, ending with the accumulator.
                let first = total.saturating_sub(REGISTERS.len());
                let mut registers = REGISTERS.into_iter();
                for (parameter, &local) in function.params.iter().enumerate().skip(first) {
                    for byte in 0..usize::from(function.locals[local].size) {
                        abi.arguments
                            .push((parameter, byte, registers.next().unwrap()));
                    }
                }
                // An unpaired trailing byte already passes through A on both
                // sides of the call. Keep it there without breaking any pair
                // loads or stores. Offset zero on the last byte excludes words.
                if let Some((_, 0, reg @ ("e" | "c"))) = abi.arguments.last_mut() {
                    *reg = "a";
                }
            } else if count >= 1 && total > REGISTERS.len() {
                // A large tuple need not force every word through memory.
                // Assign whole objects to aligned register pairs. Retain the
                // accumulator convention for a trailing scalar, and leave the
                // rest in the callee's existing frame. Never split an object
                // between memory and registers.
                let mut pairs = [["l", "h"], ["e", "d"], ["c", "b"]].into_iter();
                let mut byte_arg = None;
                for (parameter, &local) in function.params.iter().enumerate() {
                    match function.locals[local].size {
                        1 => byte_arg = Some(parameter),
                        2 => {
                            if let Some([low, high]) = pairs.next() {
                                abi.arguments
                                    .extend([(parameter, 0, low), (parameter, 1, high)]);
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(parameter) = byte_arg {
                    abi.arguments.push((parameter, 0, "a"));
                }
            } else if let Some(parameter) = function.params.len().checked_sub(1) {
                let size = function.locals[function.params[parameter]].size;
                if matches!(size, 1 | 2) || size == 4 && count >= 1 {
                    let registers = if size == 1 {
                        &["a"][..]
                    } else {
                        &["l", "h", "e", "d"][..usize::from(size)]
                    };
                    abi.arguments.extend(
                        registers
                            .iter()
                            .enumerate()
                            .map(|(byte, &r)| (parameter, byte, r)),
                    );
                }
            }
            abi
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn compile(source: &str) -> Program {
        crate::c99::compile(
            &format!("#include <stdint.h>\n{source}"),
            &[],
            &["root".into()],
            false,
        )
        .unwrap()
    }
    fn entry<'a>(program: &Program, abis: &'a [FunctionAbi], name: &str) -> &'a FunctionAbi {
        &abis[program
            .functions
            .iter()
            .position(|f| f.name == name)
            .unwrap()]
    }

    #[test]
    fn public_and_address_escaped_functions_keep_memory_interface() {
        let mut p = compile(
            "uint32_t f(uint32_t a) { return a; } uint32_t root(uint32_t a) { return f(a); }",
        );
        let a = plan(&p, true);
        assert_eq!(entry(&p, &a, "f").result, Some(4));
        assert_eq!(entry(&p, &a, "root").result, None);
        p.objects.push(Object {
            placement: Default::default(),
            name: "entry_pointer".into(),
            data: vec![0, 0],
            relocations: vec![Relocation {
                offset: 0,
                symbol: "f".into(),
                addend: 0,
            }],
            read_only: true,
            alignment: 1,
        });
        let a = plan(&p, true);
        assert_eq!(entry(&p, &a, "f").result, None);
        assert!(entry(&p, &a, "f").arguments.is_empty());
        p.objects.clear();
        let root = p.functions.iter_mut().find(|f| f.name == "root").unwrap();
        let dst = root.values.len();
        root.values.push(ValueType::WORD);
        root.instructions.insert(
            0,
            Inst::Address {
                dst,
                address: Address::Global("f".into()),
            },
        );
        assert_eq!(entry(&p, &plan(&p, true), "f").result, None);
        assert!(plan(&p, false).iter().all(|a| a.result.is_none()
            && a.arguments.is_empty()
            && a.private_parameters.is_empty()));
    }

    #[test]
    fn volatile_formal_keeps_all_argument_initialization_in_memory() {
        let p=compile("uint8_t f(volatile uint8_t a, uint8_t b) { return (uint8_t)(a+b); } uint8_t root(uint8_t x) { return (uint8_t)(f(x,1)+f(x,2)); }");
        let plans = plan(&p, true);
        let f = entry(&p, &plans, "f");
        assert!(f.arguments.is_empty());
        assert_eq!(f.result, Some(1));
        let function = p.functions.iter().find(|f| f.name == "f").unwrap();
        assert!(!f.private_parameters.contains(&function.params[0]));
    }

    #[test]
    fn ordinary_parameter_reads_are_private_but_pointer_escapes_are_not() {
        let p=compile("uint8_t read(uint8_t *p) { return *p; } uint8_t direct(uint8_t a) { a=(uint8_t)(a+1); return a; } uint8_t escaped(uint8_t a) { return read(&a); } uint8_t root(uint8_t x) { return (uint8_t)(direct(x)+escaped(x)); }");
        let plans = plan(&p, true);
        let direct = p.functions.iter().find(|f| f.name == "direct").unwrap();
        assert!(entry(&p, &plans, "direct")
            .private_parameters
            .contains(&direct.params[0]));
        let escaped = p.functions.iter().find(|f| f.name == "escaped").unwrap();
        assert!(!entry(&p, &plans, "escaped")
            .private_parameters
            .contains(&escaped.params[0]));
    }

    #[test]
    fn unpaired_trailing_byte_uses_a_and_complete_pairs_stay_together() {
        let p = compile(
            "uint8_t three(uint16_t x, uint8_t y) { return x + y; }
             uint8_t five(uint16_t x, uint16_t y, uint8_t z) { return x + y + z; }
             uint8_t two(uint8_t x, uint8_t y) { return x + y; }
             uint8_t word(uint8_t x, uint16_t y) { return x + y; }
             uint8_t root(uint16_t w, uint8_t b) {
                 return three(w,b) + five(w,w,b) + two(b,b) + word(b,w);
             }",
        );
        let plans = plan(&p, true);
        let registers = |name| {
            entry(&p, &plans, name)
                .arguments
                .iter()
                .map(|&(_, _, reg)| reg)
                .collect::<Vec<_>>()
        };
        assert_eq!(registers("three"), ["l", "h", "a"]);
        assert_eq!(registers("five"), ["l", "h", "e", "d", "a"]);
        assert_eq!(registers("two"), ["l", "h"]);
        assert_eq!(registers("word"), ["l", "h", "e"]);
    }

    #[test]
    fn oversized_byte_tuple_uses_the_registers_for_its_suffix() {
        let p = compile(
            "uint8_t f(uint8_t a, uint8_t b, uint8_t c, uint8_t d, uint8_t e,
                       uint8_t f, uint8_t g, uint8_t h, uint8_t i) {
                 if (a) return b + c + d + e;
                 return f + g + h + i;
             }
             uint8_t root(uint8_t x) {
                 return f(x,1,2,3,4,5,6,7,8) + f(0,8,7,6,5,4,3,2,x);
             }",
        );
        let plans = plan(&p, true);
        let f = entry(&p, &plans, "f");
        assert_eq!(
            f.arguments,
            vec![
                (2, 0, "l"),
                (3, 0, "h"),
                (4, 0, "e"),
                (5, 0, "d"),
                (6, 0, "c"),
                (7, 0, "b"),
                (8, 0, "a")
            ]
        );
        assert!(!f.in_registers(0) && !f.in_registers(1));
    }

    #[test]
    fn oversized_tuple_keeps_complete_words_in_pairs_and_the_last_byte_in_a() {
        let p = compile(
            "uint16_t f(uint8_t i, uint16_t a, uint16_t b, uint16_t c, uint16_t d, uint8_t j) {
                return a + b + c + d + i + j;
            }
            uint16_t root(uint16_t n) { return f(1, n, 2, 3, 4, 5) + f(6, 7, 8, 9, n, 10); }",
        );
        let plans = plan(&p, true);
        let f = entry(&p, &plans, "f");
        assert_eq!(
            f.arguments,
            vec![
                (1, 0, "l"),
                (1, 1, "h"),
                (2, 0, "e"),
                (2, 1, "d"),
                (3, 0, "c"),
                (3, 1, "b"),
                (5, 0, "a")
            ]
        );
        assert!(!f.in_registers(0) && !f.in_registers(4));
    }

    #[test]
    fn packed_tuple_registers_are_disjoint_and_follow_little_endian_byte_order() {
        let p=compile("uint32_t f(uint8_t a,uint16_t b,uint32_t c) { return a+b+c; } uint32_t root(uint32_t x) { return f(1,2,x)+f(3,4,x); }");
        let plans = plan(&p, true);
        let f = entry(&p, &plans, "f");
        assert_eq!(
            f.arguments,
            vec![
                (0, 0, "l"),
                (1, 0, "h"),
                (1, 1, "e"),
                (2, 0, "d"),
                (2, 1, "c"),
                (2, 2, "b"),
                (2, 3, "a")
            ]
        );
        assert_eq!(f.argument_registers().len(), 7);
        assert_eq!(
            f.return_registers(),
            ["hl".into(), "de".into()].into_iter().collect()
        );
    }
}
