//! Reachable instruction starts form a graph. Bytes can belong to more than
//! one node, so byte coverage is only used for rendering, never as a visited set.
use super::asm_target::Addressing;
#[path = "real_mode.rs"]
mod real_mode;
use super::{Cpu, Hints};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write;

#[derive(Clone, Copy)]
enum Flow {
    Next,
    End,
    Jump(u32, bool), // target, conditional
    Call(u32, bool),
}

// Only invoked after the decoder accepts the entire instruction.
fn flow(cpu: Cpu, pc: u32, bytes: &[u8], hints: &Hints) -> Flow {
    use Flow::*;
    let absolute16 = || u32::from(u16::from_le_bytes([bytes[1], bytes[2]]));
    let relative16 = || {
        u32::from(
            (pc as u16)
                .wrapping_add(2)
                .wrapping_add_signed(i16::from(bytes[1] as i8)),
        )
    };
    match cpu {
        Cpu::I386 => real_mode::flow(pc, bytes, hints),
        Cpu::Mos => match bytes[0] {
            0x20 => Call(absolute16(), false),
            0x4c => Jump(absolute16(), false),
            0x00 | 0x40 | 0x60 | 0x6c => End,
            op if op & 0x1f == 0x10 => Jump(relative16(), true),
            _ => Next,
        },
        Cpu::Z80 => match bytes[0] {
            0xcd => Call(absolute16(), false),
            op if op & 0xc7 == 0xc4 => Call(absolute16(), true),
            op if op & 0xc7 == 0xc7 => Call(u32::from(op & 0x38), false),
            0xc3 => Jump(absolute16(), false),
            op if op & 0xc7 == 0xc2 => Jump(absolute16(), true),
            op @ (0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38) => Jump(relative16(), op != 0x18),
            0xe9 | 0xc9 | 0x76 => End,
            0xdd | 0xfd if bytes[1] == 0xe9 => End,
            0xed if matches!(bytes[1], 0x45 | 0x4d) => End,
            _ => Next, // includes the untaken edge of conditional returns
        },
        Cpu::Mc6809 => {
            let be16 = |i: usize| u32::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            let rel8 = |len: u16, d: u8| {
                u32::from(
                    (pc as u16)
                        .wrapping_add(len)
                        .wrapping_add_signed(i16::from(d as i8)),
                )
            };
            let rel16 = |len: u16, i: usize| {
                let d = i16::from_be_bytes([bytes[i], bytes[i + 1]]);
                u32::from((pc as u16).wrapping_add(len).wrapping_add_signed(d))
            };
            match bytes[0] {
                0x0e | 0x39 | 0x3b => End,                    // direct jmp, rts, rti
                0x35 | 0x37 if (bytes[1] & 0x80) != 0 => End, // puls/pulu ...,pc
                0x1e if (bytes[1] & 0x0f) == 5 || (bytes[1] >> 4) == 5 => End, // exg ...,pc
                0x1f if (bytes[1] & 0x0f) == 5 => End,        // tfr ...,pc
                0x16 => Jump(rel16(3, 1), false),             // lbra
                0x17 => Call(rel16(3, 1), false),             // lbsr
                0x20 => Jump(rel8(2, bytes[1]), false),       // bra
                0x21 => Next,                                 // brn (2-byte no-op / skip idiom)
                0x22..=0x2f => Jump(rel8(2, bytes[1]), true),
                0x6e => match bytes[1] {
                    0x8c => Jump(rel8(3, bytes[2]), false), // jmp <dest,pcr
                    0x8d => Jump(rel16(4, 2), false),       // jmp >dest,pcr
                    _ => End,                               // indirect/indexed jmp
                },
                0x7e => Jump(be16(1), false),           // jmp extended
                0x8d => Call(rel8(2, bytes[1]), false), // bsr
                0xad => match bytes[1] {
                    0x8c => Call(rel8(3, bytes[2]), false), // jsr <dest,pcr
                    0x8d => Call(rel16(4, 2), false),       // jsr >dest,pcr
                    _ => Next,                              // indirect/indexed jsr returns
                },
                0xbd => Call(be16(1), false), // jsr extended
                0x10 if (0x22..=0x2f).contains(&bytes[1]) => Jump(rel16(4, 2), true),
                _ => Next,
            }
        }
        Cpu::M68k => {
            let op = u16::from_be_bytes([bytes[0], bytes[1]]);
            match op {
                0x4afc | 0x4e72 | 0x4e73 | 0x4e75 | 0x4e77 => End,
                0x6000..=0x6fff => {
                    let cc = (op >> 8) & 15;
                    let d8 = (op & 0xff) as u8 as i8;
                    let target = if d8 == 0 {
                        let d16 = i16::from_be_bytes([bytes[2], bytes[3]]);
                        pc.wrapping_add(2).wrapping_add_signed(i32::from(d16))
                    } else {
                        pc.wrapping_add(2).wrapping_add_signed(i32::from(d8))
                    };
                    match cc {
                        0 => Jump(target, false),
                        1 => Call(target, false),
                        _ => Jump(target, true),
                    }
                }
                _ if (op & 0xf0f8) == 0x50c8 => {
                    let d16 = i16::from_be_bytes([bytes[2], bytes[3]]);
                    let target = pc.wrapping_add(2).wrapping_add_signed(i32::from(d16));
                    Jump(target, true)
                }
                0x4e80..=0x4eff => {
                    let is_call = (op & 0x0040) == 0;
                    let target = match op & 0x003f {
                        0x38 => Some((i16::from_be_bytes([bytes[2], bytes[3]]) as i32) as u32),
                        0x39 => Some(u32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]])),
                        0x3a => {
                            let d16 = i16::from_be_bytes([bytes[2], bytes[3]]);
                            Some(pc.wrapping_add(2).wrapping_add_signed(i32::from(d16)))
                        }
                        _ => None,
                    };
                    match (is_call, target) {
                        (true, Some(dest)) => Call(dest, false),
                        (true, None) => Next, // indirect jsr returns to the next instruction
                        (false, Some(dest)) => Jump(dest, false),
                        (false, None) => End,
                    }
                }
                _ => Next,
            }
        }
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
    calls: BTreeSet<u32>,
    slots: BTreeSet<u32>,
}

