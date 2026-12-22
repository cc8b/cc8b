//! Pasmo modules for targets with separate program and writable address ranges.
use super::{finish, outline, select_program, EmitOptions, NativeOutput, Program, TrialCache};
use crate::profile::Profile;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    ops::Range,
};

/// All ranges are half-open. The board owns the stack, program placement and
/// reset code, including initialization of each noncontiguous BSS window.
/// A fixed object must be backed by readable, writable, non-aliased memory.
/// Binding ordinary RAM does not confer volatile device access semantics.
#[derive(Debug, Clone)]
pub struct RomLayout {
    pub ram: Range<u16>,
    pub fixed_bss: BTreeMap<String, Range<u16>>,
}

impl RomLayout {
    fn validate(&self, program: &Program) -> Result<(), String> {
        if self.ram.is_empty() {
            return Err("Z80 module needs a nonempty RAM range".into());
        }
        let mut occupied = vec![&self.ram];
        for (name, range) in &self.fixed_bss {
            let object = program
                .objects
                .iter()
                .find(|obj| obj.name == *name)
                .ok_or_else(|| format!("unknown fixed BSS object '{name}'"))?;
            if object.read_only
                || !object.relocations.is_empty()
                || object.data.iter().any(|&b| b != 0)
            {
                return Err(format!(
                    "fixed object '{name}' must be zero-initialized writable storage"
                ));
            }
            if range.is_empty()
                || range.len() != object.data.len()
                || !range.start.is_multiple_of(u16::from(object.alignment))
            {
                return Err(format!(
                    "invalid size or alignment for fixed BSS object '{name}'"
                ));
            }
            if occupied
                .iter()
                .any(|other| range.start < other.end && other.start < range.end)
            {
                return Err(format!(
                    "overlapping RAM range for fixed BSS object '{name}'"
                ));
            }
            occupied.push(range);
        }
        Ok(())
    }
}

/// Emit a module without an ORG directive for inclusion in a board program.
/// Layout precedes machine optimization, so address and alias information
/// describes the final hardware addresses throughout the compilation.
/// The caller checks the assembled ROM and reserves __cc8b_stack_required
/// outside all supplied RAM ranges.
pub fn emit_rom_module(
    program: &Program,
    options: EmitOptions,
    profile: &Profile,
    layout: RomLayout,
) -> Result<NativeOutput, String> {
    super::verify::verify(program)?;
    layout.validate(program)?;
    let available = layout.ram.len();
    let cache = TrialCache {
        rom: Some(layout),
        ..Default::default()
    };
    let output = select_program(program, options, profile, cache)?;
    if output.ram_bytes > available {
        return Err(format!(
            "Z80 module needs {} bytes of RAM, only {available} available",
            output.ram_bytes
        ));
    }
    Ok(output)
}

/// Link-time short calls for boards with unused Z80 restart vectors.
/// Assemble each vector fragment at its key, then assemble the module
/// outside the vector area. The board owns reset and interrupt placement.
pub struct RestartLayout {
    pub vectors: BTreeMap<u8, String>,
    pub module: String,
}

/// A restart slot holds at most seven bytes plus RET. A call to another
/// outlined leaf can be expanded in place. Limit expansion to one level,
/// so even cyclic or malformed input cannot lead to recursive exploration.
struct VectorLeaf {
    span: Range<usize>,
    body: String,
    bytes: usize,
}

fn vector_leaf(lines: &[&str], target: &str, expand: bool) -> Option<VectorLeaf> {
    target.strip_prefix("__eb_z80_outline_")?;
    let start = lines
        .iter()
        .position(|s| s.strip_suffix(':') == Some(target))?;
    let mut body = String::new();
    let mut bytes = 0;
    for (at, &line) in lines.iter().enumerate().skip(start + 1) {
        if line.trim() == "ret" {
            return Some(VectorLeaf {
                span: start..at + 1,
                body,
                bytes,
            });
        }
        if let Some(callee) = outline::direct_call(line) {
            if !expand {
                return None;
            }
            let nested = vector_leaf(lines, callee, false)?;
            body.push_str(&nested.body);
            bytes += nested.bytes;
        } else {
            bytes += outline::leaf(line, &Default::default())?.1;
            writeln!(body, "{line}").unwrap();
        }
        if bytes > 7 {
            return None;
        }
    }
    None
}

/// In order of preference on equal placement scores, worst first.
/// A new RST and RET cost 21 T, replacing CALL with RST and JP
/// costs 4 T, and a direct RST saves at least 6 T per execution.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum RestartKind {
    Extract,
    Trampoline,
    Direct,
}

struct RestartCandidate {
    sites: Vec<usize>,
    fragment: String,
    remove: Range<usize>,
    benefit: usize,
    kind: RestartKind,
}

