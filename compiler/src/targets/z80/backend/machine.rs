//! Local Z80 value numbering and control-flow-aware snapshot elimination.
//!
//! Only the explicit private-value map identifies compiler-owned memory. Every
//! byte is keyed by its physical slot, so differently named overlaid values and
//! overlapping byte/word accesses cannot create false independence. Only
//! the ordinary-load pass may eliminate redundant user reads after checking
//! alias and volatility barriers. Bulk instruction operands remain pinned.
use std::collections::{BTreeMap, BTreeSet};
#[path = "block_search.rs"]
pub(super) mod block_search;
#[path = "compact.rs"]
mod compact;
#[path = "countdown.rs"]
mod countdown;
#[path = "flags.rs"]
mod flags;
#[path = "hot_words.rs"]
pub(super) mod hot_words;
#[path = "immediates.rs"]
mod immediates;
#[path = "indexed.rs"]
mod indexed;
#[path = "joins.rs"]
mod joins;
#[path = "local_spills.rs"]
mod local_spills;
#[path = "loop_spills.rs"]
mod loop_spills;
#[path = "predicate.rs"]
mod predicate;
#[path = "promote.rs"]
mod promote;
#[path = "recompute.rs"]
mod recompute;
#[path = "relative_table.rs"]
pub(super) mod relative_table;
#[path = "reloads.rs"]
mod reloads;
#[path = "select.rs"]
mod select;
#[path = "shift_in.rs"]
mod shift_in;
#[path = "stack_spills.rs"]
pub(super) mod stack_spills;
#[path = "timing.rs"]
pub(super) mod timing;
#[path = "update.rs"]
mod update;
#[path = "walk.rs"]
mod walk;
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
    /// Absolute addresses guaranteed by the target, independent of placement.
    pub fixed_bases: std::sync::Arc<BTreeMap<String, u16>>,
    /// Additional instruction selection. Kept separate so the established
    /// register/dataflow pass remains a reproducible comparison baseline.
    pub instruction_combine: bool,
    pub address_retention: bool,
    pub block_search: bool,
    pub memory_updates: bool,
    pub branch_fusion: bool,
    pub spill_promotion: bool,
    pub spill_webs: bool,
    pub indexed_addressing: bool,
    pub indexed_trials: bool,
    pub word_promotion: bool,
    pub flag_reuse: bool,
    pub ordinary_loads: bool,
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
    pub(super) fn text(&self) -> String {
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

fn operands<'a>(line: &'a Line, op: &str) -> Option<&'a [String]> {
    match line {
        Line::Op(name, args) if name == op => Some(args),
        _ => None,
    }
}

