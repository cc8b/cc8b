//! Bounded indexed memory operations. Keep the original index value
//! live until the access, and never turn arbitrary target addresses or volatile
//! I/O into indexed bus accesses with their additional dummy-read behavior.
use super::*;
use std::cell::OnceCell;

mod scaled;
pub(super) use scaled::ScaledAccess;

struct IndexedOrigin {
    name: String,
    offset: i32,
    index: ValueId,
    maximum: u16,
    formed: usize,
}

#[derive(Clone)]
struct Access {
    at: usize,
    value: ValueId,
    offset: i32,
    size: u16,
    write: bool,
}

/// The earliest and latest predecessors of each IR instruction. Lazily
/// built once per function, only when a deferred index crosses a join.
struct Entries(Vec<(usize, usize)>);

impl Entries {
    fn new(function: &Function) -> Option<Self> {
        let edges = crate::c99::verify::successors(function).ok()?;
        let mut bounds = vec![(usize::MAX, 0); edges.len()];
        for (from, targets) in edges.iter().enumerate() {
            for &to in targets {
                let (first, last) = &mut bounds[to];
                *first = (*first).min(from);
                *last = (*last).max(from);
            }
        }
        Some(Self(bounds))
    }

    fn forward_from(&self, start: usize, to: usize) -> bool {
        let (first, last) = self.0[to];
        start <= first && first <= last && last < to
    }
}

/// Program properties shared by every round of address selection. Keep the
/// value recipes separate because each successful round can change them.
pub(super) struct AddressInputs<'a> {
    function: &'a Function,
    program: &'a Program,
    operand_maxima: &'a [[Option<u32>; 2]],
    pub count: Vec<usize>,
    pub address_taken: Vec<bool>,
    pub uses: Vec<Vec<usize>>,
    entries: OnceCell<Option<Entries>>,
}

impl<'a> AddressInputs<'a> {
    pub(super) fn new(
        function: &'a Function,
        program: &'a Program,
        operand_maxima: &'a [[Option<u32>; 2]],
    ) -> Self {
        let n = function.values.len();
        let mut inputs = Self {
            function,
            program,
            operand_maxima,
            count: vec![0; n],
            address_taken: vec![false; n],
            uses: vec![Vec::new(); n],
            entries: OnceCell::new(),
        };
        for (at, inst) in function.instructions.iter().enumerate() {
            for value in operands(inst) {
                inputs.uses[value].push(at);
            }
            if let Some(count) = destination(inst).and_then(|dst| inputs.count.get_mut(dst)) {
                *count += 1;
            }
            if let Inst::Address {
                address: Address::Value(id),
                ..
            } = inst
            {
                inputs.address_taken[*id] = true;
            }
        }
        inputs
    }

    pub(super) fn facts<'b>(&'b self, known: &'b [Option<Known>]) -> AddressFacts<'b> {
        AddressFacts {
            function: self.function,
            program: self.program,
            operand_maxima: self.operand_maxima,
            count: &self.count,
            address_taken: &self.address_taken,
            uses: &self.uses,
            entries: &self.entries,
            known,
        }
    }
}

#[derive(Clone, Copy)]
enum IndexHome {
    Temporary,
    Local,
}

pub(super) struct AddressFacts<'a> {
    function: &'a Function,
    entries: &'a OnceCell<Option<Entries>>,
    program: &'a Program,
    known: &'a [Option<Known>],
    count: &'a [usize],
    address_taken: &'a [bool],
    uses: &'a [Vec<usize>],
    /// Bounds belong to this exact pointer-add instruction, after CFG joins,
    /// loop widening and memory invalidation; never cache them by ValueId.
    operand_maxima: &'a [[Option<u32>; 2]],
}

