//! Direct control transfers observed at executed opcode addresses. A backward
//! edge can close a loop or transfer control to an earlier function. Multiple
//! entries and exits make the measured address span an estimate of loop cost.
use std::fmt::Write;

// Linked code uses documented NMOS 6502 and Z80 forms. Calls, indirect
// transfers and returns have no direct branch edge in this report.
fn branch(cpu: &str, pc: usize, bytes: &[u8]) -> Option<(&'static str, usize, bool)> {
    let op = *bytes.first()?;
    let absolute = || {
        Some(usize::from(u16::from_le_bytes([
            *bytes.get(1)?,
            *bytes.get(2)?,
        ])))
    };
    let relative = || {
        let offset = *bytes.get(1)? as i8;
        Some(usize::from(
            (pc as u16)
                .wrapping_add(2)
                .wrapping_add_signed(i16::from(offset)),
        ))
    };
    Some(match (cpu, op) {
        ("6502", 0x4c) => ("jmp", absolute()?, false),
        ("6502", _) if op & 0x1f == 0x10 => {
            let names = ["bpl", "bmi", "bvc", "bvs", "bcc", "bcs", "bne", "beq"];
            (names[usize::from(op >> 5)], relative()?, true)
        }
        // The runner records each repeated block transfer at the ED prefix.
        // The final transfer advances to the next PC and is a fallthrough.
        ("z80", 0xed) => match bytes.get(1)? {
            0xb0 => ("ldir", pc, true),
            0xb8 => ("lddr", pc, true),
            _ => return None,
        },
        ("z80", 0x10) => ("djnz", relative()?, true),
        ("z80", 0x18) => ("jr", relative()?, false),
        ("z80", 0x20 | 0x28 | 0x30 | 0x38) => {
            let names = ["jr nz", "jr z", "jr nc", "jr c"];
            (names[usize::from((op >> 3) & 3)], relative()?, true)
        }
        ("z80", 0xc3) => ("jp", absolute()?, false),
        ("z80", _) if op & 0xc7 == 0xc2 => {
            let names = [
                "jp nz", "jp z", "jp nc", "jp c", "jp po", "jp pe", "jp p", "jp m",
            ];
            (names[usize::from((op >> 3) & 7)], absolute()?, true)
        }
        _ => return None,
    })
}