fn jump(line: &Line) -> Option<&[String]> {
    operands(line, "jr").or_else(|| operands(line, "jp"))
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
        ("pop", [dst]) if dst == "ix" => Some(2),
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
                    // A word starting at the final byte of one slot also
                    // touches the next physical byte. slot_access cannot
                    // represent a transfer spanning two separate symbols.
                    if !direct_private && width == 2 {
                        if let Some(low) =
                            memory(arg).and_then(|address| result.address(address, 1))
                        {
                            result.pinned.insert(low + 1);
                        }
                    }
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
        slots.retain_private = options.address_retention && options.isolated_frame;
        slots
    }

    /// A nonescaping frame can qualify one lifetime at a time. In that
    /// case the allocator must reject unknown accesses within the lifetime.
    fn can_promote_frame(&self, options: &MachineOptions) -> bool {
        self.retain_private || (options.private_frame && options.address_retention)
    }

    /// Keep the object identity and bounds together. In particular a
    /// pointer operand such as (hl) is never a distinct named object.
    fn global_range(&self, line: &Line) -> Option<(&str, std::ops::Range<usize>)> {
        let sizes = self.global_sizes.as_ref()?;
        let [dst, src] = operands(line, "ld")? else {
            return None;
        };
        let (address, register) = if let Some(address) = memory(dst) {
            (address, src)
        } else {
            (memory(src)?, dst)
        };
        if !address.starts_with("__eb_obj_") {
            return None;
        }
        let KnownWord::Address(name, offset) = KnownWord::parse(address)? else {
            return None;
        };
        let width = if register == "a" {
            1
        } else if pair(register).is_some() || register == "ix" {
            2
        } else {
            return None;
        };
        let (key, &size) = sizes.get_key_value(&name)?;
        let start = usize::from(offset);
        (start + width <= size).then_some((key, start..start + width))
    }
    fn global_access(&self, line: &Line) -> bool {
        self.global_range(line).is_some()
    }
    fn global_byte(&self, word: &KnownWord) -> bool {
        let Some(sizes) = &self.global_sizes else {
            return false;
        };
        let KnownWord::Address(name, offset) = word else {
            return false;
        };
        name.starts_with("__eb_obj_")
            && sizes
                .get(name)
                .is_some_and(|&size| usize::from(*offset) < size)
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
    fn invalidate_registers(&mut self, writes: u8) {
        for i in 0..self.bytes.len() {
            if writes & (1 << i) != 0 {
                self.bytes[i] = self.fresh();
            }
        }
        self.addresses.clear();
    }
    fn reset(&mut self) {
        self.invalidate_registers(REGISTERS);
        self.memory.clear();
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
        let (delta, limit) = if let (Some(current), Some(wanted)) = (
            self.addresses.get(&self.pair_values(name)),
            self.addresses
                .get(&[desired[0].clone(), desired[1].clone()]),
        ) {
            if current.0 != wanted.0 {
                return None;
            }
            (wanted.1.wrapping_sub(current.1) as i16, 4u16)
        } else {
            let current = KnownWord::from_pair(self, name)?;
            let wanted = match (&desired[0], &desired[1]) {
                (Value::Byte(low), Value::Byte(high)) => {
                    KnownWord::Number(u16::from_le_bytes([*low, *high]))
                }
                (Value::Expression(low, 0), Value::Expression(high, 1)) if low == high => {
                    KnownWord::parse(low)?
                }
                _ => return None,
            };
            let delta = match (current, wanted) {
                (KnownWord::Number(a), KnownWord::Number(b)) => b.wrapping_sub(a) as i16,
                (KnownWord::Address(sa, oa), KnownWord::Address(sb, ob)) if sa == sb => {
                    ob.wrapping_sub(oa) as i16
                }
                _ => return None,
            };
            (delta, 2u16)
        };
        // Pair INC/DEC preserves every flag. Never emit a long adjustment
        // sequence: a normal word load costs three or four instruction bytes.
        (delta != 0 && delta.unsigned_abs() <= limit).then(|| {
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
        } else {
            for &byte in &slots.pinned {
                self.memory.remove(&byte);
            }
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

/// Include dispatch successors and symbols inside expressions such as
/// LOW(label+1). Only compiler-private labels can be discarded. All other
/// labels can be entry points outside this function.
pub(super) fn label_operands(line: &Line) -> impl Iterator<Item = &str> {
    let args = match line {
        Line::Op(_, args) | Line::IndirectJump(args) => args.as_slice(),
        _ => &[],
    };
    args.iter()
        .filter(|arg| arg.contains("__eb_label_"))
        .flat_map(|arg| arg.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_'))
        .filter(|token| token.starts_with("__eb_label_"))
}

fn block_references(lines: &[Line]) -> BTreeSet<&str> {
    lines.iter().flat_map(label_operands).collect()
}

// A branch around a bare RET can become a conditional RET. Only cross
// whitespace here. The caller has removed private fallthrough labels.
fn fold_early_returns(lines: &mut [Line]) {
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
        while matches!(lines.get(ret),Some(Line::Other(s)) if s.trim().is_empty()) {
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
    // Frontend block boundaries with no incoming edge are fallthroughs.
    // Removing them exposes branch inversion, return folding and straight-
    // line register lifetimes. clean_core requires complete dispatch metadata.
    let incoming = block_references(lines);
    let mut output: Vec<_> = lines
        .iter()
        .filter(|line| {
            !matches!(line, Line::Label(name)
            if name.starts_with("__eb_label_") && !incoming.contains(name.as_str()))
        })
        .cloned()
        .collect();
    let labels: BTreeSet<_> = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(label) => Some(label.as_str()),
            _ => None,
        })
        .collect();
    for at in 0..output.len() {
        let Line::Op(op, args) = &output[at] else {
            continue;
        };
        if !matches!(op.as_str(), "jp" | "jr") || args.len() != 2 {
            continue;
        }
        let Some(inverse) = inverse_condition(&args[0]) else {
            continue;
        };
        let Some(next) =
            (at + 1..output.len()).find(|&index| !matches!(output[index], Line::Other(_)))
        else {
            continue;
        };
        let Line::Op(next_op, target) = &output[next] else {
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
        } else if output[next + 1..]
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
    // Folding the last incoming branch to a return can leave the old
    // epilogue immediately after an unconditional transfer. A label,
    // even a private one, still protects an independent entry.
    output.dedup_by(|line, prev| {
        matches!(line, Line::Op(op, args) if op == "ret" && args.is_empty())
            && matches!(prev, Line::Op(op, args)
                if op == "ret" && args.is_empty()
                    || matches!(op.as_str(), "jp" | "jr") && args.len() == 1)
    });
    output
}
fn forward_state(
    lines: &[Line],
    slots: &Slots<'_>,
    state: &mut Registers,
    retain_control: bool,
) -> Vec<Line> {
    let mut output = Vec::new();
    forward_into(lines, slots, state, retain_control, &mut output);
    output
}

fn forward_into(
    lines: &[Line],
    slots: &Slots<'_>,
    state: &mut Registers,
    retain_control: bool,
    output: &mut Vec<Line>,
) {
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
            if indexed_bytes(op, args).is_some() {
                // IX itself is outside the byte equality partition. Preserve
                // unrelated registers, but always emit the indexed access.
                if indexed_address(src).is_some() {
                    state.write_reg(dst);
                } else if indexed_address(dst).is_some() {
                    state.user_write(slots);
                }
                output.push(line.clone());
                continue;
            }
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
                        state.load(dst, values, line, output);
                    } else {
                        // Every user/MMIO read remains an actual read.
                        state.write_reg(dst);
                        output.push(line.clone());
                    }
                } else if width == 1 && reg8(src).is_some() {
                    let value = state.bytes[reg8(src).unwrap()].clone();
                    state.load(dst, vec![value], line, output);
                } else if width == 2 && pair(src).is_some() {
                    let values = pair(src)
                        .unwrap()
                        .iter()
                        .map(|&r| state.bytes[r].clone())
                        .collect();
                    state.load(dst, values, line, output);
                } else {
                    let values = (0..width)
                        .map(|byte| Registers::immediate(src, byte as u8))
                        .collect();
                    state.load(dst, values, line, output);
                }
            } else if let Some(address) = memory(dst) {
                let ids = reg8(src)
                    .map(|r| vec![r])
                    .or_else(|| pair(src).map(Vec::from));
                let hl_target = (address == "hl")
                    .then(|| KnownWord::from_pair(state, "hl"))
                    .flatten();
                if let Some(ids) = ids {
                    if let Some(at) = slots.address(address, ids.len()) {
                        for (byte, r) in ids.into_iter().enumerate() {
                            state.memory.insert(at + byte, state.bytes[r].clone());
                        }
                    } else if let Some(KnownWord::Number(n)) = hl_target {
                        let cell = usize::from(n);
                        if slots.cells.binary_search(&cell).is_ok() {
                            state.memory.remove(&cell);
                        } else if !slots.retain_private {
                            state.user_write(slots);
                        }
                    } else if hl_target.as_ref().is_some_and(|w| slots.global_byte(w)) {
                        // Store through HL proven inside a declared global object.
                    } else if !slots.retain_private && !slots.global_access(line) {
                        state.user_write(slots);
                    }
                } else if let Some(KnownWord::Number(n)) = hl_target {
                    let cell = usize::from(n);
                    if slots.cells.binary_search(&cell).is_ok() {
                        state.memory.remove(&cell);
                    } else {
                        state.user_write(slots);
                    }
                } else if hl_target.as_ref().is_some_and(|w| slots.global_byte(w)) {
                    // Immediate byte store through HL proven inside a declared global object.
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
                let last = args.last().map(String::as_str).unwrap_or("");
                let self_zero = matches!(op.as_str(), "xor" | "sub") && last == "a";
                let same_as_a = reg8(last).is_some_and(|r| state.bytes[r] == state.bytes[0]);
                let unchanged = (matches!(op.as_str(), "or" | "and") && same_as_a)
                    || matches!(
                        (op.as_str(), last),
                        ("or" | "xor" | "add" | "sub", "0") | ("and", "255")
                    );
                if self_zero {
                    state.bytes[0] = Value::Byte(0);
                } else if !unchanged {
                    state.write_reg("a");
                }
            }
            "inc" | "dec" | "rl" | "rr" | "rlc" | "rrc" | "sla" | "sra" | "srl" | "set" | "res" => {
                if let Some(dst) = args.last() {
                    if dst == "(hl)" {
                        if let Some(word) = KnownWord::from_pair(state, "hl") {
                            if let Some(cell) = slots.address(&word.text(), 1) {
                                state.memory.remove(&cell);
                            } else if let KnownWord::Number(n) = word {
                                let cell = usize::from(n);
                                if slots.cells.binary_search(&cell).is_ok() {
                                    state.memory.remove(&cell);
                                } else {
                                    state.user_write(slots);
                                }
                            } else if !slots.global_byte(&word) {
                                state.user_write(slots);
                            }
                        } else {
                            state.user_write(slots);
                        }
                    } else if indexed_address(dst).is_some() {
                        state.user_write(slots);
                    } else if memory(dst).is_some() {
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
            "ex" if args == &["de", "hl"] => {
                let [hl_l, hl_h] = pair("hl").unwrap();
                let [de_l, de_h] = pair("de").unwrap();
                state.bytes.swap(hl_l, de_l);
                state.bytes.swap(hl_h, de_h);
                state.addresses.clear();
            }
            "pop" if args.len() == 1 => {
                if pair(&args[0]).is_some() {
                    state.write_reg(&args[0]);
                } else if args[0] == "af" {
                    state.write_reg("a");
                } else if !matches!(args[0].as_str(), "ix" | "iy") {
                    // Neither index register participates in the byte
                    // equality partition. An indexed read is always emitted.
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
    forward_from_entries(lines, slots, |_| false)
}

fn forward_from_entries(
    lines: &[Line],
    slots: &Slots<'_>,
    external_entry: impl Fn(&str) -> bool,
) -> Vec<Line> {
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
    let entries: Vec<_> = starts
        .iter()
        .map(|&at| at == 0 || matches!(&lines[at], Line::Label(name) if external_entry(name)))
        .collect();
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
            if entries[block] {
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

fn label_indices(lines: &[Line]) -> BTreeMap<&str, usize> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| match line {
            Line::Label(name) => Some((name.as_str(), i)),
            _ => None,
        })
        .collect()
}

fn successors(lines: &[Line]) -> Vec<Vec<usize>> {
    let labels = label_indices(lines);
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

/// A former call is no longer a barrier. Reuse the register analysis, but
/// supply no private memory slots after frame overlay. Branch targets have
/// explicit predecessors. Public symbols, outlined calls and address-taken
/// labels also have callers with unknown register contents.
fn forward_registers(lines: &[Line]) -> Option<Vec<Line>> {
    let entries: BTreeSet<_> = lines
        .iter()
        .filter(
            |line| !matches!(line, Line::Op(op, _) if matches!(op.as_str(), "jp" | "jr" | "djnz")),
        )
        .flat_map(label_operands)
        .collect();
    let values = BTreeMap::new();
    let slots = Slots::new(&values, &BTreeSet::new(), &[]);
    let forwarded = forward_from_entries(lines, &slots, |name| {
        !name.starts_with("__eb_label_") || entries.contains(name)
    });
    let size = |body: &[Line]| body.iter().map(bytes).sum::<Option<usize>>();
    (size(&forwarded)? < size(lines)? && relative_ranges_valid(&forwarded)).then_some(forwarded)
}

/// Link-time passes on private byte-returning functions. Inlining a
/// predicate can expose a scratch register for a surrounding counted loop.
pub(super) fn private_bytes(
    code: &str,
    private: &BTreeSet<&str>,
    hot: impl Fn(&str) -> bool,
) -> Option<String> {
    if private.is_empty() || code.contains("__eb_label_inlined_") {
        return None;
    }
    let mut lines: Vec<_> = code.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return None;
    }
    let inlined = predicate::inline(&mut lines, private, hot);
    if let Some(scans) = countdown::apply(&lines, private) {
        lines = scans;
    } else if !inlined {
        return None;
    }
    let lines = forward_registers(&lines).unwrap_or(lines);
    Some(lines.iter().map(|line| line.text() + "\n").collect())
}

fn reaches_self_while_active(start: usize, edges: &[Vec<usize>], active: &[bool]) -> bool {
    let mut seen = vec![false; active.len()];
    let mut pending = Vec::new();
    for &next in &edges[start] {
        if active[next] && !seen[next] {
            seen[next] = true;
            pending.push(next);
        }
    }
    while let Some(at) = pending.pop() {
        if at == start {
            return true;
        }
        for &next in &edges[at] {
            if active[next] && !seen[next] {
                seen[next] = true;
                pending.push(next);
            }
        }
    }
    false
}

pub(super) fn complete_dispatches(lines: &[Line]) -> bool {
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
    // The generated nonreturning trap consumes only the stored site ID.
    if target == "__eb_contract_fail" {
        return 0;
    }
    options
        .calls
        .get(target)
        .map_or(REGISTERS, |call| named_registers(&call.argument_registers))
}
fn call_writes(target: &str, options: &MachineOptions) -> u8 {
    if target == "__eb_contract_fail" {
        return 0;
    }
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
        "cpir" => (
            register_mask("a") | register_mask("bc") | register_mask("hl"),
            register_mask("bc") | register_mask("hl"),
            false,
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
    let (after, effects) = instruction_liveness(lines, slots, options);
    lines
        .iter()
        .zip(after)
        .zip(effects)
        .filter_map(|((line, live), effect)| {
            if effect.removable
                && effect.write.registers & live.registers == 0
                && effect.write.flags & live.flags == 0
            {
                return None;
            }
            if effect.removable && effect.write.flags == 0 {
                if let Line::Op(op, args) = line {
                    if op == "ld" && args.len() == 2 {
                        if let (Some([lo, hi]), Some(val)) = (pair(&args[0]), number(&args[1])) {
                            let lo_live = live.registers & (1 << lo) != 0;
                            let hi_live = live.registers & (1 << hi) != 0;
                            let [lo_b, hi_b] = val.to_le_bytes();
                            if lo_live && !hi_live {
                                return Some(Line::Op(
                                    "ld".into(),
                                    vec![reg_name(lo).into(), lo_b.to_string()],
                                ));
                            }
                            if !lo_live && hi_live {
                                return Some(Line::Op(
                                    "ld".into(),
                                    vec![reg_name(hi).into(), hi_b.to_string()],
                                ));
                            }
                        }
                    }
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
        "bit" | "cpir" => (0, FLAGS & !C),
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

/// Register liveness also treats undocumented X/Y bits as observable through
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
            | "cpl" | "scf" | "ccf" | "bit" | "cpir" | "ldir" | "lddr" | "ldi" | "ldd" => true,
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
    instruction_liveness(lines, slots, options).0
}

struct InstructionEffects {
    read: CombineLive,
    write: CombineLive,
    removable: bool,
}

/// Compute both masks in the same fixed point. Dead-write elimination and
/// instruction selection must agree on which flags cross a call boundary.
fn instruction_liveness(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> (Vec<CombineLive>, Vec<InstructionEffects>) {
    let effects = instruction_effects(lines, slots, options);
    (solve_liveness(&successors(lines), &effects), effects)
}

fn instruction_effects(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
) -> Vec<InstructionEffects> {
    let labels = lines
        .iter()
        .filter_map(|line| match line {
            Line::Label(name) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    lines
        .iter()
        .map(|line| {
            let (read, write, removable) = register_effects(line, slots, options, &labels);
            // A known C callee has no flag arguments. Runtime helpers and
            // conditional calls still use the conservative flag model.
            let (flag_read, flag_write) = match line {
                Line::Op(op, args)
                    if op == "call" && args.len() == 1 && options.calls.contains_key(&args[0]) =>
                {
                    (0, u8::MAX)
                }
                // A tail transfer has no successor in this function. An
                // unknown callee may read flags, even through a local exit.
                Line::Op(op, args)
                    if matches!(op.as_str(), "jp" | "jr" | "djnz")
                        && args.last().is_some_and(|target| {
                            !labels.contains(target.as_str())
                                && !options.calls.contains_key(target)
                                && target != "__eb_contract_fail"
                        }) =>
                {
                    (u8::MAX, 0)
                }
                _ => combine_flag_effects(line),
            };
            InstructionEffects {
                read: CombineLive {
                    registers: read,
                    flags: flag_read,
                },
                write: CombineLive {
                    registers: write,
                    flags: flag_write,
                },
                removable,
            }
        })
        .collect()
}

fn solve_liveness(edges: &[Vec<usize>], effects: &[InstructionEffects]) -> Vec<CombineLive> {
    let mut before = vec![CombineLive::default(); edges.len()];
    let mut after = before.clone();
    loop {
        let mut changed = false;
        for at in (0..edges.len()).rev() {
            let next = edges[at]
                .iter()
                .fold(CombineLive::default(), |mut next, &to| {
                    next.registers |= before[to].registers;
                    next.flags |= before[to].flags;
                    next
                });
            let effect = &effects[at];
            let input = CombineLive {
                registers: effect.read.registers | (next.registers & !effect.write.registers),
                flags: effect.read.flags | (next.flags & !effect.write.flags),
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
#[derive(Clone, PartialEq, Eq)]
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
                if flags_dead {
                    if matches!(
                        (op.as_str(), right),
                        ("add" | "sub" | "or" | "xor", Some(0)) | ("and", Some(255))
                    ) {
                        return Vec::new();
                    }
                    if reg8(operand).is_some()
                        && matches!(
                            (op.as_str(), left),
                            ("add" | "or" | "xor", Some(0)) | ("and", Some(255))
                        )
                    {
                        replacement = Line::Op("ld".into(), vec!["a".into(), operand.clone()]);
                    }
                }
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

fn try_relative_pointer_step(
    lines: &[Line],
    at: usize,
    end: usize,
    live: &[CombineLive],
    slots: &Slots<'_>,
    registers: &mut Registers,
) -> Option<(usize, Vec<Line>)> {
    if !registers.address_retention || at + 1 >= end {
        return None;
    }
    let Line::Op(op0, a0) = &lines[at] else {
        return None;
    };
    if op0 != "ld" || a0.len() != 2 || a0[0] != "hl" {
        return None;
    }
    let addr = memory(&a0[1])?;
    let cell = slots.address(addr, 2).filter(|&c| !slots.pinned(c, 2))?;
    let ptr_vals = [registers.read_memory(cell), registers.read_memory(cell + 1)];
    let &(ptr_base, ptr_off) = registers.addresses.get(&ptr_vals)?;
    let &(hl_base, hl_off) = registers.addresses.get(&registers.pair_values("hl"))?;
    if hl_base != ptr_base {
        return None;
    }

    // Match either:
    //   `ld hl,(ptr) / add hl,rr`  (setup_len = 0, rr already holds constant k2)
    // or:
    //   `ld hl,(ptr) / ld rr|r_lo, imm / add hl,rr`  (setup_len = 1)
    let mut matched: Option<(usize, &str, u16)> = None;
    if let Line::Op(add_op, add_args) = &lines[at + 1] {
        if add_op == "add"
            && add_args.len() == 2
            && add_args[0] == "hl"
            && matches!(add_args[1].as_str(), "de" | "bc")
        {
            if let Some(KnownWord::Number(k2)) = KnownWord::from_pair(registers, &add_args[1]) {
                matched = Some((0, add_args[1].as_str(), k2));
            }
        }
    }
    if matched.is_none() && at + 2 < end {
        if let (Line::Op(ld_op, ld_args), Line::Op(add_op, add_args)) =
            (&lines[at + 1], &lines[at + 2])
        {
            if ld_op == "ld"
                && ld_args.len() == 2
                && add_op == "add"
                && add_args.len() == 2
                && add_args[0] == "hl"
                && matches!(add_args[1].as_str(), "de" | "bc")
            {
                let p_name = add_args[1].as_str();
                let [p_lo, p_hi] = pair(p_name).unwrap();
                if let Some(imm_n) = number(&ld_args[1]) {
                    if ld_args[0] == p_name {
                        matched = Some((1, p_name, imm_n));
                    } else if ld_args[0] == reg_name(p_lo) && imm_n <= 255 {
                        if let Value::Byte(hi_b) = registers.bytes[p_hi] {
                            matched = Some((1, p_name, u16::from_le_bytes([imm_n as u8, hi_b])));
                        }
                    }
                }
            }
        }
    }

    let (setup_len, p_name, k2) = matched?;
    let add_idx = at + 1 + setup_len;
    if live[add_idx].flags != 0 {
        return None;
    }
    let target_off = ptr_off.wrapping_add(k2);
    let delta_u16 = target_off.wrapping_sub(hl_off);
    let delta_i16 = delta_u16 as i16;
    let [p_lo, p_hi] = pair(p_name).unwrap();

    if (-4..=4).contains(&delta_i16) {
        let mut out = Vec::new();
        if setup_len == 1 {
            out.extend(combine_step(
                &lines[at + 1],
                slots,
                registers,
                Some(live[at + 1]),
            ));
        }
        for _ in 0..delta_i16.unsigned_abs() {
            let step = Line::Op(
                if delta_i16 > 0 { "inc" } else { "dec" }.into(),
                vec!["hl".into()],
            );
            out.extend(combine_step(&step, slots, registers, None));
        }
        return Some((2 + setup_len, out));
    }

    // Larger displacement: replace `ld hl,(ptr)` + offset setup + `add hl,rr`
    // with a relative delta add onto `hl` whenever the modified half(ves) of `rr`
    // are dead after `add hl,rr` and the replacement is strictly smaller!
    let old_bytes: usize = lines[at..=add_idx].iter().filter_map(bytes).sum();
    if delta_u16 <= 255
        && registers.bytes[p_hi] == Value::Byte(0)
        && live[add_idx].registers & (1 << p_lo) == 0
        && 3 < old_bytes
    {
        let mut out = Vec::new();
        let ld_delta = Line::Op(
            "ld".into(),
            vec![reg_name(p_lo).into(), delta_u16.to_string()],
        );
        let add_line = Line::Op("add".into(), vec!["hl".into(), p_name.into()]);
        out.extend(combine_step(&ld_delta, slots, registers, None));
        out.extend(combine_step(&add_line, slots, registers, None));
        return Some((2 + setup_len, out));
    }
    if live[add_idx].registers & register_mask(p_name) == 0 && 4 < old_bytes {
        let mut out = Vec::new();
        let ld_delta = Line::Op("ld".into(), vec![p_name.into(), delta_u16.to_string()]);
        let add_line = Line::Op("add".into(), vec!["hl".into(), p_name.into()]);
        out.extend(combine_step(&ld_delta, slots, registers, None));
        out.extend(combine_step(&add_line, slots, registers, None));
        return Some((2 + setup_len, out));
    }
    None
}

fn combine_instructions(lines: &[Line], slots: &Slots<'_>, options: &MachineOptions) -> Vec<Line> {
    combine_instructions_inner(lines, slots, options, false)
}

fn combine_instructions_inner(
    lines: &[Line],
    slots: &Slots<'_>,
    options: &MachineOptions,
    after_promotion: bool,
) -> Vec<Line> {
    if lines.is_empty() {
        return Vec::new();
    }
    let live = combine_liveness(lines, slots, options);
    if let Some(smaller) =
        local_spills::direct_pairs(lines, &live).or_else(|| immediates::apply(lines, &live))
    {
        return smaller;
    }
    // Earlier passes still need the original spills to see both the loop
    // counter and stride. Once those assignments are settled, forward a
    // surviving copy through known calls, in analysis and emission alike.
    let step = |line: &Line, state: &mut Registers, live| {
        if after_promotion {
            if let Some([target] | [_, target]) = operands(line, "call") {
                if options.calls.contains_key(target) {
                    // A conditional call keeps only facts true on both paths.
                    // Frame isolation and register preservation are independent.
                    state.user_write(slots);
                    state.invalidate_registers(call_writes(target, options));
                    return vec![line.clone()];
                }
            }
        }
        combine_step(line, slots, state, live)
    };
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
                let _ = step(line, &mut registers, None);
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
        let mut at = starts[block];
        while at < ends[block] {
            if after_promotion {
                if let Some((consumed, stepped)) =
                    try_relative_pointer_step(lines, at, ends[block], &live, slots, &mut registers)
                {
                    output.extend(stepped);
                    at += consumed;
                    continue;
                }
            }
            let line = &lines[at];
            let fallthrough = matches!(line, Line::Op(op, args) if matches!(op.as_str(), "jp" | "jr")
                && args.last().is_some_and(|target| lines[at+1..].iter()
                    .take_while(|line| matches!(line, Line::Label(_) | Line::Other(_)))
                    .any(|line| matches!(line, Line::Label(name) if name == target))));
            if !fallthrough {
                output.extend(step(line, &mut registers, Some(live[at])));
            }
            at += 1;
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
        "neg" | "cpir" | "ldir" | "lddr" | "ldi" | "ldd" => Some(2),
        "dw" => Some(args.len() * 2),
        "db" if args.iter().all(|arg| {
            arg.split_once('-').is_some_and(|(a, b)| {
                [a, b].iter().all(|label| {
                    label.starts_with("__eb_label_")
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                })
            })
        }) =>
        {
            Some(args.len())
        }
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
pub(super) fn offsets(lines: &[Line]) -> Option<(Vec<usize>, BTreeMap<String, usize>)> {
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
pub(super) fn relative_ranges_valid(lines: &[Line]) -> bool {
    let Some((positions, labels)) = offsets(lines) else {
        return false;
    };
    lines.iter().enumerate().all(|(at, line)| {
        if let Line::Op(op, args) = line {
            if op == "db" {
                // A switch entry is an unsigned displacement from its
                // lowest target. Check it again after whole-image layout.
                return args.iter().all(|edge| {
                    let Some((target, base)) = edge.split_once('-') else {
                        return false;
                    };
                    labels
                        .get(target)
                        .zip(labels.get(base))
                        .and_then(|(to, from)| to.checked_sub(*from))
                        .is_some_and(|offset| u8::try_from(offset).is_ok())
                });
            }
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

/// Run after every pass that can eliminate a private slot. Word transfers
/// can span separately named objects and indirect updates expose addresses.
pub(super) fn finish_transfers(
    body: &str,
    values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> Option<String> {
    let lines: Vec<_> = body.lines().map(Line::parse).collect();
    if !complete_dispatches(&lines) {
        return None;
    }
    let joined = options
        .branch_fusion
        .then(|| joins::apply(&lines))
        .flatten();
    let lines = joined.as_deref().unwrap_or(&lines);
    let distances = compact::distances(lines, values, pinned, options);
    let lines = distances.as_deref().unwrap_or(lines);
    // Slot liveness needs the original access widths. A paired load may
    // span two independent byte slots and name only the lower one.
    let scan = loop_spills::apply(lines, values, pinned, options);
    // Moving a cursor store into the loop can expose a private reload
    // on the same fallthrough path as the saved pointer.
    let recomputed = scan.as_deref().and_then(|body| {
        let slots = Slots::with_options(values, pinned, body, options);
        recompute::apply(body, &slots, options).filter(|patch| relative_ranges_valid(patch))
    });
    let lines = recomputed.as_deref().or(scan.as_deref()).unwrap_or(lines);
    let search = block_search::pointer(lines, options);
    let lines = search.as_deref().unwrap_or(lines);
    let indexed = recompute::carry_index(lines, values, pinned, options);
    let lines = indexed.as_deref().unwrap_or(lines);
    let strided = recompute::strided_stores(lines, values, pinned, options);
    let lines = strided.as_deref().unwrap_or(lines);
    let walked = walk::apply(lines, values, pinned, options);
    let lines = walked.as_deref().unwrap_or(lines);
    // Splitting a loop or folding a distance can leave an unused scratch
    // register and expose a direct ALU operand. Recheck before pairing any
    // private byte slots, while their original widths are still available.
    let cleanup = (options.spill_webs
        && (scan.is_some() || distances.is_some() || walked.is_some()))
    .then(|| {
        let slots = Slots::with_options(values, pinned, lines, options);
        let live = eliminate_register_writes(lines, &slots, options);
        compact::apply(&live, &slots, options)
    })
    .filter(|patch| patch.len() < lines.len() && relative_ranges_valid(patch));
    let lines = cleanup.as_deref().unwrap_or(lines);
    let paired = compact::pair_transfers(lines, values, pinned, options);
    let updated = if options.memory_updates {
        update::reuse_addresses(paired.as_deref().unwrap_or(lines), values, pinned, options)
    } else {
        None
    };
    let folded = updated
        .or(paired)
        .or(cleanup)
        .or(walked)
        .or(strided)
        .or(indexed)
        .or(search)
        .or(recomputed)
        .or(scan)
        .or(distances)
        .or(joined)?;
    Some(folded.iter().map(|line| line.text() + "\n").collect())
}

#[test]
fn paired_loads_require_a_complete_dispatch_and_an_uninterrupted_window() {
    let fold = |text: &str| {
        finish_transfers(
            text,
            &BTreeMap::new(),
            &BTreeSet::new(),
            &MachineOptions::default(),
        )
    };
    let load = "ld a,(value)\nld l,a\nld a,(value+1)\nld h,a\n";
    assert!(fold(&format!("{load}ret\n")).is_some());
    assert!(fold(&format!("{load}jp (hl)\n")).is_none());
    assert!(fold(&load.replace("ld l,a", "ld l,a\nentry:")).is_none());
}

pub(super) fn clean_with_options(
    source: &str,
    private_values: &BTreeMap<String, (usize, usize)>,
    pinned: &BTreeSet<String>,
    options: &MachineOptions,
) -> String {
    let first = clean_once(source, private_values, pinned, options);
    if first == source
        || !options.instruction_combine
        || !options.cfg_registers
        || !options.spill_webs
    {
        return first;
    }
    // Late instruction selection can shorten register lifetimes or remove
    // the last read of one half of a word. Give promotion and forwarding one
    // more opportunity, while all private accesses still have their original
    // slot widths. finish_transfers may later pair two distinct byte slots.
    let second = clean_once(&first, private_values, pinned, options);
    if matches!((encoded_bytes(&second), encoded_bytes(&first)),
        (Some(new), Some(old)) if new < old)
    {
        second
    } else {
        first
    }
}

fn clean_once(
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
    let mut slots = Slots::with_options(private_values, pinned, &lines, options);
    // Give promotion first refusal on byte counters. Then fold updates
    // of the remaining memory residents with fresh register liveness.
    let updated = (options.memory_updates && options.private_frame && options.address_retention)
        .then(|| update::apply(&lines, &slots, options, false))
        .filter(|patch| *patch != lines);
    if let Some(patch) = &updated {
        slots = Slots::with_options(private_values, pinned, patch, options);
    }
    let mut selected = updated.unwrap_or_else(|| lines.clone());
    if options.address_retention && options.spill_webs {
        let stepped = combine_instructions_inner(&selected, &slots, options, true);
        if stepped != selected {
            let cleaned =
                eliminate_register_writes(&eliminate_stores(&stepped, &slots), &slots, options);
            if relative_ranges_valid(&cleaned) {
                selected = cleaned;
            }
        }
    }
    if options.address_retention {
        if let Some(patch) = recompute::apply(&selected, &slots, options) {
            selected = patch;
        }
    }
    if let Some(patch) = shift_in::apply(&selected, &slots, options) {
        selected = patch;
    }
    // A load already available on every incoming edge is cheaper to remove
    // than to fold into an ALU operand. Once folded, the independent load
    // and the common arithmetic suffix on the two paths are both hidden.
    if options.ordinary_loads {
        selected = reloads::apply(&selected, &slots, options);
        if options.branch_fusion && !options.calls.is_empty() {
            selected = select::apply(&selected, options, select::Phase::AfterReloads);
        }
    }
    for _ in 0..2 {
        let next = compact::apply(&selected, &slots, options);
        if next == selected {
            break;
        }
        selected = next;
    }
    if options.address_retention && options.spill_webs {
        let post_slots = Slots::with_options(private_values, pinned, &selected, options);
        let pruned = eliminate_register_writes(
            &eliminate_stores(&selected, &post_slots),
            &post_slots,
            options,
        );
        if pruned != selected && relative_ranges_valid(&pruned) {
            let final_slots = Slots::with_options(private_values, pinned, &pruned, options);
            let recompacted = compact::apply(&pruned, &final_slots, options);
            selected = if relative_ranges_valid(&recompacted) {
                recompacted
            } else {
                pruned
            };
        }
    }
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
        // Try splitting the loop before a register becomes committed to
        // a counter for every trip. The guard can keep HL, the stride
        // pair and A live through the skip. Allocate the shorter interval.
        let rotated = if options.instruction_combine
            && options.cfg_registers
            && !options.call_preserved.is_empty()
        {
            loop_spills::apply(&lines, private_values, pinned, options)
        } else {
            None
        };
        let promoted = rotated.unwrap_or_else(|| {
            let slots = Slots::with_options(private_values, pinned, &lines, options);
            promote::apply(&lines, &slots, options)
        });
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
                next = select::apply(&fold_control_flow(&next), options, select::Phase::Layout);
            }
            if options.memory_updates {
                next = update::apply(
                    &next,
                    &slots,
                    options,
                    options.private_frame
                        && options.address_retention
                        && options.instruction_combine,
                );
            }
            // An update may materialize a formerly direct private address.
            // Recompute pinned physical cells before any further forwarding.
            let slots = Slots::with_options(private_values, pinned, &next, options);
            if options.instruction_combine {
                next = combine_instructions(&next, &slots, options);
                // Remove the scratch-pair clobber before allocating spills.
                if let Some(folded) = compact::page_bases(&next, &slots, options) {
                    next = folded;
                }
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