pub(super) struct Analysis<'a> {
    cpu: Cpu,
    origin: u32,
    image: &'a [u8],
    hints: Hints,
    code: BTreeMap<u32, Instruction>,
    coverage: Vec<u8>,
    routines: BTreeMap<u32, Routine>,
    branches: BTreeSet<u32>,
    rejected: BTreeMap<u32, &'static str>,
    notes: BTreeMap<u32, String>,
}

fn fmt_addr(cpu: Cpu, pc: u32) -> String {
    if cpu.target().addressing != Addressing::Flat16 {
        format!("${pc:06x}")
    } else {
        format!("${pc:04x}")
    }
}

fn fmt_hex(cpu: Cpu, pc: u32) -> String {
    if cpu.target().addressing != Addressing::Flat16 {
        format!("{pc:06x}")
    } else {
        format!("{pc:04x}")
    }
}

pub(super) fn analyze(
    cpu: Cpu,
    origin: u32,
    image: &[u8],
    mut hints: Hints,
) -> Result<Analysis<'_>, String> {
    let profile = cpu.target();
    let max_space: u64 = match profile.addressing {
        Addressing::Flat16 => 65_536,
        Addressing::Linear32 | Addressing::SegmentOffset => 0x1_0000_0000,
    };
    let base = u64::from(origin);
    if image.is_empty() || base + (image.len() as u64) > max_space {
        let label = if profile.addressing != Addressing::Flat16 {
            "32-bit"
        } else {
            "16-bit"
        };
        return Err(format!(
            "expected a nonempty image fitting in {label} address space"
        ));
    }
    let offset = |pc: u32| (pc.wrapping_sub(origin)) as usize;
    let inside = |pc: u32| pc >= origin && u64::from(pc) < base + (image.len() as u64);
    if hints.roots.is_empty() {
        hints.roots.insert(origin);
    }
    for &pc in hints.roots.iter().chain(hints.comments.keys()) {
        if !inside(pc) {
            return Err(format!("address {} outside image", fmt_addr(cpu, pc)));
        }
    }
    let mut blocked = vec![false; image.len()];
    let mut notes = BTreeMap::new();
    let mut routines = BTreeMap::<u32, Routine>::new();
    for &pc in &hints.roots {
        routines.entry(pc).or_default().entry = true;
    }
    for &(start, count) in &hints.data {
        if !inside(start) || count > image.len() - offset(start) {
            return Err(format!(
                "data range at {} outside image",
                fmt_addr(cpu, start)
            ));
        }
        blocked
            .get_mut(offset(start)..offset(start) + count)
            .ok_or_else(|| format!("data range at {} outside image", fmt_addr(cpu, start)))?
            .fill(true);
    }
    let ptr_width = if profile.addressing != Addressing::Flat16 {
        4usize
    } else {
        2usize
    };
    for &(start, count) in &hints.tables {
        if !inside(start) || count > (image.len() - offset(start)) / ptr_width {
            return Err(format!("table at {} outside image", fmt_addr(cpu, start)));
        }
        let range = offset(start)..offset(start) + count * ptr_width;
        let table = image
            .get(range.clone())
            .ok_or_else(|| format!("table at {} outside image", fmt_addr(cpu, start)))?;
        blocked[range].fill(true);
        for (i, entry) in table.chunks_exact(ptr_width).enumerate() {
            let slot = start + (i * ptr_width) as u32;
            let dest = if cpu == Cpu::I386 {
                real_mode::pointer(entry, slot, &hints)
            } else if ptr_width == 4 {
                u32::from_be_bytes([entry[0], entry[1], entry[2], entry[3]])
            } else {
                u32::from(u16::from_le_bytes(
                    profile.order.swap_if_big([entry[0], entry[1]]),
                ))
            };
            notes.insert(slot, format!("dispatch[{i}] -> {}", fmt_addr(cpu, dest)));
            if inside(dest) {
                routines.entry(dest).or_default().slots.insert(slot);
            }
        }
    }
    for &(start, count, table_base) in &hints.rel_tables {
        if !inside(start) || count > (image.len() - offset(start)) / 2 {
            return Err(format!("table at {} outside image", fmt_addr(cpu, start)));
        }
        let range = offset(start)..offset(start) + count * 2;
        let table = image
            .get(range.clone())
            .ok_or_else(|| format!("table at {} outside image", fmt_addr(cpu, start)))?;
        blocked[range].fill(true);
        let anchor = table_base.unwrap_or(start);
        for (i, word) in table.chunks_exact(2).enumerate() {
            let slot = start + (i * 2) as u32;
            let delta = i16::from_le_bytes(profile.order.swap_if_big([word[0], word[1]]));
            let dest = if profile.addressing != Addressing::Flat16 {
                anchor.wrapping_add_signed(i32::from(delta))
            } else {
                u32::from((anchor as u16).wrapping_add_signed(delta))
            };
            notes.insert(slot, format!("dispatch[{i}] -> {}", fmt_addr(cpu, dest)));
            if inside(dest) {
                routines.entry(dest).or_default().slots.insert(slot);
            }
        }
    }
    let mut pending: VecDeque<u32> = routines.keys().copied().collect();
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
        if !pc.is_multiple_of(u32::from(profile.instruction_alignment)) {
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
        let flow = flow(cpu, pc, &image[i..i + len], &result.hints);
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
                                origin + next as u32,
                                format!("{size} inline bytes for {}", fmt_addr(cpu, target)),
                            );
                        }
                        next += size;
                    }
                }
            }
        }
        if next < image.len() {
            pending.push_back(origin + next as u32);
        }
    }
    result.routines.retain(|pc, _| result.code.contains_key(pc));
    Ok(result)
}

