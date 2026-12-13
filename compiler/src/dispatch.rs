//! Share the return path of a cold, closed jump table. Before:
//!   indirect jump -> case: call f / jump resume
//! After:
//!   call dispatch / jump resume / dispatch: indirect jump -> f
//! A mixed table can still jump to local code that ends in RET/RTS.
//! The indirect jump and the new call preserve registers and flags. Charge
//! one stack word per transformed table, even for mutually exclusive sites.
use crate::profile::Profile;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Cpu {
    Z80,
    Mos,
}
const TARGETS: &str = "jp (hl) ; cc8b targets: ";

fn label(line: &str) -> Option<&str> {
    line.strip_suffix(':')
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
}

fn jump(line: &str) -> Option<&str> {
    let (op, arg) = line.trim().split_once(' ')?;
    (matches!(op, "jp" | "jr" | "jmp") && !arg.contains(',')).then_some(arg)
}

fn call(line: &str) -> Option<&str> {
    let (op, arg) = line.trim().split_once(' ')?;
    (matches!(op, "jsr" | "call")
        && ["__eb_fn_", "__eb_outline_", "__eb_z80_outline_"]
            .iter()
            .any(|prefix| arg.starts_with(prefix)))
    .then_some(arg)
}

struct Code<'a> {
    cpu: Cpu,
    lines: Vec<&'a str>,
    labels: HashMap<&'a str, usize>,
    uses: HashMap<&'a str, Vec<usize>>,
}

