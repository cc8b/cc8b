//! Explicit far I/O can address other banks. Ordinary pointers still use bank zero.
use super::{BTreeMap, Bus, Image};

const SOURCE: &str = r#"
#include <stdint.h>
#include <cc8b.h>

void copy_far(void) {
    eb_poke_far(0x80u, 0x0123u, eb_peek_far(0xffu, 0xffffu));
}

void acknowledge(uint8_t bank, uint16_t offset) {
    (void)eb_peek_far(bank, offset);
    (void)eb_peek_far(bank, offset);
    eb_poke_far(bank, offset, 0u);
    eb_poke_far(0x80u, 0x0123u, 0u);
}

uint8_t near_byte(uint16_t offset, uint8_t value) {
    uint8_t saved = eb_peek_far(0u, offset);
    eb_poke_far(0u, offset, value);
    return saved;
}

uint16_t exchange_far(uint8_t bank, uint16_t offset, uint8_t value) {
    volatile uint8_t *p = (volatile uint8_t *)offset;
    uint8_t first = eb_peek_far(bank, offset);
    *p = 0x31u;
    uint8_t second = eb_peek_far(bank, offset);
    eb_poke_far(bank, offset, (uint8_t)(value ^ second));
    return (uint16_t)first | ((uint16_t)*p << 8);
}

uint8_t latch;
uint8_t alias_far(uint8_t bank, uint16_t offset, uint8_t value) {
    latch = 0xc3u;
    eb_poke_far(bank, offset, value);
    return latch;
}
"#;

// Only these tests map nonzero banks. Require every far address to be
// installed explicitly and let bank zero retain the standard bus guards.
struct Banked<'a> {
    near: &'a mut Image,
    high: &'a mut BTreeMap<u32, u8>,
}

impl Bus for Banked<'_> {
    fn read(&mut self, address: u32) -> u8 {
        if address <= 0xffff {
            return self.near.read(address);
        }
        let value = self.high[&address];
        self.near.accesses.push(('R', address, value));
        value
    }

    fn write(&mut self, address: u32, value: u8) {
        if address <= 0xffff {
            return self.near.write(address, value);
        }
        *self.high.get_mut(&address).expect("unmapped far write") = value;
        self.near.accesses.push(('W', address, value));
    }
}

fn run(image: &mut Image, name: &str, high: &mut BTreeMap<u32, u8>) {
    let entry = image.symbols[name].try_into().unwrap();
    image.execute(entry, 0x81, |cpu, near| {
        cpu.step(&mut Banked { near, high })
    });
}

