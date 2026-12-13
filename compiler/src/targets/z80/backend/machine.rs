//! Local Z80 value numbering and control-flow-aware snapshot elimination.
//!
//! Only the explicit private-value map identifies compiler-owned memory. Every
//! byte is keyed by its physical slot, so differently named overlaid values and
//! overlapping byte/word accesses cannot create false independence. User memory
//! accesses are never removed. Addresses taken by bulk instructions are pinned.
use std::collections::{BTreeMap, BTreeSet};
#[path = "compact.rs"]
mod compact;
#[path = "flags.rs"]
mod flags;
#[path = "immediates.rs"]
mod immediates;
#[path = "indexed.rs"]
mod indexed;
#[path = "local_spills.rs"]
mod local_spills;
#[path = "promote.rs"]
mod promote;
#[path = "select.rs"]
mod select;
#[path = "stack_spills.rs"]
pub(super) mod stack_spills;
#[path = "timing.rs"]
pub(super) mod timing;
#[path = "update.rs"]
mod update;
#[path = "webs.rs"]
mod webs;
#[path = "word_promote.rs"]
mod word_promote;

/// Registers read by a known direct callee. The native ABI currently permits
/// every call to clobber all general registers; unknown callees read all of them.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct CallAbi {
    pub argument_registers: BTreeSet<String>,
}
#[derive(Clone, Default, PartialEq, Eq, Hash)]
pub(super) struct MachineOptions {
    pub cfg_registers: bool,
    /// Private ABI and nonescaping local addresses, even in a function with
    /// an unbounded write elsewhere. Such writes still block live snapshots.
    pub private_frame: bool,
    /// Materialized RAM and ROM objects are separate from the static frame.
    pub global_sizes: std::sync::Arc<BTreeMap<String, usize>>,
    /// Additional instruction selection. Kept separate so the established
    /// register/dataflow pass remains a reproducible comparison baseline.
    pub instruction_combine: bool,
    pub address_retention: bool,
    pub memory_updates: bool,
    pub branch_fusion: bool,
    pub spill_promotion: bool,
    pub spill_webs: bool,
    pub indexed_addressing: bool,
    pub indexed_trials: bool,
    pub word_promotion: bool,
    pub flag_reuse: bool,
    /// Stronger whole-function proof including every write and callee.
    pub isolated_frame: bool,
    pub return_registers: BTreeSet<String>,
    pub calls: BTreeMap<String, CallAbi>,
    /// Untouched physical registers of already selected direct callees.
    /// No entry implies the full caller-clobbered ABI.
    pub call_preserved: BTreeMap<String, BTreeSet<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    Label(String),
    Op(String, Vec<String>),
    Other(String),
    IndirectJump(Vec<String>),
}
impl Line {
    pub(super) fn parse(text: &str) -> Self {
        if let Some((code, comment)) = text.split_once(';') {
            if code.trim().eq_ignore_ascii_case("jp (hl)") {
                if let Some(targets) = comment.trim().strip_prefix("cc8b targets: ") {
                    return Self::IndirectJump(
                        targets
                            .split(',')
                            .map(str::trim)
                            .map(str::to_owned)
                            .collect(),
                    );
                }
            }
        }
        let code = text.split(';').next().unwrap_or("").trim();
        if code.is_empty() {
            return Self::Other(text.into());
        }
        if let Some(label) = code.strip_suffix(':') {
            return Self::Label(label.to_owned());
        }
        let (op, args) = code.split_once(char::is_whitespace).unwrap_or((code, ""));
        Self::Op(
            op.to_ascii_lowercase(),
            args.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect(),
        )
    }
    fn text(&self) -> String {
        match self {
            Self::Label(label) => format!("{label}:"),
            Self::Op(op, args) if args.is_empty() => format!("    {op}"),
            Self::Op(op, args) => format!("    {op} {}", args.join(",")),
            Self::Other(text) => text.clone(),
            Self::IndirectJump(targets) => {
                format!("    jp (hl) ; cc8b targets: {}", targets.join(","))
            }
        }
    }
}

fn memory(operand: &str) -> Option<&str> {
    operand.strip_prefix('(')?.strip_suffix(')')
}
fn indexed(operand: &str) -> bool {
    matches!(operand, "ix" | "iy" | "ixh" | "ixl" | "iyh" | "iyl")
        || memory(operand).is_some_and(|address| {
            matches!(address, "ix" | "iy")
                || ["ix+", "ix-", "iy+", "iy-"]
                    .iter()
                    .any(|prefix| address.starts_with(prefix))
        })
}

/// Only documented IX displacement forms selected by this backend are modeled.
/// IY and index-register halves remain conservative unknown instructions.
fn indexed_address(operand: &str) -> Option<i8> {
    let address = memory(operand)?.strip_prefix("ix")?;
    let offset = if address.is_empty() {
        0
    } else {
        if !address.starts_with(['+', '-']) {
            return None;
        }
        address.parse::<i16>().ok()?
    };
    i8::try_from(offset).ok()
}

fn indexed_bytes(op: &str, args: &[String]) -> Option<usize> {
    match (op, args) {
        ("ld", [dst, src]) if dst == "ix" => {
            let address = memory(src).unwrap_or(src);
            (!indexed(src) && register_mask(address) == 0 && address != "sp").then_some(4)
        }
        ("ld", [dst, src]) if reg8(dst).is_some() && indexed_address(src).is_some() => Some(3),
        ("ld", [dst, src]) if indexed_address(dst).is_some() && reg8(src).is_some() => Some(3),
        ("ld", [dst, src])
            if indexed_address(dst).is_some() && number(src).is_some_and(|n| n <= 255) =>
        {
            Some(4)
        }
        ("inc" | "dec", [operand]) if indexed_address(operand).is_some() => Some(3),
        ("add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp", operands)
            if (operands.len() == 1 || operands.len() == 2 && operands[0] == "a")
                && operands
                    .last()
                    .is_some_and(|operand| indexed_address(operand).is_some()) =>
        {
            Some(3)
        }
        _ => None,
    }
}
fn reg8(name: &str) -> Option<usize> {
    ["a", "b", "c", "d", "e", "h", "l"]
        .iter()
        .position(|&r| r == name)
}
fn reg_name(id: usize) -> &'static str {
    ["a", "b", "c", "d", "e", "h", "l"][id]
}
/// The low byte precedes the high byte, matching memory order.
fn pair(name: &str) -> Option<[usize; 2]> {
    match name {
        "bc" => Some([2, 1]),
        "de" => Some([4, 3]),
        "hl" => Some([6, 5]),
        _ => None,
    }
}
fn number(text: &str) -> Option<u16> {
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix('$')) {
        u16::from_str_radix(hex, 16).ok()
    } else {
        text.parse::<i64>().ok().map(|v| v as u16)
    }
}

