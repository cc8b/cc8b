//! Independent test-only execution of documented Z80 instructions.
//!
//! The test harness runs independently of cc8b. Unsupported instructions are
//! errors. Flag/cycle rules follow Zilog UM0080; see the hardcoded CPU fixtures.
#![allow(dead_code)]
use std::ops::Range;

pub const C: u8 = 1;
pub const N: u8 = 2;
pub const PV: u8 = 4;
pub const H: u8 = 16;
pub const Z: u8 = 64;
pub const S: u8 = 128;
// The whole $ff00 page is reserved. Calls begin at $fffe and use $ffff
// only as a sentinel PC, leaving the last two bytes outside the active stack.
const STACK: Range<usize> = 0xff00..0xfffe;
const STOP: u16 = 0xffff;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read { address: u16, value: u8 },
    Write { address: u16, value: u8 },
}

pub struct Cpu {
    pub memory: Box<[u8]>,
    pub a: u8,
    pub f: u8,
    pub b: u8,
    pub c: u8,
    pub d: u8,
    pub e: u8,
    pub h: u8,
    pub l: u8,
    pub ix: u16,
    pub iy: u16,
    pub pc: u16,
    pub sp: u16,
    pub cycles: u64,
    pub steps: usize,
    code: Vec<Range<usize>>,
    writable: Vec<Range<usize>>,
    traced: Vec<Range<usize>>,
    pub accesses: Vec<Access>,
    /// Optional cumulative T-states at each opcode PC; calls never reset it.
    pub profile_cycles: Option<Box<[u64]>>,
    /// Completed instructions at each opcode PC, including each block repeat.
    pub profile_hits: Option<Box<[u64]>>,
    /// Taken direct JR/JP, DJNZ and repeating block edges. Unconditional
    /// jumps always count. Calls, returns and indirect jumps are excluded.
    pub profile_taken: Option<Box<[u64]>>,
    profiling_enabled: bool,
}