fn addresses(cpu: Cpu, set: &BTreeSet<u32>) -> String {
    set.iter()
        .map(|&pc| fmt_addr(cpu, pc))
        .collect::<Vec<_>>()
        .join(",")
}

impl Analysis<'_> {
    fn label(&self, pc: u32) -> Option<String> {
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
        Some(format!("{prefix}_{}", fmt_hex(self.cpu, pc)))
    }
    fn mnemonic(&self, op: &Instruction) -> String {
        if self.cpu == Cpu::I386 && op.text.contains(':') {
            // Far immediates must preserve the particular segment:offset pair.
            if !self.hints.raw {
                if let Flow::Jump(dst, _) | Flow::Call(dst, _) = op.flow {
                    if let Some(label) = self.label(dst) {
                        return format!("{} ; -> {label}", op.text);
                    }
                }
            }
            return op.text.clone();
        }
        if let Flow::Jump(target, _) | Flow::Call(target, _) = op.flow {
            if op.len > 1 {
                if let Some(label) = self.label(target) {
                    if let Some((lhs, rhs)) = op.text.rsplit_once('$') {
                        let suffix = rhs.trim_start_matches(|c: char| c.is_ascii_hexdigit());
                        return format!("{lhs}{label}{suffix}");
                    }
                }
            }
        }
        op.text.clone()
    }
    fn overlaps(&self, pc: u32, op: &Instruction) -> bool {
        let i = (pc - self.origin) as usize;
        self.coverage[i..i + op.len].iter().any(|&n| n > 1)
    }
    fn marker(&self, pc: u32) -> bool {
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
        if self.hints.format == super::asm_io::Format::Mz {
            output
                .push_str("; Format: mz\n; MZ file offsets. Header and overlay bytes preserved.\n");
        }
        let directive = match self.cpu {
            Cpu::I386 => {
                writeln!(output, "; Intel 386 (16-bit DOS)\norg ${:06x}", self.origin).unwrap();
                "db"
            }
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
            Cpu::Mc6809 => {
                writeln!(output, "; Motorola 6809\norg ${:04x}", self.origin).unwrap();
                "fcb"
            }
            Cpu::M68k => {
                writeln!(output, "; Motorola 68000\norg ${:06x}", self.origin).unwrap();
                "dc.b"
            }
        };
        let is_flat16 = self.cpu.target().addressing == Addressing::Flat16;
        let mut i = 0;
        while i < self.image.len() {
            let pc = self.origin + i as u32;
            let addr_str = fmt_addr(self.cpu, pc);
            if !self.hints.raw {
                if let Some(info) = self.routines.get(&pc) {
                    output.push('\n');
                    if info.entry {
                        output.push_str("; entry\n");
                    }
                    if !info.calls.is_empty() {
                        writeln!(output, "; called from {}", addresses(self.cpu, &info.calls))
                            .unwrap();
                    }
                    if !info.slots.is_empty() {
                        writeln!(output, "; table slots {}", addresses(self.cpu, &info.slots))
                            .unwrap();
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
                writeln!(output, "; {addr_str} stopped: {reason}").unwrap();
            }
            let mut line = None;
            let mut n = 1;
            if let Some(op) = self.code.get(&pc) {
                let mnemonic = self.mnemonic(op);
                // No assembler can emit two instructions at the same byte.
                // Show all interpretations, splitting the raw span at every
                // start. Also protect relative branches across the $ffff seam on Flat16.
                let reason = if self.overlaps(pc, op) {
                    Some("overlap")
                } else if self.cpu == Cpu::I386
                    && super::i386::encode(&op.text, pc).as_deref()
                        != Ok(&self.image[i..i + op.len])
                {
                    Some("alternate encoding")
                } else if is_flat16
                    && matches!(op.flow, Flow::Jump(t, _) if op.len == 2 && !(-128..=127).contains(&(t as i64 - pc as i64 - 2)))
                {
                    Some("address wrap")
                } else if (1..op.len).any(|d| self.marker(pc + d as u32)) {
                    Some("interior annotation")
                } else {
                    None
                };
                if let Some(reason) = reason {
                    writeln!(output, "; {addr_str} {reason}: {mnemonic}").unwrap();
                } else {
                    n = op.len;
                    line = Some(mnemonic);
                }
            }
            if line.is_none() {
                while n < 8
                    && i + n < self.image.len()
                    && !self.marker(pc + n as u32)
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
                writeln!(output, "    {line:<36} ; {addr_str}  {hex}").unwrap();
            } else {
                let values = bytes
                    .iter()
                    .map(|b| format!("${b:02x}"))
                    .collect::<Vec<_>>()
                    .join(",");
                writeln!(output, "    {directive} {values:<32} ; {addr_str}").unwrap();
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
                .unwrap_or_else(|| format!("sub_{}", fmt_hex(self.cpu, pc)));
            let comment = self.hints.comments.get(&pc).map_or("", String::as_str);
            writeln!(
                result,
                "{}\t{name}\t{}\t{}\t{}\t{comment}",
                fmt_addr(self.cpu, pc),
                info.entry,
                addresses(self.cpu, &info.calls),
                addresses(self.cpu, &info.slots)
            )
            .unwrap();
        }
        result
    }
    pub(super) fn summary(&self) -> String {
        let bytes = self.coverage.iter().filter(|&&n| n > 0).count();
        let shared = self.coverage.iter().filter(|&&n| n > 1).count();
        format!(
            "{} routines, {} instructions, {bytes}/{} bytes reached, {shared} shared bytes, {} stopped paths",
            self.routines.len(),
            self.code.len(),
            self.image.len(),
            self.rejected.len()
        )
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
            (Cpu::Mc6809, &[0x39]),
            (Cpu::Mc6809, &[0x35, 0x90]),
            (Cpu::Mc6809, &[0x6e, 0x84]),
            (Cpu::M68k, &[0x4e, 0xd0]),
            (Cpu::M68k, &[0x4e, 0x75]),
        ] {
            let image = [insn, &[0, 0]].concat();
            let analysis = analyze(cpu, 0x2000, &image, Hints::default()).unwrap();
            assert_eq!(analysis.code.len(), 1);
            assert_eq!(analysis.coverage[insn.len()..], [0, 0]);
        }
    }
}