impl<'a> Code<'a> {
    // Read the actual words or split low/high bytes. Only one dispatch site
    // may use this table. Its default path must go around the entire region.
    fn table(&self, name: &str, prefix: &str, data: &mut Vec<usize>) -> Option<Vec<&'a str>> {
        let mut entries = Vec::new();
        let first = self.labels.get(name)? + 1;
        for (i, line) in self.lines.iter().enumerate().skip(first) {
            let Some(row) = line.trim().strip_prefix(prefix) else {
                break;
            };
            data.push(i);
            entries.extend(row.split(','));
        }
        (!entries.is_empty()).then_some(entries)
    }

    fn rewrite(&self, at: usize, changes: &mut HashMap<usize, String>) -> Option<()> {
        let lines = &self.lines;
        let z80 = self.cpu == Cpu::Z80;
        let (invoke, goto, ret) = if z80 {
            ("call", "jp", "ret")
        } else {
            ("jsr", "jmp", "rts")
        };
        let header = at.saturating_sub(16)..at;
        let (load, table) = header.clone().rev().find_map(|i| {
            let s = lines[i].trim();
            let name = if z80 {
                s.strip_prefix("ld de,")?
                    .starts_with("__eb_z80_switch_table_")
                    .then_some(&s[6..])?
            } else {
                s.strip_prefix("lda ")?
                    .strip_suffix(",x")?
                    .strip_suffix("_high")?
            };
            Some((i, name))
        })?;
        let mut data = Vec::new();
        let only_use = |name: &str, pos: usize| self.uses.get(name).is_some_and(|v| v == &[pos]);
        let entries = if z80 {
            if !only_use(table, load) {
                return None;
            }
            let targets: HashSet<_> = lines[at].trim().strip_prefix(TARGETS)?.split(',').collect();
            let entries = self.table(table, "dw ", &mut data)?;
            if targets != entries.iter().copied().collect() {
                return None;
            }
            entries
        } else {
            let high = format!("{table}_high");
            if !only_use(table, load.checked_sub(2)?)
                || !only_use(&high, load)
                || lines[load - 1].trim() != "sta __eb_dst"
                || lines[load + 1].trim() != "sta __eb_dst+1"
                || !lines[load + 2..at].iter().all(|s| label(s).is_some())
            {
                return None;
            }
            let low = self.table(table, ".byte ", &mut data)?;
            let high = self.table(&high, ".byte ", &mut data)?;
            let names = low
                .iter()
                .map(|s| s.strip_prefix('<'))
                .collect::<Option<Vec<_>>>()?;
            if high.len() != names.len()
                || high
                    .iter()
                    .zip(&names)
                    .any(|(h, n)| h.strip_prefix('>') != Some(*n))
            {
                return None;
            }
            names
        };
        let first = at + 1;
        let last = entries
            .iter()
            .map(|s| self.labels.get(s).copied())
            .collect::<Option<Vec<_>>>()?;
        if last.iter().min()? != &first {
            return None;
        }
        let end = header.rev().find_map(|i| {
            let (op, args) = lines[i].trim().split_once(' ')?;
            if !matches!(op, "jp" | "jr" | "jmp" | "bcs" | "bcc") {
                return None;
            }
            let target = *self.labels.get(args.rsplit(',').next()?)?;
            (target > *last.iter().max()?).then_some(target)
        })?;
        let arms = first..end;
        let join = jump(lines[end - 1])?;
        if arms.contains(self.labels.get(join)?) || changes.contains_key(&at) {
            return None;
        }
        // No alternative entry can arrive without the new return address.
        // No path can leave with it still on the stack. Reject unknown code,
        // stack manipulation and nested switches. A local branch is fine.
        let mut exits = Vec::new();
        let mut direct = HashMap::new();
        for i in arms.clone() {
            let s = lines[i].trim();
            if let Some(name) = label(s) {
                if name.starts_with("__eb_") && !name.starts_with("__eb_label_") {
                    return None;
                }
                if self
                    .uses
                    .get(name)
                    .into_iter()
                    .flatten()
                    .any(|&u| u != at && !arms.contains(&u) && !data.contains(&u))
                {
                    return None;
                }
                continue;
            }
            let (op, arg) = s.split_once(' ').unwrap_or((s, ""));
            if call(s).is_some() {
                continue;
            }
            if jump(s) == Some(join) {
                exits.push(i);
                // Eliminate the whole wrapper only if nothing can fall
                // through to it and it has no internal branch predecessors.
                if i >= first + 2 && (i == first + 2 || jump(lines[i - 3]).is_some()) {
                    if let (Some(name), Some(target)) = (label(lines[i - 2]), call(lines[i - 1])) {
                        if entries.contains(&name)
                            && !self.uses.get(name)?.iter().any(|j| arms.contains(j))
                        {
                            direct.insert(name, target);
                        }
                    }
                }
                continue;
            }
            if matches!(
                op,
                "jp" | "jr"
                    | "jmp"
                    | "beq"
                    | "bne"
                    | "bcc"
                    | "bcs"
                    | "bmi"
                    | "bpl"
                    | "bvc"
                    | "bvs"
                    | "djnz"
            ) {
                if !arms.contains(self.labels.get(arg.rsplit(',').next()?)?) {
                    return None;
                }
            } else if !matches!(
                op,
                "ld" | "lda"
                    | "ldx"
                    | "ldy"
                    | "sta"
                    | "stx"
                    | "sty"
                    | "tax"
                    | "txa"
                    | "tay"
                    | "tya"
                    | "inc"
                    | "dec"
                    | "inx"
                    | "dex"
                    | "iny"
                    | "dey"
                    | "cp"
                    | "cmp"
                    | "cpx"
                    | "cpy"
                    | "add"
                    | "adc"
                    | "sub"
                    | "sbc"
                    | "and"
                    | "ora"
                    | "or"
                    | "xor"
                    | "eor"
                    | "bit"
                    | "clc"
                    | "sec"
                    | "asl"
                    | "lsr"
                    | "rol"
                    | "ror"
            ) || words(arg).any(|w| w == "sp")
            {
                return None;
            }
        }
        // A local return saves at least one byte. A direct entry drops an
        // additional three-byte call and the return. Never grow the span
        // of a branch across the dispatch. Interior spans only shrink.
        if exits.len() + 4 * direct.len() <= 6 || data.iter().any(|i| changes.contains_key(i)) {
            return None;
        }
        let stub = format!("__eb_label_invoke_{table}");
        if self.labels.contains_key(stub.as_str()) {
            return None;
        }
        let mut dispatch = format!("    {invoke} {stub}\n    {goto} {join}\n{stub}:\n");
        if z80 {
            let mut names: Vec<_> = entries
                .iter()
                .map(|n| direct.get(n).copied().unwrap_or(n))
                .collect();
            names.sort_unstable();
            names.dedup();
            write!(dispatch, "    {TARGETS}{}", names.join(",")).unwrap();
        } else {
            dispatch.push_str(lines[at]);
        }
        changes.insert(at, dispatch);
        for i in exits {
            if let Some(target) = call(lines[i - 1]) {
                let remove =
                    i >= first + 2 && label(lines[i - 2]).is_some_and(|n| direct.contains_key(n));
                if remove {
                    changes.insert(i - 2, String::new());
                }
                changes.insert(
                    i - 1,
                    if remove {
                        String::new()
                    } else {
                        format!("    {goto} {target}")
                    },
                );
                changes.insert(i, String::new());
            } else {
                changes.insert(i, format!("    {ret}"));
            }
        }
        for i in data {
            let (prefix, row) = lines[i].split_once(if z80 { "dw " } else { ".byte " })?;
            let values: Vec<_> = row
                .split(',')
                .map(|arg| {
                    let (kind, name) = arg.split_at(usize::from(!z80));
                    format!("{kind}{}", direct.get(name).copied().unwrap_or(name))
                })
                .collect();
            changes.insert(
                i,
                format!(
                    "{prefix}{}{}",
                    if z80 { "dw " } else { ".byte " },
                    values.join(",")
                ),
            );
        }
        Some(())
    }
}

