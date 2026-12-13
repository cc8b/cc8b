//! Test-only NMOS 6502 execution. This module independently checks the machine
//! code assembled by ca65.

/// Compare against independent C compilers even when macOS provides Clang as gcc.
#[allow(dead_code)] // Some test crates only use the CPU.
pub fn host_compilers() -> [&'static str; 2] {
    let gcc = ["gcc", "gcc-16", "gcc-15", "gcc-14", "gcc-13"]
        .into_iter()
        .find(|name| {
            std::process::Command::new(name)
                .arg("--version")
                .output()
                .is_ok_and(|result| {
                    result.status.success()
                        && !String::from_utf8_lossy(&result.stdout)
                            .to_lowercase()
                            .contains("clang")
                })
        })
        .expect("host comparisons require GNU GCC and Clang on PATH");
    ["clang", gcc]
}

const C: u8 = 0x01;
const Z: u8 = 0x02;
const I: u8 = 0x04;
const D: u8 = 0x08;
const V: u8 = 0x40;
const N: u8 = 0x80;
const RETURN_PC: u16 = 0xfffe;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryAccess {
    Read { address: u16, value: u8 },
    Write { address: u16, value: u8 },
}

pub struct Cpu {
    pub memory: Box<[u8]>,
    a: u8,
    x: u8,
    y: u8,
    sp: u8,
    p: u8,
    pc: u16,
    scratch_end: usize,
    scratch_written: u16,
    cycles: u64,
    /// Optional cumulative cycles at each opcode PC. Calls never reset it.
    pub profile_cycles: Option<Box<[u64]>>,
    /// Executions and taken direct branches indexed by opcode address.
    /// Absolute JMP always counts as taken. Indirect jumps and calls are excluded.
    pub profile_hits: Option<Box<[u64]>>,
    pub profile_taken: Option<Box<[u64]>>,
    profiling_enabled: bool,
    putchar_hook: Option<u16>,
    output: Vec<u8>,
    code_range: std::ops::Range<usize>,
    user_memory: Vec<std::ops::Range<usize>>,
    trace_memory: bool,
    accesses: Vec<MemoryAccess>,
}

impl Cpu {
    pub fn new(program: &[u8], origin: u16) -> Self {
        let mut memory = vec![0xa5; 65536].into_boxed_slice();
        let start = usize::from(origin);
        memory[start..start + program.len()].copy_from_slice(program);
        Self {
            memory,
            a: 0,
            x: 0,
            y: 0,
            sp: 0xfd,
            p: 0,
            pc: origin,
            scratch_end: 0xf0,
            scratch_written: 0,
            cycles: 0,
            profile_cycles: None,
            profile_hits: None,
            profile_taken: None,
            profiling_enabled: false,
            putchar_hook: None,
            output: Vec::new(),
            code_range: start..start + program.len(),
            user_memory: Vec::new(),
            trace_memory: false,
            accesses: Vec::new(),
        }
    }

    /// Dynamic NMOS 6502 cycles executed by the most recent call, including
    /// its final RTS but excluding the synthetic caller's stack setup. This is
    /// separate from the instruction-step count returned by call_guarded.
    /// On an execution error the count describes the partially executed call.
    pub fn last_cycles(&self) -> u64 {
        self.cycles
    }

    /// Extent of successful scratch writes in the latest call, measured from
    /// $40 through the highest address written. Holes count toward the extent;
    /// reads, the hardware stack, and merely allocated scratch do not. This is
    /// an independent execution measurement, not the backend's allocation size.
    pub fn last_scratch_bytes(&self) -> u16 {
        self.scratch_written
    }

    /// Intercept the platform character-output ABI at a linked RTS-only stub.
    /// Capture A, then deliberately destroy all allowed registers/status bits,
    /// including decimal mode. Executing the real RTS still verifies the JSR
    /// return path and hardware stack. This models no platform I/O timing beyond
    /// the stub's RTS, and is used only for test output capture.
    pub fn set_putchar_hook(&mut self, address: u16) {
        assert_eq!(
            self.memory[usize::from(address)],
            0x60,
            "putchar hook must be an RTS stub"
        );
        self.putchar_hook = Some(address);
    }

    pub fn captured_output(&self) -> &[u8] {
        &self.output
    }

    /// Once at power-on, before writing entry arguments. Leave the surrounding
    /// scratch and frame bytes poisoned to catch accidental dependencies.
    #[allow(dead_code)]
    pub fn clear_zero_page_bss(&mut self, labels: &std::collections::HashMap<String, u16>) {
        match (
            labels.get("__cc8b_zp_bss_start"),
            labels.get("__cc8b_zp_bss_end"),
        ) {
            (Some(&start), Some(&end)) => {
                assert!(0x40 <= start && start < end && end <= 0xf0);
                self.memory[usize::from(start)..usize::from(end)].fill(0);
            }
            (None, None) => {}
            _ => panic!("incomplete zero-page BSS bounds"),
        }
    }

    /// Explicit test-owned user data, never the compiler ABI, stack, or code.
    /// A wrapping word uses two separately allowed regions at $ffff and $0000.
    pub fn allow_user_memory(&mut self, start: u16, length: usize) -> Result<(), String> {
        let start = usize::from(start);
        let end = start
            .checked_add(length)
            .filter(|end| *end <= 65536)
            .ok_or("user memory range exceeds address space")?;
        if length == 0 {
            return Err("user memory range is empty".into());
        }
        for reserved in [0x20..0xf0, 0x100..0x200, self.code_range.clone()] {
            if start < reserved.end && reserved.start < end {
                return Err("user memory overlaps compiler ABI, stack, or code".into());
            }
        }
        self.user_memory.push(start..end);
        Ok(())
    }

