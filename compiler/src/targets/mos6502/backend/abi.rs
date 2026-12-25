//! Internal register results and profitable argument passing. Public
//! roots and address-escaped functions keep the static memory interface.
use super::*;
use crate::machine::StateSet;

/// One calling convention per selected program. The graph already knows
/// which names are private and how many direct calls reach each function.
#[derive(Clone, Copy, Default)]
pub(super) struct Signature {
    pub argument: Option<RegisterArgument>,
    pub result: Option<u16>,
}

impl Signature {
    pub fn return_live(self) -> StateSet {
        StateSet::D
            | match self.result {
                Some(1) => StateSet::A,
                Some(2) => StateSet::A | StateSet::X,
                _ => StateSet::EMPTY,
            }
    }
}

fn scalar_result(function: &Function) -> Option<u16> {
    let width = function.return_type?.size;
    matches!(width, 1 | 2).then_some(width)
}

pub(in crate::targets) fn return_live(program: &Program, function: &Function) -> StateSet {
    let result = scalar_result(function).filter(|_| program.is_private(function));
    Signature {
        result,
        ..Default::default()
    }
    .return_live()
}

pub(super) fn signatures(program: &Program, graph: &CallGraph) -> CallEffects {
    let mut calls = CallEffects::default();
    for (id, f) in program.functions.iter().enumerate() {
        let signature = if graph.private[id] {
            Signature {
                argument: register_argument(f, graph.sites[id]),
                result: scalar_result(f),
            }
        } else {
            Signature::default()
        };
        // Native routines enter in binary mode. Unknown helpers retain
        // the conservative machine input contract.
        let mut inputs = StateSet::D;
        if let Some(argument) = signature.argument {
            for register in [StateSet::A, StateSet::X, StateSet::Y]
                .into_iter()
                .take(argument.count)
            {
                inputs |= register;
            }
        }
        calls.inputs.insert(format!("__eb_fn_{}", f.name), inputs);
        calls.signatures.insert(f.name.clone(), signature);
    }
    calls
}

#[derive(Clone, Copy)]
pub(super) struct RegisterArgument {
    pub first_parameter: usize,
    /// Argument bytes in A, X, Y order; inactive entries are unused.
    pub bytes: [(usize, u16); 3],
    pub count: usize,
}

fn register_argument(function: &Function, sites: CallSites) -> Option<RegisterArgument> {
    let calls = match sites {
        CallSites::Many(calls) => calls,
        // A sole byte or word argument can use the result convention
        // in reverse. Its snapshot then crosses a wrapper without a
        // second argument copy, even when there is just one caller.
        CallSites::One(_) if function.params.len() == 1 => 1,
        _ => return None,
    };
    let parameter = function.params.len().checked_sub(1)?;
    if function.params.iter().any(|&p| function.locals[p].volatile) {
        return None;
    }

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
    // For a wider signature, keep the last scalar in A and take the
    // preceding byte in X. Y remains available for indexed source loads.
    // Use the same reuse threshold as a complete tuple and never split a
    // parameter between a frame and registers.
    if calls >= 4 && total > 3 && parameter > 0 && width == 1 {
        let previous = parameter - 1;
        if function.locals[function.params[previous]].size == 1 {
            return Some(RegisterArgument {
                first_parameter: previous,
                bytes: [(parameter, 0), (previous, 0), (0, 0)],
                count: 2,
            });
        }
    }
    if !matches!(width, 1 | 2) {
        return None;
    }
    // One prologue store replaces each call site's argument stores. Two sites
    // are profitable even for a word constant with identical high/low bytes:
    // that old path needs eight bytes per site, versus four plus six once.
    Some(RegisterArgument {
        first_parameter: parameter,
        bytes: [(parameter, 0), (parameter, 1), (0, 0)],
        count: usize::from(width),
    })
}

struct ArgumentSlot {
    function: usize,
    local: LocalId,
}