fn set_args(image: &mut Image, name: &str, bank: u8, offset: u16, value: u8) {
    let arg = |i| image.symbols[&format!("{name}__arg{i}")];
    image.memory[arg(0)] = bank;
    image.memory[arg(1)..arg(1) + 2].copy_from_slice(&offset.to_le_bytes());
    image.memory[arg(2)] = value;
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn constant_copy_matches_handwritten_long_addressing() {
    // LDA $ffffff, STA $800123, RTS
    let hand = [0xaf, 0xff, 0xff, 0xff, 0x8f, 0x23, 0x01, 0x80, 0x60];
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["copy_far"], SOURCE);
        let check = |image: &mut Image| {
            let mut high = BTreeMap::from([(0xffffff, 0x97), (0x800123, 0)]);
            run(image, "copy_far", &mut high);
            assert_eq!(
                image.accesses,
                [('R', 0xffffff, 0x97), ('W', 0x800123, 0x97)]
            );
            assert_eq!(high[&0x800123], 0x97);
            (image.code.len(), image.cost)
        };
        let compiled = check(&mut image);
        if opt == "-O1" {
            eprintln!("constant far copy (bytes, (instructions, clocks)): {compiled:?}");
            assert_eq!(&image.memory[image.code.clone()], &hand);
            let entry = image.symbols["copy_far"];
            image.code = entry..entry + hand.len();
            image.memory[image.code.clone()].copy_from_slice(&hand);
            assert_eq!(compiled, check(&mut image));
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn dynamic_banks_preserve_order_and_alias_bank_zero() {
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["exchange_far", "alias_far"], SOURCE);
        for bank in [0u8, 1, 0x7f, 0x80, 0xfe, 0xff] {
            for offset in [0u16, 1, 0xb0ff, 0xb100, 0xfffe, 0xffff] {
                let near = u32::from(offset);
                let far = (u32::from(bank) << 16) | near;
                let value = bank.wrapping_add(offset as u8) ^ 0x93;
                let mut high = BTreeMap::from([(far, 0x75)]);
                image.memory[offset as usize] = 0x46;
                set_args(&mut image, "exchange_far", bank, offset, value);
                run(&mut image, "exchange_far", &mut high);
                let first = if bank == 0 { 0x46 } else { 0x75 };
                let second = if bank == 0 { 0x31 } else { 0x75 };
                let written = value ^ second;
                let last = if bank == 0 { written } else { 0x31 };
                assert_eq!(
                    image.accesses,
                    [
                        ('R', far, first),
                        ('W', near, 0x31),
                        ('R', far, second),
                        ('W', far, written),
                        ('R', near, last),
                    ],
                    "{opt} address ${far:06x}"
                );
                let result = image.symbols["exchange_far__result"];
                assert_eq!(&image.memory[result..result + 2], &[first, last]);
            }

            // A bank-zero store must also invalidate a cached nonvolatile global.
            let latch = image.symbols["latch"] as u16;
            let address = (u32::from(bank) << 16) | u32::from(latch);
            let mut high = BTreeMap::from([(address, 0)]);
            set_args(&mut image, "alias_far", bank, latch, 0x52);
            run(&mut image, "alias_far", &mut high);
            let expected = if bank == 0 { 0x52 } else { 0xc3 };
            assert_eq!(image.memory[image.symbols["alias_far__result"]], expected);
            assert_eq!(image.memory[latch as usize], expected);
            if bank != 0 {
                assert_eq!(high[&address], 0x52);
            }
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn repeated_access_matches_a_single_handwritten_pointer_setup() {
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["acknowledge"], SOURCE);
        let offset = image.symbols["acknowledge__arg1"];
        let bank = image.symbols["acknowledge__arg0"];
        image.memory[bank] = 0x20;
        image.memory[offset..offset + 2].copy_from_slice(&0xc242u16.to_le_bytes());
        let check = |image: &mut Image| {
            let mut high = BTreeMap::from([(0x20c242, 0x77), (0x800123, 0xcc)]);
            run(image, "acknowledge", &mut high);
            assert_eq!(
                image.accesses,
                [
                    ('R', 0x20c242, 0x77),
                    ('R', 0x20c242, 0x77),
                    ('W', 0x20c242, 0),
                    ('W', 0x800123, 0)
                ]
            );
            (image.code.len(), image.cost)
        };
        let compiled = check(&mut image);
        if opt == "-O1" {
            // LDA dp / STA dp for the pointer, two LDA [dp], then write
            // the same zero to [dp] and a long absolute address.
            let dp = u8::try_from(image.zp.start).unwrap();
            let mut hand = Vec::new();
            for (index, src) in [offset, offset + 1, bank].into_iter().enumerate() {
                hand.extend([0xa5, u8::try_from(src).unwrap(), 0x85, dp + index as u8]);
            }
            hand.extend([
                0xa7, dp, 0xa7, dp, 0xa9, 0, 0x87, dp, 0x8f, 0x23, 1, 0x80, 0x60,
            ]);
            let entry = image.symbols["acknowledge"];
            image.code = entry..entry + hand.len();
            image.memory[image.code.clone()].copy_from_slice(&hand);
            let reference = check(&mut image);
            eprintln!("repeated far access (bytes, (instructions, clocks)): {compiled:?}, hand {reference:?}");
            assert_eq!(compiled, reference);
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn constant_bank_zero_retains_near_wrap_and_the_two_accesses() {
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["near_byte"], SOURCE);
        for offset in [0u16, 0xb0ff, 0xfffe, 0xffff] {
            let arg = image.symbols["near_byte__arg0"];
            image.memory[arg..arg + 2].copy_from_slice(&offset.to_le_bytes());
            image.memory[image.symbols["near_byte__arg1"]] = 0x81;
            image.memory[offset as usize] = 0x42;
            run(&mut image, "near_byte", &mut BTreeMap::new());
            assert_eq!(
                image.accesses,
                [('R', offset.into(), 0x42), ('W', offset.into(), 0x81)]
            );
            assert_eq!(image.memory[image.symbols["near_byte__result"]], 0x42);
        }
    }
}