    /// Record logical data accesses in configured user regions, not instruction
    /// fetches or NMOS dummy bus cycles. Primitive lowering uses ordinary loads
    /// and stores, so each observed event corresponds to one volatile access.
    pub fn trace_user_memory(&mut self, enabled: bool) {
        self.trace_memory = enabled;
        self.accesses.clear();
    }

    pub fn memory_accesses(&self) -> &[MemoryAccess] {
        &self.accesses
    }

    fn is_user_memory(&self, address: u16) -> bool {
        self.user_memory
            .iter()
            .any(|range| range.contains(&usize::from(address)))
    }

    fn data_read(&mut self, address: u16) -> u8 {
        let value = self.memory[usize::from(address)];
        if self.trace_memory && self.is_user_memory(address) {
            self.accesses.push(MemoryAccess::Read { address, value });
        }
        value
    }

    pub fn call(&mut self, entry: u16, arguments: &[u8]) -> Result<(u16, usize), String> {
        self.call_guarded(entry, arguments, 176)
    }

    /// Long native routines can require more instructions than a scalar
    /// kernel. Keep their explicit budget separate from the normal 100k guard.
    pub fn call_with_limit(
        &mut self,
        entry: u16,
        arguments: &[u8],
        instruction_limit: usize,
    ) -> Result<(u16, usize), String> {
        self.call_guarded_with_limit(entry, arguments, 176, instruction_limit)
    }

    /// Generated stores must stay in the reported scratch block or explicitly
    /// configured user memory. Arguments, other zero page, and code stay guarded.
    /// The CPU's stack operations alone may write page one. Check every store,
    /// so an accidental write followed by restoration is still detected.
    pub fn call_guarded(
        &mut self,
        entry: u16,
        arguments: &[u8],
        scratch_bytes: u16,
    ) -> Result<(u16, usize), String> {
        self.call_guarded_with_limit(entry, arguments, scratch_bytes, 100_000)
    }

    fn call_guarded_with_limit(
        &mut self,
        entry: u16,
        arguments: &[u8],
        scratch_bytes: u16,
        instruction_limit: usize,
    ) -> Result<(u16, usize), String> {
        self.cycles = 0;
        self.scratch_written = 0;
        self.output.clear();
        self.accesses.clear();
        if arguments.len() > 32 {
            return Err("argument block exceeds $20..$3f".into());
        }
        if scratch_bytes > 176 {
            return Err("scratch block exceeds $40..$ef".into());
        }
        self.scratch_end = 0x40 + usize::from(scratch_bytes);
        self.memory[0x20..0x40].fill(0x5a);
        self.memory[0x20..0x20 + arguments.len()].copy_from_slice(arguments);
        self.a = 0x55;
        self.x = 0xaa;
        self.y = 0x33;
        self.sp = 0xfd;
        // The native ABI requires binary mode on entry. Other arithmetic flags
        // are deliberately hostile: each operation must establish its own carry
        // input rather than inheriting a convenient value from the caller.
        self.p = 0x20 | N | V | C;
        self.pc = entry;
        let return_address = RETURN_PC - 1;
        self.push((return_address >> 8) as u8);
        self.push(return_address as u8);
        for steps in 0..instruction_limit {
            if self.pc == RETURN_PC {
                if self.sp != 0xfd {
                    return Err("unbalanced hardware stack".into());
                }
                if self.p & D != 0 {
                    return Err(
                        "routine returned with decimal mode set; ABI requires binary mode".into(),
                    );
                }
                return Ok((u16::from(self.a) | (u16::from(self.x) << 8), steps));
            }
            if self.putchar_hook == Some(self.pc) {
                if self.output.len() >= 65536 {
                    return Err("test character output limit exceeded".into());
                }
                self.output.push(self.a);
                self.a = 0x5b;
                self.x = 0xa5;
                self.y = 0x3c;
                self.p = 0x20 | C | Z | N | V | D;
            }
            self.step()?;
        }
        Err(format!(
            "instruction limit {instruction_limit} reached at ${:04x}",
            self.pc
        ))
    }

    fn store(&mut self, address: u16, value: u8) -> Result<(), String> {
        let index = usize::from(address);
        let scratch = (0x40..self.scratch_end).contains(&index);
        let user = self.is_user_memory(address);
        if !scratch && !user {
            return Err(format!(
                "write outside declared scratch block: ${address:04x}, allowed $0040..${:04x}",
                self.scratch_end
            ));
        }
        self.memory[index] = value;
        if scratch {
            self.scratch_written = self.scratch_written.max(address + 1 - 0x40);
        }
        if user && self.trace_memory {
            self.accesses.push(MemoryAccess::Write { address, value });
        }
        Ok(())
    }