impl AddressFacts<'_> {
    /// Choose the final index only after proving all of its memory accesses.
    /// Derived field addresses can share a parent's index, so a displacement
    /// folded out of the index must move to every one of those addresses.
    pub(super) fn displaced_indices(&self) -> BTreeMap<ValueId, Known> {
        let mut changes = BTreeMap::new();
        if self.fold_index_offsets(&mut changes) {
            for (id, fact) in self.known.iter().enumerate() {
                let Some(Known::Indexed(name, offset, index)) = fact else {
                    continue;
                };
                if let Some(&Known::Offset(source, bias)) = changes.get(index) {
                    let adjusted = *offset + i32::from(bias);
                    changes.insert(id, Known::Indexed(name.clone(), adjusted, source));
                }
            }
        }
        changes
    }

    /// Keep the original byte live instead of storing a zero-extended word.
    /// Inspect the converged plan: an indexed access already proves that
    /// its index survives from the add to the last read or write. A full
    /// pointer or a bitwise operation consumes the byte at the binary op
    /// itself. In all cases prove the interval from the cast to that op.
    pub(super) fn byte_extensions(&self) -> BTreeMap<ValueId, Known> {
        let mut changes = BTreeMap::new();
        let f = self.function;
        for (at, inst) in f.instructions.iter().enumerate() {
            let Inst::Cast {
                dst: index,
                src,
                boolean: false,
            } = *inst
            else {
                continue;
            };
            let &[used] = self.uses[index].as_slice() else {
                continue;
            };
            if at >= used
                || self.known[index].is_some()
                || f.values[src] != ValueType::BYTE
                || f.values[index].size != 2
                || [src, index]
                    .iter()
                    .any(|&v| self.count[v] != 1 || self.address_taken[v])
            {
                continue;
            }
            let Inst::Binary { dst, op, lhs, rhs } = f.instructions[used] else {
                continue;
            };
            let base = if lhs == index { rhs } else { lhs };
            let valid = match (op, &self.known[dst]) {
                (
                    Binary::Add,
                    Some(Known::Indexed(_, _, v) | Known::IndirectIndex { index: v, .. }),
                ) => *v == index,
                (Binary::Add, None) => {
                    f.values[dst].size == 2 && matches!(self.known[base], Some(Known::Address(..)))
                }
                (Binary::And | Binary::Or | Binary::Xor, None) => f.values[dst].size == 2,
                _ => false,
            };
            if valid && !f.instructions[at + 1..used].iter().any(barrier) {
                changes.insert(index, Known::WidenedByte(src));
            }
        }
        changes
    }

    /// Constants may follow the parent address in the instruction stream. Read
    /// their unique definition so recognizing a field does not depend on which
    /// iteration of known-value discovery happens to visit it first.
    fn constant(&self, value: ValueId) -> Option<u32> {
        if self.count[value] != 1 || self.address_taken[value] {
            return None;
        }
        self.function
            .instructions
            .iter()
            .find_map(|inst| match inst {
                Inst::Const { dst, value: n } if *dst == value => Some(*n),
                _ => None,
            })
    }

    fn displacement(&self, op: Binary, lhs: ValueId, rhs: ValueId, base: ValueId) -> Option<i32> {
        match op {
            Binary::Add if lhs == base && rhs != base => i32::try_from(self.constant(rhs)?).ok(),
            Binary::Add if rhs == base && lhs != base => i32::try_from(self.constant(lhs)?).ok(),
            Binary::Sub if lhs == base && rhs != base => {
                i32::try_from(self.constant(rhs)?).ok()?.checked_neg()
            }
            _ => None,
        }
    }

    /// Every descendant must remain an address: only constant field offsets
    /// and ordinary bounded memory leaves are accepted. Validate the complete
    /// tree before removing its parent pointer snapshot. A small work budget
    /// prevents pathological shared expression graphs from expanding forever.
    fn accesses(&self, position: usize, value: ValueId, offset: i32) -> Option<Vec<Access>> {
        fn visit(
            facts: &AddressFacts<'_>,
            at: usize,
            value: ValueId,
            offset: i32,
            depth: usize,
            budget: &mut usize,
            out: &mut Vec<Access>,
        ) -> Option<()> {
            if depth == 8 || *budget == 0 || facts.uses[value].is_empty() {
                return None;
            }
            *budget -= 1;
            for &use_at in &facts.uses[value] {
                if use_at <= at {
                    return None;
                }
                let (data, write) = match &facts.function.instructions[use_at] {
                    Inst::Load {
                        dst,
                        address,
                        volatile: false,
                    } if *address == value => (*dst, false),
                    Inst::Store {
                        address,
                        src,
                        volatile: false,
                    } if *address == value && *src != value => (*src, true),
                    Inst::Binary { dst, op, lhs, rhs }
                        if facts.function.values[*dst].size == 2
                            && facts.count[*dst] == 1
                            && !facts.address_taken[*dst] =>
                    {
                        let delta = facts.displacement(*op, *lhs, *rhs, value)?;
                        visit(
                            facts,
                            use_at,
                            *dst,
                            offset.checked_add(delta)?,
                            depth + 1,
                            budget,
                            out,
                        )?;
                        continue;
                    }
                    _ => return None,
                };
                out.push(Access {
                    at: use_at,
                    value: data,
                    offset,
                    size: facts.function.values[data].size,
                    write,
                });
            }
            Some(())
        }
        let mut out = Vec::new();
        visit(self, position, value, offset, 0, &mut 256, &mut out)?;
        Some(out)
    }

    /// Recover the original bounded index addition through immutable constant
    /// fields. The bound belongs to that original instruction, never the later
    /// field addition (whose bounded operand is usually just the constant).
    fn origin(
        &self,
        position: usize,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
        depth: usize,
    ) -> Option<IndexedOrigin> {
        if depth == 8 {
            return None;
        }
        if op == Binary::Add {
            let fixed = match (&self.known[lhs], &self.known[rhs]) {
                (Some(Known::Address(name, offset)), _) => Some((name, *offset, rhs)),
                (_, Some(Known::Address(name, offset))) => Some((name, *offset, lhs)),
                _ => None,
            };
            if let Some((name, offset, index)) = fixed {
                if self.function.values[index].size != 2
                    || offset < 0
                    || self.count[index] != 1
                    || self.address_taken[index]
                {
                    return None;
                }
                let maximum = self
                    .operand_maxima
                    .get(position)
                    .and_then(|bounds| bounds[usize::from(index == rhs)])
                    .filter(|&maximum| maximum <= 255)
                    .map(|n| n as u16)
                    .or_else(|| self.index_maximum(index, 0))?;
                return Some(IndexedOrigin {
                    name: name.clone(),
                    offset,
                    index,
                    maximum,
                    formed: position,
                });
            }
        }
        for base in [lhs, rhs] {
            let Some(delta) = self.displacement(op, lhs, rhs, base) else {
                continue;
            };
            if self.function.values[base].size != 2
                || self.count[base] != 1
                || self.address_taken[base]
            {
                continue;
            }
            let (at, inst) = self
                .function
                .instructions
                .iter()
                .enumerate()
                .find(|(_, inst)| destination(inst) == Some(base))?;
            if at >= position {
                return None;
            }
            let Inst::Binary { op, lhs, rhs, .. } = inst else {
                return None;
            };
            let mut origin = self.origin(at, *op, *lhs, *rhs, depth + 1)?;
            origin.offset = origin.offset.checked_add(delta)?;
            return Some(origin);
        }
        None
    }
    /// This is a value bound, not a promise about a mutable source object.
    /// Casts and copies themselves retain their materialized snapshots.
    fn index_maximum(&self, value: ValueId, depth: usize) -> Option<u16> {
        if depth == 8 || self.count[value] != 1 || self.address_taken[value] {
            return None;
        }
        let ty = self.function.values[value];
        if let Some(Known::Constant(n)) = self.known[value] {
            return (n <= 255).then_some(n as u16);
        }
        let definition = self
            .function
            .instructions
            .iter()
            .find(|inst| destination(inst) == Some(value))?;
        let bound = match definition {
            Inst::Cast { src, boolean, .. } => {
                if *boolean {
                    Some(1)
                } else if self.function.values[*src].size == 1 && !self.function.values[*src].signed
                {
                    Some(self.index_maximum(*src, depth + 1).unwrap_or(255))
                } else {
                    None
                }
            }
            Inst::Copy { src, .. } => self.index_maximum(*src, depth + 1),
            Inst::Binary {
                op: Binary::Mul,
                lhs,
                rhs,
                ..
            } => {
                // The unoptimized frontend represents byte-element scaling
                // explicitly. Its result remains a materialized snapshot.
                if self.known[*rhs] == Some(Known::Constant(1)) {
                    self.index_maximum(*lhs, depth + 1)
                } else if self.known[*lhs] == Some(Known::Constant(1)) {
                    self.index_maximum(*rhs, depth + 1)
                } else {
                    None
                }
            }
            Inst::Binary {
                op: Binary::And,
                lhs,
                rhs,
                ..
            } => [*lhs, *rhs].into_iter().find_map(|operand| {
                if let Some(Known::Constant(mask)) = self.known[operand] {
                    (mask <= 255).then_some(mask as u16)
                } else {
                    None
                }
            }),
            _ => None,
        };
        bound.or_else(|| (ty.size == 1 && !ty.signed).then_some(255))
    }

    /// Use (pointer),Y only while the bounded pointer and byte index are
    /// still the snapshots taken at the addition. The frame allocator must
    /// keep both operands live through each dereference of the result.
    pub(super) fn indirect(
        &self,
        position: usize,
        dst: ValueId,
        window: &global_writes::IndexedWindow,
    ) -> Option<Known> {
        let global_writes::IndexedWindow {
            base,
            index,
            width,
            page_read,
        } = *window;
        // A numeric page never establishes that later reads or writes
        // are confined. Only fold the immediate, single byte read.
        if page_read && self.uses[dst].as_slice() != [position + 1] {
            return None;
        }
        if self.function.values[dst].size != 2
            || [base, index].iter().any(|&v| {
                self.function.values[v].size != 2
                    || self.count[v] != 1
                    || self.address_taken[v]
                    || !matches!(self.known[v], None | Some(Known::Storage(_)))
            })
        {
            return None;
        }
        let last = *self.uses[dst].last()?;
        for &at in &self.uses[dst] {
            let value = match self.function.instructions[at] {
                Inst::Load {
                    address,
                    dst: result,
                    volatile: false,
                } if address == dst => result,
                Inst::Store {
                    address,
                    src,
                    volatile: false,
                } if !page_read && address == dst && src != dst => src,
                _ => return None,
            };
            if at <= position || !(1..=width.min(8)).contains(&self.function.values[value].size) {
                return None;
            }
        }
        if self.function.instructions[position + 1..last]
            .iter()
            .any(barrier)
        {
            return None;
        }
        Some(Known::IndirectIndex { base, index })
    }

    pub(super) fn indexed(
        &self,
        position: usize,
        dst: ValueId,
        op: Binary,
        lhs: ValueId,
        rhs: ValueId,
        global_stores: &[bool],
    ) -> Option<Known> {
        if self.function.values[dst].size != 2 {
            return None;
        }
        let origin = self.origin(position, op, lhs, rhs, 0)?;
        let IndexedOrigin {
            name,
            offset,
            index,
            maximum,
            formed,
        } = origin;
        let accesses = self.bounded_accesses(position, dst, &name, offset, maximum)?;
        let last = accesses.iter().map(|access| access.at).max()?;
        let private = OnceCell::new();
        self.stable_index(formed, last, |at| {
            let Inst::Store { address, src, .. } = self.function.instructions[at] else {
                return false;
            };
            private
                .get_or_init(|| self.private_index(index))
                .is_some_and(|home| {
                    global_stores.get(at) == Some(&true)
                        || matches!(home, IndexHome::Temporary)
                            && storage::direct_local(
                                self.function,
                                &self.known[address],
                                self.function.values[src].size,
                            )
                            .is_some()
                })
        })?;
        Some(Known::Indexed(name, offset, index))
    }

    /// A materialized product survives local and global stores. A direct
    /// local load may be deferred, so only disjoint global stores are safe.
    fn private_index(&self, mut index: ValueId) -> Option<IndexHome> {
        for _ in 0..8 {
            if self.count[index] != 1 || self.address_taken[index] {
                return None;
            }
            let definition = self
                .function
                .instructions
                .iter()
                .find(|i| destination(i) == Some(index));
            match definition {
                Some(
                    Inst::Cast {
                        src,
                        boolean: false,
                        ..
                    }
                    | Inst::Copy { src, .. },
                ) => index = *src,
                Some(
                    Inst::Binary {
                        op: Binary::Mul | Binary::Shl | Binary::And,
                        ..
                    }
                    | Inst::WideningMul { .. },
                ) => return self.known[index].is_none().then_some(IndexHome::Temporary),
                Some(Inst::Load {
                    address,
                    volatile: false,
                    ..
                }) if self.function.values[index] == ValueType::BYTE => {
                    storage::direct_local(
                        self.function,
                        &self.known[*address],
                        self.function.values[index].size,
                    )?;
                    return Some(IndexHome::Local);
                }
                _ => return None,
            }
        }
        None
    }

    fn stable_index(
        &self,
        formed: usize,
        last: usize,
        safe_store: impl Fn(usize) -> bool,
    ) -> Option<()> {
        // An assignment can compute the destination before a conditional
        // expression chooses the byte to store. Extend the same index through
        // forward paths only. Every intervening label must be entered
        // from inside this window, never from a previous loop iteration.
        for at in formed + 1..last {
            match &self.function.instructions[at] {
                Inst::Label(_) => {
                    let entries = self.entries.get_or_init(|| Entries::new(self.function));
                    if !entries.as_ref()?.forward_from(formed, at) {
                        return None;
                    }
                }
                Inst::Branch { .. } | Inst::Jump(_) => {}
                Inst::Store {
                    volatile: false, ..
                } if safe_store(at) => {}
                inst if barrier(inst) => return None,
                _ => {}
            }
        }
        Some(())
    }

    fn bounded_accesses(
        &self,
        position: usize,
        dst: ValueId,
        name: &str,
        offset: i32,
        maximum: u16,
    ) -> Option<Vec<Access>> {
        let (extent, read_only) = self
            .program
            .objects
            .iter()
            .find(|object| global_symbol(self.program, &object.name) == name)
            .map(|object| (object.data.len(), object.read_only))
            .or_else(|| {
                self.function
                    .locals
                    .iter()
                    .enumerate()
                    .find(|(id, local)| !local.volatile && local_symbol(self.function, *id) == name)
                    .map(|(_, local)| (usize::from(local.size), false))
            })?;
        let accesses = self.accesses(position, dst, offset)?;
        for access in &accesses {
            if !(1..=8).contains(&access.size)
                || access.offset < 0
                || access.write && read_only
                || (access.offset as usize)
                    .checked_add(usize::from(maximum))?
                    .checked_add(usize::from(access.size))?
                    > extent
            {
                return None;
            }
        }
        Some(accesses)
    }
}