struct Slots<'a> {
    values: &'a BTreeMap<String, (usize, usize)>,
    pinned: BTreeSet<usize>,
    first: usize,
    words: usize,
    cells: Vec<usize>,
    address_retention: bool,
    retain_private: bool,
    global_sizes: Option<std::sync::Arc<BTreeMap<String, usize>>>,
}
impl<'a> Slots<'a> {
    fn new(
        values: &'a BTreeMap<String, (usize, usize)>,
        pinned: &BTreeSet<String>,
        lines: &[Line],
    ) -> Self {
        let first = values.values().map(|&(at, _)| at).min().unwrap_or(0);
        let end = values
            .values()
            .map(|&(at, size)| at + size)
            .max()
            .unwrap_or(first);
        let mut result = Self {
            values,
            pinned: BTreeSet::new(),
            first,
            words: (end - first).div_ceil(64),
            cells: values
                .values()
                .flat_map(|&(at, size)| at..at + size)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            address_retention: false,
            retain_private: false,
            global_sizes: None,
        };
        for name in pinned {
            result.pin(name);
        }
        // A bulk copy/rotate takes a temporary address in a register. Keep its
        // stores even though subsequent (HL)/(DE) accesses lack the symbol.
        for line in lines {
            if let Line::Op(op, args) = line {
                for (index, arg) in args.iter().enumerate() {
                    let other = if index == 0 {
                        args.get(1)
                    } else {
                        args.first()
                    };
                    let width = other.map_or(0, |other| {
                        if reg8(other).is_some() {
                            1
                        } else if pair(other).is_some() || other == "ix" {
                            2
                        } else {
                            0
                        }
                    });
                    // An absolute user address can name the same bytes as
                    // a symbolic slot, including one byte of a word access.
                    // Pin these before dead-store removal or spill selection.
                    if let Some(base) = memory(arg).and_then(number) {
                        for offset in 0..width.max(1) {
                            let byte = usize::from(base.wrapping_add(offset as u16));
                            if result.cells.binary_search(&byte).is_ok() {
                                result.pinned.insert(byte);
                            }
                        }
                    }
                    let direct_private = op == "ld"
                        && width != 0
                        && memory(arg)
                            .and_then(|address| result.address(address, width))
                            .is_some();
                    // An expression outside the supported symbol+offset form
                    // may still read this object's storage. Pin its symbols;
                    // never mistake an unrecognized read for an absent read.
                    if !direct_private {
                        for token in arg.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
                        {
                            result.pin(token);
                        }
                    }
                }
            }
        }
        result
    }
    fn with_options(
        values: &'a BTreeMap<String, (usize, usize)>,
        pinned: &BTreeSet<String>,
        lines: &[Line],
        options: &MachineOptions,
    ) -> Self {
        let mut slots = Self::new(values, pinned, lines);
        slots.address_retention = options.address_retention;
        if options.address_retention {
            slots.global_sizes = Some(options.global_sizes.clone());
        }
        slots.retain_private =
            options.address_retention && options.isolated_frame && slots.pinned.is_empty();
        slots
    }
    /// Exact symbolic direct references cannot touch any frame byte if the
    /// complete access stays within the declared global object's extent.
    fn global_access(&self, line: &Line) -> bool {
        let Some(sizes) = &self.global_sizes else {
            return false;
        };
        let Line::Op(op, args) = line else {
            return false;
        };
        if op != "ld" || args.len() != 2 {
            return false;
        }
        let write = memory(&args[0]).is_some();
        let Some(address) = memory(&args[usize::from(!write)]) else {
            return false;
        };
        if !address.starts_with("__eb_obj_") {
            return false;
        }
        let Some(KnownWord::Address(name, offset)) = KnownWord::parse(address) else {
            return false;
        };
        let reg = &args[usize::from(write)];
        let width = if reg == "a" {
            1
        } else if pair(reg).is_some() || reg == "ix" {
            2
        } else {
            return false;
        };
        sizes
            .get(&name)
            .is_some_and(|&size| usize::from(offset) + width <= size)
    }
    // Where a complete-function proof failed, do not carry a register web
    // across any access that can reach the private frame. Branches themselves
    // are transparent; the caller checks every reachable path with liveness.
    fn web_barrier(&self, line: &Line) -> bool {
        if self.retain_private || slot_access(line, self).is_some() || self.global_access(line) {
            return false;
        }
        match line {
            Line::Label(_) | Line::IndirectJump(_) => false,
            Line::Other(s) => !s.trim().is_empty(),
            Line::Op(op, _) if matches!(op.as_str(), "jr" | "jp" | "djnz" | "ret") => false,
            Line::Op(_, args) => {
                !local_spills::transparent(line) || args.iter().any(|arg| memory(arg).is_some())
            }
        }
    }
    fn pin(&mut self, name: &str) {
        if let Some(&(at, size)) = self.values.get(name) {
            self.pinned.extend(at..at + size);
        }
    }
    fn address(&self, expression: &str, width: usize) -> Option<usize> {
        let end = expression.find(['+', '-']).unwrap_or(expression.len());
        let (name, tail) = expression.split_at(end);
        let &(base, size) = self.values.get(name)?;
        let mut offset = 0i64;
        let mut rest = tail;
        while !rest.is_empty() {
            let sign = if rest.starts_with('+') {
                1
            } else if rest.starts_with('-') {
                -1
            } else {
                return None;
            };
            rest = &rest[1..];
            let next = rest.find(['+', '-']).unwrap_or(rest.len());
            offset += sign * i64::from(number(&rest[..next])?);
            rest = &rest[next..];
        }
        let offset = usize::try_from(offset).ok()?;
        (offset.checked_add(width)? <= size).then_some(base + offset)
    }
    fn pinned(&self, at: usize, width: usize) -> bool {
        (at..at + width).any(|byte| self.pinned.contains(&byte))
    }
    fn bits(&self) -> Vec<u64> {
        vec![0; self.words]
    }
    fn mark(&self, bits: &mut [u64], at: usize, width: usize) {
        for byte in at..at + width {
            let bit = byte - self.first;
            bits[bit / 64] |= 1 << (bit % 64);
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Value {
    Byte(u8),
    Expression(String, u8),
    Fresh(u64),
}
struct Registers {
    next: u64,
    bytes: [Value; 7],
    memory: BTreeMap<usize, Value>,
    partial_pairs: bool,
    address_retention: bool,
    // A block-local relation between immutable byte-value pairs and modular
    // word offsets. It is deliberately absent from Facts: labels/joins cannot
    // mistake a previous loop iteration's changing pointer for a stable base.
    addresses: BTreeMap<[Value; 2], (u64, u16)>,
}
impl Registers {
    fn new() -> Self {
        Self {
            next: 7,
            bytes: std::array::from_fn(|i| Value::Fresh(i as u64)),
            memory: BTreeMap::new(),
            partial_pairs: false,
            address_retention: false,
            addresses: BTreeMap::new(),
        }
    }
    fn fresh(&mut self) -> Value {
        self.next += 1;
        Value::Fresh(self.next)
    }
    fn reset(&mut self) {
        for i in 0..7 {
            self.bytes[i] = self.fresh();
        }
        self.memory.clear();
        self.addresses.clear();
    }
    fn pair_values(&self, name: &str) -> [Value; 2] {
        pair(name).unwrap().map(|id| self.bytes[id].clone())
    }
    fn advance_pair(&mut self, name: &str, delta: u16) {
        if delta == 0 {
            return;
        }
        let old = self.pair_values(name);
        let (base, offset) = if let Some(&address) = self.addresses.get(&old) {
            address
        } else {
            self.next += 1;
            let address = (self.next, 0);
            self.addresses.insert(old, address);
            address
        };
        let target = (base, offset.wrapping_add(delta));
        let values = self
            .addresses
            .iter()
            .find_map(|(values, &address)| (address == target).then(|| values.clone()))
            .unwrap_or_else(|| [self.fresh(), self.fresh()]);
        self.addresses.insert(values.clone(), target);
        for (id, value) in pair(name).unwrap().into_iter().zip(values) {
            self.bytes[id] = value;
        }
    }
    fn relative_pair_moves(&self, name: &str, desired: &[Value]) -> Option<Vec<Line>> {
        if !self.address_retention || desired.len() != 2 {
            return None;
        }
        let current = self.addresses.get(&self.pair_values(name))?;
        let wanted = self
            .addresses
            .get(&[desired[0].clone(), desired[1].clone()])?;
        if current.0 != wanted.0 {
            return None;
        }
        let delta = wanted.1.wrapping_sub(current.1) as i16;
        // Pair INC/DEC preserves every flag. Never emit a long adjustment
        // sequence: a normal word load costs at most four instruction bytes.
        (delta.unsigned_abs() <= 4).then(|| {
            (0..delta.unsigned_abs())
                .map(|_| {
                    Line::Op(
                        if delta < 0 { "dec" } else { "inc" }.into(),
                        vec![name.into()],
                    )
                })
                .collect()
        })
    }
    fn user_write(&mut self, slots: &Slots<'_>) {
        if !slots.retain_private {
            self.memory.clear();
        }
    }
    fn write_reg(&mut self, name: &str) {
        if let Some(i) = reg8(name) {
            self.bytes[i] = self.fresh();
        } else if let Some(ids) = pair(name) {
            for i in ids {
                self.bytes[i] = self.fresh();
            }
        } else {
            self.reset();
        }
    }
    fn read_memory(&mut self, at: usize) -> Value {
        if let Some(value) = self.memory.get(&at) {
            return value.clone();
        }
        let value = self.fresh();
        self.memory.insert(at, value.clone());
        value
    }
    fn immediate(text: &str, byte: u8) -> Value {
        number(text).map_or_else(
            || Value::Expression(text.into(), byte),
            |n| Value::Byte((n >> (8 * byte)) as u8),
        )
    }
    /// Try both byte orders, simulating every move before selecting it. This
    /// permits partial pair reuse without destroying a still-needed source;
    /// an unresolvable register swap retains the original memory load.
    fn pair_moves(&self, dst: &str, ids: &[usize], desired: &[Value]) -> Option<Vec<Line>> {
        let mut candidates = Vec::new();
        for order in [[0, 1], [1, 0]] {
            let mut state = self.bytes.clone();
            let mut code = Vec::new();
            let mut cost = 0;
            let mut valid = true;
            for index in order {
                let to = ids[index];
                let value = &desired[index];
                if &state[to] == value {
                    continue;
                }
                let source = if let Some(from) = state.iter().position(|known| known == value) {
                    cost += 1;
                    reg_name(from).to_owned()
                } else if let Value::Byte(byte) = value {
                    cost += 2;
                    byte.to_string()
                } else {
                    valid = false;
                    break;
                };
                code.push(Line::Op("ld".into(), vec![reg_name(to).into(), source]));
                state[to] = value.clone();
            }
            if valid {
                candidates.push((cost, code));
            }
        }
        let immediate = match (&desired[0], &desired[1]) {
            (Value::Byte(low), Value::Byte(high)) => {
                Some(u16::from_le_bytes([*low, *high]).to_string())
            }
            (Value::Expression(low, 0), Value::Expression(high, 1)) if low == high => {
                Some(low.clone())
            }
            _ => None,
        };
        if let Some(immediate) = immediate {
            candidates.push((3, vec![Line::Op("ld".into(), vec![dst.into(), immediate])]));
        }
        if let Some(code) = self.relative_pair_moves(dst, desired) {
            candidates.push((code.len(), code));
        }
        candidates
            .into_iter()
            .min_by_key(|(cost, _)| *cost)
            .map(|(_, code)| code)
    }
    /// Every replacement is a flag-neutral register move and costs no more
    /// bytes than the original load. Equal-size replacements can erase spills.
    fn load(&mut self, dst: &str, desired: Vec<Value>, original: &Line, output: &mut Vec<Line>) {
        let ids = reg8(dst)
            .map(|r| vec![r])
            .or_else(|| pair(dst).map(Vec::from))
            .unwrap();
        if ids.iter().zip(&desired).all(|(&r, v)| &self.bytes[r] == v) {
            return;
        }
        if ids.len() == 1 {
            if let Some(src) = self.bytes.iter().position(|v| v == &desired[0]) {
                output.push(Line::Op(
                    "ld".into(),
                    vec![dst.into(), reg_name(src).into()],
                ));
            } else {
                output.push(original.clone());
            }
        } else if let Some(moves) = self
            .partial_pairs
            .then(|| self.pair_moves(dst, &ids, &desired))
            .flatten()
            .filter(|moves| {
                moves.iter().filter_map(bytes).sum::<usize>() <= bytes(original).unwrap_or(0)
            })
        {
            output.extend(moves);
        } else if let Some(other) = ["bc", "de", "hl"].into_iter().find(|&name| {
            name != dst
                && pair(name)
                    .unwrap()
                    .iter()
                    .zip(&desired)
                    .all(|(&r, v)| &self.bytes[r] == v)
        }) {
            for (&to, from) in ids.iter().zip(pair(other).unwrap()) {
                output.push(Line::Op(
                    "ld".into(),
                    vec![reg_name(to).into(), reg_name(from).into()],
                ));
            }
        } else {
            output.push(original.clone());
        }
        for (&id, value) in ids.iter().zip(desired) {
            self.bytes[id] = value;
        }
    }
}

fn forward(lines: &[Line], slots: &Slots<'_>) -> Vec<Line> {
    let mut state = Registers::new();
    state.address_retention = slots.address_retention;
    state.partial_pairs = slots.address_retention;
    forward_state(lines, slots, &mut state, false)
}

/// Address reloads can become DEC HL followed by an existing INC HL run.
/// Pair steps touch no flags or memory, so contiguous inverse steps cancel.
fn fold_pair_steps(lines: &[Line]) -> Vec<Line> {
    let mut output = Vec::with_capacity(lines.len());
    let mut at = 0;
    while at < lines.len() {
        let target = match &lines[at] {
            Line::Op(op, args)
                if matches!(op.as_str(), "inc" | "dec")
                    && args.len() == 1
                    && pair(&args[0]).is_some() =>
            {
                Some(&args[0])
            }
            _ => None,
        };
        let Some(target) = target else {
            output.push(lines[at].clone());
            at += 1;
            continue;
        };
        let mut end = at;
        let mut delta = 0u16;
        while let Some(Line::Op(op, args)) = lines.get(end) {
            if !matches!(op.as_str(), "inc" | "dec")
                || args.as_slice() != std::slice::from_ref(target)
            {
                break;
            }
            delta = delta.wrapping_add(if op == "inc" { 1 } else { u16::MAX });
            end += 1;
        }
        let signed = delta as i16;
        if usize::from(signed.unsigned_abs()) < end - at {
            output.extend((0..signed.unsigned_abs()).map(|_| {
                Line::Op(
                    if signed < 0 { "dec" } else { "inc" }.into(),
                    vec![target.clone()],
                )
            }));
        } else {
            output.extend_from_slice(&lines[at..end]);
        }
        at = end;
    }
    output
}

/// C branches often arrive as two jumps even when one destination is the
/// following block. Invert the condition to make that block fall through.
/// Only local labels participate; external tail interfaces remain unchanged.
fn inverse_condition(condition: &str) -> Option<&'static str> {
    Some(match condition {
        "z" => "nz",
        "nz" => "z",
        "c" => "nc",
        "nc" => "c",
        "pe" => "po",
        "po" => "pe",
        "p" => "m",
        "m" => "p",
        _ => return None,
    })
}

// A branch around a bare RET can become a conditional RET. Internal labels
// often mark the return block even if it has no incoming branch. Never move
// a second entry point, including one referenced by a switch table.
fn fold_early_returns(lines: &mut [Line]) {
    let incoming: BTreeSet<_> = lines
        .iter()
        .flat_map(|line| match line {
            Line::Op(_, args) | Line::IndirectJump(args) => args.as_slice(),
            _ => &[],
        })
        .cloned()
        .collect();
    for at in 0..lines.len() {
        let Line::Op(op, args) = &lines[at] else {
            continue;
        };
        if !matches!(op.as_str(), "jp" | "jr") || args.len() != 2 {
            continue;
        }
        let Some(inverse) = inverse_condition(&args[0]) else {
            continue;
        };
        let mut ret = at + 1;
        while matches!(lines.get(ret),Some(Line::Label(name)) if name.starts_with("__eb_label_") && !incoming.contains(name))
            || matches!(lines.get(ret),Some(Line::Other(s)) if s.trim().is_empty())
        {
            ret += 1;
        }
        if !matches!(lines.get(ret),Some(Line::Op(op,params)) if op=="ret" && params.is_empty()) {
            continue;
        }
        if lines[ret + 1..]
            .iter()
            .take_while(|l| matches!(l, Line::Label(_) | Line::Other(_)))
            .any(|l| matches!(l,Line::Label(target) if target==&args[1]))
        {
            lines[at] = Line::Op("ret".into(), vec![inverse.into()]);
            lines[ret] = Line::Other(String::new());
        }
    }
}

fn fold_control_flow(lines: &[Line]) -> Vec<Line> {
    let labels: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(label) => Some(label.as_str()),
            _ => None,
        })
        .collect();
    let mut output = lines.to_vec();
    for (at, line) in lines.iter().enumerate() {
        let Line::Op(op, args) = line else {
            continue;
        };
        if !matches!(op.as_str(), "jp" | "jr") || args.len() != 2 {
            continue;
        }
        let Some(inverse) = inverse_condition(&args[0]) else {
            continue;
        };
        let Some(next) =
            (at + 1..lines.len()).find(|&index| !matches!(lines[index], Line::Other(_)))
        else {
            continue;
        };
        let Line::Op(next_op, target) = &lines[next] else {
            continue;
        };
        if !matches!(next_op.as_str(), "jp" | "jr")
            || target.len() != 1
            || !labels.contains(args[1].as_str())
            || !labels.contains(target[0].as_str())
        {
            continue;
        }
        if args[1] == target[0] {
            output[at] = Line::Op("jp".into(), target.clone());
            output[next] = Line::Other(String::new());
        } else if lines[next + 1..]
            .iter()
            .take_while(|line| matches!(line, Line::Label(_) | Line::Other(_)))
            .any(|line| matches!(line, Line::Label(label) if label == &args[1]))
        {
            // Start with JP: JR does not support parity/sign conditions, and
            // every relative displacement must be re-proved after editing.
            output[at] = Line::Op("jp".into(), vec![inverse.into(), target[0].clone()]);
            output[next] = Line::Other(String::new());
        }
    }
    let returns: BTreeSet<_> = output
        .iter()
        .enumerate()
        .filter_map(|(at, line)| {
            let Line::Label(label) = line else {
                return None;
            };
            output[at + 1..]
                .iter()
                .find(|next| !matches!(next, Line::Label(_) | Line::Other(_)))
                .is_some_and(
                    |next| matches!(next, Line::Op(op, args) if op == "ret" && args.is_empty()),
                )
                .then(|| label.clone())
        })
        .collect();
    for at in 0..output.len() {
        let Line::Op(op, args) = &output[at] else {
            continue;
        };
        if !matches!(op.as_str(), "jp" | "jr")
            || args.is_empty()
            || args.len() > 2
            || args.len() == 2
                && !matches!(
                    args[0].as_str(),
                    "z" | "nz" | "c" | "nc" | "pe" | "po" | "p" | "m"
                )
        {
            continue;
        }
        let target = args.last().unwrap();
        let fallthrough = output[at + 1..]
            .iter()
            .take_while(|line| matches!(line, Line::Label(_) | Line::Other(_)))
            .any(|line| matches!(line, Line::Label(label) if label == target));
        if returns.contains(target) && !fallthrough {
            // The target performs exactly one stack pop. Returning here has
            // the same register/flag/memory effects on both conditional edges.
            output[at] = Line::Op("ret".into(), args[..args.len() - 1].to_vec());
        }
    }
    fold_early_returns(&mut output);
    output
}
fn forward_state(
    lines: &[Line],
    slots: &Slots<'_>,
    state: &mut Registers,
    retain_control: bool,
) -> Vec<Line> {
    let mut output = Vec::new();
    for line in lines {
        let Line::Op(op, args) = line else {
            if !retain_control {
                state.reset();
            }
            output.push(line.clone());
            continue;
        };
        if op == "ld" && args.len() == 2 {
            let (dst, src) = (&args[0], &args[1]);
            if matches!(src.as_str(), "i" | "r")
                || matches!(dst.as_str(), "i" | "r")
                || indexed(src)
                || indexed(dst)
            {
                // LD A,I/R reads special CPU state and changes flags. It is
                // not an immediate expression or a flag-neutral register move.
                state.reset();
                output.push(line.clone());
                continue;
            }
            if reg8(dst).is_some() || pair(dst).is_some() {
                let width = if reg8(dst).is_some() { 1 } else { 2 };
                if let Some(address) = memory(src) {
                    if let Some(at) = slots
                        .address(address, width)
                        .filter(|&at| !slots.pinned(at, width))
                    {
                        let values = (at..at + width).map(|at| state.read_memory(at)).collect();
                        state.load(dst, values, line, &mut output);
                    } else {
                        // Every user/MMIO read remains an actual read.
                        state.write_reg(dst);
                        output.push(line.clone());
                    }
                } else if width == 1 && reg8(src).is_some() {
                    let value = state.bytes[reg8(src).unwrap()].clone();
                    state.load(dst, vec![value], line, &mut output);
                } else if width == 2 && pair(src).is_some() {
                    let values = pair(src)
                        .unwrap()
                        .iter()
                        .map(|&r| state.bytes[r].clone())
                        .collect();
                    state.load(dst, values, line, &mut output);
                } else {
                    let values = (0..width)
                        .map(|byte| Registers::immediate(src, byte as u8))
                        .collect();
                    state.load(dst, values, line, &mut output);
                }
            } else if let Some(address) = memory(dst) {
                let ids = reg8(src)
                    .map(|r| vec![r])
                    .or_else(|| pair(src).map(Vec::from));
                if let Some(ids) = ids {
                    if let Some(at) = slots.address(address, ids.len()) {
                        for (byte, r) in ids.into_iter().enumerate() {
                            state.memory.insert(at + byte, state.bytes[r].clone());
                        }
                    } else if !slots.retain_private && !slots.global_access(line) {
                        state.user_write(slots);
                    }
                } else {
                    state.user_write(slots);
                }
                output.push(line.clone());
            } else {
                state.reset();
                output.push(line.clone());
            }
            continue;
        }
        match op.as_str() {
            "jp" | "jr" | "ret" if retain_control => {}
            "djnz" if retain_control => state.write_reg("b"),
            "cp" | "bit" | "scf" | "ccf" => {}
            "add" | "adc" | "sbc" if args.len() == 2 && args[0] == "hl" => {
                let delta = (op == "add" && state.address_retention)
                    .then(|| KnownWord::from_pair(state, &args[1]))
                    .flatten();
                if let Some(KnownWord::Number(delta)) = delta {
                    state.advance_pair("hl", delta);
                } else {
                    state.write_reg("hl");
                }
            }
            "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cpl" | "daa" | "neg"
            | "rlca" | "rrca" | "rla" | "rra" => {
                if op == "xor" && args == &["a"] {
                    state.bytes[0] = Value::Byte(0);
                } else {
                    state.write_reg("a");
                }
            }
            "inc" | "dec" | "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "set" | "res" => {
                if let Some(dst) = args.last() {
                    if memory(dst).is_some() {
                        // RMW selection may have introduced a private address.
                        // Without an exact pointed-cell proof, invalidate it.
                        state.memory.clear();
                    } else if state.address_retention
                        && matches!(op.as_str(), "inc" | "dec")
                        && pair(dst).is_some()
                    {
                        state.advance_pair(dst, if op == "inc" { 1 } else { u16::MAX });
                    } else {
                        state.write_reg(dst);
                    }
                } else {
                    state.reset();
                }
            }
            "nop" | "push" | "di" | "ei" => {}
            "ldir" | "lddr" | "ldi" | "ldd" => {
                for pair in ["bc", "de", "hl"] {
                    state.write_reg(pair);
                }
                state.memory.clear();
            }
            _ => state.reset(),
        }
        output.push(line.clone());
    }
    output
}

