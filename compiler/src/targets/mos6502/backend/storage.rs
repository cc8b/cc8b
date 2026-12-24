//! Deferred ordinary loads across stores to proven disjoint objects or fields.
//! The proof uses allocated object identities and complete byte extents, never
//! a symbol prefix or a promise that two arbitrary target pointers differ.
use super::*;

/// Store facts proved against the original, conservative frames. A rebuilt
/// frame may consume these facts, but must not generate its own justification.
/// They distinguish allocated globals from local backing storage only; they
/// never establish disjointness between two arbitrary user pointers.
pub(super) struct GlobalStores<'a> {
    function: &'a Function,
    stores: &'a [bool],
    eligible: Vec<bool>,
}

impl<'a> GlobalStores<'a> {
    pub(super) fn new(function: &'a Function, stores: &'a [bool]) -> Self {
        let mut eligible = vec![false; function.locals.len()];
        if stores.iter().any(|&proved| proved) {
            let escaped = crate::c99::opt::escaping_locals(function).0;
            for (id, local) in function.locals.iter().enumerate() {
                eligible[id] = !local.volatile && !escaped.contains(&id);
            }
        }
        Self {
            function,
            stores,
            eligible,
        }
    }

    fn global_store(&self, position: usize) -> bool {
        self.stores.get(position) == Some(&true)
            && matches!(
                self.function.instructions.get(position),
                Some(Inst::Store {
                    volatile: false,
                    ..
                })
            )
    }

    fn preserves_region(&self, source: &Region, position: usize) -> bool {
        matches!(source.object, ObjectId::Local(id) if self.eligible[id])
            && self.global_store(position)
    }

    /// A deferred pointer offset extends the lifetime of a memory-backed base.
    /// Permit the same local/global separation proof there, while rejecting
    /// numeric addresses, globals, escaped locals and out-of-object addends.
    pub(super) fn preserves_storage(&self, storage: &str, width: u16, position: usize) -> bool {
        if width == 0 || !self.global_store(position) {
            return false;
        }
        let split = storage.find(['+', '-']).unwrap_or(storage.len());
        let (name, mut suffix) = storage.split_at(split);
        let Some(local) = self
            .function
            .locals
            .iter()
            .enumerate()
            .find_map(|(id, local)| {
                (self.eligible[id] && name == local_symbol(self.function, id)).then_some(local)
            })
        else {
            return false;
        };
        let mut offset = 0i64;
        while !suffix.is_empty() {
            let sign = suffix.as_bytes()[0];
            suffix = &suffix[1..];
            let end = suffix.find(['+', '-']).unwrap_or(suffix.len());
            let Ok(amount) = suffix[..end].parse::<i64>() else {
                return false;
            };
            let Some(next) = (match sign {
                b'+' => offset.checked_add(amount),
                b'-' => offset.checked_sub(amount),
                _ => None,
            }) else {
                return false;
            };
            offset = next;
            suffix = &suffix[end..];
        }
        usize::try_from(offset)
            .ok()
            .and_then(|offset| offset.checked_add(usize::from(width)))
            .is_some_and(|end| end <= usize::from(local.size))
    }
}

#[derive(PartialEq, Eq)]
enum ObjectId {
    Global(usize),
    Local(usize),
}

struct Region {
    object: ObjectId,
    start: usize,
    end: usize,
}

impl Region {
    fn disjoint(&self, other: &Self) -> bool {
        self.object != other.object || self.end <= other.start || other.end <= self.start
    }
}

/// A bounded ordinary frame access cannot reach an unaddressed value.
pub(super) fn direct_local(f: &Function, fact: &Option<Known>, width: u16) -> Option<LocalId> {
    let Some(Known::Address(name, offset)) = fact else {
        return None;
    };
    let end = u16::try_from(*offset).ok()?.checked_add(width)?;
    // Decode one canonical symbol instead of formatting every local name.
    let digits = name.strip_prefix(&f.name)?.strip_prefix("__local")?;
    let id = digits.parse::<LocalId>().ok()?;
    let local = f.locals.get(id)?;
    (!local.volatile && end <= local.size && *name == local_symbol(f, id)).then_some(id)
}

fn region(
    f: &Function,
    program: &Program,
    known: &[Option<Known>],
    address: ValueId,
    size: u16,
) -> Option<Region> {
    let Some(Known::Address(name, offset)) = &known[address] else {
        return None;
    };
    let start = usize::try_from(*offset).ok()?;
    let end = start.checked_add(usize::from(size))?;
    let (object, extent) = program
        .objects
        .iter()
        .enumerate()
        .find(|(_, object)| global_symbol(program, &object.name) == *name)
        .map(|(id, object)| (ObjectId::Global(id), object.data.len()))
        .or_else(|| {
            f.locals
                .iter()
                .enumerate()
                .find(|(id, local)| !local.volatile && local_symbol(f, *id) == *name)
                .map(|(id, local)| (ObjectId::Local(id), usize::from(local.size)))
        })?;
    (size != 0 && end <= extent).then_some(Region { object, start, end })
}