/// Keep each argument evaluation at its original position and replace
/// only its private destination.
/// The static call graph places the callee beyond the active frame, but a
/// raw pointer could still observe an early write. Stop at the first read
/// outside a proved object, effect, transfer, or competing call frame.
fn outgoing_slots(
    program: &Program,
    frames: &[Frame],
    graph: &CallGraph,
    id: usize,
) -> BTreeMap<ValueId, ArgumentSlot> {
    let (f, frame) = (&program.functions[id], &frames[id]);
    let mut slots = BTreeMap::new();
    if (!frame.isolated && frame.bounded_accesses.is_empty())
        || !storage::deferred_reads_in_bounds(f, program, frame)
    {
        return slots;
    }
    let single = crate::c99::verify::single_use_values(f);
    for (at, inst) in f.instructions.iter().enumerate() {
        let Inst::Call { function, args, .. } = inst else {
            continue;
        };
        let Some(child) = program.functions.iter().position(|g| &g.name == function) else {
            continue;
        };
        let callee = &program.functions[child];
        let target = &frames[child];
        if args.len() != callee.params.len()
            || !graph.private[child]
            || target.base < frame.base + frame.size
            || callee.params.iter().any(|&p| callee.locals[p].volatile)
        {
            continue;
        }
        let count =
            register_argument(callee, graph.sites[child]).map_or(args.len(), |a| a.first_parameter);
        if count == 0 {
            continue;
        }
        for inst in f.instructions[..at].iter().rev() {
            if destination(inst).is_some_and(|v| frame.known[v].is_some()) {
                continue;
            }
            let dst = match *inst {
                // Absolute indexed selection has already checked the full
                // width of every descendant against its allocated object.
                Inst::Load {
                    dst,
                    address,
                    volatile: false,
                } if frame.bounded_accesses.contains(&address)
                    || matches!(frame.known[address], Some(Known::Indexed(..))) =>
                {
                    dst
                }
                // Refine is a range fact. A checked contract has its own
                // Guard instruction, which still stops this scan.
                Inst::Refine { .. } => continue,
                // These operations use only captured operands and emit no
                // helper calls. Any deferred reads must also be disjoint
                // from the callee's frame while we assemble its arguments.
                Inst::Binary {
                    dst,
                    op: Binary::Add | Binary::Sub | Binary::And | Binary::Or | Binary::Xor,
                    ..
                }
                | Inst::Cast {
                    dst,
                    boolean: false,
                    ..
                } if frame.isolated => dst,
                _ => break,
            };
            let Some(i) = args[..count].iter().position(|&arg| arg == dst) else {
                continue;
            };
            let local = callee.params[i];
            let size = callee.locals[local].size;
            if single[dst] && size == f.values[dst].size && (1..=4).contains(&size) {
                slots.insert(
                    dst,
                    ArgumentSlot {
                        function: child,
                        local,
                    },
                );
            }
        }
    }
    slots
}

/// Captured values have no storage in the caller. Recolor affected frames
/// before resolving the callee locations, since any ancestor can shrink.
pub(super) fn place_arguments(
    program: &Program,
    frames: &mut [Frame],
    graph: &CallGraph,
    packing: frame_slots::Packing,
) -> Result<(), String> {
    let plans: Vec<_> = (0..frames.len())
        .map(|id| outgoing_slots(program, frames, graph, id))
        .collect();
    let mut recolored = false;
    for (id, plan) in plans.iter().enumerate() {
        let frame = &mut frames[id];
        if plan.is_empty() && frame.copies.is_empty() {
            continue;
        }
        let function = &program.functions[id];
        // A coalesced snapshot has one definition, one use and no
        // address. Giving it a slot also excludes all scalar lifetimes
        // sharing its bytes from private-register forwarding.
        let snapshots: BTreeSet<_> = frame
            .copies
            .keys()
            .filter_map(|&at| destination(&function.instructions[at]))
            .collect();
        allocate_storage(function, frame, |v| {
            plan.contains_key(&v) || snapshots.contains(&v)
        })?;
        recolored = true;
    }
    if recolored {
        layout_frames(graph, frames)?;
    }
    packing.apply(program, graph, frames)?;
    for (id, plan) in plans.into_iter().enumerate() {
        for (v, slot) in plan {
            let target = &frames[slot.function];
            let offset = target.base + target.locals[slot.local];
            frames[id].outgoing.insert(v, offset);
        }
        // A late argument copy still names the callee's slot. Bind these
        // even when no expression could be captured early.
        frames[id].callee_slots = graph.edges[id]
            .iter()
            .flat_map(|&child| symbols::named_slots(&program.functions[child], &frames[child]))
            .collect();
    }
    Ok(())
}