fn barrier(inst: &Inst) -> bool {
    matches!(
        inst,
        Inst::Store { .. }
            | Inst::Vram { .. }
            | Inst::FarLoad { .. }
            | Inst::FarStore { .. }
            | Inst::Fill { .. }
            | Inst::Call { .. }
            | Inst::Label(_)
            | Inst::Jump(_)
            | Inst::Branch { .. }
            | Inst::Contract { .. }
            | Inst::Guard { .. }
            | Inst::Trap { .. }
            | Inst::Return(_)
            | Inst::Load { volatile: true, .. }
    )
}

/// After absolute,Y selection, form a single-use full-width pointer directly
/// in zero page. For table[word - bias] the relocation is table - bias, so
/// there is just one word addition and no intermediate pointer spill. Keep
/// the actual (zp),Y access and its bus behavior, even for volatile objects.
pub(super) fn relocate_words(
    f: &Function,
    known: &mut [Option<Known>],
    count: &[usize],
    address_taken: &[bool],
    uses: &[Vec<usize>],
) {
    let mut defs = vec![None; known.len()];
    let word = |v: ValueId| f.values[v].size == 2 && count[v] == 1 && !address_taken[v];
    for (at, inst) in f.instructions.iter().enumerate() {
        if let Some(dst) = destination(inst) {
            defs[dst] = Some(at);
        }
        let Inst::Binary {
            dst,
            op: Binary::Add,
            lhs,
            rhs,
        } = *inst
        else {
            continue;
        };
        if known[dst].is_some() || !word(dst) || !word(lhs) || !word(rhs) {
            continue;
        }
        let [end] = uses[dst][..] else { continue };
        if end <= at || f.instructions[at + 1..end].iter().any(barrier) {
            continue;
        }
        match f.instructions[end] {
            Inst::Load { address, .. } if address == dst => (),
            Inst::Store { address, src, .. } if address == dst && src != dst => (),
            _ => continue,
        }
        let (name, offset, index) = match (&known[lhs], &known[rhs]) {
            (Some(Known::Address(name, offset)), None | Some(Known::Storage(_))) => {
                (name.clone(), *offset, rhs)
            }
            (None | Some(Known::Storage(_)), Some(Known::Address(name, offset))) => {
                (name.clone(), *offset, lhs)
            }
            _ => continue,
        };
        // Walk back through unsigned word arithmetic, including the IR's
        // unit scale for a byte subscript. Only defer a single-use snapshot
        // across straight-line instructions that cannot modify its backing.
        let mut adjustment = offset as u16;
        let mut source = index;
        let mut consumer = at;
        let mut absolute = false;
        for _ in 0..8 {
            let Some(start) = defs[source] else { break };
            // Refine records a fact, without a run-time read. A checked
            // contract has real users and still terminates the walk.
            let Some((&last, earlier)) = uses[source].split_last() else {
                break;
            };
            if last != consumer
                || earlier
                    .iter()
                    .any(|&pos| pos <= start || !matches!(f.instructions[pos], Inst::Refine { .. }))
                || known[source].is_some()
                || start >= consumer
                || f.instructions[start + 1..consumer].iter().any(barrier)
            {
                break;
            }
            let Inst::Binary { op, lhs, rhs, .. } = f.instructions[start] else {
                break;
            };
            // For a byte subscript expressed relative to a known base,
            // table + (address - table) is address modulo 65536. Keep
            // the proof of the original array window in the IR.
            if let (Binary::Sub, Some(Known::Address(origin, bias))) = (op, &known[rhs]) {
                if name == *origin
                    && word(lhs)
                    && word(rhs)
                    && matches!(known[lhs], None | Some(Known::Storage(_)))
                    && adjustment == *bias as u16
                {
                    absolute = true;
                    known[source] = Some(Known::CancelledDifference(lhs));
                    source = lhs;
                }
                break;
            }
            let (base, bias) = match (op, &known[lhs], &known[rhs]) {
                (Binary::Mul, _, Some(Known::Constant(1))) => (lhs, 0),
                (Binary::Mul, Some(Known::Constant(1)), _) => (rhs, 0),
                (Binary::Add, _, Some(Known::Constant(n))) => (lhs, *n as u16),
                (Binary::Add, Some(Known::Constant(n)), _) => (rhs, *n as u16),
                (Binary::Sub, _, Some(Known::Constant(n))) => (lhs, (*n as u16).wrapping_neg()),
                _ => break,
            };
            if !word(base) || !matches!(known[base], None | Some(Known::Storage(_))) {
                break;
            }
            known[source] = Some(Known::Offset(base, bias));
            adjustment = adjustment.wrapping_add(bias);
            source = base;
            consumer = start;
        }
        // Word arithmetic wraps modulo 2^16. A signed relocation keeps
        // linker expressions small even for a negative array bias.
        known[dst] = Some(if absolute {
            Known::Offset(source, 0)
        } else {
            Known::Relocated(name, i32::from(adjustment as i16), source)
        });
    }
}