    fn fetch(&mut self) -> u8 {
        let byte = self.memory[usize::from(self.pc)];
        self.pc = self.pc.wrapping_add(1);
        byte
    }
    fn word(&mut self) -> u16 {
        let low = u16::from(self.fetch());
        low | (u16::from(self.fetch()) << 8)
    }
    fn push(&mut self, value: u8) {
        self.memory[0x100 + usize::from(self.sp)] = value;
        self.sp = self.sp.wrapping_sub(1);
    }
    fn pop(&mut self) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        self.memory[0x100 + usize::from(self.sp)]
    }
    fn flag(&mut self, flag: u8, set: bool) {
        if set {
            self.p |= flag;
        } else {
            self.p &= !flag;
        }
    }
    fn nz(&mut self, value: u8) -> u8 {
        self.flag(Z, value == 0);
        self.flag(N, value & 0x80 != 0);
        value
    }
    fn compare(&mut self, left: u8, right: u8) {
        self.flag(C, left >= right);
        self.nz(left.wrapping_sub(right));
    }
    // Address modes shared by the regular ORA/AND/EOR/ADC/STA/LDA/CMP/SBC group.
    fn group_address(&mut self, opcode: u8) -> Result<u16, String> {
        Ok(match opcode & 0x1f {
            0x01 => {
                let ptr = self.fetch().wrapping_add(self.x);
                u16::from(self.memory[usize::from(ptr)])
                    | (u16::from(self.memory[usize::from(ptr.wrapping_add(1))]) << 8)
            }
            0x05 => u16::from(self.fetch()),
            0x09 => {
                let address = self.pc;
                self.pc = self.pc.wrapping_add(1);
                address
            }
            0x0d => self.word(),
            0x11 => {
                let ptr = self.fetch();
                let address = u16::from(self.memory[usize::from(ptr)])
                    | (u16::from(self.memory[usize::from(ptr.wrapping_add(1))]) << 8);
                self.indexed_address(address, self.y, opcode >> 5 != 4)
            }
            0x15 => u16::from(self.fetch().wrapping_add(self.x)),
            0x19 => {
                let base = self.word();
                self.indexed_address(base, self.y, opcode >> 5 != 4)
            }
            0x1d => {
                let base = self.word();
                self.indexed_address(base, self.x, opcode >> 5 != 4)
            }
            _ => return Err(format!("invalid group opcode ${opcode:02x}")),
        })
    }
    // Only indexed reads incur the conditional page-cross cycle. Stores and
    // read/modify/write instructions already pay their fixed indexed cost.
    fn indexed_address(&mut self, base: u16, index: u8, read_penalty: bool) -> u16 {
        let target = base.wrapping_add(u16::from(index));
        if read_penalty && base & 0xff00 != target & 0xff00 {
            self.cycles += 1;
        }
        target
    }

    fn add(&mut self, value: u8, subtract: bool) -> Result<(), String> {
        if self.p & D != 0 {
            return Err("generated code performed arithmetic with decimal mode set".into());
        }
        let operand = if subtract { !value } else { value };
        let sum = u16::from(self.a) + u16::from(operand) + u16::from(self.p & C);
        let result = sum as u8;
        self.flag(C, sum > 255);
        self.flag(V, (!(self.a ^ operand) & (self.a ^ result) & 0x80) != 0);
        self.a = self.nz(result);
        Ok(())
    }
    fn branch(&mut self, condition: bool) {
        let offset = self.fetch() as i8;
        if condition {
            let from = self.pc; // branch penalty uses PC after the operand fetch
            if self.profiling_enabled {
                // A taken branch with displacement zero also lands at fallthrough.
                let pc = usize::from(from.wrapping_sub(2));
                self.profile_taken.as_mut().unwrap()[pc] += 1;
            }
            self.pc = self.pc.wrapping_add_signed(i16::from(offset));
            self.cycles += 1 + u64::from(from & 0xff00 != self.pc & 0xff00);
        }
    }

    /// Start or pause profiling without losing counts from earlier calls.
    pub fn enable_profile(&mut self, enabled: bool) {
        if enabled && self.profile_cycles.is_none() {
            self.profile_cycles = Some(vec![0u64; 65536].into_boxed_slice());
            self.profile_hits = Some(vec![0u64; 65536].into_boxed_slice());
            self.profile_taken = Some(vec![0u64; 65536].into_boxed_slice());
        }
        self.profiling_enabled = enabled;
    }

    fn step(&mut self) -> Result<(), String> {
        let pc = self.pc;
        let before = self.cycles;
        self.execute_instruction()?;
        if self.profiling_enabled {
            self.profile_cycles.as_mut().unwrap()[usize::from(pc)] += self.cycles - before;
            self.profile_hits.as_mut().unwrap()[usize::from(pc)] += 1;
        }
        Ok(())
    }

    fn execute_instruction(&mut self) -> Result<(), String> {
        let address = self.pc;
        let opcode = self.fetch();
        self.cycles += u64::from(
            base_cycles(opcode)
                .ok_or_else(|| format!("unsupported opcode ${opcode:02x} at ${address:04x}"))?,
        );
        if opcode & 3 == 1 && opcode != 0x89 {
            let address = self.group_address(opcode)?;
            let value = if opcode >> 5 == 4 {
                0
            } else {
                self.data_read(address)
            };
            match opcode >> 5 {
                0 => self.a = self.nz(self.a | value),
                1 => self.a = self.nz(self.a & value),
                2 => self.a = self.nz(self.a ^ value),
                3 => self.add(value, false)?,
                4 => self.store(address, self.a)?,
                5 => self.a = self.nz(value),
                6 => self.compare(self.a, value),
                7 => self.add(value, true)?,
                _ => unreachable!(),
            }
            return Ok(());
        }
        // Shift/rotate and INC/DEC memory opcodes share their addressing pattern.
        if matches!(opcode & 0x1f, 0x06 | 0x0e | 0x16 | 0x1e)
            && matches!(opcode >> 5, 0 | 1 | 2 | 3 | 6 | 7)
        {
            let target = match opcode & 0x1f {
                0x06 => u16::from(self.fetch()),
                0x0e => self.word(),
                0x16 => u16::from(self.fetch().wrapping_add(self.x)),
                0x1e => self.word().wrapping_add(u16::from(self.x)),
                _ => unreachable!(),
            };
            let value = self.data_read(target);
            let result = self.shift(opcode >> 5, value);
            self.store(target, result)?;
            return Ok(());
        }
        match opcode {
            0x0a | 0x2a | 0x4a | 0x6a => self.a = self.shift(opcode >> 5, self.a),
            0xa2 => {
                let value = self.fetch();
                self.x = self.nz(value);
            }
            0xa6 | 0xb6 | 0xae | 0xbe => {
                let target = match opcode {
                    0xa6 => u16::from(self.fetch()),
                    0xb6 => u16::from(self.fetch().wrapping_add(self.y)),
                    0xae => self.word(),
                    _ => {
                        let base = self.word();
                        self.indexed_address(base, self.y, true)
                    }
                };
                let value = self.data_read(target);
                self.x = self.nz(value);
            }
            0xa0 => {
                let value = self.fetch();
                self.y = self.nz(value);
            }
            0xa4 | 0xb4 | 0xac | 0xbc => {
                let target = match opcode {
                    0xa4 => u16::from(self.fetch()),
                    0xb4 => u16::from(self.fetch().wrapping_add(self.x)),
                    0xac => self.word(),
                    _ => {
                        let base = self.word();
                        self.indexed_address(base, self.x, true)
                    }
                };
                let value = self.data_read(target);
                self.y = self.nz(value);
            }
            0x86 | 0x96 | 0x8e | 0x84 | 0x94 | 0x8c => {
                let target = match opcode {
                    0x86 | 0x84 => u16::from(self.fetch()),
                    0x96 => u16::from(self.fetch().wrapping_add(self.y)),
                    0x94 => u16::from(self.fetch().wrapping_add(self.x)),
                    _ => self.word(),
                };
                self.store(target, if opcode & 2 != 0 { self.x } else { self.y })?;
            }
            0xe0 | 0xc0 => {
                let value = self.fetch();
                self.compare(if opcode == 0xe0 { self.x } else { self.y }, value);
            }
            0xe4 | 0xc4 | 0xec | 0xcc => {
                let target = if opcode & 0x0f == 4 {
                    u16::from(self.fetch())
                } else {
                    self.word()
                };
                let value = self.data_read(target);
                self.compare(if opcode & 0x20 != 0 { self.x } else { self.y }, value);
            }
            0x18 => self.p &= !C,
            0x38 => self.p |= C,
            0x58 => self.p &= !I,
            0x78 => self.p |= I,
            0xb8 => self.p &= !V,
            0xd8 => self.p &= !D,
            0xf8 => self.p |= D,
            0x48 => self.push(self.a),
            0x68 => {
                let value = self.pop();
                self.a = self.nz(value);
            }
            0x08 => self.push(self.p | 0x30),
            0x28 => {
                self.p = self.pop() | 0x20;
            }
            0xaa => self.x = self.nz(self.a),
            0xa8 => self.y = self.nz(self.a),
            0x8a => self.a = self.nz(self.x),
            0x98 => self.a = self.nz(self.y),
            0xba => self.x = self.nz(self.sp),
            0x9a => self.sp = self.x,
            0xe8 => self.x = self.nz(self.x.wrapping_add(1)),
            0xc8 => self.y = self.nz(self.y.wrapping_add(1)),
            0xca => self.x = self.nz(self.x.wrapping_sub(1)),
            0x88 => self.y = self.nz(self.y.wrapping_sub(1)),
            0x4c => {
                self.pc = self.word();
                if self.profiling_enabled {
                    self.profile_taken.as_mut().unwrap()[usize::from(address)] += 1;
                }
            }
            0x6c => {
                let ptr = self.word();
                let high = (ptr & 0xff00) | (ptr.wrapping_add(1) & 0xff);
                self.pc = u16::from(self.memory[usize::from(ptr)])
                    | (u16::from(self.memory[usize::from(high)]) << 8);
            }
            0x20 => {
                let target = self.word();
                let return_address = self.pc.wrapping_sub(1);
                self.push((return_address >> 8) as u8);
                self.push(return_address as u8);
                self.pc = target;
            }
            0x60 => {
                let low = u16::from(self.pop());
                let high = u16::from(self.pop());
                self.pc = (low | (high << 8)).wrapping_add(1);
            }
            0x10 => self.branch(self.p & N == 0),
            0x30 => self.branch(self.p & N != 0),
            0x50 => self.branch(self.p & V == 0),
            0x70 => self.branch(self.p & V != 0),
            0x90 => self.branch(self.p & C == 0),
            0xb0 => self.branch(self.p & C != 0),
            0xd0 => self.branch(self.p & Z == 0),
            0xf0 => self.branch(self.p & Z != 0),
            0x24 | 0x2c => {
                let target = if opcode == 0x24 {
                    u16::from(self.fetch())
                } else {
                    self.word()
                };
                let value = self.data_read(target);
                self.flag(Z, self.a & value == 0);
                self.flag(N, value & N != 0);
                self.flag(V, value & V != 0);
            }
            0xea => {}
            _ => {
                return Err(format!(
                    "unsupported opcode ${opcode:02x} at ${address:04x}"
                ));
            }
        }
        Ok(())
    }

    fn shift(&mut self, operation: u8, value: u8) -> u8 {
        let carry = self.p & C;
        let result = match operation {
            0 => {
                self.flag(C, value & 0x80 != 0);
                value << 1
            }
            1 => {
                self.flag(C, value & 0x80 != 0);
                (value << 1) | carry
            }
            2 => {
                self.flag(C, value & 1 != 0);
                value >> 1
            }
            3 => {
                self.flag(C, value & 1 != 0);
                (value >> 1) | (carry << 7)
            }
            6 => value.wrapping_sub(1),
            7 => value.wrapping_add(1),
            _ => unreachable!(),
        };
        self.nz(result)
    }
}