/// A state is an equality partition of registers and physical private bytes.
/// Fresh IDs have no meaning across states: normalization names each class by
/// its first member. In particular, a loop execution never reuses a static
/// instruction ID as proof that a changing value is still the same value.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Facts(Vec<Value>);
impl Facts {
    fn initial(slots: &Slots<'_>) -> Self {
        Self(
            (0..7 + slots.cells.len())
                .map(|id| Value::Fresh(id as u64))
                .collect(),
        )
    }
    fn save(registers: &mut Registers, slots: &Slots<'_>) -> Self {
        let mut values = registers.bytes.to_vec();
        values.extend(slots.cells.iter().map(|&at| registers.read_memory(at)));
        let mut names = BTreeMap::new();
        let mut next = 0;
        for value in &mut values {
            if let Value::Fresh(id) = value {
                let id = *names.entry(*id).or_insert_with(|| {
                    let id = next;
                    next += 1;
                    id
                });
                *value = Value::Fresh(id);
            }
        }
        Self(values)
    }
    fn restore(&self, slots: &Slots<'_>) -> Registers {
        Registers {
            partial_pairs: true,
            address_retention: slots.address_retention,
            addresses: BTreeMap::new(),
            next: self
                .0
                .iter()
                .filter_map(|v| {
                    if let Value::Fresh(id) = v {
                        Some(*id)
                    } else {
                        None
                    }
                })
                .max()
                .unwrap_or(0)
                + 1,
            bytes: std::array::from_fn(|id| self.0[id].clone()),
            memory: slots
                .cells
                .iter()
                .copied()
                .zip(self.0[7..].iter().cloned())
                .collect(),
        }
    }
    fn meet(states: &[&Facts]) -> Option<Self> {
        let first = states.first()?;
        if states.len() == 1 {
            return Some((*first).clone());
        }
        let mut values = Vec::with_capacity(first.0.len());
        let mut classes = BTreeMap::new();
        let mut next = 0;
        for at in 0..first.0.len() {
            let key: Vec<_> = states.iter().map(|state| state.0[at].clone()).collect();
            if !matches!(key[0], Value::Fresh(_)) && key.iter().all(|value| value == &key[0]) {
                values.push(key[0].clone());
            } else {
                let class = *classes.entry(key).or_insert_with(|| {
                    let id = next;
                    next += 1;
                    id
                });
                values.push(Value::Fresh(class));
            }
        }
        Some(Self(values))
    }
}

