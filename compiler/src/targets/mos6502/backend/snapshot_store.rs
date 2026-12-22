//! Keep the first/last bytes in X/A across an adjacent ordinary load and store.
//! Words need no temporary memory; four-byte values keep only their two middle
//! bytes in the original frame slots. Every source byte is read before any
//! destination write, preserving source/destination overlap at any offset.
//! No extra scratch or stack storage is introduced. Volatile accesses retain
//! normal code, as do destinations that could overwrite a staged middle byte.
use super::*;

impl Emitter<'_> {
    pub(super) fn snapshot_store(&mut self, position: usize, uses: &[usize]) -> bool {
        let Inst::Load {
            dst,
            address: source,
            volatile: false,
        } = self.function.instructions[position]
        else {
            return false;
        };
        let width = usize::from(self.ty(dst).size);
        if !matches!(width, 2 | 4) || uses[dst] != 1 || self.frame.known[dst].is_some() {
            return false;
        }
        let Some(Inst::Store {
            address,
            src,
            volatile: false,
        }) = self.function.instructions.get(position + 1)
        else {
            return false;
        };
        if *src != dst {
            return false;
        }
        let Some(output) = self.placement_store(*address, width) else {
            return false;
        };
        // Ordinary locals and the result arena can have physical aliases.
        // Read the retained middle slots only after writing the first/last
        // output bytes, so require the complete destination to be disjoint.
        for byte in 1..width - 1 {
            let Some(staged) = self.placement_byte(&self.slot(dst, byte)) else {
                return false;
            };
            for byte in 0..width {
                let Some(target) = self.placement_byte(&format!("{output}+{byte}")) else {
                    return false;
                };
                if target == staged {
                    return false;
                }
            }
        }
        let (operands, increment) = if let Some((base, index)) = self.absolute_index(source) {
            self.line("ldy", self.byte(index, 0));
            (
                (0..width)
                    .map(|b| {
                        if b == 0 {
                            format!("{base},y")
                        } else {
                            format!("{base}+{b},y")
                        }
                    })
                    .collect::<Vec<_>>(),
                false,
            )
        } else if let Some(base) = self.direct_address(source) {
            (
                (0..width)
                    .map(|b| {
                        if b == 0 {
                            base.clone()
                        } else {
                            Self::direct_byte(&base, b)
                        }
                    })
                    .collect(),
                false,
            )
        } else {
            if self.native_unbounded(source, width as u16) {
                return false;
            }
            let pointer = self.prepare_indirect(source, width as u16, "__eb_src", Some(dst));
            (vec![format!("({pointer}),y"); width], true)
        };
        for (byte, operand) in operands.iter().enumerate() {
            self.line("lda", operand);
            if byte == 0 {
                self.line("tax", "");
            } else if byte + 1 < width {
                self.line("sta", self.slot(dst, byte));
            }
            if increment && byte + 1 < width {
                self.line("iny", "");
            }
        }
        self.line("sta", format!("{output}+{}", width - 1));
        self.line("stx", &output);
        for byte in 1..width - 1 {
            self.line("lda", self.slot(dst, byte));
            self.line("sta", format!("{output}+{byte}"));
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dword_snapshot_refuses_physical_middle_slot_aliases_before_emitting() {
        let program = Program::default();
        let function = Function {
            name: "snapshot_alias".into(),
            params: vec![],
            return_type: None,
            locals: vec![Local {
                name: "output".into(),
                size: 4,
                alignment: 1,
                volatile: false,
            }],
            values: vec![
                ValueType::WORD,
                ValueType {
                    size: 4,
                    signed: false,
                },
                ValueType::WORD,
            ],
            instructions: vec![
                Inst::Load {
                    dst: 1,
                    address: 0,
                    volatile: false,
                },
                Inst::Store {
                    address: 2,
                    src: 1,
                    volatile: false,
                },
            ],
        };
        // Result backing is base+8..+11, retained middle bytes base+9/+10.
        // Include aliases of each endpoint with either retained byte, plus
        // disjoint locals on both sides. Physical identity, not spelling,
        // determines whether a local can safely receive the snapshot.
        for local in 4..=12 {
            let frame = Frame {
                cpu: MosCpu::Nmos6502,
                bounded_accesses: BTreeSet::new(),
                isolated: false,
                outgoing: BTreeMap::new(),
                indirect_bytes: BTreeSet::new(),
                scaled: BTreeMap::new(),
                operand_maxima: vec![],
                base: 16,
                size: 32,
                locals: vec![local],
                result: 28,
                values: vec![Some(0), Some(8), None],
                known: vec![
                    None,
                    None,
                    Some(Known::Address("snapshot_alias__local0".into(), 0)),
                ],
            };
            let mut helpers = BTreeSet::new();
            let mut emitter = Emitter {
                program: &program,
                function: &function,
                frame: &frame,
                text: String::new(),
                serial: 0,
                helpers: &mut helpers,
                pointers: [None, None],
                global_writes: &[],
                global_write: false,
            };
            let overlap = (local..local + 4).contains(&9) || (local..local + 4).contains(&10);
            assert_eq!(
                emitter.snapshot_store(0, &[1, 1, 1]),
                !overlap,
                "local offset{local}"
            );
            if overlap {
                assert!(emitter.text.is_empty(), "fallback must emit nothing");
            }
        }
    }
}
