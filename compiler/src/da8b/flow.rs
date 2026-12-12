//! Reachable instruction starts form a graph. Bytes can belong to more than
//! one node, so byte coverage is only used for rendering, never as a visited set.
use super::{Cpu, Hints};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write;

#[derive(Clone, Copy)]
enum Flow {
    Next,
    End,
    Jump(u16, bool), // target, conditional
    Call(u16, bool),
}

// Only invoked after the decoder accepts the entire instruction.
fn flow(cpu: Cpu, pc: u16, bytes: &[u8]) -> Flow {
    use Flow::*;
    let absolute = || u16::from_le_bytes([bytes[1], bytes[2]]);
    let relative = || {
        pc.wrapping_add(2)
            .wrapping_add_signed(i16::from(bytes[1] as i8))
    };
    match cpu {
        Cpu::Mos => match bytes[0] {
            0x20 => Call(absolute(), false),
            0x4c => Jump(absolute(), false),
            0x00 | 0x40 | 0x60 | 0x6c => End,
            op if op & 0x1f == 0x10 => Jump(relative(), true),
            _ => Next,
        },
        Cpu::Z80 => match bytes[0] {
            0xcd => Call(absolute(), false),
            op if op & 0xc7 == 0xc4 => Call(absolute(), true),
            op if op & 0xc7 == 0xc7 => Call(u16::from(op & 0x38), false),
            0xc3 => Jump(absolute(), false),
            op if op & 0xc7 == 0xc2 => Jump(absolute(), true),
            op @ (0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38) => Jump(relative(), op != 0x18),
            0xe9 | 0xc9 | 0x76 => End,
            0xdd | 0xfd if bytes[1] == 0xe9 => End,
            0xed if matches!(bytes[1], 0x45 | 0x4d) => End,
            _ => Next, // includes the untaken edge of conditional returns
        },
    }
}

struct Instruction {
    len: usize,
    text: String,
    flow: Flow,
}

#[derive(Default)]
struct Routine {
    entry: bool,
    calls: BTreeSet<u16>,
    slots: BTreeSet<u16>,
}

pub(super) struct Analysis<'a> {
    cpu: Cpu,
    origin: u16,
    image: &'a [u8],
    hints: Hints,
    code: BTreeMap<u16, Instruction>,
    coverage: Vec<u8>,
    routines: BTreeMap<u16, Routine>,
    branches: BTreeSet<u16>,
    rejected: BTreeMap<u16, &'static str>,
    notes: BTreeMap<u16, String>,
}