/// An ordinary load can be read as late as the call instruction that uses
/// it. Check its original address, even when it precedes the first argument
/// capture. Numeric addresses and out-of-object displacements may overlap
/// an inactive frame.
pub(super) fn deferred_reads_in_bounds(f: &Function, program: &Program, frame: &Frame) -> bool {
    f.instructions.iter().all(|inst| match *inst {
        Inst::Load { dst, address, .. } if matches!(frame.known[dst], Some(Known::Storage(_))) => {
            region(f, program, &frame.known, address, f.values[dst].size).is_some()
        }
        _ => true,
    })
}

/// The caller already requires one unescaped definition of `dst`. Its address
/// facts likewise represent immutable values. Keep the existing capture for
/// overlap, unknown writes, volatile operations, calls, and control-flow edges.
pub(super) fn load(
    program: &Program,
    known: &[Option<Known>],
    uses: &[usize],
    position: usize,
    dst: ValueId,
    address: ValueId,
    global_stores: &GlobalStores<'_>,
) -> Option<Known> {
    let f = global_stores.function;
    if uses.iter().any(|&at| at <= position) {
        return None;
    }
    let storage = match &known[address] {
        Some(Known::Address(name, offset)) => {
            if *offset == 0 {
                name.clone()
            } else {
                format!("{name}{offset:+}")
            }
        }
        Some(Known::Constant(n)) => format!("${:04x}", n & 65535),
        _ => return None,
    };
    let last = uses.iter().copied().max().unwrap_or(position);
    let source = region(f, program, known, address, f.values[dst].size);
    for at in position + 1..=last {
        match &f.instructions[at] {
            Inst::Store {
                address,
                src,
                volatile,
            } => {
                // A final byte store reads its byte before writing it. A
                // final use as the store's pointer also captures that pointer
                // before any writes. Preserve these existing safe cases.
                let final_capture = at == last && (f.values[dst].size == 1 || *src != dst);
                if !final_capture {
                    if *volatile {
                        return None;
                    }
                    if source
                        .as_ref()
                        .is_some_and(|source| global_stores.preserves_region(source, at))
                    {
                        continue;
                    }
                    let target = region(f, program, known, *address, f.values[*src].size)?;
                    if !source.as_ref()?.disjoint(&target) {
                        return None;
                    }
                }
            }
            Inst::Vram { .. }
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
                if at != last =>
            {
                return None;
            }
            _ => {}
        }
    }
    Some(Known::Storage(storage))
}

#[cfg(test)]
mod tests {
    use super::*;

    // The unknown target deliberately has no local Known::Address fact. The
    // supplied Store bit stands for the independent whole-program proof that
    // this pointer reaches only an allocated global. This isolates consumption
    // of that proof from the existing direct-object disjointness optimization.
    fn fixture(width: u16) -> (Function, Vec<Option<Known>>, Vec<bool>) {
        let scalar = ValueType {
            size: width,
            signed: false,
        };
        let function = Function {
            name: "defer".into(),
            params: vec![0],
            return_type: Some(scalar),
            locals: vec![Local {
                name: "source".into(),
                size: width + 2,
                alignment: 1,
                volatile: false,
            }],
            values: vec![
                ValueType::WORD,
                scalar,
                ValueType::WORD,
                ValueType::BYTE,
                scalar,
            ],
            instructions: vec![
                Inst::Address {
                    dst: 0,
                    address: Address::Local(0),
                },
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Const { dst: 3, value: 17 },
                Inst::Store {
                    address: 2,
                    src: 3,
                    volatile: false,
                },
                Inst::Copy { dst: 4, src: 1 },
                Inst::Return(Some(4)),
            ],
        };
        let mut known = vec![None; function.values.len()];
        known[0] = Some(Known::Address(local_symbol(&function, 0), 0));
        (
            function,
            known,
            vec![false, false, false, true, false, false],
        )
    }

    fn deferred(f: &Function, known: &[Option<Known>], flags: &[bool]) -> Option<Known> {
        let use_position = f
            .instructions
            .iter()
            .position(|instruction| matches!(instruction, Inst::Copy { dst: 4, src: 1 }))
            .unwrap();
        load(
            &Program::default(),
            known,
            &[use_position],
            1,
            1,
            0,
            &GlobalStores::new(f, flags),
        )
    }