/// Emit a YAML mapping for direct branches and jumps in CODE [start, end).
/// Only hits at opcode PCs count. Embedded data and operand bytes are skipped.
/// `taken` records actual conditional outcomes, even for zero displacement.
///
/// Span totals sum all executions from target through latch, **including**
/// the latch's self_cycles. They may include unrelated entries and overlapping
/// spans, and exclude callees outside that address range. Never sum spans to
/// get total runtime. Only taken, in-range backward/self edges get span fields.
pub fn report(
    target: &str,
    memory: &[u8],
    hits: &[u64],
    taken: &[u64],
    cycles: &[u64],
    start: usize,
    end: usize,
) -> String {
    let mut yaml = String::from("branches:");
    // Prefix sums make overlapping spans linear in the size of CODE and keep
    // totals exact even when several PCs have large 64-bit counters.
    let mut totals = vec![(0u128, 0u128); end - start + 1];
    for pc in start..end {
        let (count, time) = totals[pc - start];
        let next = (count + u128::from(hits[pc]), time + u128::from(cycles[pc]));
        totals[pc - start + 1] = next;
        let executions = hits[pc];
        if executions == 0 {
            continue;
        }
        let Some((op, dest, conditional)) = branch(target, pc, &memory[pc..end]) else {
            continue;
        };
        let yes = if conditional { taken[pc] } else { executions };
        let no = executions - yes;
        let edge = match dest.cmp(&pc) {
            std::cmp::Ordering::Less => "backward",
            std::cmp::Ordering::Equal => "self",
            std::cmp::Ordering::Greater => "forward",
        };
        write!(
            yaml,
            "\n  0x{pc:04x}: {{target: 0x{dest:04x}, opcode: {op}, edge: {edge}, \
             executions: {executions}, taken: {yes}, not_taken: {no}, self_cycles: {}",
            cycles[pc]
        )
        .unwrap();
        if yes != 0 && (start..=pc).contains(&dest) {
            let (before_count, before_time) = totals[dest - start];
            write!(
                yaml,
                ", span_instructions: {}, span_cycles: {}",
                next.0 - before_count,
                next.1 - before_time
            )
            .unwrap();
        }
        yaml.push('}');
    }
    if yaml == "branches:" {
        yaml.push_str(" {}");
    }
    yaml.push('\n');
    yaml
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(cpu: &str, start: usize, code: &[u8], trace: &[(usize, u64, u64, u64)]) -> String {
        let mut memory = vec![0; 65536];
        let mut hits = vec![0; 65536];
        let mut taken = vec![0; 65536];
        let mut cycles = vec![0; 65536];
        let end = start + code.len();
        memory[start..end].copy_from_slice(code);
        for &(pc, n, yes, cost) in trace {
            hits[pc] = n;
            taken[pc] = yes;
            cycles[pc] = cost;
        }
        report(cpu, &memory, &hits, &taken, &cycles, start, end)
    }

    #[test]
    fn only_direct_non_call_opcodes_can_create_edges() {
        for op in 0..=255 {
            let bytes = [op, 0x80, 0x12];
            for (cpu, relative, absolute) in [
                (
                    "6502",
                    &[0x10, 0x30, 0x50, 0x70, 0x90, 0xb0, 0xd0, 0xf0][..],
                    &[0x4c][..],
                ),
                (
                    "z80",
                    &[0x10, 0x18, 0x20, 0x28, 0x30, 0x38][..],
                    &[0xc2, 0xc3, 0xca, 0xd2, 0xda, 0xe2, 0xea, 0xf2, 0xfa][..],
                ),
            ] {
                let expected = if relative.contains(&op) {
                    Some((0xff82, op != 0x18))
                } else if absolute.contains(&op) {
                    Some((0x1280, !matches!(op, 0x4c | 0xc3)))
                } else {
                    None
                };
                let got = branch(cpu, 0, &bytes).map(|(_, dest, cond)| (dest, cond));
                assert_eq!(got, expected, "{cpu} opcode {op:#04x}");
            }
        }
    }

    #[test]
    fn mos_cross_page_branch_has_measured_cost_and_overlapping_spans() {
        // LDX #3, DEX, BNE DEX (twice across a page), BCC over table, JMP.
        let code = [
            0xa2, 3, 0xca, 0xd0, 0xfd, 0x90, 3, 0x4c, 0xfc, 0x80, 0x4c, 0xfc, 0x80,
        ];
        let trace = [
            (0x80fc, 1, 0, 2),
            (0x80fe, 3, 0, 6),
            (0x80ff, 3, 2, 10),
            (0x8101, 1, 1, 3),
            (0x8106, 1, 0, 3),
        ];
        assert_eq!(
            rows("6502", 0x80fc, &code, &trace),
            "branches:
  0x80ff: {target: 0x80fe, opcode: bne, edge: backward, executions: 3, taken: 2, not_taken: 1, self_cycles: 10, span_instructions: 6, span_cycles: 16}
  0x8101: {target: 0x8106, opcode: bcc, edge: forward, executions: 1, taken: 1, not_taken: 0, self_cycles: 3}
  0x8106: {target: 0x80fc, opcode: jmp, edge: backward, executions: 1, taken: 1, not_taken: 0, self_cycles: 3, span_instructions: 9, span_cycles: 24}
"
        );
    }

    #[test]
    fn z80_djnz_and_direct_jumps_exclude_calls_and_indirect_transfers() {
        let code = [
            0x00, 0x00, 0x10, 0xfc, // NOP, NOP, DJNZ $4000
            0x20, 0, 0xcc, 0, 0x40, // JR NZ to the next PC, CALL Z
            0xfa, 0, 0x40, 0x18, 0xfe, // JP M never taken, JR to itself
            0xc3, 0x11, 0x40, 0xe9, // JP $4011, JP (HL)
        ];
        let trace = [
            (0x4000, 4, 0, 16),
            (0x4001, 4, 0, 16),
            (0x4002, 4, 3, 47),
            (0x4004, 1, 1, 12),
            (0x4006, 1, 0, 10),
            (0x4009, 1, 0, 10),
            (0x400c, 2, 0, 24),
            (0x400e, 1, 0, 10),
            (0x4011, 1, 0, 4),
        ];
        assert_eq!(
            rows("z80", 0x4000, &code, &trace),
            "branches:
  0x4002: {target: 0x4000, opcode: djnz, edge: backward, executions: 4, taken: 3, not_taken: 1, self_cycles: 47, span_instructions: 12, span_cycles: 79}
  0x4004: {target: 0x4006, opcode: jr nz, edge: forward, executions: 1, taken: 1, not_taken: 0, self_cycles: 12}
  0x4009: {target: 0x4000, opcode: jp m, edge: backward, executions: 1, taken: 0, not_taken: 1, self_cycles: 10}
  0x400c: {target: 0x400c, opcode: jr, edge: self, executions: 2, taken: 2, not_taken: 0, self_cycles: 24, span_instructions: 2, span_cycles: 24}
  0x400e: {target: 0x4011, opcode: jp, edge: forward, executions: 1, taken: 1, not_taken: 0, self_cycles: 10}
"
        );
    }

    #[test]
    fn z80_repeated_transfers_are_conditional_self_edges_at_the_prefix() {
        let code = [0xed, 0xb0, 0xed, 0xb8, 0xed, 0xa0, 0xed, 0xa8];
        let trace = [
            (0x1000, 3, 2, 58),
            (0x1002, 1, 0, 16),
            (0x1004, 1, 0, 16),
            (0x1006, 1, 0, 16),
        ];
        assert_eq!(rows("z80",0x1000,&code,&trace),
            "branches:
  0x1000: {target: 0x1000, opcode: ldir, edge: self, executions: 3, taken: 2, not_taken: 1, self_cycles: 58, span_instructions: 3, span_cycles: 58}
  0x1002: {target: 0x1002, opcode: lddr, edge: self, executions: 1, taken: 0, not_taken: 1, self_cycles: 16}
");
        assert_eq!(rows("z80", 0x1004, &code[4..], &trace), "branches: {}\n");
    }

    #[test]
    fn code_limits_exclude_external_spans_and_truncated_transfers() {
        let trace = [(0xfffa, 1, 0, 6), (0xfffd, 1, 1, 4), (0xffff, 1, 0, 3)];
        assert_eq!(
            rows("6502", 0xfffa, &[0x20, 0, 1, 0xf0, 2, 0x4c], &trace),
            "branches:
  0xfffd: {target: 0x0001, opcode: beq, edge: backward, executions: 1, taken: 1, not_taken: 0, self_cycles: 4}
"
        );
    }
}