pub(super) fn analyze(
    cpu: Cpu,
    origin: u16,
    image: &[u8],
    mut hints: Hints,
) -> Result<Analysis<'_>, String> {
    let profile = cpu.target();
    let base = usize::from(origin);
    if image.is_empty() || image.len() > 65536 - base {
        return Err("expected a nonempty image fitting in 16-bit address space".into());
    }
    let offset = |pc: u16| usize::from(pc.wrapping_sub(origin));
    let inside = |pc: u16| pc >= origin && offset(pc) < image.len();
    if hints.roots.is_empty() {
        hints.roots.insert(origin);
    }
    for &pc in hints.roots.iter().chain(hints.comments.keys()) {
        if !inside(pc) {
            return Err(format!("address ${pc:04x} outside image"));
        }
    }
    let mut blocked = vec![false; image.len()];
    let mut notes = BTreeMap::new();
    let mut routines = BTreeMap::<u16, Routine>::new();
    for &pc in &hints.roots {
        routines.entry(pc).or_default().entry = true;
    }
    for &(start, count) in &hints.data {
        blocked
            .get_mut(offset(start)..offset(start) + count)
            .ok_or_else(|| format!("data range at ${start:04x} outside image"))?
            .fill(true);
    }
    for &(start, count) in &hints.tables {
        let range = offset(start)..offset(start) + count * 2;
        let table = image
            .get(range.clone())
            .ok_or_else(|| format!("table at ${start:04x} outside image"))?;
        blocked[range].fill(true);
        for (i, word) in table.chunks_exact(2).enumerate() {
            let slot = start + (i * 2) as u16;
            let dest = u16::from_le_bytes(cpu.target().order.swap_if_big([word[0], word[1]]));
            notes.insert(slot, format!("dispatch[{i}] -> ${dest:04x}"));
            if inside(dest) {
                routines.entry(dest).or_default().slots.insert(slot);
            }
        }
    }
    let mut pending: VecDeque<u16> = routines.keys().copied().collect();
    let mut result = Analysis {
        cpu,
        origin,
        image,
        hints,
        code: BTreeMap::new(),
        coverage: vec![0; image.len()],
        routines,
        branches: BTreeSet::new(),
        rejected: BTreeMap::new(),
        notes,
    };
    while let Some(pc) = pending.pop_front() {
        if !inside(pc) || result.code.contains_key(&pc) || result.rejected.contains_key(&pc) {
            continue;
        }
        let i = offset(pc);
        if !pc.is_multiple_of(u16::from(profile.instruction_alignment)) {
            result.rejected.insert(pc, "unaligned instruction address");
            continue;
        }
        if blocked[i] {
            result.rejected.insert(pc, "path reaches marked data");
            continue;
        }
        let Some((len, text)) = cpu.decode(&image[i..], pc, result.hints.index_halves) else {
            result
                .rejected
                .insert(pc, "unsupported or truncated instruction");
            continue;
        };
        if blocked[i..i + len].contains(&true) {
            result
                .rejected
                .insert(pc, "instruction would cross into marked data");
            continue;
        }
        for byte in &mut result.coverage[i..i + len] {
            *byte += 1;
        }
        let flow = flow(cpu, pc, &image[i..i + len]);
        result.code.insert(pc, Instruction { len, text, flow });
        let mut next = i + len;
        match flow {
            Flow::Next => {}
            Flow::End => continue,
            Flow::Jump(target, conditional) => {
                result.branches.insert(target);
                pending.push_back(target);
                if !conditional {
                    continue;
                }
            }
            Flow::Call(target, conditional) => {
                if inside(target) {
                    result.routines.entry(target).or_default().calls.insert(pc);
                    pending.push_back(target);
                }
                if !conditional {
                    if result.hints.stops.contains(&target) {
                        continue;
                    }
                    if let Some(&size) = result.hints.inline.get(&target) {
                        // These bytes are operands on this path. A separate branch
                        // into them is still allowed to establish an instruction.
                        if next < image.len() {
                            result.notes.insert(
                                (base + next) as u16,
                                format!("{size} inline bytes for ${target:04x}"),
                            );
                        }
                        next += size;
                    }
                }
            }
        }
        if next < image.len() {
            pending.push_back((base + next) as u16);
        }
    }
    result.routines.retain(|pc, _| result.code.contains_key(pc));
    Ok(result)
}

