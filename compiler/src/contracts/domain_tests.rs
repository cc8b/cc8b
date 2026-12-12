//! Domain tests check that every original-defined result is included in the
//! abstract facts. They are independent of the narrowing rewrite's decisions.
use super::*;

#[test]
fn interval_leading_zeros_never_exclude_any_word_pattern_below_the_bound() {
    for maximum in [
        0, 1, 2, 3, 7, 15, 16, 31, 63, 127, 128, 255, 256, 511, 32767, 32768, 65535,
    ] {
        let facts = interval(Type::U16, 0, maximum);
        assert!(facts.valid_for(Type::U16));
        assert_eq!(facts.max_bound(), maximum);
        for value in 0..=65535 {
            assert_eq!(
                facts.contains(value),
                value <= maximum,
                "maximum {maximum}, value {value}"
            );
        }
    }
}

#[test]
fn bitwise_transfers_use_interval_bounds_without_assuming_explicit_known_bits() {
    let a = Facts {
        intervals: vec![(0, 31)],
        known_zero: 0,
        known_one: 0,
    };
    let b = Facts {
        intervals: vec![(0, 63)],
        known_zero: 0,
        known_one: 0,
    };
    for (op, bound) in [(BinOp::And, 31), (BinOp::Or, 63), (BinOp::Xor, 63)] {
        let result = binary(op, Type::U16, &a, &b);
        assert_eq!(result.max_bound(), bound);
        for x in 0..=255 {
            for y in 0..=255 {
                if a.contains(x) && b.contains(y) {
                    let value = ir::eval_binary(op, Type::U16, x, y).unwrap();
                    assert!(
                        result.contains(value),
                        "{op:?}: {x},{y} => {value}, {result:?}"
                    );
                }
            }
        }
    }
    let sets = [
        interval(Type::I16, 0xff80, 65535),
        Facts {
            intervals: vec![(0, 255)],
            known_zero: 0x0055,
            known_one: 0x0080,
        },
        Facts {
            intervals: vec![(0, 127)],
            known_zero: 0,
            known_one: 0x0010,
        },
    ];
    for a in &sets {
        for b in &sets {
            let xs: Vec<_> = (0..=65535).filter(|v| a.contains(*v)).collect();
            let ys: Vec<_> = (0..=65535).filter(|v| b.contains(*v)).collect();
            for op in [BinOp::And, BinOp::Or, BinOp::Xor] {
                let facts = binary(op, Type::I16, a, b);
                for &x in &xs {
                    for &y in &ys {
                        assert!(
                            facts.contains(ir::eval_binary(op, Type::I16, x, y).unwrap()),
                            "{op:?} {x},{y}: {facts:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn subtraction_narrows_only_when_the_pattern_difference_cannot_borrow() {
    for (ty, a, b, expected) in [
        (
            Type::U16,
            interval(Type::U16, 100, 200),
            interval(Type::U16, 0, 99),
            Some((1, 200)),
        ),
        (
            Type::I16,
            interval(Type::I16, 65520, 65535),
            interval(Type::I16, 65504, 65519),
            Some((1, 31)),
        ),
        (
            Type::U16,
            interval(Type::U16, 0, 255),
            interval(Type::U16, 0, 255),
            None,
        ),
        (
            Type::I16,
            interval(Type::I16, 0, 15),
            Facts::singleton(1, Type::I16),
            None,
        ),
        (
            Type::I16,
            interval(Type::I16, 32768, 32783),
            interval(Type::I16, 1, 15),
            Some((32753, 32782)),
        ),
    ] {
        let facts = binary(BinOp::Sub, ty, &a, &b);
        if let Some((lo, hi)) = expected {
            assert_eq!((facts.min_bound(), facts.max_bound()), (lo, hi));
        } else {
            assert_eq!(facts.max_bound(), 65535);
        }
        let xs: Vec<_> = (0..=65535).filter(|v| a.contains(*v)).collect();
        let ys: Vec<_> = (0..=65535).filter(|v| b.contains(*v)).collect();
        let mut defined = 0;
        for x in xs {
            for &y in &ys {
                if let Ok(result) = ir::eval_binary(BinOp::Sub, ty, x, y) {
                    defined += 1;
                    assert!(facts.contains(result), "{ty:?} {x}-{y}={result}, {facts:?}");
                }
            }
        }
        assert!(defined > 0);
    }
    let empty = Facts {
        intervals: vec![],
        ..Facts::full(Type::U16)
    };
    assert!(
        binary(BinOp::Sub, Type::U16, &empty, &Facts::full(Type::U16))
            .intervals
            .is_empty()
    );
    let impossible = Facts {
        intervals: vec![(0, 15)],
        known_zero: 0,
        known_one: 256,
    };
    assert!(
        binary(BinOp::Sub, Type::U16, &Facts::full(Type::U16), &impossible)
            .intervals
            .is_empty()
    );
}

#[test]
fn variable_left_shift_bounds_cover_every_defined_input_and_keep_wrap_barriers() {
    for (ty, lo, hi, count_lo, count_hi, maximum) in [
        (Type::U8, 0, 1, 0, 7, 128),
        (Type::U8, 0, 2, 0, 7, 255), // Possible byte wrap: no tightened bound.
        (Type::U8, 0, 255, 0, 0, 255),
        (Type::U8, 0, 1, 0, 8, 255), // Includes an undefined width-sized count.
        (Type::U16, 0, 1, 0, 7, 128),
        (Type::U16, 0, 2, 0, 7, 256), // Must not claim a byte-sized result.
        (Type::U16, 0, 1, 0, 8, 256),
        (Type::U16, 0, 1, 0, 15, 32768),
        (Type::U16, 0, 255, 1, 8, 65280),
        (Type::U16, 0, 256, 0, 8, 65535), // Possible word wrap.
        (Type::U16, 0, 65535, 0, 1, 65535),
        (Type::U16, 0, 1, 0, 16, 65535),
        (Type::I16, 0, 1, 0, 7, 128),
        (Type::I16, 0, 255, 0, 7, 32640),
        (Type::I16, 0, 32767, 0, 1, 65534),
        (Type::I16, 32768, 65535, 0, 7, 65535),
    ] {
        let a = interval(ty, lo, hi);
        let b = interval(ty, count_lo, count_hi);
        let facts = binary(BinOp::Shl, ty, &a, &b);
        assert_eq!(facts.max_bound(), maximum, "{ty:?} {a:?} << {b:?}");
        assert!(facts.valid_for(ty));
        for x in lo..=hi {
            for count in count_lo..=count_hi {
                if let Ok(value) = ir::eval_binary(BinOp::Shl, ty, x, count) {
                    assert!(
                        facts.contains(value),
                        "{ty:?}: {x} << {count} = {value}, {facts:?}"
                    );
                }
            }
        }
    }
    // An interval containing signed negative counts must not use its signed
    // numeric maximum as a shift bound. Count patterns remain unsigned facts.
    let negative_counts = Facts {
        intervals: vec![(0, 7), (65535, 65535)],
        ..Facts::full(Type::I16)
    };
    assert_eq!(
        binary(
            BinOp::Shl,
            Type::I16,
            &interval(Type::I16, 0, 1),
            &negative_counts,
        )
        .max_bound(),
        65535
    );
}

fn return_facts(source: &str) -> (Program, Facts) {
    let program = crate::parser::parse(source).unwrap();
    let function = program.functions.iter().find(|f| f.name == "f").unwrap();
    let body = function.cfg.as_ref().unwrap();
    let facts = value_facts(body, &program.arrays);
    let returns: Vec<_> = body
        .blocks
        .iter()
        .filter_map(|b| match b.terminator {
            Terminator::Return(value) => Some(value),
            _ => None,
        })
        .collect();
    assert_eq!(returns.len(), 1);
    let fact = facts[returns[0]].clone();
    (program, fact)
}

#[test]
fn shared_facts_bound_arithmetic_after_contract_snapshots() {
    for (expression, bound) in [
        ("x*3u", 45),
        ("x+y", 46),
        ("x|y", 31),
        ("x^y", 31),
        ("15u-x", 15),
        ("x&y", 15),
    ] {
        let source=format!("#include <stdint.h>\nuint16_t f(uint16_t x,uint16_t y){{/*@ assume(x<16u && y<32u); @*/return {expression};}}");
        let (program, facts) = return_facts(&source);
        assert_eq!(facts.max_bound(), bound, "{expression}: {facts:?}");
        for x in 0..16 {
            for y in 0..32 {
                let value = cfg::execute_program(&program, "f", &[x, y])
                    .unwrap()
                    .return_value;
                assert!(facts.contains(value), "{expression} {x},{y}: {facts:?}");
            }
        }
    }
    for (limit, maximum) in [(2, 128), (3, 256)] {
        let source = format!(
            "#include <stdint.h>\nuint16_t f(uint16_t x,uint16_t n){{
                /*@ assume(x<{limit}u && n<8u); @*/ return x<<n;
            }}"
        );
        let (program, facts) = return_facts(&source);
        assert_eq!(facts.max_bound(), maximum);
        for x in 0..limit {
            for n in 0..8 {
                let value = cfg::execute_program(&program, "f", &[x, n])
                    .unwrap()
                    .return_value;
                assert!(facts.contains(value));
            }
        }
    }
}

#[test]
fn joins_reassignments_mutable_memory_and_negative_patterns_remain_conservative() {
    for (source,cases) in [
        ("uint16_t f(uint16_t x){/*@ assume(x<16u); @*/return x-1u;}",vec![vec![0],vec![1],vec![15]]),
        ("int16_t f(int16_t x){/*@ assume(x>=0 && x<16); @*/return x-1;}",vec![vec![0],vec![15]]),
        ("uint16_t f(uint16_t x){/*@ assume(x<16u); @*/x=1000;return x*3u;}",vec![vec![0],vec![15]]),
        ("uint16_t f(uint16_t x,uint8_t flag){if(flag){/*@ assume(x<16u); @*/}return x*3u;}",vec![vec![0,1],vec![15,1],vec![1000,0],vec![65535,0]]),
        ("uint16_t f(uint16_t x,uint8_t count){/*@ assume(x<16u); @*/while(count){x=x+1u;count--;}return x*3u;}",vec![vec![15,0],vec![15,100],vec![0,255]]),
        ("uint16_t state[1]={1};uint16_t f(uint16_t x){/*@ assume(x<16u); @*/state[0]=x;state[0]=500;return state[0]*3u;}",vec![vec![0],vec![15]]),
    ] {
        let (program,facts)=return_facts(&format!("#include <stdint.h>\n{source}"));
        assert!(facts.max_bound()>255,"unexpected byte bound: {source}: {facts:?}");
        for arguments in cases {
            let value=cfg::execute_program(&program,"f",&arguments).unwrap().return_value;
            assert!(facts.contains(value),"{source} {arguments:?} => {value}, {facts:?}");
        }
    }
}