impl Emitter<'_> {
    pub(super) fn receive_register_argument(&mut self) {
        if let Some(argument) = self.calls.signatures[&self.function.name].argument {
            for (register, &(parameter, byte)) in
                argument.bytes[..argument.count].iter().enumerate()
            {
                let name = local_symbol(self.function, self.function.params[parameter]);
                self.line(["sta", "stx", "sty"][register], format!("{name}+{byte}"));
            }
        }
    }

    /// Adjacent single-use scalar argument. All bytes go to the callee
    /// in address order and there are no intervening argument stores.
    pub(super) fn load_register_argument(
        &mut self,
        position: usize,
        dst: ValueId,
        address: ValueId,
        uses: &[usize],
    ) -> bool {
        let Some(Inst::Call { function, args, .. }) = self.function.instructions.get(position + 1)
        else {
            return false;
        };
        if args.as_slice() != [dst] || uses[dst] != 1 {
            return false;
        }
        let Some(arg) = self.calls.signatures[function].argument else {
            return false;
        };
        let Some(source) = self.direct_address(address) else {
            return false;
        };
        if arg.count != usize::from(self.ty(dst).size)
            || !matches!(&arg.bytes[..arg.count], [(0, 0)] | [(0, 0), (0, 1)])
        {
            return false;
        }
        self.line("lda", Self::direct_byte(&source, 0));
        if arg.count == 2 {
            self.line("ldx", Self::direct_byte(&source, 1));
        }
        true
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
        let Some(width) = self.register_result() else {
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

    /// Both bytes are already captured when the callee returns. A single
    /// adjacent direct store can consume A/X without a caller spill. This
    /// retains low-to-high byte order even for volatile, overlapping or
    /// wrapping destinations. Return whether the store was consumed.
    pub(super) fn capture_register_result(
        &mut self,
        value: ValueId,
        width: u16,
        position: usize,
        uses: &[usize],
    ) -> bool {
        let output = match self.function.instructions.get(position + 1) {
            Some(Inst::Store { address, src, .. })
                if *src == value && uses[value] == 1 && self.ty(value).size == width =>
            {
                self.direct_address(*address)
            }
            _ => None,
        };
        for (byte, op) in ["sta", "stx"]
            .into_iter()
            .take(usize::from(width))
            .enumerate()
        {
            let operand = match &output {
                Some(address) => Self::direct_byte(address, byte),
                None => self.slot(value, byte),
            };
            self.line(op, operand);
        }
        output.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOURCE: &str = include_str!("../../../../tests/fixtures/argument_loads.c");

    #[test]
    fn register_suffix_respects_visibility_widths_and_call_count() {
        let source = include_str!("../../../../tests/fixtures/argument_tail.c");
        let inputs = |source: &str, roots: &[&str]| {
            let roots: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
            let p = crate::c99::compile(source, &[], &roots, false).unwrap();
            let calls = signatures(&p, &call_graph(&p).unwrap());
            let suffix = calls.signatures["mix"]
                .argument
                .map(|arg| (arg.first_parameter, arg.bytes[..arg.count].to_vec()));
            (suffix, calls.inputs["__eb_fn_mix"])
        };
        let entry = &["entry"];
        let ax = StateSet::A | StateSet::X | StateSet::D;
        let single = "#include <cc8b.h>\n\
                      uint16_t mix(uint16_t x) { return x+1u; }\n\
                      uint16_t entry(uint16_t x) { return mix(x); }";
        assert_eq!(inputs(single, entry), (Some((0, vec![(0, 0), (0, 1)])), ax));
        assert_eq!(inputs(single, &["entry", "mix"]), (None, StateSet::D));
        let byte = single.replace("uint16_t", "uint8_t");
        assert_eq!(
            inputs(&byte, entry),
            (Some((0, vec![(0, 0)])), StateSet::A | StateSet::D)
        );
        let two = single
            .replace("mix(uint16_t x)", "mix(uint16_t x, uint8_t y)")
            .replace("mix(x)", "mix(x, 1u)");
        assert_eq!(inputs(&two, entry), (None, StateSet::D));
        assert_eq!(inputs(source, entry), (Some((1, vec![(2, 0), (1, 0)])), ax));
        assert_eq!(inputs(source, &["entry", "mix"]), (None, StateSet::D));
        let volatile = source.replace("uint8_t left", "volatile uint8_t left");
        assert_eq!(inputs(&volatile, entry), (None, StateSet::D));

        // Never split a word between the frame and registers. Three sites
        // also keep the single-parameter convention even for byte arguments.
        let wide_left = source.replace("uint8_t left", "uint16_t left");
        let three = source.replace("mix(0x89cdu, a, b)", "b");
        for s in [&wide_left, &three] {
            assert_eq!(
                inputs(s, entry),
                (Some((2, vec![(2, 0)])), StateSet::A | StateSet::D)
            );
        }
        let wide_right = source.replace("uint8_t right", "uint16_t right");
        assert_eq!(
            inputs(&wide_right, entry),
            (Some((2, vec![(2, 0), (2, 1)])), ax)
        );
    }

    #[test]
    fn sibling_arguments_keep_their_own_extents_without_early_capture() {
        use super::super::register_alloc::{Facts, Location};

        let source = r#"
            #include <stdint.h>
            uint8_t narrow(uint8_t x) { return x + 1; }
            uint16_t wide(uint16_t x) { return x + 1; }
            uint16_t entry(uint8_t x) { return narrow(x) + wide(x); }
        "#;
        let roots = [
            "entry".to_string(),
            "narrow".to_string(),
            "wide".to_string(),
        ];
        let p = crate::c99::compile(source, &[], &roots, false).unwrap();
        let mut frames = super::super::frames(&p).unwrap();
        place_arguments(
            &p,
            &mut frames,
            &call_graph(&p).unwrap(),
            frame_slots::Packing::Compact,
        )
        .unwrap();
        let id = p.functions.iter().position(|f| f.name == "entry").unwrap();
        let frame = &frames[id];
        assert!(frame.outgoing.is_empty());
        let facts = Facts::new(&p, &p.functions[id], frame);
        let base = frame.callee_slots["narrow__arg0"].0;
        assert!(base >= frame.base + frame.size);
        assert_eq!(
            facts.location("narrow__arg0", true),
            Some(Location::Frame(base))
        );
        assert_eq!(
            facts.location("wide__arg0+1", true),
            Some(Location::Frame(base + 1))
        );
        assert_eq!(facts.location("narrow__arg0+1", true), None);
        assert_eq!(facts.location("wide__arg0+2", true), None);
        assert_eq!(facts.location("narrow__result+1", false), None);
        assert_eq!(facts.location("other__arg0", false), None);
    }

    fn captures(source: &str, roots: &[&str], change: impl FnOnce(&mut Function)) -> usize {
        let names: Vec<_> = roots.iter().map(|s| s.to_string()).collect();
        let mut program = crate::c99::compile(source, &[], &names, true).unwrap();
        let id = program
            .functions
            .iter()
            .position(|f| f.name == "sample")
            .unwrap();
        change(&mut program.functions[id]);
        let mut frames = super::super::frames(&program).unwrap();
        let graph = call_graph(&program).unwrap();
        let windows = global_writes::ProgramBounds::analyze(&program, &mut ProofCache::default());
        windows.mark_frames(&program, &graph, &mut frames);
        let bounds = global_writes::bounded_accesses(
            &program,
            &frames,
            &global_writes::AccessBounds {
                program: &windows,
                advances: &Default::default(),
            },
        );
        frames[id].bounded_accesses.clone_from(&bounds[id]);
        place_arguments(&program, &mut frames, &graph, frame_slots::Packing::Compact).unwrap();
        let caller = &frames[id];
        for (&value, &address) in &caller.outgoing {
            assert!(caller.values[value].is_none());
            assert!(address >= caller.base + caller.size);
        }
        caller.outgoing.len()
    }

    #[test]
    fn computed_arguments_require_disjoint_storage() {
        let source = include_str!("../../../../tests/fixtures/argument_expressions.c");
        let placed = |s: &str| captures(s, &["sample"], |_| {});
        assert_eq!(placed(source), 4);
        assert_eq!(captures(source, &["sample", "blend"], |_| {}), 0);
        // A read in the callee can observe a frame slot through an
        // unbounded pointer, even if none of its stores are indirect.
        let raw = source.replace("p[4]", "*(const uint8_t *)0x4000u");
        assert_eq!(placed(&raw), 0);
    }

    #[test]
    fn early_argument_stores_require_bounded_reads_and_private_parameters() {
        let ordinary = |source: &str| captures(source, &["entry"], |_| {});
        assert_eq!(ordinary(SOURCE), 4);
        for root in ["sample", "blend"] {
            assert_eq!(captures(SOURCE, &["entry", root], |_| {}), 0);
        }
        // The raw load can remain deferred until the call, even if the
        // other four reads all have proved global bounds.
        for raw in ["*(const uint8_t *)0x4000u", "rows[513]"] {
            let source = SOURCE.replace("blend(tag,", &format!("blend({raw},"));
            assert_eq!(ordinary(&source), 0, "{raw}");
        }
        let volatile = SOURCE.replace("p[6]", "*(const volatile uint8_t *)(p + 6)");
        assert_eq!(ordinary(&volatile), 0);
    }

    #[test]
    fn captures_stop_at_calls_and_exclude_register_arguments() {
        for (before, expected) in [(true, 0), (false, 3)] {
            let count = captures(SOURCE, &["entry"], |f| {
                let at = f
                    .instructions
                    .iter()
                    .position(|inst| matches!(inst, Inst::Call { .. }))
                    .unwrap();
                // Give the second site independent operands. It selects the
                // register ABI for the last byte at both sites, and consumes
                // the same frame if it intervenes between loads and their use.
                let mut extra = f.instructions[at].clone();
                let Inst::Call { dst, args, .. } = &mut extra else {
                    unreachable!()
                };
                *dst = None;
                let tag = args[0];
                args.fill(tag);
                f.instructions
                    .insert(if before { at } else { at + 1 }, extra);
            });
            assert_eq!(count, expected, "intervening call = {before}");
        }
    }

    #[test]
    fn shared_arguments_keep_their_caller_storage() {
        assert_eq!(
            captures(SOURCE, &["entry"], |f| {
                for inst in &mut f.instructions {
                    if let Inst::Call { args, .. } = inst {
                        args[1] = args[2];
                    }
                }
            }),
            2
        );
    }
}
