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

/// Compiler-private zero-page blocks, in ABI order. Retain the whole
/// block even when a particular lowering only touches its low byte.
const BLOCKS: [(&str, usize); 8] = [
    ("__eb_a", 4),
    ("__eb_b", 4),
    ("__eb_r", 4),
    ("__eb_src", 2),
    ("__eb_dst", 2),
    ("__eb_len", 2),
    ("__eb_tmp", 1),
    ("__eb_sign", 2),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Scratch([bool; BLOCKS.len()]);

impl Scratch {
    pub const ALL: Self = Self([true; BLOCKS.len()]);

    fn blocks(self) -> impl Iterator<Item = (&'static str, usize)> {
        BLOCKS
            .into_iter()
            .zip(self.0)
            .filter_map(|(block, used)| used.then_some(block))
    }

    pub fn bytes(self) -> usize {
        self.blocks().map(|(_, size)| size).sum()
    }

    pub fn emit(self, out: &mut String) {
        use std::fmt::Write;
        out.push_str(".segment \"ZEROPAGE\"\n");
        for (name, size) in self.blocks() {
            writeln!(out, "{name}: .res {size}").unwrap();
        }
    }

    /// Scan the selected assembly, including arithmetic helpers and
    /// relocated/indirect operands. Skip only our own reservations.
    pub fn referenced(text: &str) -> Self {
        let mut used = [false; BLOCKS.len()];
        for line in text.lines() {
            let code = line.split(';').next().unwrap().trim();
            if !code.contains("__eb_") {
                continue;
            }
            if let Some((name, amount)) = code.split_once(": .res ") {
                if amount
                    .parse::<usize>()
                    .is_ok_and(|n| BLOCKS.contains(&(name, n)))
                {
                    continue;
                }
            }
            for token in code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_') {
                if token.starts_with("__eb_") {
                    if let Some(i) = BLOCKS.iter().position(|&(name, _)| name == token) {
                        used[i] = true;
                    }
                }
            }
        }
        Self(used)
    }

    pub fn covers(self, required: Self) -> bool {
        self.0
            .into_iter()
            .zip(required.0)
            .all(|(have, need)| have || !need)
    }
}

pub(super) fn scratch_byte(operand: &str) -> Option<(&str, usize)> {
    let mut parts = operand.split('+');
    let name = parts.next()?;
    let &(_, size) = BLOCKS.iter().find(|&&(symbol, _)| name == symbol)?;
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

#[cfg(test)]
mod scratch_tests {
    use super::*;
    use crate::targets::mos6502::link::ZeroPage;

    #[test]
    fn scratch_reservations_use_the_linkers_full_budget() {
        assert_eq!(Scratch::ALL.bytes(), ZeroPage::SCRATCH);
        let mut declarations = String::new();
        Scratch::ALL.emit(&mut declarations);
        assert_eq!(Scratch::referenced(&declarations).bytes(), 0);
        for (name, size) in BLOCKS {
            let reference = format!("    lda {name}+{}", size - 1);
            let required = Scratch::referenced(&reference);
            assert_eq!(required.bytes(), size);
            assert_eq!(required.blocks().next(), Some((name, size)));
            assert!(scratch_byte(&format!("{name}+{size}")).is_none());
        }
    }

    #[test]
    fn compact_layout_must_cover_all_reselected_helper_operands() {
        let body = "; __eb_sign\n__eb_fn_user__eb_tmp:\n    lda (__eb_src),y\n    sta __eb_a+2\n";
        let used = Scratch::referenced(body);
        assert_eq!(
            used.blocks().collect::<Vec<_>>(),
            [("__eb_a", 4), ("__eb_src", 2)]
        );
        assert!(used.covers(Scratch::referenced("lda #<(__eb_src+1)")));
        assert!(!used.covers(Scratch::referenced("sta (__eb_dst),y")));
        assert!(!used.covers(Scratch::referenced(".word __eb_a, __eb_len")));
    }
}