/// NMOS timing specification for the runner's supported opcodes. Deliberately
/// independent of compiler::machine and the emitter's static cost accounting.
/// Branch and indexed-read penalties are added only when execution takes them.
fn base_cycles(opcode: u8) -> Option<u8> {
    if opcode & 3 == 1 && opcode != 0x89 {
        let store = opcode >> 5 == 4;
        return Some(match opcode & 0x1f {
            0x01 => 6, // (zero-page,X)
            0x05 => 3,
            0x09 => 2,
            0x0d => 4,
            0x11 => {
                if store {
                    6
                } else {
                    5
                }
            } // (zero-page),Y
            0x15 => 4,
            0x19 | 0x1d => {
                if store {
                    5
                } else {
                    4
                }
            }
            _ => return None,
        });
    }
    if matches!(opcode & 0x1f, 0x06 | 0x0e | 0x16 | 0x1e)
        && matches!(opcode >> 5, 0 | 1 | 2 | 3 | 6 | 7)
    {
        return Some(match opcode & 0x1f {
            0x06 => 5,
            0x0e => 6,
            0x16 => 6,
            0x1e => 7,
            _ => unreachable!(),
        });
    }
    Some(match opcode {
        0x0a | 0x2a | 0x4a | 0x6a | // accumulator shift/rotate
        0xa2 | 0xa0 | 0xe0 | 0xc0 | // immediate register loads/compares
        0x18 | 0x38 | 0x58 | 0x78 | 0xb8 | 0xd8 | 0xf8 | // flags
        0xaa | 0xa8 | 0x8a | 0x98 | 0xba | 0x9a | // transfers
        0xe8 | 0xc8 | 0xca | 0x88 | 0xea | // increments/decrements/NOP
        0x10 | 0x30 | 0x50 | 0x70 | 0x90 | 0xb0 | 0xd0 | 0xf0 => 2,
        0xa6 | 0xa4 | 0x86 | 0x84 | 0xe4 | 0xc4 | 0x24 => 3,
        0xb6 | 0xae | 0xbe | 0xb4 | 0xac | 0xbc | // LDX/LDY indexed or absolute
        0x96 | 0x8e | 0x94 | 0x8c | 0xec | 0xcc | 0x2c => 4,
        0x48 | 0x08 => 3, // push A/status
        0x68 | 0x28 => 4, // pull A/status
        0x4c => 3, // JMP absolute
        0x6c => 5, // JMP indirect
        0x20 | 0x60 => 6, // JSR/RTS
        _ => return None,
    })
}