/// Facts cross a label only when all reachable incoming edges agree. The
/// complete fixed point is computed before rewriting any instruction. If the
/// bounded analysis cannot converge, retain the established local pass.
fn forward_cfg(lines: &[Line], slots: &Slots<'_>) -> Vec<Line> {
    if lines.is_empty() {
        return Vec::new();
    }
    let edges = successors(lines);
    let mut leaders = BTreeSet::from([0]);
    for (at, line) in lines.iter().enumerate() {
        if matches!(line, Line::Label(_)) {
            leaders.insert(at);
        }
        if (matches!(line, Line::IndirectJump(_))
            || matches!(line,Line::Op(op,_) if matches!(op.as_str(),"jp"|"jr"|"ret"|"djnz")))
            && at + 1 < lines.len()
        {
            leaders.insert(at + 1);
        }
    }
    let starts: Vec<_> = leaders.into_iter().collect();
    let ends: Vec<_> = starts
        .iter()
        .copied()
        .skip(1)
        .chain([lines.len()])
        .collect();
    let mut owner = vec![0; lines.len()];
    for (block, (&start, &end)) in starts.iter().zip(&ends).enumerate() {
        owner[start..end].fill(block);
    }
    let mut predecessors = vec![Vec::new(); starts.len()];
    for (block, &end) in ends.iter().enumerate() {
        for &next in &edges[end - 1] {
            predecessors[owner[next]].push(block);
        }
    }
    let initial = Facts::initial(slots);
    let mut incoming: Vec<Option<Facts>> = vec![None; starts.len()];
    let mut outgoing: Vec<Option<Facts>> = vec![None; starts.len()];
    let mut converged = false;
    for _ in 0..starts.len().saturating_mul(2).saturating_add(8).min(128) {
        let mut changed = false;
        for block in 0..starts.len() {
            let mut sources: Vec<_> = predecessors[block]
                .iter()
                .filter_map(|&previous| outgoing[previous].as_ref())
                .collect();
            if block == 0 {
                sources.push(&initial);
            }
            let Some(input) = Facts::meet(&sources) else {
                continue;
            };
            let mut registers = input.restore(slots);
            let _ = forward_state(
                &lines[starts[block]..ends[block]],
                slots,
                &mut registers,
                true,
            );
            let output = Facts::save(&mut registers, slots);
            if incoming[block].as_ref() != Some(&input) || outgoing[block].as_ref() != Some(&output)
            {
                changed = true;
            }
            incoming[block] = Some(input);
            outgoing[block] = Some(output);
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return forward(lines, slots);
    }
    let mut output = Vec::new();
    for block in 0..starts.len() {
        let mut registers = incoming[block].as_ref().unwrap_or(&initial).restore(slots);
        output.extend(forward_state(
            &lines[starts[block]..ends[block]],
            slots,
            &mut registers,
            true,
        ));
    }
    output
}

fn successors(lines: &[Line]) -> Vec<Vec<usize>> {
    let labels: BTreeMap<_, _> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| match line {
            Line::Label(name) => Some((name.as_str(), i)),
            _ => None,
        })
        .collect();
    lines
        .iter()
        .enumerate()
        .map(|(at, line)| {
            if let Line::IndirectJump(targets) = line {
                return targets
                    .iter()
                    .filter_map(|target| labels.get(target.as_str()).copied())
                    .collect();
            }
            let mut next = Vec::new();
            let mut falls = true;
            if let Line::Op(op, args) = line {
                if matches!(op.as_str(), "jp" | "jr" | "djnz") {
                    if let Some(target) = args.last().and_then(|s| labels.get(s.as_str())) {
                        next.push(*target);
                    }
                    falls = args.len() == 2 || op == "djnz";
                } else if op == "ret" && args.is_empty() {
                    falls = false;
                }
            }
            if falls && at + 1 < lines.len() {
                next.push(at + 1);
            }
            next
        })
        .collect()
}

fn complete_dispatches(lines: &[Line]) -> bool {
    let labels: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(label) => Some(label.as_str()),
            _ => None,
        })
        .collect();
    lines.iter().all(|line| match line {
        Line::IndirectJump(targets) => {
            !targets.is_empty()
                && targets
                    .iter()
                    .all(|target| labels.contains(target.as_str()))
        }
        // Without a complete successor set, memory liveness cannot establish
        // which snapshots the destination will read. Keep the original body.
        Line::Op(op, args) if op == "jp" && args.len() == 1 && memory(&args[0]).is_some() => false,
        _ => true,
    })
}

// Direct reads and writes to the *physical* bytes of a private slot.
// A single cell may have several symbolic names after frame overlay.
#[derive(Clone, Copy)]
struct SlotAccess<'a> {
    at: usize,
    width: usize,
    register: &'a str,
    write: bool,
}

fn slot_access<'a>(line: &'a Line, slots: &Slots<'_>) -> Option<SlotAccess<'a>> {
    let Line::Op(op, args) = line else {
        return None;
    };
    if op != "ld" || args.len() != 2 {
        return None;
    }
    let write = memory(&args[0]).is_some();
    let address = memory(&args[usize::from(!write)])?;
    let register = args[usize::from(write)].as_str();
    let width = if reg8(register).is_some() {
        1
    } else if pair(register).is_some() || register == "ix" {
        2
    } else {
        return None;
    };
    Some(SlotAccess {
        at: slots.address(address, width)?,
        width,
        register,
        write,
    })
}

