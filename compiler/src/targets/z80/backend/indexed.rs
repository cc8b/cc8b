//! Keep a captured pointer base in IX for repeated byte-field accesses.
//!
//! Selection is local to one call-free basic block. A base is captured at its
//! original private word load, before that storage can be redefined. Ordinary
//! indirect operations retain their order and exact effective addresses. This
//! module only changes memory operands and adds a flag-neutral IX load; normal
//! register/store DCE decides which old address computations are dead, using
//! the established flag liveness proof. The caller rejects native code growth.
//!
//! The existing frame-isolation/bounded-write proof is required: user stores
//! cannot change the private snapshots whose equalities we track. Explicit
//! writes to private storage invalidate overlapping aliases, including bytes.
use super::*;
#[path = "indexed_flow.rs"]
mod flow;
#[path = "indexed_trials.rs"]
mod trials;

#[derive(Clone, Copy, Debug)]
enum Known {
    Constant(u16),
    Pointer { base: usize, offset: u16 },
}

#[derive(Default)]
struct Base {
    /// Capture at the same point as the original private pointer read.
    origin: usize,
    operand: String,
    accesses: Vec<(usize, usize, i16)>,
}

struct State {
    pairs: [Option<Known>; 3],
    bytes: [Option<u8>; 7],
    memory: BTreeMap<usize, Known>,
    bases: Vec<Base>,
}

type Constants = [Option<u8>; 7];

/// Only register bits flow across CFG edges. Pointer identities and memory
/// equalities remain local to a block. In particular this recovers a dominating
/// D=0 when existing lowering has shortened LD DE,offset to LD E,offset.
fn constant_step(line: &Line, input: Constants, writes: u8) -> Constants {
    let mut output = input;
    let Line::Op(op, args) = line else {
        return output;
    };
    if !tracked(line)
        && indexed_bytes(op, args).is_none()
        && !matches!(
            op.as_str(),
            "call"
                | "jp"
                | "jr"
                | "djnz"
                | "ret"
                | "halt"
                | "ldir"
                | "lddr"
                | "ldi"
                | "ldd"
                | "push"
                | "pop"
        )
    {
        return [None; 7];
    }
    for (id, value) in output.iter_mut().enumerate() {
        if writes & (1 << id) != 0 {
            *value = None;
        }
    }
    if op == "ld" && args.len() == 2 {
        if let Some(id) = reg8(&args[0]) {
            output[id] = reg8(&args[1])
                .and_then(|id| input[id])
                .or_else(|| number(&args[1]).map(|n| n as u8));
        } else if let Some([low, high]) = pair(&args[0]) {
            if let Some(value) = number(&args[1]) {
                let [lo, hi] = value.to_le_bytes();
                output[low] = Some(lo);
                output[high] = Some(hi);
            }
        }
    } else if op == "ex" && args == &["de", "hl"] {
        let [e, d] = pair("de").unwrap();
        let [l, h] = pair("hl").unwrap();
        output[e] = input[l];
        output[d] = input[h];
        output[l] = input[e];
        output[h] = input[d];
    } else if matches!(op.as_str(), "inc" | "dec") && args.len() == 1 {
        if let Some(id) = reg8(&args[0]) {
            output[id] = input[id].map(|value| {
                if op == "inc" {
                    value.wrapping_add(1)
                } else {
                    value.wrapping_sub(1)
                }
            });
        } else if let Some([low, high]) = pair(&args[0]) {
            if let (Some(lo), Some(hi)) = (input[low], input[high]) {
                let value = u16::from_le_bytes([lo, hi]);
                let value = if op == "inc" {
                    value.wrapping_add(1)
                } else {
                    value.wrapping_sub(1)
                };
                let [lo, hi] = value.to_le_bytes();
                output[low] = Some(lo);
                output[high] = Some(hi);
            }
        }
    } else if matches!(op.as_str(), "xor" | "sub") && args == &["a"] {
        output[0] = Some(0);
    }
    output
}