#[test]
fn runner_enters_in_binary_mode_and_rejects_decimal_mode_returns() {
    // LDA arg0; CLC; ADC arg1; RTS. No CLD: the caller supplies D=0.
    let mut cpu = Cpu::new(&[0xa5, 0x20, 0x18, 0x65, 0x21, 0x60], 0x8000);
    for arguments in [[255, 1], [17, 25]] {
        let result = cpu.call_guarded(0x8000, &arguments, 0).unwrap().0 as u8;
        assert_eq!(result, arguments[0].wrapping_add(arguments[1]));
        assert_eq!(cpu.last_cycles(), 14);
    }
    // SED; RTS violates the return invariant even without arithmetic.
    let mut cpu = Cpu::new(&[0xf8, 0x60], 0x8000);
    assert!(cpu
        .call_guarded(0x8000, &[], 0)
        .unwrap_err()
        .contains("returned with decimal mode set"));
}

#[test]
fn runner_checks_carry_borrow_rotations_and_stack() {
    // CLD; CLC; LDA #$ff; ADC #1; TAX; LDA #$80; ROR A; RTS.
    let mut cpu = Cpu::new(
        &[
            0xd8, 0x18, 0xa9, 0xff, 0x69, 1, 0xaa, 0xa9, 0x80, 0x6a, 0x60,
        ],
        0x8000,
    );
    assert_eq!(cpu.call(0x8000, &[]).unwrap().0, 0x00c0);
    // CLD; SEC; LDA #0; SBC #1; TAX; LDA #0; SBC #0; RTS.
    let mut cpu = Cpu::new(
        &[0xd8, 0x38, 0xa9, 0, 0xe9, 1, 0xaa, 0xa9, 0, 0xe9, 0, 0x60],
        0x8000,
    );
    assert_eq!(cpu.call(0x8000, &[]).unwrap().0, 0xffff);
}

#[test]
fn runner_rejects_argument_and_out_of_scratch_writes() {
    for address in [
        0x001f, 0x0020, 0x003f, 0x0041, 0x00ef, 0x00f0, 0x0200, 0x8000,
    ] {
        // CLD; LDA #1; STA absolute; RTS. Only $40 is declared scratch.
        let bytes = [
            0xd8,
            0xa9,
            1,
            0x8d,
            address as u8,
            (address >> 8) as u8,
            0x60,
        ];
        let mut cpu = Cpu::new(&bytes, 0x8000);
        assert!(
            cpu.call_guarded(0x8000, &[0x55], 1)
                .unwrap_err()
                .contains("write outside declared scratch block"),
            "address ${address:04x} escaped the memory guard"
        );
        assert_eq!(cpu.memory[0x20], 0x55);
    }
    let mut cpu = Cpu::new(&[0xd8, 0xa9, 1, 0x85, 0x40, 0x60], 0x8000);
    cpu.call_guarded(0x8000, &[0x55], 1).unwrap();
    assert_eq!(cpu.memory[0x40], 1);
    assert_eq!(cpu.memory[0x20], 0x55);
}