fn restart_candidates(
    assembly: &str,
    lines: &[&str],
    profile: &Profile,
    allow_new_calls: bool,
) -> Vec<RestartCandidate> {
    let mut calls = BTreeMap::<&str, Vec<usize>>::new();
    let mut leaves = BTreeMap::<(&str, usize), Vec<usize>>::new();
    let mut hot = false;
    let mut in_function = false;
    for (index, &line) in lines.iter().enumerate() {
        if let Some(name) = line
            .strip_prefix("__eb_fn_")
            .and_then(|s| s.strip_suffix(':'))
        {
            hot = profile.protects(name);
            in_function = true;
        } else if line.starts_with("__eb_z80_") {
            hot = false;
            in_function = false;
        } else if !hot {
            if let Some(target) = outline::direct_call(line) {
                calls.entry(target).or_default().push(index);
            } else if in_function && allow_new_calls {
                // Never introduce an RST inside a movable helper. Each new
                // call is a leaf, so all extra return addresses are disjoint.
                // Keep cheap comparisons inline through final placement.
                // Even a load and immediate test together can cost less
                // than the 21 T-states for a new RST and RET.
                if outline::branch_test(lines, index)
                    || line.trim().starts_with("ld a,")
                        && outline::branch_test(lines, index + 1)
                        && (lines[index + 1].trim().starts_with("cp ")
                            || lines[index + 1].trim().ends_with(",a"))
                {
                    continue;
                }
                if let Some((_, width @ 2..=7)) = outline::leaf(line, &Default::default()) {
                    leaves.entry((line, width)).or_default().push(index);
                }
            }
        }
    }

    // Charge all eight bytes of a slot, including unused padding. Give a
    // 50% preference to substitutions that already paid for a call.
    let mut ranked = Vec::new();
    for (target, sites) in calls {
        let saved = 2 * sites.len();
        if saved <= 8 {
            continue;
        }
        let mut remove = 0..0;
        let (fragment, kind) = if let Some(mut leaf) = vector_leaf(lines, target, true) {
            // A helper may also be a shared tail, a fallthrough target or
            // referenced by a hot caller. In those cases keep its old entry.
            let refs = assembly
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|&word| word == target)
                .count();
            if refs == sites.len() + 1
                && leaf.span.start > 0
                && finish::terminal(lines[leaf.span.start - 1])
            {
                remove = leaf.span;
            }
            leaf.body.push_str("    ret\n");
            (leaf.body, RestartKind::Direct)
        } else {
            (format!("    jp {target}\n"), RestartKind::Trampoline)
        };
        let reclaimed = lines[remove.clone()]
            .iter()
            .filter_map(|line| super::machine::bytes(&super::machine::Line::parse(line)))
            .sum::<usize>();
        ranked.push(RestartCandidate {
            sites,
            fragment,
            remove,
            benefit: 3 * (saved + reclaimed),
            kind,
        });
    }
    for ((line, width), sites) in leaves {
        let saved = (width - 1) * sites.len();
        if saved > 8 {
            ranked.push(RestartCandidate {
                sites,
                fragment: format!("{line}\n    ret\n"),
                remove: 0..0,
                benefit: 2 * saved,
                kind: RestartKind::Extract,
            });
        }
    }
    ranked.sort_by_key(|c| Reverse((c.benefit, c.kind)));
    ranked
}

/// Relax direct CALLs and share frequent instructions in free ROM slots.
/// A direct vector saves six T-states over CALL, a trampoline costs four.
/// Extracting an instruction adds 21 T-states and one return address.
/// Preserve profiled hot functions and require a proven stack allowance
/// before introducing a new call.
///
/// Supply only free eight-byte slots. Zero is reserved for reset. A board
/// using IM 1 must also keep $38 for its interrupt handler. This is a final
/// ROM layout step, never applied to ordinary relocatable or flat builds.
pub fn place_restart_calls(
    output: &NativeOutput,
    available: &[u8],
    profile: &Profile,
) -> Result<RestartLayout, String> {
    let mut free = BTreeSet::new();
    for &address in available {
        if !(8..=0x38).contains(&address) || address % 8 != 0 || !free.insert(address) {
            return Err(format!(
                "invalid or repeated Z80 restart vector ${address:02x}"
            ));
        }
    }
    let code = output.code().ok_or("missing Z80 code section")?;
    let lines: Vec<_> = code.lines().collect();
    let stack = outline::stack_bound(&output.assembly).filter(|&n| n <= 254);
    let ranked = restart_candidates(&output.assembly, &lines, profile, stack.is_some());
    let mut vectors = BTreeMap::new();
    let mut replacements = BTreeMap::new();
    let mut removed = BTreeSet::new();
    let mut extra_stack = false;
    for (address, candidate) in free.into_iter().zip(ranked) {
        extra_stack |= candidate.kind == RestartKind::Extract;
        removed.extend(candidate.remove);
        vectors.insert(address, candidate.fragment);
        replacements.extend(candidate.sites.into_iter().map(|index| (index, address)));
    }
    // Removing code between surviving endpoints can only decrease branch
    // and dispatch displacements. Omit even selected calls in moved bodies.
    let mut body = String::with_capacity(code.len());
    for (index, line) in lines.iter().enumerate() {
        if removed.contains(&index) {
            continue;
        }
        if let Some(address) = replacements.get(&index) {
            writeln!(body, "    rst ${address:02x}").unwrap();
        } else {
            writeln!(body, "{line}").unwrap();
        }
    }
    let mut module = output.assembly.replacen(code, &body, 1);
    if let Some(old) = stack.filter(|_| extra_stack) {
        module = module.replacen(
            &format!("__cc8b_stack_required equ {old}\n"),
            &format!("__cc8b_stack_required equ {}\n", old + 2),
            1,
        );
    }
    Ok(RestartLayout { vectors, module })
}