fn szp(value: u8) -> u8 {
    (value & (S | 0x28))
        | if value == 0 { Z } else { 0 }
        | if value.count_ones() & 1 == 0 { PV } else { 0 }
}
impl Cpu {
    pub fn new(image: &[u8], origin: u16) -> Self {
        let mut cpu = Self {
            memory: vec![0xa5; 65536].into_boxed_slice(),
            a: 0,
            f: 0,
            b: 0,
            c: 0,
            d: 0,
            e: 0,
            h: 0,
            l: 0,
            ix: 0,
            iy: 0,
            pc: origin,
            sp: STACK.end as u16,
            cycles: 0,
            steps: 0,
            code: vec![],
            writable: vec![],
            traced: vec![],
            accesses: vec![],
            profile_cycles: None,
            profile_hits: None,
            profile_taken: None,
            profiling_enabled: false,
        };
        cpu.add_code(image, origin);
        cpu
    }
    pub fn add_code(&mut self, image: &[u8], origin: u16) {
        let range = usize::from(origin)..usize::from(origin) + image.len();
        assert!(range.end <= STACK.start);
        assert!(self
            .code
            .iter()
            .all(|r| r.end <= range.start || range.end <= r.start));
        self.memory[range.clone()].copy_from_slice(image);
        self.code.push(range);
    }
    pub fn allow_memory(&mut self, start: u16, length: usize) {
        let range = usize::from(start)..usize::from(start) + length;
        assert!(length != 0 && range.end <= 65536);
        assert!(range.end <= STACK.start);
        assert!(self
            .code
            .iter()
            .all(|r| r.end <= range.start || range.end <= r.start));
        self.writable.push(range);
    }
    pub fn trace(&mut self, start: u16, length: usize) {
        assert!(usize::from(start) + length <= 65536);
        self.traced
            .push(usize::from(start)..usize::from(start) + length);
    }
    pub fn clear_trace(&mut self) {
        self.traced.clear();
        self.accesses.clear();
    }
    pub fn hl(&self) -> u16 {
        u16::from_be_bytes([self.h, self.l])
    }
    pub fn de(&self) -> u16 {
        u16::from_be_bytes([self.d, self.e])
    }
    pub fn bc(&self) -> u16 {
        u16::from_be_bytes([self.b, self.c])
    }
    pub fn set_hl(&mut self, value: u16) {
        [self.h, self.l] = value.to_be_bytes();
    }
    pub fn set_de(&mut self, value: u16) {
        [self.d, self.e] = value.to_be_bytes();
    }
    pub fn set_bc(&mut self, value: u16) {
        [self.b, self.c] = value.to_be_bytes();
    }
    fn pair(&self, id: u8) -> u16 {
        match id {
            0 => self.bc(),
            1 => self.de(),
            2 => self.hl(),
            3 => self.sp,
            _ => unreachable!(),
        }
    }
    fn set_pair(&mut self, id: u8, value: u16) {
        match id {
            0 => self.set_bc(value),
            1 => self.set_de(value),
            2 => self.set_hl(value),
            3 => self.sp = value,
            _ => unreachable!(),
        }
    }
    fn fetch(&mut self) -> Result<u8, String> {
        if !self.code.iter().any(|r| r.contains(&usize::from(self.pc))) {
            return Err(format!("instruction fetch outside code at {:04x}", self.pc));
        }
        let value = self.memory[usize::from(self.pc)];
        self.pc = self.pc.wrapping_add(1);
        Ok(value)
    }
    fn fetch_word(&mut self) -> Result<u16, String> {
        let low = self.fetch()?;
        let high = self.fetch()?;
        Ok(u16::from_le_bytes([low, high]))
    }
    fn read(&mut self, address: u16) -> u8 {
        let value = self.memory[usize::from(address)];
        if self
            .traced
            .iter()
            .any(|r| r.contains(&usize::from(address)))
        {
            self.accesses.push(Access::Read { address, value });
        }
        value
    }
    fn write(&mut self, address: u16, value: u8) -> Result<(), String> {
        if !self
            .writable
            .iter()
            .any(|r| r.contains(&usize::from(address)))
        {
            return Err(format!("write outside allowed RAM at {address:04x}"));
        }
        self.memory[usize::from(address)] = value;
        if self
            .traced
            .iter()
            .any(|r| r.contains(&usize::from(address)))
        {
            self.accesses.push(Access::Write { address, value });
        }
        Ok(())
    }
    fn read_word(&mut self, address: u16) -> u16 {
        let lo = self.read(address);
        let hi = self.read(address.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }
    fn write_word(&mut self, address: u16, value: u16) -> Result<(), String> {
        let [lo, hi] = value.to_le_bytes();
        self.write(address, lo)?;
        self.write(address.wrapping_add(1), hi)
    }
    fn register(&mut self, id: u8) -> u8 {
        match id {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => self.h,
            5 => self.l,
            6 => self.read(self.hl()),
            7 => self.a,
            _ => unreachable!(),
        }
    }
    fn set_register(&mut self, id: u8, value: u8) -> Result<(), String> {
        match id {
            0 => self.b = value,
            1 => self.c = value,
            2 => self.d = value,
            3 => self.e = value,
            4 => self.h = value,
            5 => self.l = value,
            6 => self.write(self.hl(), value)?,
            7 => self.a = value,
            _ => unreachable!(),
        };
        Ok(())
    }
    fn push(&mut self, value: u16) -> Result<(), String> {
        for byte in value.to_be_bytes() {
            self.sp = self.sp.wrapping_sub(1);
            if !STACK.contains(&usize::from(self.sp)) {
                return Err("stack overflow".into());
            }
            self.memory[usize::from(self.sp)] = byte;
            if self
                .traced
                .iter()
                .any(|range| range.contains(&usize::from(self.sp)))
            {
                self.accesses.push(Access::Write {
                    address: self.sp,
                    value: byte,
                });
            }
        }
        Ok(())
    }
    fn pop(&mut self) -> Result<u16, String> {
        let mut bytes = [0; 2];
        for byte in &mut bytes {
            if !STACK.contains(&usize::from(self.sp)) {
                return Err("stack underflow".into());
            }
            *byte = self.read(self.sp);
            self.sp = self.sp.wrapping_add(1);
        }
        Ok(u16::from_le_bytes(bytes))
    }
    fn condition(&self, id: u8) -> bool {
        match id {
            0 => self.f & Z == 0,
            1 => self.f & Z != 0,
            2 => self.f & C == 0,
            3 => self.f & C != 0,
            4 => self.f & PV == 0,
            5 => self.f & PV != 0,
            6 => self.f & S == 0,
            7 => self.f & S != 0,
            _ => unreachable!(),
        }
    }
    fn alu(&mut self, op: u8, value: u8) {
        let left = self.a;
        let carry = u8::from(matches!(op, 1 | 3) && self.f & C != 0);
        match op {
            0 | 1 => {
                let wide = u16::from(left) + u16::from(value) + u16::from(carry);
                let result = wide as u8;
                self.f = (result & (S | 0x28))
                    | if result == 0 { Z } else { 0 }
                    | if (left & 15) + (value & 15) + carry > 15 {
                        H
                    } else {
                        0
                    }
                    | if (!(left ^ value) & (left ^ result) & 128) != 0 {
                        PV
                    } else {
                        0
                    }
                    | if wide > 255 { C } else { 0 };
                self.a = result;
            }
            2 | 3 | 7 => {
                let result = left.wrapping_sub(value).wrapping_sub(carry);
                self.f = (result & (S | 0x28))
                    | N
                    | if result == 0 { Z } else { 0 }
                    | if (left & 15) < (value & 15) + carry {
                        H
                    } else {
                        0
                    }
                    | if ((left ^ value) & (left ^ result) & 128) != 0 {
                        PV
                    } else {
                        0
                    }
                    | if u16::from(left) < u16::from(value) + u16::from(carry) {
                        C
                    } else {
                        0
                    };
                if op == 7 {
                    self.f = (self.f & !0x28) | (value & 0x28);
                } else {
                    self.a = result;
                }
            }
            4 => {
                self.a &= value;
                self.f = szp(self.a) | H;
            }
            5 => {
                self.a ^= value;
                self.f = szp(self.a);
            }
            6 => {
                self.a |= value;
                self.f = szp(self.a);
            }
            _ => unreachable!(),
        }
    }
    fn daa(&mut self) {
        let before = self.a;
        let negative = self.f & N != 0;
        let carry = self.f & C != 0 || !negative && before > 0x99;
        let correction = if self.f & H != 0 || !negative && (before & 15) > 9 {
            6
        } else {
            0
        } | if carry { 0x60 } else { 0 };
        self.a = if negative {
            before.wrapping_sub(correction)
        } else {
            before.wrapping_add(correction)
        };
        self.f = szp(self.a)
            | (self.f & N)
            | if (before ^ self.a) & 16 != 0 { H } else { 0 }
            | u8::from(carry);
    }
    // One block iteration per CPU step, including the prefix fetch on repeats.
    fn finish_block(&mut self, repeat: bool) {
        if repeat {
            let start = self.pc.wrapping_sub(2);
            self.direct_jump(start, start);
            self.cycles += 21;
        } else {
            self.cycles += 16;
        }
    }
    fn extended(&mut self) -> Result<(), String> {
        let op = self.fetch()?;
        if op & 0xcf == 0x43 {
            let at = self.fetch_word()?;
            self.write_word(at, self.pair((op >> 4) & 3))?;
            self.cycles += 20;
            return Ok(());
        }
        if op & 0xcf == 0x4b {
            let at = self.fetch_word()?;
            let value = self.read_word(at);
            self.set_pair((op >> 4) & 3, value);
            self.cycles += 20;
            return Ok(());
        }
        if matches!(op & 0xcf, 0x42 | 0x4a) {
            let left = self.hl();
            let right = self.pair((op >> 4) & 3);
            let carry = u16::from(self.f & C != 0);
            let subtract = op & 8 == 0;
            let result = if subtract {
                left.wrapping_sub(right).wrapping_sub(carry)
            } else {
                left.wrapping_add(right).wrapping_add(carry)
            };
            let overflow = if subtract {
                (left ^ right) & (left ^ result) & 0x8000 != 0
            } else {
                (!(left ^ right)) & (left ^ result) & 0x8000 != 0
            };
            let half = if subtract {
                (left & 4095) < (right & 4095) + carry
            } else {
                (left & 4095) + (right & 4095) + carry > 4095
            };
            let c = if subtract {
                u32::from(left) < u32::from(right) + u32::from(carry)
            } else {
                u32::from(left) + u32::from(right) + u32::from(carry) > 65535
            };
            self.f = ((result >> 8) as u8 & (S | 0x28))
                | if result == 0 { Z } else { 0 }
                | if half { H } else { 0 }
                | if overflow { PV } else { 0 }
                | if subtract { N } else { 0 }
                | u8::from(c);
            self.set_hl(result);
            self.cycles += 15;
            return Ok(());
        }
        match op {
            0x44 => {
                let value = self.a;
                self.a = 0;
                self.alu(2, value);
                self.cycles += 8;
            }
            0xa0 | 0xb0 | 0xa8 | 0xb8 => {
                let value = self.read(self.hl());
                self.write(self.de(), value)?;
                let delta = if op & 8 == 0 { 1 } else { 0xffff };
                self.set_hl(self.hl().wrapping_add(delta));
                self.set_de(self.de().wrapping_add(delta));
                self.set_bc(self.bc().wrapping_sub(1));
                let sum = self.a.wrapping_add(value);
                self.f = (self.f & (S | Z | C))
                    | if self.bc() != 0 { PV } else { 0 }
                    | (sum & 8)
                    | ((sum & 2) << 4);
                self.finish_block(op & 16 != 0 && self.bc() != 0);
            }
            0xb1 => {
                // CPIR preserves A and carry. P/V indicates remaining bytes,
                // even if this comparison succeeded and the search stops.
                let value = self.read(self.hl());
                self.set_hl(self.hl().wrapping_add(1));
                self.set_bc(self.bc().wrapping_sub(1));
                let diff = self.a.wrapping_sub(value);
                let half = (self.a & 15) < (value & 15);
                let adjusted = diff.wrapping_sub(u8::from(half));
                self.f = (self.f & C)
                    | N
                    | (diff & S)
                    | if diff == 0 { Z } else { 0 }
                    | if half { H } else { 0 }
                    | if self.bc() != 0 { PV } else { 0 }
                    | (adjusted & 8)
                    | ((adjusted & 2) << 4);
                self.finish_block(diff != 0 && self.bc() != 0);
            }
            _ => return Err(format!("unsupported ED opcode {op:02x}")),
        }
        Ok(())
    }
    fn cb(&mut self) -> Result<(), String> {
        let op = self.fetch()?;
        let reg = op & 7;
        let old = self.register(reg);
        let group = op >> 6;
        let bit = (op >> 3) & 7;
        if group == 0 {
            let carry = self.f & C;
            let (result, out) = match bit {
                0 => (old.rotate_left(1), old >> 7),
                1 => (old.rotate_right(1), old & 1),
                2 => ((old << 1) | carry, old >> 7),
                3 => ((old >> 1) | (carry << 7), old & 1),
                4 => (old << 1, old >> 7),
                5 => ((old >> 1) | (old & 128), old & 1),
                6 => return Err("unsupported undocumented SLL".into()),
                7 => (old >> 1, old & 1),
                _ => unreachable!(),
            };
            self.f = szp(result) | out;
            self.set_register(reg, result)?;
        } else if group == 1 {
            let set = old & (1 << bit) != 0;
            self.f = (self.f & C)
                | H
                | (old & 0x28)
                | if !set { Z | PV } else { 0 }
                | if bit == 7 && set { S } else { 0 };
        } else {
            let mask = 1 << bit;
            self.set_register(reg, if group == 2 { old & !mask } else { old | mask })?;
        }
        self.cycles += if reg == 6 {
            if group == 1 {
                12
            } else {
                15
            }
        } else {
            8
        };
        Ok(())
    }
    /// Only the documented indexed forms emitted by the current backend.
    /// Zilog UM008011-0816, printed pp75-87,100-106,168-171: the displacement
    /// is signed, H/L remain ordinary registers in memory transfers, and the
    /// timings below include both prefix and opcode fetches. Unknown prefixes,
    /// index-half registers and DD/FD-CB extensions intentionally fail closed.
    fn indexed(&mut self, prefix: u8) -> Result<(), String> {
        let op = self.fetch()?;
        if prefix == 0xdd && op == 0xe1 {
            self.ix = self.pop()?;
            self.cycles += 14;
            return Ok(());
        }
        if matches!(op, 0x21 | 0x2a) {
            let word = self.fetch_word()?;
            let value = if op == 0x2a {
                self.read_word(word)
            } else {
                word
            };
            if prefix == 0xdd {
                self.ix = value;
            } else {
                self.iy = value;
            }
            self.cycles += if op == 0x2a { 20 } else { 14 };
            return Ok(());
        }
        let load = op & 0xc7 == 0x46 && op != 0x76;
        let store = (0x70..=0x77).contains(&op) && op != 0x76;
        let alu = op & 0xc7 == 0x86;
        if !(load || store || alu || matches!(op, 0x34..=0x36)) {
            return Err(format!("unsupported {prefix:02X} opcode {op:02x}"));
        }
        let displacement = self.fetch()? as i8;
        let base = if prefix == 0xdd { self.ix } else { self.iy };
        let address = base.wrapping_add_signed(i16::from(displacement));
        if load {
            let value = self.read(address);
            self.set_register((op >> 3) & 7, value)?;
        } else if store {
            let value = self.register(op & 7);
            self.write(address, value)?;
        } else if op == 0x36 {
            let value = self.fetch()?;
            self.write(address, value)?;
        } else if alu {
            let value = self.read(address);
            self.alu((op >> 3) & 7, value);
        } else {
            let old = self.read(address);
            let decrement = op == 0x35;
            let value = if decrement {
                old.wrapping_sub(1)
            } else {
                old.wrapping_add(1)
            };
            self.f = (self.f & C)
                | (value & (S | 0x28))
                | if value == 0 { Z } else { 0 }
                | if (old ^ value) & 16 != 0 { H } else { 0 }
                | if (!decrement && old == 127) || (decrement && old == 128) {
                    PV
                } else {
                    0
                }
                | if decrement { N } else { 0 };
            self.write(address, value)?;
        }
        self.cycles += if matches!(op, 0x34 | 0x35) { 23 } else { 19 };
        Ok(())
    }
    /// Enable or pause profiling without losing counts from earlier calls.
    pub fn enable_profile(&mut self, enabled: bool) {
        if enabled && self.profile_cycles.is_none() {
            self.profile_cycles = Some(vec![0u64; 65536].into_boxed_slice());
            self.profile_hits = Some(vec![0u64; 65536].into_boxed_slice());
            self.profile_taken = Some(vec![0u64; 65536].into_boxed_slice());
        }
        self.profiling_enabled = enabled;
    }
    // Record the actual decision. A taken jump to the next instruction is
    // indistinguishable from fallthrough if we only compare PC values.
    fn direct_jump(&mut self, start: u16, target: u16) {
        self.pc = target;
        if self.profiling_enabled {
            self.profile_taken.as_mut().unwrap()[usize::from(start)] += 1;
        }
    }
    pub fn step(&mut self) -> Result<(), String> {
        let pc = usize::from(self.pc);
        let before = self.cycles;
        self.execute_instruction()?;
        if self.profiling_enabled {
            self.profile_cycles.as_mut().unwrap()[pc] += self.cycles - before;
            self.profile_hits.as_mut().unwrap()[pc] += 1;
        }
        Ok(())
    }
    fn execute_instruction(&mut self) -> Result<(), String> {
        let start = self.pc;
        let op = self.fetch()?;
        self.steps += 1;
        if (0x40..=0x7f).contains(&op) {
            if op == 0x76 {
                return Err(format!("HALT at {start:04x}"));
            }
            let src = op & 7;
            let dst = (op >> 3) & 7;
            let value = self.register(src);
            self.set_register(dst, value)?;
            self.cycles += if src == 6 || dst == 6 { 7 } else { 4 };
            return Ok(());
        }
        if (0x80..=0xbf).contains(&op) {
            let reg = op & 7;
            let value = self.register(reg);
            self.alu((op >> 3) & 7, value);
            self.cycles += if reg == 6 { 7 } else { 4 };
            return Ok(());
        }
        if op & 0xc7 == 0x06 {
            let reg = (op >> 3) & 7;
            let value = self.fetch()?;
            self.set_register(reg, value)?;
            self.cycles += if reg == 6 { 10 } else { 7 };
            return Ok(());
        }
        if op & 0xc7 == 0x04 || op & 0xc7 == 0x05 {
            let reg = (op >> 3) & 7;
            let old = self.register(reg);
            let dec = op & 1 != 0;
            let result = if dec {
                old.wrapping_sub(1)
            } else {
                old.wrapping_add(1)
            };
            self.f = (self.f & C)
                | (result & (S | 0x28))
                | if result == 0 { Z } else { 0 }
                | if (old ^ result) & 16 != 0 { H } else { 0 }
                | if (!dec && old == 127) || (dec && old == 128) {
                    PV
                } else {
                    0
                }
                | if dec { N } else { 0 };
            self.set_register(reg, result)?;
            self.cycles += if reg == 6 { 11 } else { 4 };
            return Ok(());
        }
        if op & 0xcf == 0x01 {
            let value = self.fetch_word()?;
            self.set_pair((op >> 4) & 3, value);
            self.cycles += 10;
            return Ok(());
        }
        if op & 0xcf == 0x03 || op & 0xcf == 0x0b {
            let pair = (op >> 4) & 3;
            let value = self
                .pair(pair)
                .wrapping_add(if op & 8 == 0 { 1 } else { 0xffff });
            self.set_pair(pair, value);
            self.cycles += 6;
            return Ok(());
        }
        if op & 0xcf == 0x09 {
            let left = self.hl();
            let right = self.pair((op >> 4) & 3);
            let wide = u32::from(left) + u32::from(right);
            let value = wide as u16;
            self.f = (self.f & (S | Z | PV))
                | ((value >> 8) as u8 & 0x28)
                | if (left & 4095) + (right & 4095) > 4095 {
                    H
                } else {
                    0
                }
                | if wide > 65535 { C } else { 0 };
            self.set_hl(value);
            self.cycles += 11;
            return Ok(());
        }
        if op & 0xc7 == 0xc6 {
            let value = self.fetch()?;
            self.alu((op >> 3) & 7, value);
            self.cycles += 7;
            return Ok(());
        }
        if op & 0xc7 == 0xc2 {
            let address = self.fetch_word()?;
            if self.condition((op >> 3) & 7) {
                self.direct_jump(start, address);
            }
            self.cycles += 10;
            return Ok(());
        }
        if op & 0xc7 == 0xc4 {
            let address = self.fetch_word()?;
            if self.condition((op >> 3) & 7) {
                self.push(self.pc)?;
                self.pc = address;
                self.cycles += 17;
            } else {
                self.cycles += 10;
            }
            return Ok(());
        }
        if op & 0xc7 == 0xc0 {
            if self.condition((op >> 3) & 7) {
                self.pc = self.pop()?;
                self.cycles += 11;
            } else {
                self.cycles += 5;
            }
            return Ok(());
        }
        if op & 0xcf == 0xc5 {
            let pair = (op >> 4) & 3;
            self.push(if pair == 3 {
                u16::from_be_bytes([self.a, self.f])
            } else {
                self.pair(pair)
            })?;
            self.cycles += 11;
            return Ok(());
        }
        if op & 0xcf == 0xc1 {
            let pair = (op >> 4) & 3;
            let value = self.pop()?;
            if pair == 3 {
                [self.a, self.f] = value.to_be_bytes();
            } else {
                self.set_pair(pair, value);
            }
            self.cycles += 10;
            return Ok(());
        }
        match op {
            0x00 => self.cycles += 4,
            0x02 | 0x12 => {
                let at = if op == 2 { self.bc() } else { self.de() };
                self.write(at, self.a)?;
                self.cycles += 7;
            }
            0x0a | 0x1a => {
                self.a = self.read(if op == 0x0a { self.bc() } else { self.de() });
                self.cycles += 7;
            }
            0x07 | 0x0f | 0x17 | 0x1f => {
                let old = self.a;
                let carry = self.f & C;
                let (out, value) = match op {
                    0x07 => (old >> 7, old.rotate_left(1)),
                    0x0f => (old & 1, old.rotate_right(1)),
                    0x17 => (old >> 7, (old << 1) | carry),
                    _ => (old & 1, (old >> 1) | (carry << 7)),
                };
                self.a = value;
                self.f = (self.f & (S | Z | PV)) | (value & 0x28) | out;
                self.cycles += 4;
            }
            0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {
                let displacement = self.fetch()? as i8;
                let taken = if op == 0x10 {
                    self.b = self.b.wrapping_sub(1);
                    self.b != 0
                } else {
                    op == 0x18 || self.condition((op >> 3) - 4)
                };
                if taken {
                    self.direct_jump(start, self.pc.wrapping_add_signed(i16::from(displacement)));
                }
                self.cycles += if op == 0x10 {
                    if taken {
                        13
                    } else {
                        8
                    }
                } else if taken {
                    12
                } else {
                    7
                };
            }
            0x22 => {
                let at = self.fetch_word()?;
                self.write_word(at, self.hl())?;
                self.cycles += 16;
            }
            0x2a => {
                let at = self.fetch_word()?;
                let value = self.read_word(at);
                self.set_hl(value);
                self.cycles += 16;
            }
            0x32 => {
                let at = self.fetch_word()?;
                self.write(at, self.a)?;
                self.cycles += 13;
            }
            0x3a => {
                let at = self.fetch_word()?;
                self.a = self.read(at);
                self.cycles += 13;
            }
            0x27 => {
                self.daa();
                self.cycles += 4;
            }
            0x2f => {
                self.a = !self.a;
                self.f = (self.f & (S | Z | PV | C)) | H | N | (self.a & 0x28);
                self.cycles += 4;
            }
            0x37 => {
                self.f = (self.f & (S | Z | PV)) | (self.a & 0x28) | C;
                self.cycles += 4;
            }
            0x3f => {
                let carry = self.f & C;
                self.f = (self.f & (S | Z | PV)) | (self.a & 0x28) | if carry != 0 { H } else { C };
                self.cycles += 4;
            }
            0xc3 => {
                let address = self.fetch_word()?;
                self.direct_jump(start, address);
                self.cycles += 10;
            }
            0xc9 => {
                self.pc = self.pop()?;
                self.cycles += 10;
            }
            0xcd => {
                let at = self.fetch_word()?;
                self.push(self.pc)?;
                self.pc = at;
                self.cycles += 17;
            }
            op if op & 0xc7 == 0xc7 => {
                self.push(self.pc)?;
                self.pc = u16::from(op & 0x38);
                self.cycles += 11;
            }
            0xe9 => {
                self.pc = self.hl();
                self.cycles += 4;
            }
            0xeb => {
                let old = self.hl();
                self.set_hl(self.de());
                self.set_de(old);
                self.cycles += 4;
            }
            0xf9 => {
                self.sp = self.hl();
                self.cycles += 6;
            }
            0xcb => self.cb()?,
            0xdd | 0xfd => self.indexed(op)?,
            0xed => self.extended()?,
            _ => return Err(format!("unsupported opcode {op:02x} at {start:04x}")),
        }
        Ok(())
    }
    pub fn call(&mut self, entry: u16) -> Result<(), String> {
        self.call_with_limit(entry, 1_000_000)
    }
    pub fn call_with_limit(&mut self, entry: u16, limit: usize) -> Result<(), String> {
        self.a = 0xa5;
        self.f = S | Z | H | PV | N | C;
        self.set_bc(0x5aa5);
        self.set_de(0xaa55);
        self.set_hl(0x55aa);
        self.ix = 0x3cc3;
        self.iy = 0xc33c;
        self.sp = STACK.end as u16;
        self.pc = entry;
        self.cycles = 0;
        self.steps = 0;
        self.accesses.clear();
        self.push(STOP)?;
        while self.pc != STOP {
            if self.steps >= limit {
                return Err("instruction budget exhausted".into());
            }
            self.step()?;
        }
        if usize::from(self.sp) != STACK.end {
            return Err(format!("unbalanced stack: {:04x}", self.sp));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documented_byte_alu_flags_exhaust_every_operand_and_carry() {
        let mut cpu = Cpu::new(&[0x80, 0x88, 0x90, 0x98], 0x4000);
        for op in 0..4u16 {
            for carry in 0..2u8 {
                for lhs in 0..=255u8 {
                    for rhs in 0..=255u8 {
                        cpu.a = lhs;
                        cpu.b = rhs;
                        cpu.f = carry;
                        cpu.pc = 0x4000 + op;
                        cpu.step().unwrap();
                        let incoming = if op & 1 != 0 { i32::from(carry) } else { 0 };
                        let signed_left = i32::from(lhs as i8);
                        let signed_right = i32::from(rhs as i8);
                        let subtract = op >= 2;
                        let total = if subtract {
                            i32::from(lhs) - i32::from(rhs) - incoming
                        } else {
                            i32::from(lhs) + i32::from(rhs) + incoming
                        };
                        let signed = if subtract {
                            signed_left - signed_right - incoming
                        } else {
                            signed_left + signed_right + incoming
                        };
                        let half = if subtract {
                            i32::from(lhs & 15) - i32::from(rhs & 15) - incoming
                        } else {
                            i32::from(lhs & 15) + i32::from(rhs & 15) + incoming
                        };
                        let value = total as u8;
                        let flags = (value & S)
                            | u8::from(!(0..=255).contains(&total))
                            | if value == 0 { Z } else { 0 }
                            | if !(-128..=127).contains(&signed) {
                                PV
                            } else {
                                0
                            }
                            | if !(0..=15).contains(&half) { H } else { 0 }
                            | if subtract { N } else { 0 };
                        assert_eq!(cpu.a, value);
                        assert_eq!(cpu.f & 0xd7, flags, "op{op} {lhs} {rhs} carry{carry}");
                    }
                }
            }
        }
    }
    #[test]
    fn documented_word_adc_sbc_boundaries_and_flags() {
        let mut cpu = Cpu::new(&[0xed, 0x5a, 0xed, 0x52], 0x4000);
        for subtract in [false, true] {
            for carry in [false, true] {
                for rhs in [0u16, 1, 0x7fff, 0x8000, 0xffff] {
                    for lhs in 0..=65535u16 {
                        cpu.set_hl(lhs);
                        cpu.set_de(rhs);
                        cpu.f = u8::from(carry);
                        cpu.pc = if subtract { 0x4002 } else { 0x4000 };
                        cpu.step().unwrap();
                        let incoming = i64::from(carry);
                        let left = i64::from(lhs);
                        let right = i64::from(rhs);
                        let total = if subtract {
                            left - right - incoming
                        } else {
                            left + right + incoming
                        };
                        let signed = if subtract {
                            i64::from(lhs as i16) - i64::from(rhs as i16) - incoming
                        } else {
                            i64::from(lhs as i16) + i64::from(rhs as i16) + incoming
                        };
                        let half = if subtract {
                            (left & 4095) - (right & 4095) - incoming
                        } else {
                            (left & 4095) + (right & 4095) + incoming
                        };
                        let result = total as u16;
                        let flags = if result & 0x8000 != 0 { S } else { 0 }
                            | if result == 0 { Z } else { 0 }
                            | if !(-32768..=32767).contains(&signed) {
                                PV
                            } else {
                                0
                            }
                            | if !(0..=4095).contains(&half) { H } else { 0 }
                            | if subtract { N } else { 0 }
                            | u8::from(!(0..=65535).contains(&total));
                        assert_eq!(cpu.hl(), result);
                        assert_eq!(cpu.f & 0xd7, flags);
                    }
                }
            }
        }
    }
    #[test]
    fn hardcoded_decimal_adjust_subtraction_and_flag_fixtures() {
        let mut cpu = Cpu::new(&[0x27], 0x4000);
        for (a, f, result, flags) in [
            (0x9a, 0, 0x00, Z | PV | H | C),
            (0x13, H, 0x19, 0),
            (0x0f, N | H, 0x09, N | PV),
            (0xa0, N | C, 0x40, N | C),
            (0x00, H | C, 0x66, PV | C),
        ] {
            cpu.a = a;
            cpu.f = f;
            cpu.pc = 0x4000;
            cpu.step().unwrap();
            assert_eq!(cpu.a, result);
            assert_eq!(cpu.f & 0xd7, flags);
        }
    }
    #[test]
    fn decimal_adjust_after_adc_matches_all_byte_pairs_with_both_carries() {
        let mut cpu = Cpu::new(&[0x88, 0x27], 0x4000);
        for left in 0..=255u16 {
            for right in 0..=255u16 {
                for incoming in 0..=1u16 {
                    cpu.pc = 0x4000;
                    cpu.a = left as u8;
                    cpu.b = right as u8;
                    cpu.f = incoming as u8;
                    cpu.step().unwrap();
                    let before = cpu.a;
                    cpu.step().unwrap();
                    let sum = left + right + incoming;
                    let carry = sum > 255 || (sum & 255) > 0x99;
                    let correction = if (left & 15) + (right & 15) + incoming > 9 {
                        6
                    } else {
                        0
                    } + if carry { 0x60 } else { 0 };
                    let result = (sum + correction) as u8;
                    let flags = (result & S)
                        | if result == 0 { Z } else { 0 }
                        | if result.count_ones().is_multiple_of(2) {
                            PV
                        } else {
                            0
                        }
                        | if (before ^ result) & 16 != 0 { H } else { 0 }
                        | u8::from(carry);
                    assert_eq!(cpu.a, result, "ADC/DAA {left:x}+{right:x}+{incoming}");
                    assert_eq!(cpu.f & 0xd7, flags);
                }
            }
        }
    }
    #[test]
    fn ldir_copies_ordered_bytes_with_documented_cycles_and_flags() {
        let mut cpu = Cpu::new(
            &[
                0x21, 0x00, 0x90, 0x11, 0x04, 0x90, 0x01, 4, 0, 0xed, 0xb0, 0xc9,
            ],
            0x4000,
        );
        cpu.allow_memory(0x9000, 8);
        cpu.trace(0x9000, 8);
        cpu.memory[0x9000..0x9004].copy_from_slice(&[0x10, 0x20, 0x30, 0x40]);
        cpu.call(0x4000).unwrap();
        assert_eq!(&cpu.memory[0x9004..0x9008], &[0x10, 0x20, 0x30, 0x40]);
        assert_eq!(cpu.cycles, 119);
        assert_eq!(cpu.bc(), 0);
        assert_eq!(cpu.hl(), 0x9004);
        assert_eq!(cpu.de(), 0x9008);
        assert_eq!(cpu.f & 0xd7, S | Z | C);
        let expected = (0..4u16)
            .flat_map(|i| {
                [
                    Access::Read {
                        address: 0x9000 + i,
                        value: (i as u8 + 1) * 16,
                    },
                    Access::Write {
                        address: 0x9004 + i,
                        value: (i as u8 + 1) * 16,
                    },
                ]
            })
            .collect::<Vec<_>>();
        assert_eq!(cpu.accesses, expected);
    }
    #[test]
    fn zero_bc_block_transfers_wrap_and_repeat_instead_of_becoming_noops() {
        for (opcode, cycles, pc) in [(0xa0, 16, 0x4002), (0xb0, 21, 0x4000)] {
            let mut cpu = Cpu::new(&[0xed, opcode], 0x4000);
            cpu.allow_memory(0x9000, 4);
            cpu.trace(0x9000, 4);
            cpu.memory[0x9000] = 0x37;
            cpu.set_hl(0x9000);
            cpu.set_de(0x9002);
            cpu.set_bc(0);
            cpu.f = S | Z | C | H | N;
            cpu.step().unwrap();
            assert_eq!(cpu.bc(), 0xffff);
            assert_eq!(cpu.hl(), 0x9001);
            assert_eq!(cpu.de(), 0x9003);
            assert_eq!(cpu.pc, pc);
            assert_eq!(cpu.cycles, cycles);
            assert_eq!(cpu.f & 0xd7, S | Z | PV | C);
            assert_eq!(
                cpu.accesses,
                vec![
                    Access::Read {
                        address: 0x9000,
                        value: 0x37
                    },
                    Access::Write {
                        address: 0x9002,
                        value: 0x37
                    }
                ]
            );
        }
    }
    #[test]
    fn cpir_stops_at_first_match_or_exhaustion_and_preserves_carry() {
        for (count, key, reads, flags) in [
            (4, 0x21, 1, N | Z | PV),
            (4, 0x10, 2, N | Z | PV),
            (2, 0x10, 2, N | Z),
            (1, 0x10, 1, N | H | S),
            (4, 0x80, 4, N),
        ] {
            for carry in [0, C] {
                let mut cpu = Cpu::new(&[0xed, 0xb1], 0x4000);
                let data = [0x21, 0x10, 0x10, 0x20];
                cpu.memory[0x9000..0x9004].copy_from_slice(&data);
                cpu.trace(0x9000, data.len());
                cpu.set_hl(0x9000);
                cpu.set_de(0x1234);
                cpu.set_bc(count);
                cpu.a = key;
                cpu.f = S | Z | H | PV | carry;
                for i in 0..reads {
                    cpu.step().unwrap();
                    assert_eq!(cpu.pc, if i + 1 == reads { 0x4002 } else { 0x4000 });
                }
                assert_eq!(cpu.bc(), count - reads);
                assert_eq!(cpu.hl(), 0x9000 + reads);
                assert_eq!((cpu.a, cpu.de()), (key, 0x1234));
                assert_eq!(cpu.f & 0xd7, flags | carry);
                assert_eq!(cpu.cycles, 21 * u64::from(reads - 1) + 16);
                let expected = (0..reads)
                    .map(|i| Access::Read {
                        address: 0x9000 + i,
                        value: data[usize::from(i)],
                    })
                    .collect::<Vec<_>>();
                assert_eq!(cpu.accesses, expected);
            }
        }
    }
    #[test]
    fn cpir_zero_count_wraps_through_the_address_space_and_profiles_each_read() {
        let mut cpu = Cpu::new(&[0xed, 0xb1], 0x4000);
        cpu.enable_profile(true);
        cpu.set_hl(0xffff);
        cpu.set_bc(0);
        // The initial memory pattern and the two instruction bytes exclude zero.
        cpu.a = 0;
        cpu.step().unwrap();
        assert_eq!((cpu.hl(), cpu.bc(), cpu.pc), (0, 0xffff, 0x4000));
        assert_eq!(cpu.f & 0xd7, N | H | PV);
        for _ in 1..65536 {
            cpu.step().unwrap();
        }
        assert_eq!((cpu.hl(), cpu.bc(), cpu.pc), (0xffff, 0, 0x4002));
        assert_eq!(cpu.f & 0xd7, N | H);
        assert_eq!(cpu.profile_hits.unwrap()[0x4000], 65536);
        assert_eq!(cpu.profile_taken.unwrap()[0x4000], 65535);
        assert_eq!(cpu.profile_cycles.unwrap()[0x4000], 21 * 65535 + 16);
    }
    #[test]
    fn hardcoded_cb_shift_rotate_and_bit_operations() {
        let mut cpu = Cpu::new(
            &[
                0xcb, 0x17, 0xcb, 0x1f, 0xcb, 0x2f, 0xcb, 0x3f, 0xcb, 0x7f, 0xcb, 0xbf, 0xcb, 0xff,
            ],
            0x4000,
        );
        for (pc, a, f, value, flags) in [
            (0, 0x80, C, 1, C),
            (2, 1, C, 0x80, S | C),
            (4, 0x81, 0, 0xc0, S | PV | C),
            (6, 0x81, 0, 0x40, C),
            (8, 0x80, C, 0x80, S | H | C),
            (10, 0xff, Z, 0x7f, Z),
            (12, 0, C, 0x80, C),
        ] {
            cpu.pc = 0x4000 + pc;
            cpu.a = a;
            cpu.f = f;
            cpu.step().unwrap();
            assert_eq!(cpu.a, value);
            assert_eq!(cpu.f & 0xd7, flags);
        }
    }
    #[test]
    fn calls_push_pop_relative_branches_and_cycles_are_independent() {
        // CALL sub; JR done; sub: PUSH BC; LD BC,1234; POP BC; RET; done: RET.
        let code = [
            0xcd, 0x05, 0x40, 0x18, 0x07, 0xc5, 0x01, 0x34, 0x12, 0xc1, 0xc9, 0x00, 0xc9,
        ];
        let mut cpu = Cpu::new(&code, 0x4000);
        cpu.call(0x4000).unwrap();
        assert_eq!(cpu.bc(), 0x5aa5);
        assert_eq!(cpu.sp, 0xfffe);
        assert_eq!(cpu.cycles, 80);
        let mut loop_cpu = Cpu::new(&[0x06, 3, 0x10, 0xfe, 0xc9], 0x4000);
        loop_cpu.call(0x4000).unwrap();
        assert_eq!(loop_cpu.cycles, 51);
        assert_eq!(loop_cpu.b, 0);
    }
    #[test]
    fn optional_profiling_counts_only_opcode_pcs_and_survives_calls() {
        let mut cpu = Cpu::new(&[0x3e, 7, 0x3c, 0xc9], 0x4000);
        cpu.enable_profile(false);
        cpu.call(0x4000).unwrap();
        assert!(cpu.profile_cycles.is_none());
        assert!(cpu.profile_hits.is_none());
        assert!(cpu.profile_taken.is_none());
        cpu.enable_profile(true);
        cpu.call(0x4000).unwrap();
        cpu.call(0x4000).unwrap();
        let profile = cpu.profile_cycles.as_ref().unwrap();
        assert_eq!(&profile[0x4000..0x4004], &[14, 0, 8, 20]);
        assert_eq!(profile.iter().sum::<u64>(), 42);
        cpu.enable_profile(false);
        cpu.call(0x4000).unwrap();
        assert_eq!(cpu.profile_cycles.as_ref().unwrap().iter().sum::<u64>(), 42);
        cpu.enable_profile(true);
        cpu.call(0x4000).unwrap();
        assert_eq!(cpu.cycles, 21);
        assert_eq!(
            &cpu.profile_cycles.as_ref().unwrap()[0x4000..0x4004],
            &[21, 0, 12, 30]
        );
        assert_eq!(&cpu.profile_hits.unwrap()[0x4000..0x4004], &[3, 0, 3, 3]);
        assert_eq!(cpu.profile_taken.unwrap().iter().sum::<u64>(), 0);
    }
    #[test]
    fn profiling_distinguishes_taken_from_fallthrough_at_the_same_pc() {
        // All twelve conditional JR/JP forms target the next instruction.
        // JP cc also takes the same time for both outcomes.
        let mut code = Vec::new();
        let mut sites = Vec::new();
        for (i, flag) in [Z, Z, C, C, PV, PV, S, S].into_iter().enumerate() {
            let opcode_bits = (i as u8) << 3;
            let pc = 0x4000 + code.len();
            sites.push((pc, flag, i % 2 != 0, 3));
            code.push(0xc2 | opcode_bits);
            code.extend_from_slice(&((pc + 3) as u16).to_le_bytes());
            if i < 4 {
                sites.push((pc + 3, flag, i % 2 != 0, 2));
                code.extend_from_slice(&[0x20 | opcode_bits, 0]);
            }
        }
        let mut cpu = Cpu::new(&code, 0x4000);
        cpu.enable_profile(true);
        for (pc, flag, set, len) in sites {
            let mut taken = 0;
            for flags in 0..=255 {
                cpu.pc = pc as u16;
                cpu.f = flags;
                cpu.step().unwrap();
                taken += u64::from((flags & flag != 0) == set);
                assert_eq!(usize::from(cpu.pc), pc + len);
                assert_eq!(cpu.profile_taken.as_ref().unwrap()[pc], taken);
            }
            assert_eq!(cpu.profile_hits.as_ref().unwrap()[pc], 256);
            let cycles = if len == 3 { 256 * 10 } else { 128 * (7 + 12) };
            assert_eq!(cpu.profile_cycles.as_ref().unwrap()[pc], cycles);
        }
    }
    #[test]
    fn profiling_counts_loop_trips_and_direct_jumps_across_pause() {
        // B starts at zero, so DJNZ iterates 256 times. CALL, RET and JP (HL)
        // must not look like loop edges, even when their target is backward.
        let code = [
            0x06, 0, 0x10, 0xfe, // LD B,0 / DJNZ self
            0x18, 0, 0xc3, 9, 0x40, // JR next / JP next
            0xcd, 13, 0x40, 0xc9, // CALL sub / RET
            0x21, 12, 0x40, 0xe9, // sub: LD HL,ret / JP (HL)
        ];
        let mut cpu = Cpu::new(&code, 0x4000);
        for enabled in [true, false, true] {
            cpu.enable_profile(enabled);
            cpu.call(0x4000).unwrap();
        }
        let hits = cpu.profile_hits.unwrap();
        let taken = cpu.profile_taken.unwrap();
        let cycles = cpu.profile_cycles.unwrap();
        assert_eq!(hits[0x4002], 2 * 256);
        assert_eq!(taken[0x4002], 2 * 255);
        assert_eq!(cycles[0x4002], 2 * (255 * 13 + 8));
        assert_eq!(taken[0x4004], 2);
        assert_eq!(taken[0x4006], 2);
        assert_eq!(taken.iter().sum::<u64>(), 2 * (255 + 2));
        assert_eq!(hits.iter().sum::<u64>(), 2 * cpu.steps as u64);
        assert_eq!(cycles.iter().sum::<u64>(), 2 * cpu.cycles);
    }
    #[test]
    fn profiling_counts_block_transfer_repeats_at_the_prefix() {
        for op in [0xa0, 0xa8, 0xb0, 0xb8] {
            let mut cpu = Cpu::new(&[0xed, op], 0x4000);
            cpu.set_bc(3);
            cpu.set_de(0x8002);
            cpu.allow_memory(0x8000, 5);
            cpu.enable_profile(true);
            while cpu.pc == 0x4000 {
                cpu.step().unwrap();
            }
            let repeats = if op & 16 == 0 { 0 } else { 2 };
            assert_eq!(
                &cpu.profile_hits.unwrap()[0x4000..0x4002],
                &[repeats + 1, 0]
            );
            assert_eq!(&cpu.profile_taken.unwrap()[0x4000..0x4002], &[repeats, 0]);
            assert_eq!(cpu.profile_cycles.unwrap()[0x4000], 21 * repeats + 16);
        }
    }
    #[test]
    fn stack_and_page_crossing_word_bus_order_is_explicit() {
        let mut cpu = Cpu::new(&[0xe5, 0xd1, 0x22, 0xff, 0x90, 0x2a, 0xff, 0x90], 0x4000);
        cpu.allow_memory(0x90ff, 2);
        cpu.trace(0x90ff, 2);
        cpu.trace(0xff00, 256);
        cpu.set_hl(0x1234);
        cpu.f = 0xff;
        for _ in 0..4 {
            cpu.step().unwrap();
        }
        assert_eq!(cpu.sp, 0xfffe);
        assert_eq!(cpu.de(), 0x1234);
        assert_eq!(cpu.hl(), 0x1234);
        assert_eq!(cpu.f, 0xff);
        assert_eq!(cpu.cycles, 53);
        assert_eq!(
            cpu.accesses,
            vec![
                Access::Write {
                    address: 0xfffd,
                    value: 0x12
                },
                Access::Write {
                    address: 0xfffc,
                    value: 0x34
                },
                Access::Read {
                    address: 0xfffc,
                    value: 0x34
                },
                Access::Read {
                    address: 0xfffd,
                    value: 0x12
                },
                Access::Write {
                    address: 0x90ff,
                    value: 0x34
                },
                Access::Write {
                    address: 0x9100,
                    value: 0x12
                },
                Access::Read {
                    address: 0x90ff,
                    value: 0x34
                },
                Access::Read {
                    address: 0x9100,
                    value: 0x12
                }
            ]
        );
    }
    #[test]
    fn unknown_instruction_code_writes_stack_errors_and_budgets_fail_closed() {
        for bytes in [[0xdd, 0x00], [0xed, 0x00], [0xcb, 0x30]] {
            let mut cpu = Cpu::new(&bytes, 0x4000);
            assert!(cpu.call(0x4000).unwrap_err().contains("unsupported"));
        }
        let mut cpu = Cpu::new(&[0x32, 0x00, 0x40, 0xc9], 0x4000);
        assert!(cpu.call(0x4000).unwrap_err().contains("write outside"));
        let mut cpu = Cpu::new(&[0xc3, 0x00, 0x40], 0x4000);
        assert!(cpu
            .call_with_limit(0x4000, 10)
            .unwrap_err()
            .contains("budget"));
        let mut cpu = Cpu::new(&[0xc1, 0xc9], 0x4000);
        assert!(cpu.call(0x4000).unwrap_err().contains("underflow"));
        let mut cpu = Cpu::new(&[0xcd, 0x00, 0x40], 0x4000);
        assert!(cpu.call(0x4000).unwrap_err().contains("overflow"));
    }
}