#[test]
fn scratch_write_extent_is_independent_of_allocation_and_resets() {
    // A read and stack activity do not count as scratch writes.
    let mut cpu = Cpu::new(&[0xa5, 0xef, 0x48, 0x68, 0x60], 0x8000);
    cpu.call_guarded(0x8000, &[], 176).unwrap();
    assert_eq!(cpu.last_scratch_bytes(), 0);

    // LDA #1; STA $45; STA $40; RTS: six-byte extent despite two writes.
    cpu.memory[0x8000..0x8007].copy_from_slice(&[0xa9, 1, 0x85, 0x45, 0x85, 0x40, 0x60]);
    cpu.call_guarded(0x8000, &[], 176).unwrap();
    assert_eq!(cpu.last_scratch_bytes(), 6);
    cpu.call_guarded(0x8000, &[], 5).unwrap_err();
    assert_eq!(cpu.last_scratch_bytes(), 0); // rejected write is not counted

    cpu.memory[0x8000] = 0x60;
    cpu.call_guarded(0x8000, &[], 0).unwrap();
    assert_eq!(cpu.last_scratch_bytes(), 0);
    cpu.call_guarded(0x8000, &[0; 33], 0).unwrap_err();
    assert_eq!(cpu.last_scratch_bytes(), 0);
}

#[test]
fn dynamic_cycles_count_arithmetic_rotates_and_reset_between_calls() {
    // Independent fixed total: CLD(2), CLC(2), LDA #(2), ADC #(2),
    // TAX(2), LDA #(2), ROR A(2), RTS(6) = 20 cycles / 8 instructions.
    let code = [
        0xd8, 0x18, 0xa9, 0xff, 0x69, 1, 0xaa, 0xa9, 0x80, 0x6a, 0x60,
    ];
    let mut cpu = Cpu::new(&code, 0x8000);
    let (value, steps) = cpu.call(0x8000, &[]).unwrap();
    assert_eq!((value, steps), (0x00c0, 8));
    assert_eq!(cpu.last_cycles(), 20);
    cpu.call(0x8000, &[]).unwrap();
    assert_eq!(cpu.last_cycles(), 20); // per call, not accumulated across samples
    assert!(cpu.call_guarded(0x8000, &[], 177).is_err());
    assert_eq!(cpu.last_cycles(), 0);
}

#[test]
fn dynamic_branch_cycles_follow_condition_and_post_operand_page() {
    // Every official conditional branch: base 2, taken +1.
    for (opcode, flag, on_set) in [
        (0x10, N, false),
        (0x30, N, true),
        (0x50, V, false),
        (0x70, V, true),
        (0x90, C, false),
        (0xb0, C, true),
        (0xd0, Z, false),
        (0xf0, Z, true),
    ] {
        for taken in [false, true] {
            let mut cpu = Cpu::new(&[opcode, 2], 0x8000);
            cpu.p = if taken == on_set { flag } else { 0 };
            cpu.step().unwrap();
            assert_eq!(
                cpu.last_cycles(),
                if taken { 3 } else { 2 },
                "opcode ${opcode:02x}"
            );
            assert_eq!(cpu.pc, if taken { 0x8004 } else { 0x8002 });
        }
    }
    // BNE forward/backward across a page, and across only the instruction's
    // fetch page. The comparison is against PC *after* fetching displacement.
    for (origin, offset, taken, target, cycles) in [
        (0x80fd, 1, true, 0x8100, 4),
        (0x80fd, 1, false, 0x80ff, 2),
        (0x8100, 0xfc, true, 0x80fe, 4),
        (0x8105, 0xfc, true, 0x8103, 3),
        (0x80ff, 1, true, 0x8102, 3),
    ] {
        let mut cpu = Cpu::new(&[0xd0, offset], origin);
        cpu.p = if taken { 0 } else { Z };
        cpu.step().unwrap();
        assert_eq!((cpu.pc, cpu.last_cycles()), (target, cycles));
    }
}

#[test]
fn dynamic_indexed_reads_charge_actual_page_crossings() {
    // All regular ALU/read families have the same conditional penalties.
    // STA is intentionally excluded: its indexed timing is fixed.
    for operation in [0x00, 0x20, 0x40, 0x60, 0xa0, 0xc0, 0xe0] {
        for mode in [0x19, 0x1d, 0x11] {
            for crossing in [false, true] {
                let base: u16 = if crossing { 0x22ff } else { 0x2200 };
                let code = if mode == 0x11 {
                    vec![operation | mode, 0x10]
                } else {
                    vec![operation | mode, base as u8, (base >> 8) as u8]
                };
                let mut cpu = Cpu::new(&code, 0x8000);
                cpu.p = 0;
                cpu.x = 1;
                cpu.y = 1;
                cpu.memory[0x10] = base as u8;
                cpu.memory[0x11] = (base >> 8) as u8;
                cpu.step().unwrap();
                let normal = if mode == 0x11 { 5 } else { 4 };
                assert_eq!(
                    cpu.last_cycles(),
                    normal + u64::from(crossing),
                    "opcode ${:02x}",
                    operation | mode
                );
            }
        }
    }
    // LDX absolute,Y and LDY absolute,X are outside the regular ALU group.
    for opcode in [0xbe, 0xbc] {
        for crossing in [false, true] {
            let base: u16 = if crossing { 0x22ff } else { 0x2200 };
            let mut cpu = Cpu::new(&[opcode, base as u8, (base >> 8) as u8], 0x8000);
            cpu.x = 1;
            cpu.y = 1;
            cpu.step().unwrap();
            assert_eq!(cpu.last_cycles(), 4 + u64::from(crossing));
        }
    }
    // Zero-page index wrapping and indexed-indirect pointer wrapping are fixed.
    let mut cpu = Cpu::new(&[0xb5, 0xff], 0x8000); // LDA $ff,X
    cpu.x = 1;
    cpu.step().unwrap();
    assert_eq!(cpu.last_cycles(), 4);
    let mut cpu = Cpu::new(&[0xa1, 0xff], 0x8000); // LDA ($ff,X)
    cpu.x = 1;
    cpu.memory[0] = 0;
    cpu.memory[1] = 0x22;
    cpu.step().unwrap();
    assert_eq!(cpu.last_cycles(), 6);
}

