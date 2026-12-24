//! Physical symbols shared by emission, register allocation and outlining.
use super::{Frame, Function, Program};
use std::collections::BTreeMap;

pub(super) fn local_symbol(f: &Function, id: usize) -> String {
    format!("{}__local{id}", f.name)
}

pub(super) fn global_symbol(program: &Program, name: &str) -> String {
    if program
        .functions
        .iter()
        .any(|function| function.name == name)
    {
        format!("__eb_fn_{name}")
    } else {
        format!("__eb_obj_{name}")
    }
}

pub(super) fn scratch_byte(operand: &str) -> Option<(&str, usize)> {
    let mut parts = operand.split('+');
    let name = parts.next()?;
    let size = match name {
        "__eb_a" | "__eb_b" | "__eb_r" => 4,
        "__eb_src" | "__eb_dst" | "__eb_len" | "__eb_sign" => 2,
        "__eb_tmp" => 1,
        _ => return None,
    };
    let byte = parts.try_fold(0usize, |sum, part| sum.checked_add(part.parse().ok()?))?;
    // Out-of-object offsets can alias another scratch object. Do not retain
    // facts for an expression whose complete physical destination is unknown.
    (byte < size).then_some((name, byte))
}

/// Resolve direct call symbols using the final static activation layout.
/// Retain the extent of each alias even when siblings share storage.
pub(super) fn named_slots<'a>(
    f: &'a Function,
    frame: &'a Frame,
) -> impl Iterator<Item = (String, (usize, usize))> + 'a {
    let args = f.params.iter().enumerate().map(move |(id, &local)| {
        let offset = frame.base + frame.locals[local];
        let width = usize::from(f.locals[local].size);
        (format!("{}__arg{id}", f.name), (offset, width))
    });
    args.chain(std::iter::once((
        format!("{}__result", f.name),
        (
            frame.base + frame.result,
            f.return_type.map_or(0, |ty| usize::from(ty.size)),
        ),
    )))
}

/// Physical addresses relative to the overlay, including every exported alias.
pub(super) fn frame_aliases(program: &Program, frames: &[Frame]) -> BTreeMap<String, usize> {
    let mut aliases = BTreeMap::new();
    for (f, frame) in program.functions.iter().zip(frames) {
        for (id, &offset) in frame.locals.iter().enumerate() {
            aliases.insert(local_symbol(f, id), frame.base + offset);
        }
        for (id, offset) in frame.values.iter().enumerate() {
            if let Some(offset) = offset {
                aliases.insert(format!("{}__value{id}", f.name), frame.base + offset);
            }
        }
        aliases.extend(named_slots(f, frame).map(|(name, (address, _))| (name, address)));
    }
    aliases
}