    #[test]
    fn proved_global_writes_preserve_complete_local_byte_word_and_dword_loads() {
        for width in [1, 2, 4] {
            let (f, mut known, flags) = fixture(width);
            assert!(deferred(&f, &known, &[]).is_none());
            for offset in [0, 1, 2] {
                known[0] = Some(Known::Address(local_symbol(&f, 0), offset));
                assert!(matches!(
                    deferred(&f, &known, &flags),
                    Some(Known::Storage(_))
                ));
            }
            for offset in [-1, 3, 65535] {
                known[0] = Some(Known::Address(local_symbol(&f, 0), offset));
                assert!(
                    deferred(&f, &known, &flags).is_none(),
                    "width {width}, offset {offset}"
                );
            }
        }
    }

    #[test]
    fn local_escape_and_volatility_reject_global_store_extension() {
        for width in [1, 2, 4] {
            let (mut f, known, mut flags) = fixture(width);
            f.locals[0].volatile = true;
            assert!(deferred(&f, &known, &flags).is_none());
            f.locals[0].volatile = false;
            // Even a later escape excludes this local from the new proof.
            f.instructions.insert(
                5,
                Inst::Store {
                    address: 2,
                    src: 0,
                    volatile: false,
                },
            );
            flags.insert(5, false);
            assert!(deferred(&f, &known, &flags).is_none());
        }
    }

    #[test]
    fn proof_does_not_claim_two_global_or_arbitrary_objects_are_disjoint() {
        let (f, mut known, flags) = fixture(2);
        let program = Program {
            objects: vec![Object {
                placement: Default::default(),
                name: "data".into(),
                data: vec![0; 8],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            ..Program::default()
        };
        known[0] = Some(Known::Address(global_symbol(&program, "data"), 0));
        assert!(load(
            &program,
            &known,
            &[4],
            1,
            1,
            0,
            &GlobalStores::new(&f, &flags)
        )
        .is_none());
        known[0] = Some(Known::Constant(0x8000));
        assert!(deferred(&f, &known, &flags).is_none());
    }

    #[test]
    fn mutation_unknown_writes_and_control_effects_keep_the_original_capture() {
        for width in [1, 2, 4] {
            let (f, known, flags) = fixture(width);
            let barriers = vec![
                Inst::Store {
                    address: 0,
                    src: 3,
                    volatile: false,
                },
                Inst::Store {
                    address: 2,
                    src: 3,
                    volatile: false,
                },
                Inst::Store {
                    address: 2,
                    src: 3,
                    volatile: true,
                },
                Inst::Load {
                    dst: 3,
                    address: 2,
                    volatile: true,
                },
                Inst::Fill {
                    address: 2,
                    value: 3,
                    count: 3,
                },
                Inst::Call {
                    dst: None,
                    function: "unknown".into(),
                    args: vec![],
                },
                Inst::Label(0),
                Inst::Jump(0),
                Inst::Branch {
                    condition: 3,
                    yes: 0,
                    no: 1,
                },
            ];
            for barrier in barriers {
                let mut changed = f.clone();
                changed.instructions.insert(4, barrier.clone());
                let mut changed_flags = flags.clone();
                changed_flags.insert(4, false);
                assert!(
                    deferred(&changed, &known, &changed_flags).is_none(),
                    "{barrier:?}, width {width}"
                );
            }
        }
    }

    #[test]
    fn pointer_storage_base_requires_exact_complete_eligible_local_extent() {
        let (mut f, _, flags) = fixture(2);
        let name = local_symbol(&f, 0);
        {
            let facts = GlobalStores::new(&f, &flags);
            for (suffix, width) in [("", 4), ("+1", 2), ("+3-1", 2)] {
                assert!(facts.preserves_storage(&format!("{name}{suffix}"), width, 3));
            }
            for (suffix, width) in [
                ("", 0),
                ("+3", 2),
                ("-1", 1),
                ("+65536", 1),
                ("+9223372036854775807+1", 1),
                ("+", 1),
                ("+1,x", 1),
            ] {
                assert!(!facts.preserves_storage(&format!("{name}{suffix}"), width, 3));
            }
            for bad in ["$8000", "__eb_obj_data", "defer__value0", "defer__arg0"] {
                assert!(!facts.preserves_storage(bad, 1, 3));
            }
            assert!(!facts.preserves_storage(&name, 1, 2));
            assert!(!facts.preserves_storage(&name, 1, 999));
        }
        f.instructions[3] = Inst::Store {
            address: 2,
            src: 3,
            volatile: true,
        };
        assert!(!GlobalStores::new(&f, &flags).preserves_storage(&name, 1, 3));
        f.instructions[3] = Inst::Const { dst: 3, value: 0 };
        assert!(!GlobalStores::new(&f, &flags).preserves_storage(&name, 1, 3));
    }
}