#[test]
fn indexed_stores_and_memory_rmw_use_fixed_cycles() {
    for (base, index) in [(0x003fu16, 1u8), (0xffff, 0x41)] {
        // Both cases address private $40; the second crosses $ffff->$0000.
        for opcode in [0x99, 0x9d] {
            // STA absolute,Y / absolute,X
            let mut cpu = Cpu::new(&[opcode, base as u8, (base >> 8) as u8], 0x8000);
            cpu.x = index;
            cpu.y = index;
            cpu.a = 42;
            cpu.step().unwrap();
            assert_eq!((cpu.memory[0x40], cpu.last_cycles()), (42, 5));
        }
        let mut cpu = Cpu::new(&[0x91, 0x10], 0x8000); // STA ($10),Y
        cpu.memory[0x10] = base as u8;
        cpu.memory[0x11] = (base >> 8) as u8;
        cpu.y = index;
        cpu.a = 42;
        cpu.step().unwrap();
        assert_eq!((cpu.memory[0x40], cpu.last_cycles()), (42, 6));
        for operation in [0x00, 0x20, 0x40, 0x60, 0xc0, 0xe0] {
            let mut cpu = Cpu::new(&[operation | 0x1e, base as u8, (base >> 8) as u8], 0x8000);
            cpu.x = index;
            cpu.step().unwrap();
            assert_eq!(cpu.last_cycles(), 7);
        }
    }
    for operation in [0x00, 0x20, 0x40, 0x60, 0xc0, 0xe0] {
        for (code, cycles) in [
            (vec![operation | 0x06, 0x40], 5),
            (vec![operation | 0x0e, 0x40, 0], 6),
            (vec![operation | 0x16, 0xff], 6),
        ] {
            let mut cpu = Cpu::new(&code, 0x8000);
            cpu.x = 0x41;
            cpu.step().unwrap();
            assert_eq!(cpu.last_cycles(), cycles);
        }
    }
}

#[test]
fn dynamic_stack_subroutine_and_jump_cycles_are_hardcoded() {
    // CLD(2), PHA(3), PHP(3), PLP(4), PLA(4), RTS(6) = 22.
    let mut cpu = Cpu::new(&[0xd8, 0x48, 0x08, 0x28, 0x68, 0x60], 0x8000);
    assert_eq!(cpu.call(0x8000, &[]).unwrap().1, 6);
    assert_eq!(cpu.last_cycles(), 22);
    // JSR $8004(6); RTS(6); subroutine LDA #7(2); RTS(6) = 20.
    let mut cpu = Cpu::new(&[0x20, 4, 0x80, 0x60, 0xa9, 7, 0x60], 0x8000);
    assert_eq!(cpu.call(0x8000, &[]).unwrap().0 as u8, 7);
    assert_eq!(cpu.last_cycles(), 20);
    // Absolute jump(3) + final RTS(6).
    let mut cpu = Cpu::new(&[0x4c, 3, 0x80, 0x60], 0x8000);
    cpu.call(0x8000, &[]).unwrap();
    assert_eq!(cpu.last_cycles(), 9);
    // Indirect JMP(5) retains NMOS's high-byte fetch wrap at $22ff.
    let mut cpu = Cpu::new(&[0x6c, 0xff, 0x22, 0x60], 0x8000);
    cpu.memory[0x22ff] = 3;
    cpu.memory[0x2200] = 0x80;
    cpu.memory[0x2300] = 0x12;
    cpu.call(0x8000, &[]).unwrap();
    assert_eq!(cpu.last_cycles(), 11);
}

#[test]
fn optional_profile_counts_selected_calls_and_penalties_at_opcode_pcs() {
    // LDX #2, DEX, BNE $80fe, JSR $8105, RTS. The taken BNE crosses
    // a page. In the subroutine LDA $21ff,Y crosses another page (Y=$33).
    let code = [
        0xa2, 2, 0xca, 0xd0, 0xfd, 0x20, 0x05, 0x81, 0x60, 0xb9, 0xff, 0x21, 0x60,
    ];
    let mut cpu = Cpu::new(&code, 0x80fc);
    cpu.call(0x80fc, &[]).unwrap();
    assert!(cpu.profile_cycles.is_none());
    for (enabled, calls) in [(true, 1), (false, 1), (true, 2)] {
        cpu.enable_profile(enabled);
        cpu.call(0x80fc, &[]).unwrap();
        assert_eq!(cpu.last_cycles(), 35);
        let profile = cpu.profile_cycles.as_ref().unwrap();
        let expected = [2, 0, 4, 6, 0, 6, 0, 0, 6, 5, 0, 0, 6];
        assert_eq!(&profile[0x80fc..0x8109], &expected.map(|n| n * calls));
        assert_eq!(profile.iter().sum::<u64>(), 35 * calls);
        let hits = cpu.profile_hits.as_ref().unwrap();
        let taken = cpu.profile_taken.as_ref().unwrap();
        assert_eq!(hits.iter().sum::<u64>(), 9 * calls);
        assert_eq!(hits[0x80ff], 2 * calls);
        assert_eq!(taken.iter().sum::<u64>(), calls);
        assert_eq!(taken[0x80ff], calls);
    }
}

#[test]
fn rejected_opcode_is_not_an_executed_instruction() {
    let mut cpu = Cpu::new(&[0x02], 0x8000);
    cpu.enable_profile(true);
    assert!(cpu.call(0x8000, &[]).is_err());
    assert_eq!(cpu.profile_hits.unwrap()[0x8000], 0);
    assert_eq!(cpu.profile_cycles.unwrap()[0x8000], 0);
}

