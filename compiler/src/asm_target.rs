//! Processor IDs describe assembly listings, independently of cc8b's C ABI.
//! Keep ISA names and byte order separate from a board's memory map. A
//! reserved ID cannot silently select a related but incompatible instruction set.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordOrder {
    Little,
    Big,
}
impl WordOrder {
    // The byte permutation for a word is its own inverse.
    pub fn swap_if_big(self, mut bytes: [u8; 2]) -> [u8; 2] {
        if self == Self::Big {
            bytes.reverse();
        }
        bytes
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Addressing {
    Flat16,
    SegmentOffset,
    Linear32,
}

/// Implemented instruction codecs for the CLI assembly tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    Mos,
    Z80,
    Mc6809,
    M68k,
    I386,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub id: &'static str,
    aliases: &'static [&'static str],
    pub order: WordOrder,
    pub addressing: Addressing,
    pub instruction_alignment: u8,
    pub codec: Option<Codec>,
}

use Addressing::{Flat16 as Flat, Linear32, SegmentOffset};
use WordOrder::*;

pub const TARGETS: &[Target] = &[
    Target {
        id: "6502",
        aliases: &["nmos6502", "mos6502"],
        order: Little,
        addressing: Flat,
        instruction_alignment: 1,
        codec: Some(Codec::Mos),
    },
    Target {
        id: "z80",
        aliases: &["zilogz80"],
        order: Little,
        addressing: Flat,
        instruction_alignment: 1,
        codec: Some(Codec::Z80),
    },
    Target {
        id: "mc6809",
        aliases: &["6809", "m6809"],
        order: Big,
        addressing: Flat,
        instruction_alignment: 1,
        codec: Some(Codec::Mc6809),
    },
    Target {
        id: "8080",
        aliases: &["i8080"],
        order: Little,
        addressing: Flat,
        instruction_alignment: 1,
        codec: None,
    },
    Target {
        id: "8086",
        aliases: &["i8086"],
        order: Little,
        addressing: SegmentOffset,
        instruction_alignment: 1,
        codec: None,
    },
    Target {
        id: "386",
        aliases: &["80386", "i386", "i80386", "x86-16"],
        order: Little,
        addressing: SegmentOffset,
        instruction_alignment: 1,
        codec: Some(Codec::I386),
    },
    Target {
        id: "68000",
        aliases: &["mc68000", "m68000", "m68k"],
        order: Big,
        addressing: Linear32,
        instruction_alignment: 2,
        codec: Some(Codec::M68k),
    },
];

pub fn lookup(name: &str) -> Result<&'static Target, String> {
    let name = name.trim();
    TARGETS
        .iter()
        .find(|t| {
            t.id.eq_ignore_ascii_case(name)
                || t.aliases.iter().any(|a| a.eq_ignore_ascii_case(name))
        })
        .ok_or_else(|| format!("unknown CPU target '{name}', see --list-targets"))
}

pub fn select(name: &str) -> Result<Codec, String> {
    let target = lookup(name)?;
    match target.codec {
        Some(codec) => Ok(codec),
        None => Err(format!(
            "CPU target '{}' is recognized but not implemented",
            target.id
        )),
    }
}

impl Codec {
    pub fn target(self) -> &'static Target {
        TARGETS
            .iter()
            .find(|t| t.codec == Some(self))
            .expect("registered assembly codec")
    }
}

pub fn list() {
    for t in TARGETS {
        let status = if t.codec.is_some() {
            "available"
        } else {
            "not implemented"
        };
        println!(
            "{}\t{}\t{:?}\t{:?} endian\talignment {}",
            t.id, status, t.addressing, t.order, t.instruction_alignment
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_round_trip_without_implicitly_enabling_reserved_processors() {
        let mut names = std::collections::HashSet::new();
        for target in TARGETS {
            for name in std::iter::once(target.id).chain(target.aliases.iter().copied()) {
                assert!(names.insert(name.to_ascii_lowercase()));
                assert_eq!(lookup(&name.to_uppercase()).unwrap(), target);
                match target.codec {
                    Some(codec) => assert_eq!(select(name).unwrap().target(), codec.target()),
                    None => assert!(select(name).unwrap_err().contains("not implemented")),
                }
            }
        }
        assert!(lookup("unknown").is_err());
        assert_ne!(lookup("8080"), lookup("z80"));
        assert_eq!(
            lookup("6809").unwrap().order.swap_if_big([0x34, 0x12]),
            [0x12, 0x34]
        );
        assert_eq!(
            lookup("i8086").unwrap().addressing,
            Addressing::SegmentOffset
        );
        assert_eq!(lookup("mc68000").unwrap().instruction_alignment, 2);
    }
}