pub(crate) fn optimize(
    source: &str,
    cpu: Cpu,
    profile: &Profile,
    stack: usize,
) -> Option<(String, usize)> {
    let lines: Vec<_> = source.lines().collect();
    let mut sites = Vec::new();
    let mut hot = true;
    let mut labels = HashMap::new();
    for (i, &line) in lines.iter().enumerate() {
        if let Some(name) = label(line) {
            labels.insert(name, i);
            if let Some(name) = name.strip_prefix("__eb_fn_") {
                hot = profile.protects(name);
            }
        } else if !hot
            && match cpu {
                Cpu::Z80 => line.trim().starts_with(TARGETS),
                Cpu::Mos => line.trim() == "jmp (__eb_dst)",
            }
        {
            sites.push(i)
        }
    }
    if sites.is_empty() {
        return None;
    }
    let mut uses = HashMap::<_, Vec<_>>::new();
    for (i, &line) in lines.iter().enumerate().filter(|(_, l)| !l.ends_with(':')) {
        for name in words(line).filter(|w| labels.contains_key(w)) {
            uses.entry(name).or_default().push(i);
        }
    }
    let code = Code {
        cpu,
        lines,
        labels,
        uses,
    };
    let mut changes = HashMap::new();
    let mut required = stack;
    for at in sites {
        if required <= 254 && code.rewrite(at, &mut changes).is_some() {
            required += 2;
        }
    }
    if changes.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(source.len());
    for (i, line) in code.lines.into_iter().enumerate() {
        let s = changes.get(&i).map(String::as_str).unwrap_or(line);
        if !s.is_empty() {
            writeln!(text, "{s}").unwrap();
        }
    }
    Some((text, required))
}

#[cfg(test)]
mod tests {
    use super::*;

    const Z: &str = "__eb_fn_next:
    jr nc,invalid
    ld de,__eb_z80_switch_table_next_0
    jp (hl) ; cc8b targets: left,right,other
left:
    call __eb_fn_l
    jp resume
right:
    call __eb_fn_r
    jp resume
other:
    inc a
    jr resume
invalid:
    ret
resume:
    ret
__eb_z80_switch_table_next_0:
    dw left,right,other,right
";
    const M: &str = "__eb_fn_next:
    bcs invalid
    lda table,x
    sta __eb_dst
    lda table_high,x
    sta __eb_dst+1
jump:
    jmp (__eb_dst)
left:
    jsr __eb_fn_l
    jmp resume
right:
    jsr __eb_fn_r
    jmp resume
other:
    inx
    jmp resume
invalid:
    rts
resume:
    rts
table:
    .byte <left,<right,<other
table_high:
    .byte >left,>right,>other
";
    #[test]
    fn mixed_arms_and_repeated_destinations_keep_both_table_halves_in_sync() {
        let (z, n) = optimize(Z, Cpu::Z80, &Profile::default(), 254).unwrap();
        assert_eq!(n, 256);
        assert!(z.contains("dw __eb_fn_l,__eb_fn_r,other,__eb_fn_r"));
        assert!(z.contains("targets: __eb_fn_l,__eb_fn_r,other"));
        assert!(z.contains("inc a\n    ret\ninvalid:"));
        let (m, n) = optimize(M, Cpu::Mos, &Profile::default(), 32).unwrap();
        assert_eq!(n, 34);
        assert!(m.contains("jsr __eb_label_invoke_table\n    jmp resume"));
        for c in ['<', '>'] {
            assert!(m.contains(&format!(".byte {c}__eb_fn_l,{c}__eb_fn_r,{c}other")));
        }
        assert!(m.contains("inx\n    rts\ninvalid:"));
    }
    #[test]
    fn reject_open_regions_inconsistent_tables_and_stack_overflow() {
        let hot = Profile::train([("next", 1)]);
        for (cpu, src) in [(Cpu::Z80, Z), (Cpu::Mos, M)] {
            assert!(optimize(src, cpu, &hot, 0).is_none());
            assert!(optimize(src, cpu, &Profile::default(), 255).is_none());
            assert!(
                optimize(&format!("    jp other\n{src}"), cpu, &Profile::default(), 0).is_none()
            );
        }
        for bad in [
            Z.replace("inc a", "push af"),
            Z.replace("inc a", "jr z,invalid"),
            Z.replace("inc a", "ret nz"),
            Z.replace("dw left", "dw invalid"),
            Z.replace("inc a", "ld hl,sp"),
            Z.replace("inc a", "call unknown"),
        ] {
            assert!(
                optimize(&bad, Cpu::Z80, &Profile::default(), 0).is_none(),
                "{bad}"
            );
        }
        for bad in [
            M.replace(">left", ">other"),
            M.replace("inx", "tsx"),
            M.replace("inx", "rts"),
            M.replace("inx", "bne invalid"),
        ] {
            assert!(
                optimize(&bad, Cpu::Mos, &Profile::default(), 0).is_none(),
                "{bad}"
            );
        }
    }
}