#[test]
fn taken_branch_profile_uses_flags_even_with_zero_displacement() {
    // LDA #0, BEQ +0, BNE +0, JMP $8009, JMP ($2000), RTS.
    // All four transfers land at the next instruction.
    let code = [
        0xa9, 0, 0xf0, 0, 0xd0, 0, 0x4c, 9, 0x80, 0x6c, 0, 0x20, 0x60,
    ];
    let mut cpu = Cpu::new(&code, 0x8000);
    cpu.memory[0x2000..0x2002].copy_from_slice(&0x800cu16.to_le_bytes());
    cpu.enable_profile(true);
    cpu.call(0x8000, &[]).unwrap();
    assert_eq!(
        &cpu.profile_hits.unwrap()[0x8002..0x800a],
        &[1, 0, 1, 0, 1, 0, 0, 1]
    );
    assert_eq!(
        &cpu.profile_taken.unwrap()[0x8002..0x800a],
        &[1, 0, 0, 0, 1, 0, 0, 0]
    );
}

#[test]
fn dynamic_loop_cycles_distinguish_iterations_and_branch_page_penalties() {
    // LDX #n; loop: DEX; BNE loop; RTS. For n>0, BNE is taken n-1
    // times. Same-page timing is 2 + 2n + 3(n-1) + 2 + 6 = 5n+7.
    for count in [1u8, 2, 8, 16, 255] {
        let code = [0xa2, count, 0xca, 0xd0, 0xfd, 0x60];
        let mut same = Cpu::new(&code, 0x8000);
        let (_, steps) = same.call(0x8000, &[]).unwrap();
        assert_eq!(steps, 2 * usize::from(count) + 2);
        assert_eq!(same.last_cycles(), 5 * u64::from(count) + 7);
        // Branch operand is at $8100; every taken iteration returns to $80fe.
        let mut crossing = Cpu::new(&code, 0x80fc);
        let (_, cross_steps) = crossing.call(0x80fc, &[]).unwrap();
        assert_eq!(cross_steps, steps); // same instructions, different dynamic cycles
        assert_eq!(crossing.last_cycles(), 6 * u64::from(count) + 6);
    }
}

#[test]
fn putchar_hook_captures_resets_clobbers_and_requires_binary_mode_restoration() {
    // CLD; LDA #'A'; JSR hook; CLD; LDA #5; CLC; ADC #7; LDX #0; RTS;
    // padding; hook: RTS. The host hook preserves memory/stack but sets D.
    let code = [
        0xd8, 0xa9, b'A', 0x20, 0x11, 0x80, 0xd8, 0xa9, 5, 0x18, 0x69, 7, 0xa2, 0, 0x60, 0xea,
        0xea, 0x60,
    ];
    let mut cpu = Cpu::new(&code, 0x8000);
    cpu.set_putchar_hook(0x8011);
    for _ in 0..2 {
        assert_eq!(cpu.call_guarded(0x8000, &[42], 0).unwrap().0, 12);
        assert_eq!(cpu.captured_output(), b"A");
        assert_eq!(cpu.memory[0x20], 42);
        assert_eq!(cpu.last_scratch_bytes(), 0);
    }
    cpu.memory[0x8006] = 0xea; // removing the post-call CLD must be caught
    assert!(cpu
        .call_guarded(0x8000, &[], 0)
        .unwrap_err()
        .contains("decimal mode set"));
}

#[test]
fn user_memory_trace_preserves_access_order_and_abi_guards() {
    // CLD; LDA $4000; STA $4001; LDY #0; LDA ($40),Y; RTS.
    let code = [
        0xd8, 0xad, 0, 0x40, 0x8d, 1, 0x40, 0xa0, 0, 0xb1, 0x40, 0x60,
    ];
    let mut cpu = Cpu::new(&code, 0x8000);
    for (start, len) in [(0x20, 1), (0x100, 1), (0x8000, 1), (0x4000, 0), (0xffff, 2)] {
        assert!(cpu.allow_user_memory(start, len).is_err());
    }
    cpu.allow_user_memory(0x4000, 2).unwrap();
    cpu.trace_user_memory(true);
    cpu.memory[0x4000] = 0x7b;
    cpu.memory[0x40] = 0;
    cpu.memory[0x41] = 0x40;
    assert_eq!(cpu.call(0x8000, &[]).unwrap().0 as u8, 0x7b);
    assert_eq!(
        cpu.memory_accesses(),
        [
            MemoryAccess::Read {
                address: 0x4000,
                value: 0x7b
            },
            MemoryAccess::Write {
                address: 0x4001,
                value: 0x7b
            },
            MemoryAccess::Read {
                address: 0x4000,
                value: 0x7b
            },
        ]
    );
    assert_eq!(cpu.last_scratch_bytes(), 0);
    cpu.trace_user_memory(false);
    cpu.call(0x8000, &[]).unwrap();
    assert!(cpu.memory_accesses().is_empty());
}

#[test]
fn explicit_instruction_budget_extends_long_calls_without_relaxing_default_guard() {
    // LDY #0; outer: LDX #0; inner: DEX; BNE inner; DEY; BNE outer; RTS.
    // The two wraparound byte counters execute 65,536 inner iterations.
    let code = [0xa0, 0, 0xa2, 0, 0xca, 0xd0, 0xfd, 0x88, 0xd0, 0xf8, 0x60];
    let mut cpu = Cpu::new(&code, 0x8000);
    assert!(cpu
        .call(0x8000, &[])
        .unwrap_err()
        .contains("instruction limit 100000"));
    let (_, steps) = cpu.call_with_limit(0x8000, &[], 200_000).unwrap();
    assert!(steps > 100_000 && steps < 200_000);
    assert!(cpu
        .call(0x8000, &[])
        .unwrap_err()
        .contains("instruction limit 100000"));
}