impl Emitter<'_> {
    /// Split a relocated word into a page adjustment and a Y subscript.
    /// Only use this for a byte. Advancing Y would wrap at 255. Require
    /// ordinary, bounded memory because a page crossing can add a dummy
    /// read on NMOS and a carry into the next bank on native 65816.
    pub(super) fn page_index(&self, address: ValueId, width: u16) -> Option<(String, ValueId)> {
        let Known::Relocated(name, bias, index) = self.frame.known[address].as_ref()? else {
            return None;
        };
        if width != 1 || !self.frame.bounded_accesses.contains(&address) {
            return None;
        }
        // A bank carry from adding a byte would land at $00xx. A proven
        // access to an object outside zero page excludes this case, even
        // when a negative bias has been folded into the relocation.
        let object = name.strip_prefix("__eb_obj_")?;
        self.program
            .objects
            .iter()
            .find(|item| item.name == object && item.placement != ObjectPlacement::ZeroPage)?;
        Some((expression(name, *bias), *index))
    }

    pub(super) fn absolute_index(&self, address: ValueId) -> Option<(String, ValueId)> {
        let mut value = address;
        let mut delta = 0u16;
        for _ in 0..8 {
            match &self.frame.known[value] {
                Some(Known::Offset(base, offset)) => {
                    value = *base;
                    delta = delta.wrapping_add(*offset);
                }
                Some(Known::Indexed(name, offset, index)) => {
                    // The parent's complete-use proof guarantees that the
                    // final offset is inside its object. Offset stores signed
                    // differences in the target's 16-bit wrapping form.
                    let offset = (*offset as u16).wrapping_add(delta);
                    return Some((format!("{name}{offset:+}"), *index));
                }
                _ => return None,
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn program(body: &str) -> Program {
        crate::c99::compile(
            &format!(
                r#"
#include <stdint.h>
uint8_t data[12], output[12];
uint8_t entry(uint8_t index, uint8_t *unknown) {{ {body} }}
"#
            ),
            &[],
            &["entry".into()],
            true,
        )
        .unwrap()
    }

    fn indexed(program: &Program, object: &str) -> usize {
        let function = &program.functions[0];
        known_values(function,program).iter().filter(|value|matches!(value,Some(Known::Indexed(name,_,_))if name==&format!("__eb_obj_{object}"))).count()
    }

    fn indexed_parameter(program: &Program) -> bool {
        let graph = call_graph(program).unwrap();
        let initial = initial_frames(program, &graph).unwrap();
        let plan = global_writes::test_plans(program, &initial);
        let refined = refine_frames(program, &graph, initial, &plan).unwrap();
        let id = program
            .functions
            .iter()
            .position(|f| f.name == "touch")
            .unwrap();
        refined[id]
            .known
            .iter()
            .any(|v| matches!(v, Some(Known::IndirectIndex { .. })))
    }

    #[test]
    fn computed_bases_require_a_live_window_through_every_access() {
        let compile = |extent: usize, body: &str| {
            let source = format!(
                "#include <stdint.h>\nuint8_t rows[{extent}];\n\
                 uint16_t touch(uint16_t offset, uint8_t column, uint8_t *unknown) {{\n\
                     uint8_t *row = rows + (offset & 511u);\n\
                     column &= 31u;\n\
                     {body}\n\
                 }}"
            );
            crate::c99::compile(&source, &[], &["touch".into()], true).unwrap()
        };
        // The row can start at byte 511. Exercise both a named local and
        // an expression temporary, down to the last byte of the allocation.
        for (access, size) in [
            ("return row[column];", 543),
            ("return *(uint16_t *)(row + column);", 544),
        ] {
            for (extent, fits) in [(size, true), (size - 1, false)] {
                let expression = access.replace("row", "(rows + (offset & 511u))");
                for body in [access, &expression] {
                    assert_eq!(
                        indexed_parameter(&compile(extent, body)),
                        fits,
                        "{extent}: {body}"
                    );
                }
            }
        }
        for body in [
            "if (column) row = unknown; return row[column];",
            "while (column) { ++row; --column; } return row[offset & 31u];",
            "return ((volatile uint8_t *)row)[column];",
            "((volatile uint8_t *)row)[column] = 0; return column;",
        ] {
            assert!(!indexed_parameter(&compile(543, body)), "{body}");
        }
    }

    #[test]
    fn indirect_index_requires_an_unmodified_pointer_and_space_at_every_caller() {
        let compile = |body: &str, second: &str| {
            let source = format!(
                "#include <stdint.h>\nuint8_t data[320];\n\
                 static uint8_t touch(uint8_t *p, uint8_t i) {{ if (i == 17u) return 0u; {body} }}\n\
                 uint8_t entry(uint8_t n, uint8_t *q) {{\n\
                     if (n == 42u) return touch(data, n);\n\
                     return touch({second}, n);\n\
                 }}"
            );
            crate::c99::compile(&source, &[], &["entry".into()], true).unwrap()
        };
        let read = "return p[i];";
        let mut exact = compile(read, "data + 64u");
        assert!(indexed_parameter(&exact));
        exact.roots.push("touch".into());
        assert!(!indexed_parameter(&exact));
        for arg in ["data + 65u", "q", "(uint8_t *)0x8000u"] {
            assert!(!indexed_parameter(&compile(read, arg)), "{arg}");
        }
        for body in [
            "p = data; return p[i];",
            "return ((volatile uint8_t *)p)[i];",
            "((volatile uint8_t *)p)[i] = i; return i;",
            "return p[(uint16_t)i + 1u];",
            "return p[(int8_t)i];",
        ] {
            assert!(!indexed_parameter(&compile(body, "data")), "{body}");
        }
    }

    #[test]
    fn indexed_words_must_fit_both_the_object_and_the_byte_index() {
        let selected = |size: usize, index: &str| {
            let source = format!(
                "#include <stdint.h>\nuint16_t data[{size}];\n\
                 static void touch(uint16_t *p, uint8_t n) {{\n\
                     if (n == 17u) return;\n\
                     p[{index}] += 0x8101u;\n\
                 }}\n\
                 void entry(uint8_t n) {{ touch(data, n); touch(data + 2u, n); }}"
            );
            indexed_parameter(&crate::c99::compile(&source, &[], &["entry".into()], true).unwrap())
        };
        assert!(selected(130, "n & 127u"));
        assert!(!selected(129, "n & 127u"));
        assert!(!selected(258, "n"));
    }

    #[test]
    fn private_indices_require_complete_caller_coverage_and_a_current_parameter() {
        let compile = |setup: &str, call: &str| {
            let source = format!(
                "#include <stdint.h>\nuint8_t table[8];\n\
                 uint8_t lookup(uint8_t i, uint8_t *p) {{ {setup} return table[i]; }}\n\
                 uint8_t forward(uint8_t x, uint8_t *p) {{ return lookup(x,p); }}\n\
                 uint8_t entry(uint8_t n, uint8_t *p) {{\n\
                     if (n == 42u) return lookup(7u,p);\n\
                     return forward({call},p);\n\
                 }}"
            );
            // Preserve the two call edges, independent of inline thresholds.
            crate::c99::compile(&source, &[], &["entry".into()], false).unwrap()
        };
        let selected = |p: &Program| {
            let id = p.functions.iter().position(|f| f.name == "lookup").unwrap();
            frames(p).unwrap()[id]
                .known
                .iter()
                .any(|v| matches!(v, Some(Known::Indexed(name, ..)) if name == "__eb_obj_table"))
        };
        let mut bounded = compile("", "3u");
        assert!(selected(&bounded));
        bounded.roots.push("lookup".into());
        assert!(!selected(&bounded));
        let mut escaped = compile("", "3u");
        escaped.objects[0].relocations.push(Relocation {
            offset: 0,
            symbol: "lookup".into(),
            addend: 0,
        });
        assert!(!selected(&escaped));
        assert!(!selected(&compile("", "n")));
        assert!(!selected(&compile("", "8u")));
        assert!(!selected(&compile("*p = 12u;", "3u")));
        assert!(!selected(&compile("i = *p;", "3u")));
    }

    #[test]
    fn countdown_indices_survive_only_proven_disjoint_calls() {
        let selected = |statement: &str, argument: &str, branch: &str| {
            let source = format!(
                "#include <stdint.h>\n\
                 uint8_t src[17], dst[17];\n\
                 static void write(uint8_t i, uint8_t *p) {{ {statement} }}\n\
                 static void forward(uint8_t i, uint8_t *p) {{ write(i, p); }}\n\
                 static void unknown(uint8_t *p) {{ *p = 42; }}\n\
                 void entry(uint8_t *p) {{\
                     uint8_t n = 17;\
                     while (n) {{ --n; forward(n, {argument}); {branch} dst[n] = src[n]; }}\
                 }}"
            );
            let program = crate::c99::compile(&source, &[], &["entry".into()], false).unwrap();
            let frames = frames(&program).unwrap();
            let entry = program
                .functions
                .iter()
                .position(|f| f.name == "entry")
                .unwrap();
            frames[entry]
                .known
                .iter()
                .any(|v| matches!(v, Some(Known::Indexed(name, ..)) if name == "__eb_obj_src"))
        };
        assert!(selected("dst[i] = 1;", "p", ""));
        assert!(!selected("*p = 42;", "p", ""));
        assert!(!selected("*p = 42;", "&n", ""));
        assert!(!selected("dst[i + 1u] = 1;", "p", ""));
        // The helper's write must be bounded independently of the caller.
        let bounded = "dst[i & 15u] = 1;";
        let exit = "if (dst[0]) { unknown(p); return; }";
        assert!(selected(bounded, "p", exit));
        assert!(!selected(bounded, "&n", exit));
        assert!(!selected(bounded, "p", "if (dst[0]) unknown(p);"));
        assert!(!selected(
            bounded,
            "p",
            "if (dst[0]) { unknown(p); continue; }"
        ));
    }

    #[test]
    fn volatile_input_preserves_only_unescaped_local_bounds() {
        let indexed = |sample: &str, index: &str| {
            let source = format!(
                "#include <stdint.h>\n\
                 volatile uint8_t signal, latch; uint8_t table[3], current;\n\
                 void entry(uint8_t n, volatile uint8_t *port) {{\
                     if (n >= 3u) return; current = n; {sample} table[{index}] = 1;\
                 }}"
            );
            let program = crate::c99::compile(&source, &[], &["entry".into()], false).unwrap();
            frames(&program).unwrap()[0]
                .known
                .iter()
                .any(|v| matches!(v, Some(Known::Indexed(name, ..)) if name == "__eb_obj_table"))
        };
        assert!(indexed("uint8_t v = signal;", "n"));
        assert!(!indexed("uint8_t v = signal;", "current"));
        assert!(!indexed("uint8_t v = *port;", "n"));
        assert!(!indexed("uint8_t v = *(volatile uint8_t *)0x5000u;", "n"));
        assert!(!indexed("latch = signal;", "n"));
        assert!(!indexed("port = &n; uint8_t v = signal;", "n"));
    }

    #[test]
    fn indexed_destinations_survive_only_pure_forward_choices() {
        let assignment = |choice: &str| {
            program(&format!(
                "if (index >= 12u) return 0u; output[index] = {choice}; return 1u;"
            ))
        };
        for choice in [
            "data[index] ? 1u : 2u",
            "data[index] ? data[1] : (data[2] ? 3u : 4u)",
        ] {
            assert_eq!(indexed(&assignment(choice), "output"), 1, "{choice}");
        }
        for choice in [
            "data[index] ? ++data[1] : 2u",
            "data[index] ? ++*unknown : 2u",
            "data[index] ? *(volatile uint8_t *)unknown : 2u",
        ] {
            assert_eq!(indexed(&assignment(choice), "output"), 0, "{choice}");
        }
    }

    #[test]
    fn word_subscript_displaces_only_the_constant_part_without_wrapping() {
        let compiled = |extent: u16, dest: &str, index: &str| {
            let program = crate::c99::compile(
                &format!(
                    "#include <stdint.h>\nuint8_t data[{extent}];\n\
                     void entry(uint8_t i, uint8_t select) {{\
                         {dest}[{index}] = select ? 3u : 7u;\
                     }}"
                ),
                &[],
                &["entry".into()],
                true,
            )
            .unwrap();
            known_values(&program.functions[0], &program)
                .into_iter()
                .find_map(|fact| match fact {
                    Some(Known::Indexed(_, offset, _)) => Some(offset),
                    _ => None,
                })
        };
        assert_eq!(compiled(480, "data", "224u + i"), Some(224));
        assert_eq!(compiled(768, "data", "i + 512u"), Some(512));
        assert_eq!(compiled(479, "data", "224u + i"), None);
        assert_eq!(compiled(768, "data", "65535u + i"), None);
        assert_eq!(
            compiled(480, "((volatile uint8_t *)data)", "224u + i"),
            None
        );
        // The narrowed subscript wraps for i >= 32. It may still index
        // the first page, but adding the displacement would be wrong.
        assert_eq!(compiled(480, "data", "(uint8_t)(224u + i)"), Some(0));
    }

    #[test]
    fn joined_indices_reject_external_entries_and_backedges() {
        let deferred = |p: &Program| {
            matches!(
                known_values(&p.functions[0], p)[6],
                Some(Known::Indexed(..))
            )
        };
        let mut p = affine_ir();
        // A fallthrough label between the field address and load is safe.
        p.functions[0].instructions.insert(9, Inst::Label(0));
        assert!(deferred(&p));
        let mut alternate = p.clone();
        alternate.functions[0].instructions.insert(0, Inst::Jump(0));
        assert!(!deferred(&alternate));
        p.functions[0].instructions.splice(
            11..11,
            [
                Inst::Branch {
                    condition: 9,
                    yes: 0,
                    no: 1,
                },
                Inst::Label(1),
            ],
        );
        assert!(!deferred(&p));
    }

    #[test]
    fn guarded_and_loop_scaled_indices_use_converged_point_bounds() {
        assert_eq!(
            indexed(
                &program("if(index>=12u)return 0u; return data[index];"),
                "data"
            ),
            1
        );
        let looped=program("for(index=0u;index<6u;++index){output[(uint8_t)(index<<1)]=data[(uint8_t)(index<<1)];}return 0u;");
        assert_eq!(indexed(&looped, "data"), 1);
        assert_eq!(indexed(&looped, "output"), 1);
        assert_eq!(
            indexed(
                &program("if(index>=6u)return 0u; return data[(uint8_t)((index<<1)+1u)];"),
                "data"
            ),
            1
        );
    }

    #[test]
    fn affine_fields_keep_the_original_bound_and_validate_all_descendants() {
        for body in [
            "if(index>=6u)return 0u;return *(data+(uint16_t)(index<<1)+1u);",
            "if(index>=6u)return 0u;return *(data+(uint16_t)(index<<1)+2u-1u);",
            "if(index>=6u)return 0u;uint8_t *p=data+(uint16_t)(index<<1);return (uint8_t)(p[0]+p[1]);",
        ] {
            let program = program(body);
            let function = &program.functions[0];
            let frame = frame(function, &program).unwrap();
            let mut helpers = BTreeSet::new();
            let emitter = Emitter { calls: &Default::default(), program: &program, function, frame: &frame,
                text: String::new(), serial: 0, helpers: &mut helpers,
                pointers: [None, None], global_writes: &[], global_write: false, expansion_budget: 0 };
            assert!(function.instructions.iter().any(|inst| match inst {
                Inst::Load { address, .. } => emitter.absolute_index(*address)
                    .is_some_and(|(base, _)| base == "__eb_obj_data+1"),
                _ => false,
            }), "{body}");
        }
        for body in [
            "if(index>=7u)return 0u;return *(data+(uint16_t)(index<<1)+1u);",
            "if(index>=6u)return 0u;return *(data+(uint16_t)(index<<1)+2u);",
            "if(index>=6u)return 0u;uint8_t *p=data+(uint16_t)(index<<1);*unknown=1u;return p[1];",
            "if(index>=6u)return 0u;uint8_t *p=data+(uint16_t)(index<<1);if(output[0])*unknown=1u;return p[1];",
            "if(index>=6u)return 0u;volatile uint8_t *p=data+(uint16_t)(index<<1);return p[1];",
        ] {
            assert_eq!(indexed(&program(body), "data"), 0, "{body}");
        }
        // The first independent leaf can still be indexed before the store;
        // the second must retain its captured pointer across that store.
        let split = program("if(index>=6u)return 0u;uint8_t *p=data+(uint16_t)(index<<1);output[0]=p[0];return p[1];");
        assert!(!known_values(&split.functions[0], &split).iter().any(
            |value| matches!(value, Some(Known::Indexed(name, 1, _)) if name == "__eb_obj_data")
        ));
    }

    #[test]
    fn redefinitions_unknown_aliases_and_unbounded_loops_retain_pointer_arithmetic() {
        for body in [
            "return data[index];",
            "if(index>=12u)return 0u;index=(uint8_t)(index+20u);return data[index];",
            "for(index=0u;index<13u;++index){output[0]=data[index];}return 0u;",
            "uint8_t *alias=&index;if(index>=12u)return 0u;*unknown=255u;return data[*alias];",
            "if(index>=12u)return 0u;return ((volatile uint8_t *)data)[index];",
        ] {
            assert_eq!(indexed(&program(body), "data"), 0, "{body}");
        }
    }

    #[test]
    fn point_bounds_do_not_authorize_redefined_or_address_taken_index_values() {
        let mut program = Program {
            objects: vec![Object {
                placement: Default::default(),
                name: "data".into(),
                data: vec![0; 12],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            functions: vec![Function {
                name: "entry".into(),
                params: vec![],
                return_type: Some(ValueType::BYTE),
                locals: vec![],
                values: vec![
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::BYTE,
                    ValueType::WORD,
                ],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Global("data".into()),
                    },
                    Inst::Const { dst: 1, value: 3 },
                    Inst::Binary {
                        dst: 2,
                        op: Binary::Add,
                        lhs: 0,
                        rhs: 1,
                    },
                    Inst::Const { dst: 1, value: 250 },
                    Inst::Load {
                        dst: 3,
                        address: 2,
                        volatile: false,
                    },
                    Inst::Return(Some(3)),
                ],
            }],
            roots: vec!["entry".into()],
        };
        let bounds =
            crate::c99::range::unsigned_operand_maxima(&program.functions[0], &program).unwrap();
        assert_eq!(bounds[2][1], Some(3));
        assert!(!matches!(
            &known_values(&program.functions[0], &program)[2],
            Some(Known::Indexed(..))
        ));
        program.functions[0].instructions[3] = Inst::Address {
            dst: 4,
            address: Address::Value(1),
        };
        assert!(!matches!(
            &known_values(&program.functions[0], &program)[2],
            Some(Known::Indexed(..))
        ));
    }

    fn affine_ir() -> Program {
        Program {
            objects: vec![Object {
                placement: Default::default(),
                name: "data".into(),
                data: vec![0; 12],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            functions: vec![Function {
                name: "entry".into(),
                params: vec![0],
                return_type: Some(ValueType::BYTE),
                locals: vec![Local {
                    name: "index".into(),
                    size: 1,
                    alignment: 1,
                    volatile: false,
                }],
                values: vec![
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::BYTE,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::WORD,
                    ValueType::BYTE,
                    ValueType::WORD,
                    ValueType::WORD,
                ],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Global("data".into()),
                    },
                    Inst::Address {
                        dst: 1,
                        address: Address::Local(0),
                    },
                    Inst::Load {
                        dst: 2,
                        address: 1,
                        volatile: false,
                    },
                    Inst::Cast {
                        dst: 3,
                        src: 2,
                        boolean: false,
                    },
                    Inst::Const { dst: 4, value: 3 },
                    Inst::Binary {
                        dst: 5,
                        op: Binary::And,
                        lhs: 3,
                        rhs: 4,
                    },
                    Inst::Binary {
                        dst: 6,
                        op: Binary::Add,
                        lhs: 0,
                        rhs: 5,
                    },
                    Inst::Const { dst: 7, value: 1 },
                    Inst::Binary {
                        dst: 8,
                        op: Binary::Add,
                        lhs: 6,
                        rhs: 7,
                    },
                    Inst::Load {
                        dst: 9,
                        address: 8,
                        volatile: false,
                    },
                    Inst::Return(Some(9)),
                ],
            }],
            roots: vec!["entry".into()],
        }
    }

    #[test]
    fn constant_index_adjustment_reaches_the_base_and_derived_fields() {
        // data[(index & 3) + 3] followed by a field one byte further on.
        for (lhs, rhs) in [(5, 4), (4, 5)] {
            let mut p = affine_ir();
            let f = &mut p.functions[0];
            f.instructions.insert(
                6,
                Inst::Binary {
                    dst: 11,
                    op: Binary::Add,
                    lhs,
                    rhs,
                },
            );
            let Inst::Binary { rhs, .. } = &mut f.instructions[7] else {
                unreachable!()
            };
            *rhs = 11;
            let facts = known_values(&p.functions[0], &p);
            assert!(matches!(facts[6], Some(Known::Indexed(_, 3, 5))));
            assert!(matches!(facts[8], Some(Known::Indexed(_, 4, 5))));
            assert!(matches!(facts[11], Some(Known::Offset(5, 3))));

            // Do not defer a shared numeric sum, an escaped index or
            // a snapshot across a store, even when the index stays small.
            for extra in [
                Inst::Copy { dst: 10, src: 11 },
                Inst::Address {
                    dst: 10,
                    address: Address::Value(5),
                },
                Inst::Store {
                    address: 1,
                    src: 2,
                    volatile: false,
                },
            ] {
                let mut q = p.clone();
                q.functions[0].instructions.insert(7, extra);
                let facts = known_values(&q.functions[0], &q);
                assert!(!matches!(facts[11], Some(Known::Offset(..))));
            }
        }
    }

    #[test]
    fn word_consumers_extend_only_a_stable_unsigned_byte() {
        for op in [Binary::Add, Binary::And, Binary::Or, Binary::Xor] {
            let mut p = affine_ir();
            let f = &mut p.functions[0];
            f.return_type = Some(ValueType::WORD);
            if op != Binary::Add {
                f.instructions[0] = Inst::Const {
                    dst: 0,
                    value: 0x55aa,
                };
            }
            f.instructions.truncate(4);
            f.instructions.push(Inst::Binary {
                dst: 6,
                op,
                lhs: 0,
                rhs: 3,
            });
            f.instructions.push(Inst::Return(Some(6)));
            let deferred = |p: &Program| {
                matches!(
                    known_values(&p.functions[0], p)[3],
                    Some(Known::WidenedByte(2))
                )
            };
            assert!(deferred(&p));
            for barrier in [
                Inst::Store {
                    address: 1,
                    src: 2,
                    volatile: false,
                },
                Inst::Load {
                    dst: 9,
                    address: 1,
                    volatile: true,
                },
                Inst::Label(1),
                Inst::Copy { dst: 4, src: 3 },
                Inst::Address {
                    dst: 4,
                    address: Address::Value(2),
                },
                Inst::Const { dst: 2, value: 0 },
            ] {
                let mut changed = p.clone();
                changed.functions[0].instructions.insert(4, barrier.clone());
                assert!(!deferred(&changed), "{barrier:?}");
            }
            p.functions[0].values[2].signed = true;
            assert!(!deferred(&p));
        }
    }

    #[test]
    fn a_deferred_byte_index_must_not_cross_a_local_or_unproven_store() {
        let mut p = affine_ir();
        p.objects[0].data.resize(257, 0);
        let f = &mut p.functions[0];
        f.instructions[6] = Inst::Binary {
            dst: 6,
            op: Binary::Add,
            lhs: 0,
            rhs: 3,
        };
        f.instructions.insert(
            9,
            Inst::Store {
                address: 0,
                src: 2,
                volatile: false,
            },
        );
        let folded = |p: &Program, prove: bool| {
            let f = &p.functions[0];
            let mut plan = global_writes::AccessPlan {
                stores: vec![false; f.instructions.len()],
                ..Default::default()
            };
            plan.stores[9] = prove;
            let limits =
                crate::c99::range::index_operand_maxima(f, p, &mut Default::default()).unwrap();
            matches!(
                address_plan(f, p, &plan, &limits).known[6],
                Some(Known::Indexed(..))
            )
        };
        assert!(folded(&p, true));
        assert!(!folded(&p, false));
        p.functions[0].instructions[9] = Inst::Store {
            address: 1,
            src: 2,
            volatile: false,
        };
        assert!(!folded(&p, false));
        p.functions[0].instructions[2] = Inst::Load {
            dst: 2,
            address: 1,
            volatile: true,
        };
        p.functions[0].instructions[9] = Inst::Store {
            address: 0,
            src: 2,
            volatile: false,
        };
        assert!(!folded(&p, true));
    }

    #[test]
    fn a_private_index_survives_only_complete_ordinary_frame_stores() {
        let mut p = affine_ir();
        let f = &mut p.functions[0];
        f.instructions.insert(
            9,
            Inst::Store {
                address: 1,
                src: 2,
                volatile: false,
            },
        );
        let has_index = |p: &Program| {
            matches!(
                known_values(&p.functions[0], p)[6],
                Some(Known::Indexed(..))
            )
        };
        assert!(has_index(&p));
        for (src, volatile) in [(3, false), (2, true)] {
            let mut changed = p.clone();
            changed.functions[0].instructions[9] = Inst::Store {
                address: 1,
                src,
                volatile,
            };
            assert!(!has_index(&changed));
        }
        p.functions[0].locals[0].volatile = true;
        assert!(!has_index(&p));
    }

    #[test]
    fn affine_tree_rejects_mutable_escaped_early_and_observable_children() {
        let original = affine_ir();
        assert!(matches!(
            known_values(&original.functions[0], &original)[6],
            Some(Known::Indexed(..))
        ));
        let barriers = [
            Inst::Store {
                address: 0,
                src: 2,
                volatile: false,
            },
            Inst::Call {
                dst: None,
                function: "unknown".into(),
                args: vec![],
            },
            Inst::Address {
                dst: 10,
                address: Address::Value(8),
            },
            Inst::Copy { dst: 8, src: 6 },
        ];
        for barrier in barriers {
            let mut changed = original.clone();
            changed.functions[0].instructions.insert(9, barrier.clone());
            assert!(
                !matches!(
                    known_values(&changed.functions[0], &changed)[6],
                    Some(Known::Indexed(..))
                ),
                "{barrier:?}"
            );
        }
        let mut changed = original.clone();
        let load = changed.functions[0].instructions.remove(9);
        changed.functions[0].instructions.insert(8, load);
        assert_eq!(indexed(&changed, "data"), 0);
        let mut changed = original.clone();
        changed.functions[0].instructions[9] = Inst::Load {
            dst: 9,
            address: 8,
            volatile: true,
        };
        assert_eq!(indexed(&changed, "data"), 0);
        let mut changed = original.clone();
        changed.functions[0].instructions[9] = Inst::Store {
            address: 8,
            src: 2,
            volatile: false,
        };
        changed.objects[0].read_only = true;
        assert_eq!(indexed(&changed, "data"), 0);
        let mut changed = original;
        changed.functions[0].instructions[0] = Inst::Const {
            dst: 0,
            value: 65530,
        };
        assert_eq!(indexed(&changed, "data"), 0);
    }

    #[test]
    fn affine_offset_folding_retains_target_word_wrap_for_cancelled_offsets() {
        for (first, second) in [(Binary::Add, Binary::Sub), (Binary::Sub, Binary::Add)] {
            let mut program = affine_ir();
            let f = &mut program.functions[0];
            f.instructions[7] = Inst::Const {
                dst: 7,
                value: 65535,
            };
            f.instructions[8] = Inst::Binary {
                dst: 8,
                op: first,
                lhs: 6,
                rhs: 7,
            };
            f.instructions.insert(
                9,
                Inst::Binary {
                    dst: 10,
                    op: second,
                    lhs: 8,
                    rhs: 7,
                },
            );
            f.instructions[10] = Inst::Load {
                dst: 9,
                address: 10,
                volatile: false,
            };
            let function = &program.functions[0];
            let frame = frame(function, &program).unwrap();
            let mut helpers = BTreeSet::new();
            let emitter = Emitter {
                calls: &Default::default(),
                program: &program,
                function,
                frame: &frame,
                text: String::new(),
                serial: 0,
                helpers: &mut helpers,
                pointers: [None, None],
                global_writes: &[],
                global_write: false,
                expansion_budget: 0,
            };
            assert_eq!(
                emitter.absolute_index(10),
                Some(("__eb_obj_data+0".into(), 5))
            );
        }
    }
}