fn addresses(set: &BTreeSet<u16>) -> String {
    set.iter()
        .map(|pc| format!("${pc:04x}"))
        .collect::<Vec<_>>()
        .join(",")
}
impl Analysis<'_> {
    fn label(&self, pc: u16) -> Option<String> {
        if self.hints.raw || !self.code.contains_key(&pc) {
            return None;
        }
        let prefix = if let Some(name) = self.hints.names.get(&pc) {
            if name.as_bytes()[0].is_ascii_digit() {
                format!("sub_{name}")
            } else {
                name.clone()
            }
        } else if self.routines.contains_key(&pc) {
            "sub".into()
        } else if self.branches.contains(&pc) {
            "loc".into()
        } else {
            return None;
        };
        Some(format!("{prefix}_{pc:04x}"))
    }
    fn mnemonic(&self, op: &Instruction) -> String {
        if let Flow::Jump(target, _) | Flow::Call(target, _) = op.flow {
            if op.len > 1 {
                if let Some(label) = self.label(target) {
                    if let Some((lhs, _)) = op.text.rsplit_once('$') {
                        return format!("{lhs}{label}");
                    }
                }
            }
        }
        op.text.clone()
    }
    fn overlaps(&self, pc: u16, op: &Instruction) -> bool {
        let i = usize::from(pc - self.origin);
        self.coverage[i..i + op.len].iter().any(|&n| n > 1)
    }
    fn marker(&self, pc: u16) -> bool {
        self.code.contains_key(&pc)
            || self.rejected.contains_key(&pc)
            || self.notes.contains_key(&pc)
            || self.hints.comments.contains_key(&pc)
    }
    pub(super) fn listing(&self) -> String {
        let mut output = format!("; CPU: {}\n", self.cpu.target().id);
        if self.hints.format == super::asm_io::Format::Prg {
            output.push_str("; Format: prg\n");
        }
        let directive = match self.cpu {
            Cpu::Mos => {
                writeln!(
                    output,
                    "; NMOS 6502 (ca65)\n.setcpu \"6502\"\n.segment \"CODE\"\n.org ${:04x}",
                    self.origin
                )
                .unwrap();
                ".byte"
            }
            Cpu::Z80 => {
                writeln!(output, "; Zilog Z80 (Pasmo)\norg ${:04x}", self.origin).unwrap();
                "db"
            }
        };
        let mut i = 0;
        while i < self.image.len() {
            let pc = self.origin + i as u16;
            if !self.hints.raw {
                if let Some(info) = self.routines.get(&pc) {
                    output.push('\n');
                    if info.entry {
                        output.push_str("; entry\n");
                    }
                    if !info.calls.is_empty() {
                        writeln!(output, "; called from {}", addresses(&info.calls)).unwrap();
                    }
                    if !info.slots.is_empty() {
                        writeln!(output, "; table slots {}", addresses(&info.slots)).unwrap();
                    }
                }
                for note in [self.hints.comments.get(&pc), self.notes.get(&pc)]
                    .into_iter()
                    .flatten()
                {
                    writeln!(output, "; {note}").unwrap();
                }
                if let Some(label) = self.label(pc) {
                    writeln!(output, "{label}:").unwrap();
                }
            }
            if let Some(reason) = self.rejected.get(&pc) {
                writeln!(output, "; ${pc:04x} stopped: {reason}").unwrap();
            }
            let mut line = None;
            let mut n = 1;
            if let Some(op) = self.code.get(&pc) {
                let mnemonic = self.mnemonic(op);
                // No assembler can emit two instructions at the same byte.
                // Show all interpretations, splitting the raw span at every
                // start. Also protect relative branches across the $ffff seam.
                let reason = if self.overlaps(pc, op) {
                    Some("overlap")
                } else if matches!(op.flow,Flow::Jump(t,_) if op.len==2 && !(-128..=127).contains(&(i32::from(t)-i32::from(pc)-2)))
                {
                    Some("address wrap")
                } else if (1..op.len).any(|d| self.marker(pc + d as u16)) {
                    Some("interior annotation")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    writeln!(output, "; ${pc:04x} {reason}: {mnemonic}").unwrap();
                } else {
                    n = op.len;
                    line = Some(mnemonic);
                }
            }
            if line.is_none() {
                while n < 8
                    && i + n < self.image.len()
                    && !self.marker(pc + n as u16)
                    && (self.coverage[i] == 0) == (self.coverage[i + n] == 0)
                {
                    n += 1;
                }
            }
            let bytes = &self.image[i..i + n];
            if let Some(line) = line {
                let hex = bytes
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                writeln!(output, "    {line:<36} ; ${pc:04x}  {hex}").unwrap();
            } else {
                let values = bytes
                    .iter()
                    .map(|b| format!("${b:02x}"))
                    .collect::<Vec<_>>()
                    .join(",");
                writeln!(output, "    {directive} {values:<32} ; ${pc:04x}").unwrap();
            }
            i += n;
        }
        output
    }
    pub(super) fn functions(&self) -> String {
        let mut result = String::from("address\tname\tentry\tcall_sites\ttable_slots\tcomment\n");
        for (&pc, info) in &self.routines {
            let name = self
                .hints
                .names
                .get(&pc)
                .cloned()
                .unwrap_or_else(|| format!("sub_{pc:04x}"));
            let comment = self.hints.comments.get(&pc).map_or("", String::as_str);
            writeln!(
                result,
                "${pc:04x}\t{name}\t{}\t{}\t{}\t{comment}",
                info.entry,
                addresses(&info.calls),
                addresses(&info.slots)
            )
            .unwrap();
        }
        result
    }
    pub(super) fn summary(&self) -> String {
        let bytes = self.coverage.iter().filter(|&&n| n > 0).count();
        let shared = self.coverage.iter().filter(|&&n| n > 1).count();
        format!("{} routines, {} instructions, {bytes}/{} bytes reached, {shared} shared bytes, {} stopped paths",
            self.routines.len(),self.code.len(),self.image.len(),self.rejected.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unsupported_alternate_path_does_not_poison_the_primary_decode() {
        // JR NZ reaches ED 00, while the other path sees LD BC,$00ED.
        let image = [0x20, 1, 1, 0xed, 0, 0xc9];
        let analysis = analyze(Cpu::Z80, 0, &image, Hints::default()).unwrap();
        assert_eq!(analysis.coverage, [1; 6]);
        assert_eq!(analysis.code.keys().copied().collect::<Vec<_>>(), [0, 2, 5]);
        assert!(analysis.rejected.contains_key(&3));
        assert!(analysis.listing().contains("$0003 stopped"));
    }

    #[test]
    fn an_unconditional_call_can_skip_inline_data_while_another_path_uses_it() {
        // JR NZ points directly into the two bytes consumed by RST $28.
        let image = [0x20, 1, 0xef, 0x3e, 0x27, 0xc9];
        let mut hints = Hints::default();
        hints.inline.insert(0x28, 2);
        let analysis = analyze(Cpu::Z80, 0, &image, hints).unwrap();
        assert_eq!(analysis.code[&3].text, "ld a,$27");
        assert_eq!(analysis.code[&5].text, "ret");
    }

    #[test]
    fn nonreturning_conditional_call_keeps_the_untaken_path() {
        let image = [0xc4, 5, 0, 0xc9, 0x00, 0x76];
        let mut hints = Hints::default();
        hints.stops.insert(5);
        let analysis = analyze(Cpu::Z80, 0, &image, hints).unwrap();
        assert_eq!(analysis.coverage, [1, 1, 1, 1, 0, 1]);
        assert!(analysis.routines[&5].calls.contains(&0));
    }

    #[test]
    fn external_jumps_and_indirect_jumps_end_only_their_paths() {
        for (cpu, insn) in [
            (Cpu::Mos, &[0x6c, 0, 0][..]),
            (Cpu::Mos, &[0x4c, 0, 0]),
            (Cpu::Z80, &[0xe9]),
            (Cpu::Z80, &[0xdd, 0xe9]),
            (Cpu::Z80, &[0xfd, 0xe9]),
            (Cpu::Z80, &[0xed, 0x45]),
            (Cpu::Z80, &[0xed, 0x4d]),
            (Cpu::Z80, &[0xc3, 0, 0]),
        ] {
            let image = [insn, &[0, 0]].concat();
            let analysis = analyze(cpu, 0x2000, &image, Hints::default()).unwrap();
            assert_eq!(analysis.code.len(), 1);
            assert_eq!(analysis.coverage[insn.len()..], [0, 0]);
        }
    }
}