fn slot_liveness(
    accesses: &[Option<SlotAccess<'_>>],
    edges: &[Vec<usize>],
    slots: &Slots<'_>,
) -> Option<Vec<Vec<u64>>> {
    let mut reads = Vec::with_capacity(accesses.len());
    let mut writes = Vec::with_capacity(accesses.len());
    for access in accesses {
        let mut read = slots.bits();
        let mut write = slots.bits();
        if let Some(a) = access {
            slots.mark(if a.write { &mut write } else { &mut read }, a.at, a.width);
        }
        reads.push(read);
        writes.push(write);
    }
    let mut live = vec![slots.bits(); accesses.len()];
    let mut converged = false;
    for _ in 0..=accesses.len() {
        let mut changed = false;
        for at in (0..accesses.len()).rev() {
            let mut next = slots.bits();
            for &successor in &edges[at] {
                for (word, &value) in next.iter_mut().zip(&live[successor]) {
                    *word |= value;
                }
            }
            for ((word, &kill), &read) in next.iter_mut().zip(&writes[at]).zip(&reads[at]) {
                *word = (*word & !kill) | read;
            }
            if next != live[at] {
                live[at] = next;
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
    }
    converged.then_some(live)
}

fn live_after(
    access: SlotAccess<'_>,
    successors: &[usize],
    live: &[Vec<u64>],
    slots: &Slots<'_>,
) -> bool {
    successors.iter().any(|&next| {
        (access.at..access.at + access.width).any(|byte| {
            let bit = byte - slots.first;
            live[next][bit / 64] & (1 << (bit % 64)) != 0
        })
    })
}

fn eliminate_stores(lines: &[Line], slots: &Slots<'_>) -> Vec<Line> {
    let edges = successors(lines);
    let accesses: Vec<_> = lines.iter().map(|line| slot_access(line, slots)).collect();
    let Some(live) = slot_liveness(&accesses, &edges, slots) else {
        return lines.to_vec();
    };
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| {
            let dead = accesses[i].is_some_and(|a| {
                a.write && !slots.pinned(a.at, a.width) && !live_after(a, &edges[i], &live, slots)
            });
            (!dead).then(|| line.clone())
        })
        .collect()
}

const C: u8 = 1;
const N: u8 = 2;
const P: u8 = 4;
const H: u8 = 16;
const Z: u8 = 64;
const S: u8 = 128;
const FLAGS: u8 = C | N | P | H | Z | S;
const REGISTERS: u8 = 0xff;
const NORMAL_REGISTERS: u8 = 0x7f;
fn register_mask(name: &str) -> u8 {
    if let Some(id) = reg8(name) {
        1 << id
    } else if let Some(ids) = pair(name) {
        (1 << ids[0]) | (1 << ids[1])
    } else if name == "ix" {
        0x80
    } else if name == "af" {
        1
    } else if matches!(name, "dehl" | "de:hl") {
        register_mask("de") | register_mask("hl")
    } else {
        0
    }
}
fn named_registers(names: &BTreeSet<String>) -> u8 {
    names
        .iter()
        .fold(0, |mask, name| mask | register_mask(name))
}
fn argument_reads(target: &str, options: &MachineOptions) -> u8 {
    options
        .calls
        .get(target)
        .map_or(REGISTERS, |call| named_registers(&call.argument_registers))
}
fn call_writes(target: &str, options: &MachineOptions) -> u8 {
    options
        .call_preserved
        .get(target)
        .map_or(REGISTERS, |names| !named_registers(names))
}

/// Summarize the final body, including conditional exits and tail transfers.
/// The union includes even unreachable operations. Unsupported instructions
/// are barriers: liveness's default "reads everything" is not a write proof.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn clobbered_registers(source: &str, options: &MachineOptions) -> BTreeSet<String> {
    let lines: Vec<_> = source.lines().map(Line::parse).collect();
    let labels = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect::<BTreeSet<_>>();
    let empty = BTreeMap::new();
    let slots = Slots::new(&empty, &BTreeSet::new(), &[]);
    let mut writes = if complete_dispatches(&lines) {
        0
    } else {
        REGISTERS
    };
    for line in &lines {
        let Line::Op(op, args) = line else { continue };
        if bytes(line).is_none() || op == "dw" || (op == "ex" && args != &["de", "hl"]) {
            writes = REGISTERS;
            break;
        }
        let target = args.last().map(String::as_str).unwrap_or("");
        writes |= match op.as_str() {
            "call" => call_writes(target, options),
            "jp" | "jr" if !labels.contains(target) => call_writes(target, options),
            "djnz" if !labels.contains(target) => REGISTERS,
            _ => register_effects(line, &slots, options, &labels).1,
        };
    }
    PHYSICAL
        .into_iter()
        .filter(|name| register_mask(name) & writes != 0)
        .map(str::to_owned)
        .collect()
}

#[cfg_attr(test, allow(dead_code))]
pub(super) const PHYSICAL: [&str; 8] = ["a", "b", "c", "d", "e", "h", "l", "ix"];

fn operand_reads(operand: &str) -> u8 {
    let direct = register_mask(operand);
    if direct != 0 {
        return direct;
    }
    if indexed_address(operand).is_some() {
        register_mask("ix")
    } else {
        memory(operand).map_or(0, register_mask)
    }
}
/// Register reads/writes and whether the operation may disappear when every
/// result (including documented flags) is dead. Memory bus operations stay,
/// except loads proven to access only unpinned compiler-private snapshots.
fn register_effects(
    line: &Line,
    slots: &Slots<'_>,
    options: &MachineOptions,
    labels: &BTreeSet<&str>,
) -> (u8, u8, bool) {
    if matches!(line, Line::IndirectJump(_)) {
        return (register_mask("hl"), 0, false);
    }
    let Line::Op(op, args) = line else {
        return (0, 0, false);
    };
    let all_operands = args.iter().fold(0, |mask, arg| mask | operand_reads(arg));
    if args.iter().any(|arg| indexed(arg)) && indexed_bytes(op, args).is_none() {
        return (REGISTERS, 0, false);
    }
    match op.as_str() {
        "ld" if args.len() == 2 => {
            let (dst, src) = (&args[0], &args[1]);
            if dst == "ix" {
                let private = memory(src).is_none_or(|address| {
                    slots
                        .address(address, 2)
                        .is_some_and(|at| !slots.pinned(at, 2))
                });
                return (0, register_mask("ix"), private);
            }
            if indexed_address(src).is_some() {
                return (register_mask("ix"), register_mask(dst), false);
            }
            if indexed_address(dst).is_some() {
                return (register_mask("ix") | operand_reads(src), 0, false);
            }
            if args
                .iter()
                .any(|s| matches!(s.as_str(), "i" | "r") || indexed(s))
            {
                return (REGISTERS, 0, false);
            }
            if let Some(address) = memory(dst) {
                return (operand_reads(src) | register_mask(address), 0, false);
            }
            let written = register_mask(dst);
            if written == 0 {
                return (all_operands, 0, false);
            }
            if let Some(address) = memory(src) {
                let width = if reg8(dst).is_some() { 1 } else { 2 };
                let private = slots
                    .address(address, width)
                    .is_some_and(|at| !slots.pinned(at, width));
                (register_mask(address), written, private)
            } else {
                (operand_reads(src), written, true)
            }
        }
        "call" if args.len() == 1 => (
            argument_reads(&args[0], options),
            call_writes(&args[0], options),
            false,
        ),
        // The untaken edge keeps all inputs live. The taken edge can
        // invalidate every constant used by subsequent address selection.
        "call" => (REGISTERS, REGISTERS, false),
        "ret" => (named_registers(&options.return_registers), 0, false),
        "jp" | "jr" => {
            let target = args.last().map(String::as_str).unwrap_or("");
            if target == "(hl)" {
                (REGISTERS, 0, false)
            } else if labels.contains(target) {
                (0, 0, false)
            } else {
                (argument_reads(target, options), 0, false)
            }
        }
        "djnz" => (register_mask("b"), register_mask("b"), false),
        "push" => (all_operands, 0, false),
        "pop" => (0, all_operands, false),
        "inc" | "dec" => {
            if args
                .first()
                .is_some_and(|s| reg8(s).is_some() || pair(s).is_some())
            {
                (all_operands, all_operands, true)
            } else {
                (all_operands, 0, false)
            }
        }
        "add" | "adc" | "sbc" if args.first().is_some_and(|s| s == "hl") => {
            (all_operands, register_mask("hl"), true)
        }
        "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp" => {
            let memory_read = args.iter().any(|s| memory(s).is_some());
            let last = args.last().map(String::as_str).unwrap_or("");
            let unchanged = op == "cp"
                || matches!(
                    (op.as_str(), last),
                    ("or", "a")
                        | ("and", "a")
                        | ("or", "0")
                        | ("xor", "0")
                        | ("and", "255")
                        | ("add", "0")
                        | ("sub", "0")
                );
            let self_zero = matches!(op.as_str(), "xor" | "sub") && last == "a";
            let read = if self_zero {
                0
            } else {
                register_mask("a") | all_operands
            };
            (
                read,
                if unchanged { 0 } else { register_mask("a") },
                !memory_read,
            )
        }
        "cpl" | "daa" | "neg" | "rlca" | "rrca" | "rla" | "rra" => {
            (register_mask("a"), register_mask("a"), true)
        }
        "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "bit" | "set" | "res" => {
            let memory_read = args.iter().any(|s| memory(s).is_some());
            (
                all_operands,
                if op == "bit" || memory_read {
                    0
                } else {
                    all_operands
                },
                !memory_read,
            )
        }
        // SCF/CCF copy A's undocumented flag bits as well. A later PUSH AF
        // can observe them even after A itself has been overwritten.
        "scf" | "ccf" => (register_mask("a"), 0, true),
        "ex" if args == &["de", "hl"] => (
            register_mask("de") | register_mask("hl"),
            register_mask("de") | register_mask("hl"),
            true,
        ),
        "ldir" | "lddr" | "ldi" | "ldd" => (
            NORMAL_REGISTERS,
            NORMAL_REGISTERS & !register_mask("a"),
            false,
        ),
        "nop" | "di" | "ei" | "halt" => (0, 0, false),
        _ => (REGISTERS, 0, false),
    }
}
fn eliminate_register_writes(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Vec<Line> {
    let edges = successors(lines);
    let labels: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| {
            if let Line::Label(name) = line {
                Some(name.as_str())
            } else {
                None
            }
        })
        .collect();
    let effects: Vec<_> = lines
        .iter()
        .map(|line| register_effects(line, slots, options, &labels))
        .collect();
    let mut live = vec![0u8; lines.len()];
    loop {
        let mut changed = false;
        for at in (0..lines.len()).rev() {
            let (read, written, _) = effects[at];
            let next =
                read | (edges[at].iter().fold(0, |mask, &next| mask | live[next]) & !written);
            if next != live[at] {
                live[at] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let flags = flag_liveness(lines, &edges);
    lines
        .iter()
        .enumerate()
        .filter_map(|(at, line)| {
            let (_, written, removable) = effects[at];
            if removable {
                let registers_after = edges[at].iter().fold(0, |mask, &next| mask | live[next]);
                let flags_after = edges[at].iter().fold(0, |mask, &next| mask | flags[next]);
                let (_, written_flags) = flag_effects(line);
                if written & registers_after == 0 && written_flags & flags_after == 0 {
                    return None;
                }
            }
            Some(line.clone())
        })
        .collect()
}
fn condition(name: &str) -> u8 {
    match name {
        "c" | "nc" => C,
        "z" | "nz" => Z,
        "pe" | "po" => P,
        "p" | "m" => S,
        _ => FLAGS,
    }
}
/// Read/write masks concern documented flags. Unknown instructions preserve
/// liveness conservatively; they can never make a preceding flag write dead.
fn flag_effects(line: &Line) -> (u8, u8) {
    let Line::Op(op, args) = line else {
        return (0, 0);
    };
    match op.as_str() {
        "ld" if indexed_bytes(op, args).is_some() => (0, 0),
        "ld" if args
            .iter()
            .any(|s| matches!(s.as_str(), "i" | "r") || indexed(s)) =>
        {
            (FLAGS, 0)
        }
        "ld" | "nop" | "di" | "ei" | "djnz" | "halt" => (0, 0),
        "jp" | "jr" | "ret" => (
            if args.len() == 2 || op == "ret" && args.len() == 1 {
                condition(&args[0])
            } else {
                0
            },
            0,
        ),
        "push" if args == &["af"] => (FLAGS, 0),
        "pop" if args == &["af"] => (0, FLAGS),
        "push" | "pop" => (0, 0),
        "call" => (FLAGS, FLAGS),
        "add" if args.first().is_some_and(|s| s == "hl") => (0, H | N | C),
        "adc" | "sbc" => (C, FLAGS),
        "add" | "sub" | "and" | "or" | "xor" | "cp" | "neg" => (0, FLAGS),
        "inc" | "dec" if args.first().is_some_and(|s| pair(s).is_some() || s == "sp") => (0, 0),
        "inc" | "dec" => (0, FLAGS & !C),
        "rl" | "rr" => (C, FLAGS),
        "rlc" | "rrc" | "sla" | "sra" | "srl" => (0, FLAGS),
        "rla" | "rra" => (C, H | N | C),
        "rlca" | "rrca" => (0, H | N | C),
        "daa" => (H | N | C, FLAGS & !N),
        "cpl" => (0, H | N),
        "scf" => (0, H | N | C),
        "ccf" => (C, H | N | C),
        "bit" => (0, FLAGS & !C),
        "set" | "res" => (0, 0),
        "ldir" | "lddr" | "ldi" | "ldd" => (0, H | N | P),
        _ => (FLAGS, 0),
    }
}
fn flag_liveness(lines: &[Line], edges: &[Vec<usize>]) -> Vec<u8> {
    let mut live = vec![0; lines.len()];
    loop {
        let mut changed = false;
        for at in (0..lines.len()).rev() {
            let (read, write) = flag_effects(&lines[at]);
            let next = read | (edges[at].iter().fold(0, |bits, &to| bits | live[to]) & !write);
            if live[at] != next {
                live[at] = next;
                changed = true;
            }
        }
        if !changed {
            return live;
        }
    }
}

/// The combine pass also treats undocumented X/Y bits as observable through
/// PUSH AF. Operand substitutions preserve them; arithmetic-to-LD folding must
/// prove them dead together with the documented flags.
fn combine_flag_effects(line: &Line) -> (u8, u8) {
    let (mut read, mut write) = flag_effects(line);
    if read == FLAGS {
        read = u8::MAX;
    }
    if let Line::Op(op, args) = line {
        let xy_written = match op.as_str() {
            "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp" | "neg" | "rl" | "rr"
            | "rlc" | "rrc" | "sla" | "sra" | "srl" | "rla" | "rra" | "rlca" | "rrca" | "daa"
            | "cpl" | "scf" | "ccf" | "bit" | "ldir" | "lddr" | "ldi" | "ldd" => true,
            "inc" | "dec" => !args.first().is_some_and(|s| pair(s).is_some() || s == "sp"),
            "pop" => args == &["af"],
            "call" => true,
            _ => false,
        };
        if xy_written {
            write |= 0x28;
        }
    }
    (read, write)
}

#[derive(Clone, Copy, Default)]
struct CombineLive {
    registers: u8,
    flags: u8,
}
fn combine_liveness(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Vec<CombineLive> {
    let edges = successors(lines);
    let labels = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let effects: Vec<_> = lines
        .iter()
        .map(|line| {
            let (read, write, _) = register_effects(line, slots, options, &labels);
            let (flag_read, flag_write) = combine_flag_effects(line);
            (read, write, flag_read, flag_write)
        })
        .collect();
    let mut before = vec![CombineLive::default(); lines.len()];
    let mut after = before.clone();
    loop {
        let mut changed = false;
        for at in (0..lines.len()).rev() {
            let next = edges[at]
                .iter()
                .fold(CombineLive::default(), |mut next, &to| {
                    next.registers |= before[to].registers;
                    next.flags |= before[to].flags;
                    next
                });
            let (read, write, flag_read, flag_write) = effects[at];
            let input = CombineLive {
                registers: read | (next.registers & !write),
                flags: flag_read | (next.flags & !flag_write),
            };
            changed |= before[at].registers != input.registers || before[at].flags != input.flags;
            before[at] = input;
            after[at] = next;
        }
        if !changed {
            return after;
        }
    }
}

/// A word is either numeric or a single relocatable symbol plus a displacement.
/// Never reinterpret arbitrary assembler expressions as addresses.
#[derive(Clone)]
enum KnownWord {
    Number(u16),
    Address(String, u16),
}
impl KnownWord {
    fn parse(expression: &str) -> Option<Self> {
        if let Some(value) = number(expression) {
            return Some(Self::Number(value));
        }
        let split = expression.find(['+', '-']).unwrap_or(expression.len());
        let (name, mut tail) = expression.split_at(split);
        if name.is_empty()
            || !name.bytes().enumerate().all(|(at, byte)| {
                byte == b'_' || byte.is_ascii_alphabetic() || at != 0 && byte.is_ascii_digit()
            })
        {
            return None;
        }
        let mut offset = 0u16;
        while !tail.is_empty() {
            let negative = tail.starts_with('-');
            if !negative && !tail.starts_with('+') {
                return None;
            }
            tail = &tail[1..];
            let end = tail.find(['+', '-']).unwrap_or(tail.len());
            let delta = number(&tail[..end])?;
            offset = if negative {
                offset.wrapping_sub(delta)
            } else {
                offset.wrapping_add(delta)
            };
            tail = &tail[end..];
        }
        Some(Self::Address(name.into(), offset))
    }
    fn from_pair(state: &Registers, name: &str) -> Option<Self> {
        let [low, high] = pair(name)?;
        match (&state.bytes[low], &state.bytes[high]) {
            (Value::Byte(low), Value::Byte(high)) => {
                Some(Self::Number(u16::from_le_bytes([*low, *high])))
            }
            (Value::Expression(low, 0), Value::Expression(high, 1)) if low == high => {
                Self::parse(low)
            }
            _ => None,
        }
    }
    fn add(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Number(left), Self::Number(right)) => {
                Some(Self::Number(left.wrapping_add(right)))
            }
            (Self::Address(name, offset), Self::Number(delta))
            | (Self::Number(delta), Self::Address(name, offset)) => {
                Some(Self::Address(name, offset.wrapping_add(delta)))
            }
            _ => None,
        }
    }
    fn text(&self) -> String {
        match self {
            Self::Number(value) => value.to_string(),
            Self::Address(name, 0) => name.clone(),
            Self::Address(name, offset) => format!("{name}{:+}", *offset as i16),
        }
    }
    fn values(&self) -> [Value; 2] {
        match self {
            Self::Number(value) => value.to_le_bytes().map(Value::Byte),
            _ => [
                Value::Expression(self.text(), 0),
                Value::Expression(self.text(), 1),
            ],
        }
    }
}

fn known_byte(state: &Registers, operand: &str) -> Option<u8> {
    if let Some(id) = reg8(operand) {
        if let Value::Byte(value) = state.bytes[id] {
            return Some(value);
        }
        None
    } else if memory(operand).is_none() {
        number(operand).map(|value| value as u8)
    } else {
        None
    }
}

/// Compute new register facts from the original instruction, then optionally
/// select an equivalent instruction. No transformation removes a user read or
/// write, and calls/unknown effects use the established conservative barrier.
fn combine_step(
    line: &Line,
    slots: &Slots<'_>,
    state: &mut Registers,
    live: Option<CombineLive>,
) -> Vec<Line> {
    let mut replacement = line.clone();
    let mut result: Option<(&str, Vec<Value>)> = None;
    if let Line::Op(op, args) = line {
        let flags_dead = live.is_some_and(|live| combine_flag_effects(line).1 & live.flags == 0);
        if op == "ld" && args.len() == 2 {
            let pointer = if args[0] == "a" {
                memory(&args[1])
            } else if args[1] == "a" {
                memory(&args[0])
            } else {
                None
            };
            if let Some(pointer) = pointer.filter(|name| pair(name).is_some()) {
                if live.is_some_and(|live| register_mask(pointer) & live.registers == 0) {
                    if let Some(address) = KnownWord::from_pair(state, pointer) {
                        let mut direct = args.clone();
                        let index = usize::from(args[0] == "a");
                        direct[index] = format!("({})", address.text());
                        replacement = Line::Op(op.clone(), direct);
                    }
                }
            }
        }
        if op == "add" && args.len() == 2 && args[0] == "hl" {
            if let Some(value) = KnownWord::from_pair(state, "hl")
                .and_then(|left| left.add(KnownWord::from_pair(state, &args[1])?))
            {
                if flags_dead {
                    replacement = Line::Op("ld".into(), vec!["hl".into(), value.text()]);
                }
                result = Some(("hl", value.values().to_vec()));
            } else if matches!(
                KnownWord::from_pair(state, &args[1]),
                Some(KnownWord::Number(0))
            ) {
                result = Some((
                    "hl",
                    pair("hl")
                        .unwrap()
                        .map(|id| state.bytes[id].clone())
                        .to_vec(),
                ));
            }
        } else if matches!(op.as_str(), "inc" | "dec")
            && args.len() == 1
            && pair(&args[0]).is_some()
        {
            if let Some(value) = KnownWord::from_pair(state, &args[0]).and_then(|value| {
                value.add(KnownWord::Number(if op == "inc" { 1 } else { u16::MAX }))
            }) {
                // INC/DEC of a pair preserve every flag. Keep their compact
                // opcode but retain the updated address for later consumers.
                result = Some((&args[0], value.values().to_vec()));
            }
        } else if matches!(
            op.as_str(),
            "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp"
        ) && args.first().is_none_or(|arg| arg != "hl")
        {
            if let Some(operand) = args.last() {
                let right = known_byte(state, operand);
                if live.is_some_and(|live| register_mask(operand) & live.registers == 0)
                    && operand != "a"
                    && reg8(operand).is_some()
                {
                    if let Some(value) = right {
                        let mut immediate = args.clone();
                        *immediate.last_mut().unwrap() = value.to_string();
                        replacement = Line::Op(op.clone(), immediate);
                    }
                }
                let left = known_byte(state, "a");
                let value = match (op.as_str(), left, right) {
                    ("add", Some(left), Some(right)) => Some(left.wrapping_add(right)),
                    ("sub", Some(left), Some(right)) => Some(left.wrapping_sub(right)),
                    ("and", Some(left), Some(right)) => Some(left & right),
                    ("or", Some(left), Some(right)) => Some(left | right),
                    ("xor", Some(left), Some(right)) => Some(left ^ right),
                    _ => None,
                };
                if let Some(value) = value {
                    if flags_dead {
                        replacement = Line::Op("ld".into(), vec!["a".into(), value.to_string()]);
                    }
                    result = Some(("a", vec![Value::Byte(value)]));
                } else if matches!(
                    (op.as_str(), right),
                    ("add" | "sub" | "or" | "xor", Some(0)) | ("and", Some(255))
                ) {
                    result = Some(("a", vec![state.bytes[0].clone()]));
                }
            }
        } else if op == "ex" && args == &["de", "hl"] {
            let [low, high] = pair("hl").unwrap();
            let old_hl = [state.bytes[low].clone(), state.bytes[high].clone()];
            let [low, high] = pair("de").unwrap();
            let old_de = [state.bytes[low].clone(), state.bytes[high].clone()];
            for (id, value) in pair("hl").unwrap().into_iter().zip(old_de) {
                state.bytes[id] = value;
            }
            for (id, value) in pair("de").unwrap().into_iter().zip(old_hl) {
                state.bytes[id] = value;
            }
            return vec![replacement];
        }
    }
    let output = forward_state(&[replacement], slots, state, true);
    if let Some((register, values)) = result {
        let ids = reg8(register)
            .map(|id| vec![id])
            .unwrap_or_else(|| pair(register).unwrap().to_vec());
        for (id, value) in ids.into_iter().zip(values) {
            state.bytes[id] = value;
        }
    }
    output
}

fn combine_instructions(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    if lines.is_empty() {
        return Vec::new();
    }
    let live = combine_liveness(lines, slots, options);
    if let Some(smaller) =
        local_spills::direct_pairs(lines, &live).or_else(|| immediates::apply(lines, &live))
    {
        return smaller;
    }
    let edges = successors(lines);
    let mut leaders = BTreeSet::from([0]);
    for (at, line) in lines.iter().enumerate() {
        if matches!(line, Line::Label(_)) {
            leaders.insert(at);
        }
        if (matches!(line, Line::IndirectJump(_))
            || matches!(line, Line::Op(op, _) if matches!(op.as_str(), "jp" | "jr" | "ret" | "djnz")))
            && at + 1 < lines.len()
        {
            leaders.insert(at + 1);
        }
    }
    let starts: Vec<_> = leaders.into_iter().collect();
    let ends: Vec<_> = starts
        .iter()
        .copied()
        .skip(1)
        .chain([lines.len()])
        .collect();
    let mut owner = vec![0; lines.len()];
    for (block, (&start, &end)) in starts.iter().zip(&ends).enumerate() {
        owner[start..end].fill(block);
    }
    let mut predecessors = vec![Vec::new(); starts.len()];
    for (block, &end) in ends.iter().enumerate() {
        for &next in &edges[end - 1] {
            predecessors[owner[next]].push(block);
        }
    }
    let initial = Facts::initial(slots);
    let mut incoming = vec![None; starts.len()];
    let mut outgoing: Vec<Option<Facts>> = vec![None; starts.len()];
    let mut converged = false;
    for _ in 0..starts.len().saturating_mul(2).saturating_add(8).min(128) {
        let mut changed = false;
        for block in 0..starts.len() {
            let mut sources: Vec<_> = predecessors[block]
                .iter()
                .filter_map(|&previous| outgoing[previous].as_ref())
                .collect();
            if block == 0 || !options.cfg_registers {
                sources.push(&initial);
            }
            let Some(input) = Facts::meet(&sources) else {
                continue;
            };
            let mut registers = input.restore(slots);
            for line in &lines[starts[block]..ends[block]] {
                let _ = combine_step(line, slots, &mut registers, None);
            }
            let output = Facts::save(&mut registers, slots);
            changed |= incoming[block].as_ref() != Some(&input)
                || outgoing[block].as_ref() != Some(&output);
            incoming[block] = Some(input);
            outgoing[block] = Some(output);
        }
        if !changed {
            converged = true;
            break;
        }
    }
    if !converged {
        return lines.to_vec();
    }
    let mut output = Vec::new();
    for block in 0..starts.len() {
        let mut registers = incoming[block].as_ref().unwrap_or(&initial).restore(slots);
        for at in starts[block]..ends[block] {
            let line = &lines[at];
            let fallthrough = matches!(line, Line::Op(op, args) if matches!(op.as_str(), "jp" | "jr")
                && args.last().is_some_and(|target| lines[at+1..].iter()
                    .take_while(|line| matches!(line, Line::Label(_) | Line::Other(_)))
                    .any(|line| matches!(line, Line::Label(name) if name == target))));
            if !fallthrough {
                output.extend(combine_step(line, slots, &mut registers, Some(live[at])));
            }
        }
    }
    local_spills::fold_copies(&mut output, slots, options);
    output
}

/// Exact documented lengths for instructions emitted by this backend. A new or
/// unknown addressing mode disables shortening, rather than guessing a range.
pub(super) fn bytes(line: &Line) -> Option<usize> {
    if matches!(line, Line::IndirectJump(_)) {
        return Some(1);
    }
    let Line::Op(op, args) = line else {
        return Some(0);
    };
    let arg = |n: usize| args.get(n).map(String::as_str);
    if args.iter().any(|arg| indexed(arg)) {
        return indexed_bytes(op, args);
    }
    match op.as_str() {
        "ld" if args.len() == 2 => {
            let (dst, src) = (&args[0], &args[1]);
            if matches!(src.as_str(), "i" | "r") || matches!(dst.as_str(), "i" | "r") {
                return None;
            }
            if args.iter().any(|arg| indexed(arg)) {
                return None;
            }
            if reg8(dst).is_some() {
                if reg8(src).is_some() || matches!(src.as_str(), "(hl)" | "(bc)" | "(de)") {
                    Some(1)
                } else if memory(src).is_some() {
                    (dst == "a").then_some(3)
                } else {
                    Some(2)
                }
            } else if pair(dst).is_some() || dst == "sp" {
                if dst == "sp" && src == "hl" {
                    Some(1)
                } else if memory(src).is_some() {
                    Some(if dst == "hl" { 3 } else { 4 })
                } else {
                    Some(3)
                }
            } else if matches!(dst.as_str(), "(hl)" | "(bc)" | "(de)") {
                Some(if reg8(src).is_some() { 1 } else { 2 })
            } else if memory(dst).is_some() {
                if src == "a" || src == "hl" {
                    Some(3)
                } else if matches!(src.as_str(), "bc" | "de" | "sp") {
                    Some(4)
                } else {
                    None
                }
            } else {
                None
            }
        }
        "inc" | "dec" => arg(0)
            .filter(|name| {
                reg8(name).is_some() || pair(name).is_some() || matches!(*name, "sp" | "(hl)")
            })
            .map(|_| 1),
        "add" if arg(0) == Some("hl") => Some(1),
        "adc" | "sbc" if arg(0) == Some("hl") => Some(2),
        "add" | "adc" | "sbc" | "sub" | "and" | "or" | "xor" | "cp" => args.last().map(|last| {
            if reg8(last).is_some() || last == "(hl)" {
                1
            } else {
                2
            }
        }),
        "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "bit" | "set" | "res" => args
            .last()
            .filter(|name| reg8(name).is_some() || name.as_str() == "(hl)")
            .map(|_| 2),
        "neg" | "ldir" | "lddr" | "ldi" | "ldd" => Some(2),
        "dw" => Some(args.len() * 2),
        "jp" => Some(if arg(0) == Some("(hl)") { 1 } else { 3 }),
        "jr" | "djnz" => Some(2),
        "call" => Some(3),
        "push" | "pop" => arg(0)
            .filter(|name| pair(name).is_some() || *name == "af")
            .map(|_| 1),
        "ex" => ((arg(0) == Some("de") && arg(1) == Some("hl"))
            || (arg(0) == Some("af") && arg(1) == Some("af'"))
            || (arg(0) == Some("(sp)") && arg(1) == Some("hl")))
        .then_some(1),
        "ret" | "nop" | "halt" | "di" | "ei" | "daa" | "cpl" | "scf" | "ccf" | "rlca" | "rrca"
        | "rla" | "rra" => Some(1),
        _ => None,
    }
}

/// Exact code-size model shared with target-local IR selection. Standalone
/// machine-pass test modules do not include that outer emission path.
#[cfg_attr(test, allow(dead_code))]
pub(super) fn encoded_bytes(source: &str) -> Option<usize> {
    source
        .lines()
        .map(Line::parse)
        .try_fold(0usize, |sum, line| Some(sum + bytes(&line)?))
}
fn offsets(lines: &[Line]) -> Option<(Vec<usize>, BTreeMap<String, usize>)> {
    let mut at = 0;
    let mut positions = Vec::new();
    let mut labels = BTreeMap::new();
    for line in lines {
        positions.push(at);
        if let Line::Label(name) = line {
            labels.insert(name.clone(), at);
        }
        at += bytes(line)?;
    }
    Some((positions, labels))
}
fn relative_ranges_valid(lines: &[Line]) -> bool {
    let Some((positions, labels)) = offsets(lines) else {
        return false;
    };
    lines.iter().enumerate().all(|(at, line)| {
        if let Line::Op(op, args) = line {
            if matches!(op.as_str(), "jr" | "djnz") {
                return args
                    .last()
                    .and_then(|name| labels.get(name))
                    .is_some_and(|&target| {
                        (-128..=127).contains(&(target as isize - (positions[at] + 2) as isize))
                    });
            }
        }
        true
    })
}
fn shorten(mut lines: Vec<Line>) -> Vec<Line> {
    // Fall-through jumps have no register/flag effect and need no range proof.
    lines = lines
        .iter()
        .enumerate()
        .filter_map(|(at, line)| {
            if let Line::Op(op, args) = line {
                if op == "jp"
                    && args.len() == 1
                    && lines[at + 1..]
                        .iter()
                        .take_while(|s| matches!(s, Line::Label(_) | Line::Other(_)))
                        .any(|s| matches!(s,Line::Label(name) if name==&args[0]))
                {
                    return None;
                }
            }
            Some(line.clone())
        })
        .collect();
    loop {
        let Some((positions, labels)) = offsets(&lines) else {
            return lines;
        };
        let edges = successors(&lines);
        let live = flag_liveness(&lines, &edges);
        let mut changed = false;
        for at in 0..lines.len().saturating_sub(1) {
            let is_dec = matches!(&lines[at],Line::Op(op,args)if op=="dec"&&args==&["b"]);
            let target = match &lines[at + 1] {
                Line::Op(op, args) if op == "jp" && args.len() == 2 && args[0] == "nz" => {
                    Some(args[1].clone())
                }
                _ => None,
            };
            if is_dec {
                if let Some(target) = target {
                    if let Some(&destination) = labels.get(&target) {
                        let after = edges[at + 1].iter().fold(0, |bits, &to| bits | live[to]);
                        let adjusted =
                            destination as isize - if destination > positions[at] { 2 } else { 0 };
                        let displacement = adjusted - (positions[at] + 2) as isize;
                        if after & (FLAGS & !C) == 0 && (-128..=127).contains(&displacement) {
                            lines[at] = Line::Op("djnz".into(), vec![target]);
                            lines[at + 1] = Line::Other(String::new());
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            continue;
        }
        for at in 0..lines.len() {
            if let Line::Op(op, args) = &lines[at] {
                if op == "jp"
                    && (args.len() == 1
                        || args.len() == 2 && matches!(args[0].as_str(), "z" | "nz" | "c" | "nc"))
                {
                    if let Some(&destination) = args.last().and_then(|name| labels.get(name)) {
                        let adjusted =
                            destination as isize - if destination > positions[at] { 1 } else { 0 };
                        let displacement = adjusted - (positions[at] + 2) as isize;
                        if (-128..=127).contains(&displacement) {
                            lines[at] = Line::Op("jr".into(), args.clone());
                            changed = true;
                        }
                    }
                }
            }
        }
        if !changed {
            return lines;
        }
    }
}

/// Optimize one complete function. Registers and flags remain caller-clobbered;
/// this pass never changes user-memory accesses or arithmetic instructions.
pub(super) fn clean(
    source: &str,
    private_values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
) -> String {
    let mut lines: Vec<_> = source.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return source.to_owned();
    }
    let slots = Slots::new(private_values, pinned, &lines);
    for _ in 0..6 {
        let next = eliminate_stores(&forward(&lines, &slots), &slots);
        if next == lines {
            break;
        }
        lines = next;
    }
    let lines = shorten(lines);
    let mut output = String::new();
    for line in lines {
        let text = line.text();
        if !text.is_empty() {
            output.push_str(&text);
            output.push('\n');
        }
    }
    output
}

pub(super) fn clean_with_options(
    source: &str,
    private_values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> String {
    let baseline = clean_core(source, private_values, pinned, options);
    if !options.instruction_combine {
        return baseline;
    }
    let lines: Vec<_> = baseline.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return baseline;
    }
    let slots = Slots::with_options(private_values, pinned, &lines, options);
    let selected = compact::apply(&lines, &slots, options);
    if selected == lines || !relative_ranges_valid(&selected) {
        return baseline;
    }
    selected.iter().map(|line| line.text() + "\n").collect()
}

fn clean_core(
    source: &str,
    private_values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> String {
    if !complete_dispatches(&source.lines().map(Line::parse).collect::<Vec<_>>()) {
        return source.to_owned();
    }
    if options.flag_reuse {
        let mut baseline_options = options.clone();
        baseline_options.flag_reuse = false;
        let baseline = clean_core(source, private_values, pinned, &baseline_options);
        let lines: Vec<_> = baseline.lines().map(Line::parse).collect();
        let slots = Slots::with_options(private_values, pinned, &lines, options);
        let reused = flags::apply(&lines, &slots, options);
        if reused == lines {
            return baseline;
        }
        let source = reused.iter().map(Line::text).collect::<Vec<_>>().join("\n");
        let candidate = clean_core(&source, private_values, pinned, &baseline_options);
        if matches!((encoded_bytes(&candidate), encoded_bytes(&baseline)),
            (Some(new), Some(old)) if new <= old)
            && relative_ranges_valid(&candidate.lines().map(Line::parse).collect::<Vec<_>>())
        {
            return candidate;
        }
        return baseline;
    }
    if options.word_promotion {
        let mut baseline_options = options.clone();
        baseline_options.word_promotion = false;
        let baseline = clean_core(source, private_values, pinned, &baseline_options);
        let lines: Vec<_> = baseline.lines().map(Line::parse).collect();
        let slots = Slots::with_options(private_values, pinned, &lines, options);
        let promoted = word_promote::apply(&lines, &slots, options);
        let promoted = local_spills::apply(&promoted, &slots, options);
        if promoted == lines {
            return baseline;
        }
        let source = promoted
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n");
        let candidate = clean_core(&source, private_values, pinned, &baseline_options);
        if matches!((encoded_bytes(&candidate), encoded_bytes(&baseline)),
            (Some(new), Some(old)) if new <= old)
            && relative_ranges_valid(&candidate.lines().map(Line::parse).collect::<Vec<_>>())
        {
            return candidate;
        }
        return baseline;
    }
    if options.indexed_addressing {
        let mut baseline_options = options.clone();
        baseline_options.indexed_addressing = false;
        let baseline = clean_core(source, private_values, pinned, &baseline_options);
        let lines: Vec<_> = baseline.lines().map(Line::parse).collect();
        let slots = Slots::with_options(private_values, pinned, &lines, options);
        let rewritten = if options.indexed_trials {
            indexed::apply_trials(&lines, &slots, options)
        } else {
            indexed::apply(&lines, &slots, options)
        };
        if rewritten == lines {
            return baseline;
        }
        let source = rewritten
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n");
        let candidate = clean_core(&source, private_values, pinned, &baseline_options);
        if matches!((encoded_bytes(&candidate), encoded_bytes(&baseline)),
            (Some(new), Some(old)) if new <= old)
            && relative_ranges_valid(&candidate.lines().map(Line::parse).collect::<Vec<_>>())
        {
            return candidate;
        }
        return baseline;
    }
    if options.spill_promotion {
        let mut baseline_options = options.clone();
        baseline_options.spill_promotion = false;
        let baseline = if options.spill_webs {
            // Keep complete-cell allocations already selected, then allocate
            // independent lifetimes from the remaining spills. Splitting a
            // cell must not perturb profitable earlier register choices.
            let mut whole_cell = options.clone();
            whole_cell.spill_webs = false;
            clean_core(source, private_values, pinned, &whole_cell)
        } else {
            clean_core(source, private_values, pinned, &baseline_options)
        };
        let lines: Vec<_> = baseline.lines().map(Line::parse).collect();
        let slots = Slots::with_options(private_values, pinned, &lines, options);
        let promoted = promote::apply(&lines, &slots, options);
        if promoted == lines {
            return baseline;
        }
        let source = promoted
            .iter()
            .map(Line::text)
            .collect::<Vec<_>>()
            .join("\n");
        let candidate = clean_core(&source, private_values, pinned, &baseline_options);
        if matches!((encoded_bytes(&candidate), encoded_bytes(&baseline)),
            (Some(new), Some(old)) if new <= old)
            && relative_ranges_valid(&candidate.lines().map(Line::parse).collect::<Vec<_>>())
        {
            return candidate;
        }
        return baseline;
    }
    if options.address_retention || options.memory_updates || options.branch_fusion {
        let mut baseline_options = options.clone();
        baseline_options.address_retention = false;
        baseline_options.memory_updates = false;
        baseline_options.branch_fusion = false;
        let baseline = clean_core(source, private_values, pinned, &baseline_options);
        let original: Vec<_> = baseline.lines().map(Line::parse).collect();
        let mut lines: Vec<_> = original
            .iter()
            .map(|line| match line {
                Line::Op(op, args) if op == "jr" => Line::Op("jp".into(), args.clone()),
                _ => line.clone(),
            })
            .collect();
        for _ in 0..8 {
            let slots = Slots::with_options(private_values, pinned, &lines, options);
            let mut next = if options.address_retention {
                if options.cfg_registers {
                    forward_cfg(&lines, &slots)
                } else {
                    forward(&lines, &slots)
                }
            } else {
                lines.clone()
            };
            if options.address_retention {
                next = fold_pair_steps(&next);
            }
            if options.branch_fusion {
                next = select::apply(&fold_control_flow(&next), options);
            }
            if options.memory_updates {
                next = update::apply(&next, &slots, options);
            }
            // An update may materialize a formerly direct private address.
            // Recompute pinned physical cells before any further forwarding.
            let slots = Slots::with_options(private_values, pinned, &next, options);
            if options.instruction_combine {
                next = combine_instructions(&next, &slots, options);
            }
            next = eliminate_register_writes(&eliminate_stores(&next, &slots), &slots, options);
            if next == lines {
                break;
            }
            lines = next;
        }
        let lines = shorten(lines);
        let size = |lines: &[Line]| {
            lines
                .iter()
                .try_fold(0usize, |sum, line| Some(sum + bytes(line)?))
        };
        if !relative_ranges_valid(&lines)
            || !matches!((size(&lines), size(&original)), (Some(after), Some(before)) if after <= before)
        {
            return baseline;
        }
        return lines
            .into_iter()
            .map(|line| line.text())
            .filter(|text| !text.is_empty())
            .map(|text| text + "\n")
            .collect();
    }
    if options.instruction_combine {
        let mut baseline_options = options.clone();
        baseline_options.instruction_combine = false;
        let baseline = clean_core(source, private_values, pinned, &baseline_options);
        let original: Vec<_> = baseline.lines().map(Line::parse).collect();
        let slots = Slots::new(private_values, pinned, &original);
        // A span can grow while the whole function shrinks. Discard prior JR
        // range decisions and prove them again after the final replacements.
        let mut lines: Vec<_> = original
            .iter()
            .map(|line| match line {
                Line::Op(op, args) if op == "jr" => Line::Op("jp".into(), args.clone()),
                _ => line.clone(),
            })
            .collect();
        for _ in 0..6 {
            let next = eliminate_register_writes(
                &eliminate_stores(&combine_instructions(&lines, &slots, options), &slots),
                &slots,
                options,
            );
            if next == lines {
                break;
            }
            lines = next;
        }
        let lines = shorten(lines);
        // Immediate operands and absolute loads sometimes cost an extra byte
        // when their defining register write remains live. Keep a complete
        // function only when the final assembled-length model proves no growth.
        let size = |lines: &[Line]| {
            lines
                .iter()
                .try_fold(0usize, |sum, line| Some(sum + bytes(line)?))
        };
        if !relative_ranges_valid(&lines)
            || !matches!((size(&lines), size(&original)), (Some(after), Some(before)) if after <= before)
        {
            return baseline;
        }
        return lines
            .into_iter()
            .map(|line| line.text())
            .filter(|text| !text.is_empty())
            .map(|text| text + "\n")
            .collect();
    }
    if !options.cfg_registers {
        return clean(source, private_values, pinned);
    }
    let mut lines: Vec<_> = source.lines().map(Line::parse).collect();
    let slots = Slots::new(private_values, pinned, &lines);
    for _ in 0..6 {
        let next = eliminate_register_writes(
            &eliminate_stores(&forward_cfg(&lines, &slots), &slots),
            &slots,
            options,
        );
        if next == lines {
            break;
        }
        lines = next;
    }
    let mut output = String::new();
    for line in shorten(lines) {
        let text = line.text();
        if !text.is_empty() {
            output.push_str(&text);
            output.push('\n');
        }
    }
    output
}
