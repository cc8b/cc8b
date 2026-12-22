//! Retain equalities for compiler-owned pointer bytes across the selected CFG.
//!
//! Each fact relates current physical frame contents or a fixed address byte to
//! A or one of the four reserved pointer bytes. Joins intersect these facts;
//! writes invalidate physical aliases rather than static definition IDs. Only
//! redundant pointer stores and adjacent, dead private loads can disappear.
//! Every user-memory access remains present and in its original order.
use super::register_alloc::{Facts, Location};
use super::register_liveness::{Analysis, LineEffects};
use super::{scratch_byte, Frame, Function, Inst, Program};
use crate::machine::{Flow, MemoryEffect, Opcode, State, StateSet};
use std::collections::{BTreeSet, VecDeque};

const MAX_LINES: usize = 16_384;
const MAX_WORK: usize = 1_000_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stats {
    pub stores_removed: usize,
    pub loads_removed: usize,
    pub bytes_saved: usize,
    /// Static one-visit savings, before cleanup and outlining.
    pub cycles_saved: usize,
}
pub(super) struct Output {
    pub lines: Vec<String>,
    pub stats: Stats,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Atom {
    Frame(usize),
    Immediate(String),
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Values {
    a: BTreeSet<Atom>,
    /// Source low/high, then destination low/high. Empty means unknown.
    pointer: [BTreeSet<Atom>; 4],
}
impl Values {
    fn meet(&self, other: &Self) -> Self {
        Self {
            a: self.a.intersection(&other.a).cloned().collect(),
            pointer: std::array::from_fn(|i| {
                self.pointer[i]
                    .intersection(&other.pointer[i])
                    .cloned()
                    .collect()
            }),
        }
    }
    fn forget(&mut self, byte: usize) {
        self.a.remove(&Atom::Frame(byte));
        for pointer in &mut self.pointer {
            pointer.remove(&Atom::Frame(byte));
        }
    }
}
#[derive(Clone, Copy, Debug)]
enum Cell {
    Frame(usize),
    Pointer(usize),
    Other,
    Unknown,
}
#[derive(Clone)]
struct Access {
    cell: Cell,
    immediate: Option<String>,
    writes: bool,
    bounded: bool,
}
fn writes(opcode: Option<Opcode>) -> bool {
    matches!(
        opcode,
        Some(
            Opcode::Sta
                | Opcode::Stx
                | Opcode::Sty
                | Opcode::Inc
                | Opcode::Dec
                | Opcode::Asl
                | Opcode::Lsr
                | Opcode::Rol
                | Opcode::Ror
        )
    )
}
fn access(effect: &LineEffects, facts: &Facts) -> Access {
    let writes = writes(effect.opcode) && effect.memory != MemoryEffect::None;
    let cell = match scratch_byte(&effect.operand) {
        Some(("__eb_src", byte)) => Cell::Pointer(byte),
        Some(("__eb_dst", byte)) => Cell::Pointer(2 + byte),
        _ => match facts.location(&effect.operand, writes) {
            Some(Location::Frame(byte)) => Cell::Frame(byte),
            Some(Location::Other) => Cell::Other,
            None => Cell::Unknown,
        },
    };
    // A location counter or cheap local label can denote different bytes at
    // different instruction sites. Accept only fixed, link-stable spellings.
    let immediate = effect
        .operand
        .strip_prefix('#')
        .filter(|value| {
            !value.is_empty()
                && value
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_$()+-<>".contains(&b))
        })
        .map(|value| {
            let number = value.strip_prefix('$').map_or_else(
                || value.parse::<u8>().ok(),
                |v| u8::from_str_radix(v, 16).ok(),
            );
            number.map_or_else(|| value.to_owned(), |v| v.to_string())
        });
    Access {
        cell,
        immediate,
        writes,
        bounded: !matches!(cell, Cell::Unknown) || effect.global_access,
    }
}
fn transfer(
    input: &Values,
    effect: &LineEffects,
    access: &Access,
    eligible: &BTreeSet<usize>,
) -> Values {
    if !effect.known
        || matches!(effect.flow, Flow::Call | Flow::Return)
        || effect.flow == Flow::Jump && effect.operand.starts_with('(')
        || access.writes && !access.bounded
    {
        return Values::default();
    }
    // Ordinary reads cannot mutate nonvolatile, nonescaping private storage.
    // They stay in the output even when their resulting A value is unknown.
    let mut result = input.clone();
    if effect.opcode == Some(Opcode::Lda) {
        result.a = if let Some(value) = &access.immediate {
            BTreeSet::from([Atom::Immediate(value.clone())])
        } else {
            match access.cell {
                Cell::Frame(byte) if eligible.contains(&byte) => {
                    BTreeSet::from([Atom::Frame(byte)])
                }
                Cell::Pointer(pointer) => input.pointer[pointer].clone(),
                _ => BTreeSet::new(),
            }
        };
    } else if access.writes {
        match access.cell {
            Cell::Frame(byte) => {
                result.forget(byte);
                if effect.opcode == Some(Opcode::Sta) && eligible.contains(&byte) {
                    result.a.insert(Atom::Frame(byte));
                }
            }
            Cell::Pointer(pointer) => {
                result.pointer[pointer] = if effect.opcode == Some(Opcode::Sta) {
                    input.a.clone()
                } else {
                    BTreeSet::new()
                };
            }
            Cell::Other | Cell::Unknown => {}
        }
    }
    if effect.opcode != Some(Opcode::Lda) && effect.writes.contains(State::A) {
        result.a.clear();
    }
    result
}

pub(super) fn optimize(
    lines: &[String],
    eligible: &BTreeSet<usize>,
    analysis: &Analysis,
    program: &Program,
    function: &Function,
    frame: &Frame,
) -> Output {
    let mut output = Output {
        lines: lines.to_vec(),
        stats: Stats::default(),
    };
    let n = lines.len();
    // Selected assembly has no per-access qualifier information. Reject the
    // entire function so volatile aliases and device effects cannot silently
    // invalidate a retained relation between otherwise ordinary accesses.
    if function.instructions.iter().any(|inst| {
        matches!(
            inst,
            Inst::Load { volatile: true, .. }
                | Inst::Store { volatile: true, .. }
                | Inst::FarLoad { .. }
                | Inst::FarStore { .. }
        )
    }) {
        return output;
    }
    if n == 0
        || n > MAX_LINES
        || analysis.effects.len() != n
        || analysis.successors.len() != n
        || analysis.live_out.len() != n
        || analysis.successors.iter().flatten().any(|&next| next >= n)
        || analysis.effects.iter().any(|effect| !effect.known)
    {
        return output;
    }
    let facts = Facts::new(program, function, frame);
    let accesses: Vec<_> = analysis
        .effects
        .iter()
        .map(|effect| access(effect, &facts))
        .collect();
    // Unvisited predecessors contribute when first reached; later backedges
    // intersect earlier facts. The external entry always contributes unknown.
    // No code is changed unless the bounded fixed-point analysis completes.
    let mut incoming = vec![None; n];
    incoming[0] = Some(Values::default());
    let mut pending = VecDeque::from([0]);
    let mut queued = vec![false; n];
    queued[0] = true;
    let mut work = 0;
    while let Some(at) = pending.pop_front() {
        work += 1;
        if work > MAX_WORK {
            return output;
        }
        queued[at] = false;
        let next = transfer(
            incoming[at].as_ref().expect("queued reachable line"),
            &analysis.effects[at],
            &accesses[at],
            eligible,
        );
        for &successor in &analysis.successors[at] {
            let merged = incoming[successor]
                .as_ref()
                .map_or_else(|| next.clone(), |old| old.meet(&next));
            if incoming[successor].as_ref() != Some(&merged) {
                incoming[successor] = Some(merged);
                if !queued[successor] {
                    pending.push_back(successor);
                    queued[successor] = true;
                }
            }
        }
    }
    let mut remove = vec![false; n];
    for at in 0..n {
        let redundant = if let (Some(state), Cell::Pointer(pointer), Some(Opcode::Sta)) = (
            &incoming[at],
            accesses[at].cell,
            analysis.effects[at].opcode,
        ) {
            !state.a.is_disjoint(&state.pointer[pointer])
        } else {
            false
        };
        if !redundant {
            continue;
        }
        remove[at] = true;
        output.stats.stores_removed += 1;
        output.stats.bytes_saved += 2;
        output.stats.cycles_saved += 3;
        // The STA itself changes no CPU flags. Its adjacent producer can also
        // disappear only if the original CFG proves A, N and Z dead afterward.
        // Never remove an observable source read or cross a label/instruction.
        if at != 0
            && analysis.effects[at - 1].opcode == Some(Opcode::Lda)
            && !analysis.live_out[at].intersects(StateSet::A | StateSet::N | StateSet::Z)
            && (accesses[at - 1].immediate.is_some()
                || match accesses[at - 1].cell {
                    Cell::Frame(byte) => eligible.contains(&byte),
                    Cell::Pointer(_) => true,
                    _ => false,
                })
        {
            remove[at - 1] = true;
            output.stats.loads_removed += 1;
            let (bytes, cycles) = if accesses[at - 1].immediate.is_some() {
                (2, 2)
            } else if matches!(accesses[at - 1].cell, Cell::Pointer(_)) {
                (2, 3)
            } else {
                (3, 4)
            };
            output.stats.bytes_saved += bytes;
            output.stats.cycles_saved += cycles;
        }
    }
    output.lines = lines
        .iter()
        .enumerate()
        .filter(|(at, _)| !remove[*at])
        .map(|(_, line)| line.clone())
        .collect();
    output
}
