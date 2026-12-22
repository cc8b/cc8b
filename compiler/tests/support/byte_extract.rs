//! Every pair of adjacent source bytes, with nonzero bits outside the
//! selected pair so that picking the wrong word cannot pass by accident.
pub struct Case {
    pub name: String,
    pub width: usize,
    offset: u32,
    count: u32,
}

pub fn fixture() -> (String, Vec<Case>) {
    let mut source = String::from("#include <stdint.h>\n");
    let mut cases = Vec::new();
    for (ty, width, offset) in [
        ("uint16_t", 2, 0),
        ("int16_t", 2, 0),
        ("uint32_t", 4, 8),
        ("int32_t", 4, 16),
    ] {
        for bits in 0..8 {
            let count = offset + bits;
            let name = format!("extract_{ty}_{count}");
            source.push_str(&format!(
                "uint8_t {name}({ty} v) {{ return (uint8_t)(v >> {count}); }}\n"
            ));
            cases.push(Case {
                name,
                width,
                offset,
                count,
            });
        }
    }
    (source, cases)
}

impl Case {
    pub fn exercise(&self, mut run: impl FnMut(u32) -> (u32, u64)) -> u64 {
        let mut clocks = 0;
        for word in 0..=u32::from(u16::MAX) {
            let mask = if self.width == 2 { 0xffff } else { u32::MAX };
            let input = ((word << self.offset) | (0xa55a_3cc3 & !(0xffff << self.offset))) & mask;
            let (result, cycles) = run(input);
            assert_eq!(
                result,
                (input >> self.count) & 255,
                "{}({input:#x})",
                self.name
            );
            clocks += cycles;
        }
        clocks
    }
}