pub(super) fn constant_inputs(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Vec<Constants> {
    let edges = successors(lines);
    let mut predecessors = vec![Vec::new(); lines.len()];
    for (from, next) in edges.iter().enumerate() {
        for &to in next {
            predecessors[to].push(from);
        }
    }
    let labels = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let writes: Vec<_> = lines
        .iter()
        .map(|line| register_effects(line, slots, options, &labels).1)
        .collect();
    // Outer None is unreachable, inner None is an unknown byte. An external
    // unknown state always meets at entry, including a backedge to entry.
    let mut incoming: Vec<Option<Constants>> = vec![None; lines.len()];
    let mut outgoing = incoming.clone();
    for _ in 0..lines.len().saturating_mul(2).saturating_add(8).min(4096) {
        let mut changed = false;
        for (at, line) in lines.iter().enumerate() {
            let mut sources = predecessors[at].iter().filter_map(|&from| outgoing[from]);
            let input = if at == 0 {
                Some([None; 7])
            } else {
                sources.next()
            };
            let input = input.map(|mut result| {
                for source in sources {
                    for id in 0..7 {
                        if result[id] != source[id] {
                            result[id] = None;
                        }
                    }
                }
                result
            });
            let output = input.map(|input| constant_step(line, input, writes[at]));
            changed |= input != incoming[at] || output != outgoing[at];
            incoming[at] = input;
            outgoing[at] = output;
        }
        if !changed {
            return incoming
                .into_iter()
                .map(|state| state.unwrap_or([None; 7]))
                .collect();
        }
    }
    // A bounded analysis never guesses constants when convergence is delayed.
    vec![[None; 7]; lines.len()]
}

fn pair_id(register: &str) -> Option<usize> {
    match register {
        "bc" => Some(0),
        "de" => Some(1),
        "hl" => Some(2),
        _ => None,
    }
}

fn tracked(line: &Line) -> bool {
    let Line::Op(op, args) = line else {
        return true;
    };
    match (op.as_str(), args.as_slice()) {
        ("ld", [dst, src]) => {
            if matches!(dst.as_str(), "i" | "r" | "sp") || matches!(src.as_str(), "i" | "r" | "sp")
            {
                return false;
            }
            reg8(dst).is_some()
                || pair_id(dst).is_some()
                || (memory(dst).is_some()
                    && (reg8(src).is_some()
                        || pair_id(src).is_some()
                        || number(src).is_some_and(|value| value <= 255)))
        }
        ("ex", [left, right]) => left == "de" && right == "hl",
        (
            "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp" | "inc" | "dec" | "rl"
            | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "bit" | "set" | "res" | "cpl" | "daa"
            | "neg" | "rlca" | "rrca" | "rla" | "rra" | "scf" | "ccf" | "nop",
            _,
        ) => true,
        _ => false,
    }
}

impl State {
    fn new(constants: Constants) -> Self {
        let mut result = Self {
            pairs: [None; 3],
            bytes: constants,
            memory: BTreeMap::new(),
            bases: vec![],
        };
        for (id, name) in ["bc", "de", "hl"].into_iter().enumerate() {
            let [low, high] = pair(name).unwrap();
            if let (Some(low), Some(high)) = (constants[low], constants[high]) {
                result.pairs[id] = Some(Known::Constant(u16::from_le_bytes([low, high])));
            }
        }
        result
    }

    fn pair(&self, register: &str) -> Option<Known> {
        self.pairs[pair_id(register)?]
    }

    fn set_pair(&mut self, register: &str, value: Option<Known>) {
        let Some(id) = pair_id(register) else { return };
        self.pairs[id] = value;
        let ids = pair(register).unwrap();
        let bytes = match value {
            Some(Known::Constant(value)) => value.to_le_bytes().map(Some),
            _ => [None; 2],
        };
        for (id, value) in ids.into_iter().zip(bytes) {
            self.bytes[id] = value;
        }
    }

    fn set_byte(&mut self, register: usize, value: Option<u8>) {
        self.bytes[register] = value;
        for (id, name) in ["bc", "de", "hl"].into_iter().enumerate() {
            let [low, high] = pair(name).unwrap();
            if register == low || register == high {
                self.pairs[id] = match (self.bytes[low], self.bytes[high]) {
                    (Some(low), Some(high)) => {
                        Some(Known::Constant(u16::from_le_bytes([low, high])))
                    }
                    _ => None,
                };
            }
        }
    }

    fn private_write(&mut self, start: usize, width: usize, value: Option<Known>) {
        self.memory
            .retain(|&at, _| at + 2 <= start || start + width <= at);
        if width == 2 {
            if let Some(value) = value {
                self.memory.insert(start, value);
            }
        }
    }

    fn numeric_write(&mut self, start: u16, width: usize, value: Option<Known>) {
        let start = usize::from(start);
        if start + width > 65536 {
            self.private_write(start, 65536 - start, None);
            self.private_write(0, start + width - 65536, None);
        } else {
            self.private_write(start, width, value);
        }
    }

    fn private_read(&mut self, at: usize, operand: &str, origin: usize) -> Known {
        if let Some(&value) = self.memory.get(&at) {
            return value;
        }
        let base = self.bases.len();
        self.bases.push(Base {
            origin,
            operand: operand.into(),
            accesses: vec![],
        });
        let value = Known::Pointer { base, offset: 0 };
        self.memory.insert(at, value);
        value
    }

    fn record_access(&mut self, at: usize, op: &str, args: &[String]) {
        let memory_index = match (op, args) {
            ("ld", [dst, src]) if reg8(dst).is_some() && memory(src).is_some() => Some(1),
            ("ld", [dst, src])
                if memory(dst).is_some() && (reg8(src).is_some() || number(src).is_some()) =>
            {
                Some(0)
            }
            ("inc" | "dec", [arg]) if arg == "(hl)" => Some(0),
            ("add" | "adc" | "sbc", [accumulator, arg]) if accumulator == "a" && arg == "(hl)" => {
                Some(1)
            }
            ("sub" | "and" | "or" | "xor" | "cp", [arg]) if arg == "(hl)" => Some(0),
            _ => None,
        };
        let Some(index) = memory_index else { return };
        let Some(register) = memory(&args[index]) else {
            return;
        };
        let Some(Known::Pointer { base, offset }) = self.pair(register) else {
            return;
        };
        let signed = offset as i16;
        if (-128..=127).contains(&signed) {
            self.bases[base].accesses.push((at, index, signed));
        }
    }

    fn step(&mut self, at: usize, line: &Line, slots: &Slots<'_>, writes: u8) {
        let Line::Op(op, args) = line else { return };
        self.record_access(at, op, args);
        if op == "ld" && args.len() == 2 {
            let (dst, src) = (&args[0], &args[1]);
            if pair_id(dst).is_some() {
                let value = if let Some(expression) = memory(src) {
                    slots
                        .address(expression, 2)
                        .filter(|&cell| !slots.pinned(cell, 2))
                        .map(|cell| self.private_read(cell, src, at))
                } else {
                    number(src).map(Known::Constant)
                };
                self.set_pair(dst, value);
                return;
            }
            if let Some(register) = reg8(dst) {
                let value = reg8(src)
                    .and_then(|id| self.bytes[id])
                    .or_else(|| number(src).map(|n| n as u8));
                self.set_byte(register, value);
                return;
            }
            if let Some(expression) = memory(dst) {
                let width = if pair_id(src).is_some() { 2 } else { 1 };
                if let Some(cell) = slots.address(expression, width) {
                    let value = self.pair(src);
                    self.private_write(cell, width, value);
                    // A saved register pair is also a base for accesses made
                    // directly through that pair before the first reload. IX
                    // can take its snapshot immediately after the store.
                    if width == 2 && value.is_none() && !slots.pinned(cell, width) {
                        let base = self.private_read(cell, dst, at + 1);
                        self.set_pair(src, Some(base));
                    }
                } else if let Some(Known::Constant(cell)) = self.pair(expression) {
                    self.numeric_write(cell, width, self.pair(src));
                } else if let Some(cell) = number(expression) {
                    self.numeric_write(cell, width, self.pair(src));
                } else if pair_id(expression).is_none()
                    && !expression.starts_with(|ch: char| ch.is_ascii_alphabetic() || ch == '_')
                {
                    // Numeric expressions with unsupported arithmetic might
                    // spell a private address. Named user-object writes obey
                    // the same retain_private proof as Registers::user_write;
                    // private-symbol expressions are resolved above or pinned
                    // by Slots before this selector can run.
                    self.memory.clear();
                }
                return;
            }
        }
        if matches!(
            op.as_str(),
            "inc" | "dec" | "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "set" | "res"
        ) {
            if let Some(Some(register)) = args.last().map(|arg| memory(arg)) {
                if let Some(Known::Constant(cell)) = self.pair(register) {
                    self.numeric_write(cell, 1, None);
                }
            }
        }
        if op == "add" && args.first().is_some_and(|arg| arg == "hl") && args.len() == 2 {
            let value = match (self.pair("hl"), self.pair(&args[1])) {
                (Some(Known::Constant(a)), Some(Known::Constant(b))) => {
                    Some(Known::Constant(a.wrapping_add(b)))
                }
                (Some(Known::Pointer { base, offset }), Some(Known::Constant(n)))
                | (Some(Known::Constant(n)), Some(Known::Pointer { base, offset })) => {
                    Some(Known::Pointer {
                        base,
                        offset: offset.wrapping_add(n),
                    })
                }
                _ => None,
            };
            self.set_pair("hl", value);
            return;
        }
        if matches!(op.as_str(), "inc" | "dec") && args.len() == 1 && pair_id(&args[0]).is_some() {
            let delta = if op == "inc" { 1 } else { u16::MAX };
            let value = self.pair(&args[0]).map(|value| match value {
                Known::Constant(n) => Known::Constant(n.wrapping_add(delta)),
                Known::Pointer { base, offset } => Known::Pointer {
                    base,
                    offset: offset.wrapping_add(delta),
                },
            });
            self.set_pair(&args[0], value);
            return;
        }
        if op == "ex" && args == &["de", "hl"] {
            let de = self.pair("de");
            let hl = self.pair("hl");
            self.set_pair("de", hl);
            self.set_pair("hl", de);
            return;
        }
        // Use the same byte transfer inside a block as on incoming edges.
        // In particular, a zero produced in A can become the high byte of
        // several field displacements. Update only written registers so an
        // unrelated byte operation cannot destroy a tracked pointer pair.
        let constants = constant_step(line, self.bytes, writes);
        for (register, value) in constants.into_iter().enumerate() {
            if writes & (1 << register) != 0 {
                self.set_byte(register, value);
            }
        }
    }
}

fn analyze_block(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
    labels: &BTreeSet<&str>,
    constants: Constants,
) -> State {
    let mut state = State::new(constants);
    for (at, line) in lines.iter().enumerate() {
        let (_, writes, _) = register_effects(line, slots, options, labels);
        state.step(at, line, slots, writes);
    }
    state
}

fn block(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
    labels: &BTreeSet<&str>,
    constants: Constants,
    min_accesses: usize,
) -> Vec<Line> {
    let state = analyze_block(lines, slots, options, labels, constants);
    let Some(base) = state
        .bases
        .iter()
        .filter(|base| base.accesses.len() >= min_accesses)
        .max_by_key(|base| base.accesses.len())
    else {
        return lines.to_vec();
    };
    rewrite_block(lines, base)
}

fn rewrite_block(lines: &[Line], base: &Base) -> Vec<Line> {
    let replacements: BTreeMap<_, _> = base
        .accesses
        .iter()
        .map(|&(at, operand, offset)| (at, (operand, offset)))
        .collect();
    let mut output = Vec::with_capacity(lines.len() + 1);
    for (at, line) in lines.iter().enumerate() {
        if at == base.origin {
            output.push(Line::Op(
                "ld".into(),
                vec!["ix".into(), base.operand.clone()],
            ));
        }
        let mut line = line.clone();
        if let Some(&(operand, offset)) = replacements.get(&at) {
            let Line::Op(_, args) = &mut line else {
                unreachable!()
            };
            args[operand] = if offset < 0 {
                format!("(ix{offset})")
            } else {
                format!("(ix+{offset})")
            };
        }
        output.push(line);
    }
    output
}

fn boundary(line: &Line) -> bool {
    !tracked(line)
        || matches!(line, Line::Label(_) | Line::IndirectJump(_))
        || matches!(line,
        Line::Op(op, _) if matches!(op.as_str(), "call" | "jp" | "jr" | "djnz" | "ret"
            | "halt" | "ldir" | "lddr" | "ldi" | "ldd" | "push" | "pop"))
}

fn has_indexed(lines: &[Line]) -> bool {
    lines.iter().any(|line| {
        matches!(line,
        Line::Op(_, args) if args.iter().any(|arg| indexed(arg)))
    })
}

pub(super) fn apply_trials(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Vec<Line> {
    trials::apply(lines, slots, options)
}

pub(super) fn apply(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    select(lines, slots, options, 3)
}

fn select(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
    min_accesses: usize,
) -> Vec<Line> {
    if !slots.retain_private || has_indexed(lines) {
        return lines.to_vec();
    }
    let labels: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let mut output = vec![];
    let constants = constant_inputs(lines, slots, options);
    let mut start = 0;
    for (at, line) in lines.iter().enumerate() {
        if boundary(line) {
            output.extend(block(
                &lines[start..at],
                slots,
                options,
                &labels,
                constants.get(start).copied().unwrap_or([None; 7]),
                min_accesses,
            ));
            output.push(line.clone());
            start = at + 1;
        }
    }
    output.extend(block(
        &lines[start..],
        slots,
        options,
        &labels,
        constants.get(start).copied().unwrap_or([None; 7]),
        min_accesses,
    ));
    output
}
