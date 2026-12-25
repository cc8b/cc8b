//! Exercise the same private helpers with and without a bounded set of callers.
use super::Image;

#[path = "../../../../compiler/tests/support/packed_decimal.rs"]
mod packed_decimal;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn decimal_adjustment_preserves_the_incoming_and_outgoing_carries() {
    // Use the middle byte for every pair, including malformed digits.
    // The low byte supplies either carry. The top byte exposes the
    // outgoing carry independently of the middle result.
    let mut bus = Image::compile("-O1", &["decimal24"]);
    let add = bus.routine("decimal24", 4, 4);
    let mut clocks = 0;
    for left in 0..=255u32 {
        for right in 0..=255u32 {
            for (low_a, low_b) in [(0, 0), (0x99, 1)] {
                let a = (left << 8) | low_a;
                let b = (right << 8) | low_b;
                let expected = packed_decimal::raw_add(3, a, b);
                assert_eq!(add.run(&mut bus, a, b), expected, "{a:#08x} + {b:#08x}");
                clocks += bus.cost.1;
            }
        }
    }
    println!(
        "W65C816 decimal adjustment, {} bytes, {clocks} clocks",
        bus.code.len()
    );
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn packed_decimal_increment_propagates_only_the_low_byte_carry() {
    let source = r#"
        #include <cc8b.h>
        uint16_t advance(uint16_t value, uint16_t other) {
            uint16_t sum = eb_bcd_add16(0x3501u, value);
            return eb_bcd_add16(sum, other);
        }
    "#;
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["advance"], source);
        let advance = image.routine("advance", 2, 2);
        for value in 0..10_000 {
            let other = (value * 17) % 10_000;
            let actual = advance.run(
                &mut image,
                super::pack_decimal(value),
                super::pack_decimal(other),
            );
            assert_eq!(actual, super::pack_decimal((value + 3501 + other) % 10_000));
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn disjoint_record_copies_use_the_full_index_range() {
    for width in [16, 255, 256, 257] {
        let source = format!(
            "typedef struct {{ unsigned char data[{width}]; }} record;\n\
             record input, output; void transfer(void) {{ output = input; }}"
        );
        let mut image = Image::compile_source("-O1", &["transfer"], &source);
        let input = image.symbols["input"];
        let output = image.symbols["output"];
        let expected: Vec<_> = (0..width).map(|i| (i * 43 + 7) as u8).collect();
        image.memory[input..input + width].copy_from_slice(&expected);
        image.trace = output..output + width;
        image.execute(image.symbols["transfer"] as u16, 0, |cpu, bus| {
            cpu.step(bus)
        });
        assert_eq!(image.memory[input..input + width], expected);
        assert_eq!(image.memory[output..output + width], expected);
        assert_eq!(image.accesses.len(), width);
        for (i, access) in image.accesses.iter().enumerate() {
            assert_eq!(*access, ('W', (output + i) as u32, expected[i]));
        }
        if width <= 256 {
            assert!(image.code.len() <= if width == 256 { 12 } else { 14 });
        }
    }
}

const SOURCE: &str = r#"
#include <stdint.h>
#include <cc8b.h>

typedef struct {
    uint16_t count, step;
    uint8_t enabled, tag;
} counter_t;
/* Keep at least 128 bytes of BSS after samples. The callers bound the
 * tag, but the helper sees a byte index into a 128-byte array. */
uint8_t samples[128];
counter_t counters[24];

static void advance(counter_t *p, uint16_t delta) {
    samples[p->tag] = (uint8_t)p->count;
    if (p->enabled) {
        p->step += delta;
        p->count += p->step;
    }
}

static uint16_t read_count(counter_t *p) {
    if (p->enabled) return p->count;
    return p->tag;
}

uint16_t advance_all(uint16_t delta, uint16_t total) {
    uint8_t i;
    for (i = 12u; i < 24u; ++i) {
        counter_t *p = &counters[i];
        if (p->tag >= 128u) continue;
        advance(p, delta);
        total += read_count(p);
    }
    return total;
}

uint16_t advance_one(counter_t *p, uint16_t delta) {
    if (p->tag >= 128u) return 0u;
    advance(p, delta);
    return read_count(p);
}
"#;

fn advance(record: &mut [u8], delta: u16) -> u16 {
    if record[4] == 0 {
        return record[5].into();
    }
    let step = u16::from_le_bytes([record[2], record[3]]).wrapping_add(delta);
    let count = u16::from_le_bytes([record[0], record[1]]).wrapping_add(step);
    record[..2].copy_from_slice(&count.to_le_bytes());
    record[2..4].copy_from_slice(&step.to_le_bytes());
    count
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn bounded_struct_loop_keeps_field_addresses_across_calls() {
    // Only the array loop reaches the private helpers in this image.
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["advance_all"], SOURCE);
        let all = image.routine("advance_all", 2, 2);
        let start = image.symbols["counters"];
        let mut records = [0u8; 24 * 6];
        let mut samples = [0xa5u8; 128];
        let first = image.symbols["samples"];
        assert_eq!(first + samples.len(), start);
        image.memory[first..first + samples.len()].copy_from_slice(&samples);
        for (i, record) in records.chunks_exact_mut(6).enumerate() {
            let n = i as u8;
            record.copy_from_slice(&[0xe8 + n, n, n, 0xff, n & 1, 0x68 + n]);
        }
        // Process only the second half so that even -O0 fits the instruction
        // limit. Skip its first record and use tag 127 on the last one.
        records[12 * 6 + 5] = 128;
        let range = start..start + records.len();
        image.memory[range.clone()].copy_from_slice(&records);
        let mut peak = (0, 0);
        for delta in [1, 0xff, 0x8000, 0xffff] {
            let mut total = 0xfffeu16;
            for record in records.chunks_exact_mut(6).skip(12) {
                if record[5] >= 128 {
                    continue;
                }
                samples[usize::from(record[5])] = record[0];
                total = total.wrapping_add(advance(record, delta));
            }
            assert_eq!(all.run(&mut image, delta.into(), 0xfffe), u32::from(total));
            assert_eq!(image.memory[range.clone()], records, "{opt} {delta:#x}");
            assert_eq!(image.memory[first..first + samples.len()], samples);
            assert!(image.accesses.is_empty());
            peak.0 = peak.0.max(image.cost.0);
            peak.1 = peak.1.max(image.cost.1);
        }
        println!(
            "{opt} bounded struct loop (bytes, peak instructions, peak clocks) {:?}",
            (image.code.len(), peak.0, peak.1)
        );
        if opt == "-O1" {
            // Rebuilding the pointer for each field used 409 bytes and
            // 5,445 clocks. Require a win without prescribing opcodes.
            assert!(image.code.len() < 409 && peak.1 < 5445);
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn mixed_callers_wrap_struct_fields_in_bank_zero() {
    // The second caller can supply any near address. Sweep the boundary
    // through both words and the trailing bytes. Image rejects bank-one I/O.
    for opt in ["-O0", "-O1"] {
        let mut image = Image::compile_source(opt, &["advance_one", "advance_all"], SOURCE);
        let one = image.routine("advance_one", 2, 2);
        for base in 0xfffau16..=0xffff {
            let address = |i: usize| usize::from(base.wrapping_add(i as u16));
            for enabled in [0, 1] {
                let mut record = [0xff, 0xfe, 0xf1, 0x3c, enabled, 0x75];
                for (i, &byte) in record.iter().enumerate() {
                    image.memory[address(i)] = byte;
                }
                let sample = image.symbols["samples"] + 0x75;
                image.memory[sample] = 0;
                let result = advance(&mut record, 0x321);
                assert_eq!(one.run(&mut image, base.into(), 0x321), u32::from(result));
                assert_eq!(image.memory[sample], 0xff);
                let actual = std::array::from_fn(|i| image.memory[address(i)]);
                assert_eq!(record, actual, "{opt} {base:#x} enabled={enabled}");
            }
        }
    }
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn indirect_store_uses_the_same_index_across_a_preserving_call() {
    // The two pointers must both use offset zero. The emulator enters
    // with Y=$aa, so losing LDY before the first read redirects the write.
    let source = r#"
        #include <stdint.h>
        volatile uint8_t port;
        static void update_port(void) {
            uint8_t x = port;
            if (x < 4u) port = (uint8_t)(x ^ 0x81u);
            else if (x == 7u) port = 19u;
            else port = x + 1u;
        }
        void copy_flag(const uint8_t *src, uint8_t *dst) {
            if (*src) {
                update_port();
                *dst = 7u;
            }
        }
    "#;
    for opt in ["-O0", "-O1"] {
        let mut bus = Image::compile_source(opt, &["copy_flag"], source);
        let copy = bus.routine("copy_flag", 2, 0);
        let port = bus.symbols["port"];
        for (value, updated) in [(1, 0x80), (7, 19), (0xff, 0)] {
            for enabled in [0, 1] {
                bus.memory[port] = value;
                bus.memory[0xb000] = enabled;
                bus.memory[0xb100..0xb200].fill(0xcc);
                copy.run(&mut bus, 0xb000, 0xb100);
                assert_eq!(bus.memory[port], if enabled == 0 { value } else { updated });
                assert_eq!(bus.memory[0xb100], if enabled == 0 { 0xcc } else { 7 });
                assert!(bus.memory[0xb101..0xb200].iter().all(|&b| b == 0xcc));
            }
        }
    }
}

#[path = "../../../../compiler/tests/support/record_scan.rs"]
mod record_scan;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn counted_record_scan_preserves_skips_reads_and_exit_index() {
    for (stride, source) in record_scan::cases() {
        let mut image = Image::compile_source("-O1", &["scan"], &source);
        let scan = image.routine("scan", 1, 2);
        let start = image.symbols["rows"];
        image.trace = start..start + stride * 16;
        let clocks = record_scan::exercise(stride, |rows, stop, seed, expected, reads| {
            image.memory[image.trace.clone()].copy_from_slice(rows);
            assert_eq!(
                scan.run(&mut image, stop.into(), seed.into()),
                u32::from(expected)
            );
            assert_eq!(image.accesses.len(), reads.len());
            for (&access, &offset) in image.accesses.iter().zip(reads) {
                assert_eq!(access, ('R', (start + offset) as u32, rows[offset]));
            }
            image.cost.1
        });
        // Independent multiplies took 109 bytes and 3,742 clocks per complete scan.
        assert!(image.code.len() <= 102 && clocks <= 1_250 * 65_536);
        println!(
            "W65C816 record scan, stride {stride}, {} bytes, {clocks} clocks",
            image.code.len()
        );
    }
}

#[path = "../../../../compiler/tests/support/record_fields.rs"]
mod record_fields;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn scaled_subscript_can_serve_two_updates_without_reordering_memory() {
    let mut image = Image::compile_source("-O1", &["bench"], record_fields::SOURCE);
    let start = image.symbols["rows"];
    image.trace = start..start + record_fields::BYTES;
    let clocks = record_fields::exercise(|i, rows, expected, offsets| {
        image.memory[image.trace.clone()].copy_from_slice(rows);
        image.memory[image.symbols["bench__arg0"]] = i;
        image.execute(image.symbols["bench"] as u16, i, |cpu, bus| cpu.step(bus));
        assert_eq!(&image.memory[image.trace.clone()], expected);
        assert_eq!(image.accesses.len(), offsets.len());
        for (n, (&access, &offset)) in image.accesses.iter().zip(offsets).enumerate() {
            let address = (start + offset) as u32;
            let expected = if n % 3 == 2 {
                ('W', address, expected[offset])
            } else {
                ('R', address, rows[offset])
            };
            assert_eq!(access, expected);
        }
        image.cost.1
    });
    assert!(image.code.len() <= 60 && clocks <= 92 * 256);
    println!(
        "W65C816 record fields: {} bytes, {clocks} clocks",
        image.code.len()
    );
}

#[path = "../../../../compiler/tests/support/byte_distance.rs"]
mod byte_distance;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn unsigned_distance_uses_one_subtraction_for_both_orders() {
    let mut image = Image::compile_source("-O1", &byte_distance::NAMES, byte_distance::SOURCE);
    for name in byte_distance::NAMES {
        let routine = image.routine(name, 1, 1);
        byte_distance::exercise(name, |a, b| routine.run(&mut image, a, b));
    }
    assert!(image.code.len() <= 52, "{} bytes", image.code.len());
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn clamped_differences_preserve_equality_and_borrow() {
    let mut image = Image::compile_source("-O1", &byte_distance::CLAMPED, byte_distance::SOURCE);
    let mut clocks = 0;
    for name in byte_distance::CLAMPED {
        let routine = image.routine(name, 1, 1);
        byte_distance::exercise(name, |a, b| {
            let result = routine.run(&mut image, a, b);
            clocks += image.cost.1;
            result
        });
    }
    println!(
        "W65C816 clamped, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 55 && clocks <= 5_800_000);
}

#[path = "../../../../compiler/tests/support/parallel_search.rs"]
mod parallel_search;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn parallel_arrays_retry_duplicate_keys_without_extra_reads() {
    let mut image = Image::compile_source("-O1", &["run"], parallel_search::SOURCE);
    let rows = parallel_search::data();
    let start = image.symbols["data"];
    let result = image.symbols["result"];
    image.trace = start..start + rows.len();
    image.memory[image.trace.clone()].copy_from_slice(&rows);
    let (clocks, peak) = parallel_search::exercise(|key, value, expected, reads| {
        image.memory[image.symbols["run__arg0"]] = key;
        image.memory[image.symbols["run__arg1"]] = value;
        image.execute(image.symbols["run"] as u16, key ^ value, |cpu, bus| {
            cpu.step(bus)
        });
        assert_eq!(image.memory[result], expected);
        assert_eq!(image.accesses.len(), reads.len());
        for (&access, &offset) in image.accesses.iter().zip(reads) {
            assert_eq!(access, ('R', (start + offset) as u32, rows[offset]));
        }
        image.cost.1
    });
    // Before index promotion the rotated scan took 59 bytes, over
    // 37 million clocks for the sweep, and up to 613 for a single search.
    assert!(image.code.len() <= 52 && clocks <= 32_000_000 && peak <= 525);
    println!(
        "W65C816 parallel search: {} bytes, {clocks} clocks, peak {peak}",
        image.code.len()
    );
}

#[path = "../../../../compiler/tests/support/scaled_index.rs"]
mod scaled_index;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn scaled_index_keeps_the_ninth_bit_without_losing_an_earlier_carry() {
    let names = scaled_index::CASES.map(|case| case.0);
    let mut image = Image::compile_source("-O1", &names, scaled_index::SOURCE);
    for case in scaled_index::CASES {
        let routine = image.routine(case.0, 1, 2);
        scaled_index::exercise(case, |i, base| routine.run(&mut image, i, base));
    }
}

#[path = "../../../../compiler/tests/support/buffer_cursor.rs"]
mod buffer_cursor;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn buffer_cursor_recovers_each_offset_byte_after_relocation() {
    for (padding, roots) in buffer_cursor::LAYOUTS {
        let mut image = Image::compile_source("-O1", roots, buffer_cursor::SOURCE);
        let base = image.symbols["buffer"];
        assert_eq!(base & 255, usize::from(padding));
        image.trace = base..base + 1024;
        let arg = image.symbols["cursor_run__arg0"];
        let clocks = buffer_cursor::exercise(|start, value, writes| {
            image.memory[arg..arg + 2].copy_from_slice(&start.to_le_bytes());
            image.memory[image.symbols["cursor_run__arg1"]] = buffer_cursor::COUNT;
            image.memory[image.symbols["cursor_run__arg2"]] = value;
            image.execute(image.symbols["cursor_run"] as u16, value, |cpu, bus| {
                cpu.step(bus)
            });
            assert_eq!(image.accesses.len(), writes.len());
            for (&access, &(offset, value)) in image.accesses.iter().zip(writes) {
                assert_eq!(access, ('W', base as u32 + u32::from(offset), value));
            }
            image.cost.1
        });
        assert!(image.code.len() <= 90 && clocks < 3_110_000);
        println!(
            "W65C816 buffer at {base:#x}, {} bytes, {clocks} clocks",
            image.code.len()
        );
    }
}

fn check_indirect_call(
    image: &mut Image,
    entry: &str,
    object: &str,
    argument: u8,
    data: &[u8],
    expected: &[(char, u16, u8)],
    result: u8,
) -> u64 {
    let base = image.symbols[object];
    image.trace = base..base + data.len();
    image.memory[image.trace.clone()].copy_from_slice(data);
    image.memory[image.symbols[&format!("{entry}__arg0")]] = argument;
    image.execute(image.symbols[entry] as u16, argument, |cpu, bus| {
        cpu.step(bus)
    });
    assert_eq!(
        image.memory[image.symbols[&format!("{entry}__result")]],
        result
    );
    let accesses = image
        .accesses
        .iter()
        .map(|&(kind, addr, value)| (kind, addr as u16 - base as u16, value));
    assert_eq!(
        accesses.collect::<Vec<_>>(),
        expected,
        "{entry}({argument})"
    );
    image.cost.1
}

#[path = "../../../../compiler/tests/support/task_selection.rs"]
mod task_selection;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn task_selection_preserves_record_reads_and_early_returns() {
    let mut image = Image::compile_source("-O1", &["run"], task_selection::SOURCE);
    image.memory[image.symbols["request"]] = 2;
    let (clocks, peak) = task_selection::exercise(|tasks, reads, result| {
        check_indirect_call(&mut image, "run", "tasks", 1, tasks, reads, result)
    });
    println!(
        "W65C816 task selector, {} bytes, {clocks} clocks, peak {peak}",
        image.code.len()
    );
    assert!(image.code.len() <= 140 && clocks <= 66_000_000 && peak <= 1_900);
}

#[path = "../../../../compiler/tests/support/band_scan.rs"]
mod band_scan;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn guarded_search_and_count_preserve_ordered_indirect_reads() {
    let mut image = Image::compile_source("-O1", &["find", "count"], band_scan::SOURCE);
    let cycles = band_scan::exercise(|case| {
        image.memory[image.symbols["level"]] = case.level;
        image.memory[image.symbols["tolerance"]] = case.tolerance;
        check_indirect_call(
            &mut image,
            case.entry,
            "bands",
            case.sample,
            case.bands,
            case.reads,
            case.result,
        )
    });
    println!("W65C816 bands {} bytes {cycles:?}", image.code.len());
    assert!(image.code.len() <= 159 && cycles[0] <= 1_940_000 && cycles[1] <= 4_420_000);
}

#[path = "../../../../compiler/tests/support/counter_scan.rs"]
mod counter_scan;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn counted_scan_preserves_wrapped_offsets_and_early_call_arguments() {
    let mut image = Image::compile_source("-O1", &["scan", "first"], counter_scan::SOURCE);
    let cycles = counter_scan::exercise(|entry, tag, data, reads, result| {
        check_indirect_call(&mut image, entry, "rows", tag, data, reads, result)
    });
    println!(
        "W65C816 counter scan, {} bytes, {cycles:?} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 204 && cycles[0] <= 415_000 && cycles[1] <= 174_000);
}

#[path = "../../../../compiler/tests/support/branch_calls.rs"]
mod branch_calls;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn branch_calls_preserve_nested_argument_snapshots() {
    let mut image = Image::compile_source("-O1", &["process"], branch_calls::SOURCE);
    let clocks = branch_calls::exercise(|i, data, accesses, expected| {
        check_indirect_call(
            &mut image, "process", "samples", i, data, accesses, expected,
        )
    });
    println!(
        "W65C816 nested helpers, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 52 && clocks <= 17_000);
}

#[path = "../../../../compiler/tests/support/scaled_access.rs"]
mod scaled_access;

#[path = "../../../../compiler/tests/support/byte_predicates.rs"]
mod byte_predicates;

#[path = "../../../../compiler/tests/support/hot_leaf.rs"]
mod hot_leaf;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn hot_leaf_keeps_volatile_arguments_and_live_results() {
    let mut image = Image::compile_source("-O1", &["mix"], hot_leaf::SOURCE);
    let clocks = hot_leaf::exercise(|key, data, accesses, result| {
        check_indirect_call(&mut image, "mix", "samples", key, data, accesses, result)
    });
    println!(
        "W65C816 hot leaf, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 33 && clocks <= 50_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn byte_predicates_use_the_bound_at_each_comparison() {
    let mut image = Image::compile_source("-O1", &["classify"], byte_predicates::SOURCE);
    let clocks = byte_predicates::exercise(|raw, data, accesses, result| {
        check_indirect_call(
            &mut image, "classify", "samples", raw, data, accesses, result,
        )
    });
    println!(
        "W65C816 predicates, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 153 && clocks <= 225_000);
}

#[path = "../../../../compiler/tests/support/tally.rs"]
mod tally;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn descending_scan_preserves_calls_skips_and_early_returns() {
    let mut image = Image::compile_source("-O1", &tally::ENTRIES, tally::SOURCE);
    let clocks = tally::exercise(|key, data, accesses, result| {
        check_indirect_call(&mut image, "tally", "samples", key, data, accesses, result)
    });
    println!("W65C816 tally, {} bytes, {clocks} clocks", image.code.len());
    assert!(image.code.len() <= 69 && clocks <= 1_260_000);
}

#[path = "../../../../compiler/tests/support/page_index.rs"]
mod page_index;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn page_indices_preserve_carries_and_order_at_every_low_byte() {
    let mut image = Image::compile_source("-O1", &["move_byte"], page_index::SOURCE);
    let clocks = page_index::exercise(|key, data, accesses, result| {
        check_indirect_call(
            &mut image,
            "move_byte",
            "buffer",
            key,
            data,
            accesses,
            result,
        )
    });
    println!(
        "W65C816 page_index, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 54 && clocks <= 22_100);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn relocated_byte_results_keep_page_carries_and_the_original_sample() {
    let mut image = Image::compile_source("-O1", &["transform"], page_index::SOURCE);
    let clocks = page_index::arithmetic(|key, data, accesses, result| {
        check_indirect_call(
            &mut image,
            "transform",
            "buffer",
            key,
            data,
            accesses,
            result,
        )
    });
    println!(
        "W65C816 page arithmetic, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 166 && clocks <= 68_000);
}

#[path = "../../../../compiler/tests/support/planes.rs"]
mod planes;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn shared_plane_indices_preserve_order_and_conditional_increments() {
    let mut image = Image::compile_source("-O1", &["adjust"], planes::SOURCE);
    let clocks = planes::exercise(|amount, data, accesses, result| {
        check_indirect_call(
            &mut image, "adjust", "samples", amount, data, accesses, result,
        )
    });
    println!(
        "W65C816 planes, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 37 && clocks <= 688_000);
}

#[path = "../../../../compiler/tests/support/quantize.rs"]
mod quantize;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn conditional_destination_retains_bounded_index_across_the_join() {
    let mut image = Image::compile_source("-O1", &["quantize"], quantize::SOURCE);
    let clocks = quantize::exercise(|pivot, data, accesses, result| {
        check_indirect_call(
            &mut image, "quantize", "samples", pivot, data, accesses, result,
        )
    });
    println!(
        "W65C816 quantize, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 42 && clocks <= 660_000);
}

#[path = "../../../../compiler/tests/support/strided_lookup.rs"]
mod strided_lookup;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn strided_lookup_preserves_each_record_access_and_the_exit_value() {
    let mut image = Image::compile_source("-O1", &["lookup"], strided_lookup::SOURCE);
    let clocks = strided_lookup::exercise(|key, data, accesses, result| {
        check_indirect_call(&mut image, "lookup", "records", key, data, accesses, result)
    });
    println!(
        "W65C816 strided lookup, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 35 && clocks <= 285_000);
}

#[path = "../../../../compiler/tests/support/rounding.rs"]
mod rounding;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn rounded_shifts_preserve_ninth_bits_signedness_and_volatile_accesses() {
    let mut image = Image::compile_source("-O1", &["rounding"], rounding::SOURCE);
    let clocks = rounding::exercise(|x, data, accesses, result| {
        check_indirect_call(&mut image, "rounding", "samples", x, data, accesses, result)
    });
    println!(
        "W65C816 rounding, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 242 && clocks <= 100_000);
}

#[path = "../../../../compiler/tests/support/masks.rs"]
mod masks;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn word_masks_retain_unsigned_and_signed_high_bytes() {
    let mut image = Image::compile_source("-O1", &["masks"], masks::SOURCE);
    let clocks = masks::exercise(|x, data, accesses, result| {
        check_indirect_call(&mut image, "masks", "samples", x, data, accesses, result)
    });
    println!("W65C816 masks, {} bytes, {clocks} clocks", image.code.len());
    assert!(image.code.len() <= 115 && clocks <= 52_000);
}

#[path = "../../../../compiler/tests/support/limits.rs"]
mod limits;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn selected_limits_keep_private_bounds_and_ordered_writes() {
    let mut image = Image::compile_source("-O1", &["classify"], limits::SOURCE);
    let clocks = limits::exercise(|key, data, accesses, result| {
        check_indirect_call(
            &mut image, "classify", "samples", key, data, accesses, result,
        )
    });
    println!(
        "W65C816 limits, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 91 && clocks <= 5_800_000);
}

#[path = "../../../../compiler/tests/support/row_walk.rs"]
mod row_walk;

#[test]
#[ignore = "requires a cc8b executable with the 65816 target"]
fn nested_row_walk_keeps_each_access_and_early_exit_across_pages() {
    let mut image = Image::compile_source("-O1", &["transform"], row_walk::SOURCE);
    let clocks = row_walk::exercise(|stop, data, accesses, expected| {
        check_indirect_call(
            &mut image,
            "transform",
            "samples",
            stop,
            data,
            accesses,
            expected,
        )
    });
    println!(
        "W65C816 row walk, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 57 && clocks <= 68_000);
}

#[path = "../../../../compiler/tests/support/bit_updates.rs"]
mod bit_updates;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn bit_updates_preserve_sample_order_and_carry_across_bytes() {
    let mut image = Image::compile_source("-O1", &bit_updates::ROOTS, bit_updates::SOURCE);
    let clocks = bit_updates::compare_bits(|name, i, data, accesses, expected| {
        check_indirect_call(&mut image, name, "samples", i, data, accesses, expected)
    });
    let addresses = bit_updates::VARIABLES.map(|name| image.symbols[name]);
    bit_updates::shifts(|name, x| {
        bit_updates::seed(&mut image.memory, addresses, x);
        image.execute(image.symbols[name] as u16, 0, |cpu, bus| cpu.step(bus));
        bit_updates::result(&image.memory, addresses)
    });
    println!(
        "W65C816 bit updates, {} bytes, {clocks} pack clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 113 && clocks <= 475_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn guarded_bytes_keep_every_input_and_test_read() {
    let mut image = Image::compile_source("-O1", &["distance", "toggle"], scaled_access::SOURCE);
    let clocks = scaled_access::guarded(|entry, i, data, accesses, expected| {
        check_indirect_call(&mut image, entry, "rows", i, data, accesses, expected)
    });
    println!(
        "W65C816 guarded bytes, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 35 && clocks <= 29_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn computed_row_base_survives_indexed_loads_and_stores() {
    let mut image = Image::compile_source("-O1", &["insert_row", "keep"], scaled_access::SOURCE);
    assert_eq!(image.symbols["rows"] & 255, 253);
    let clocks = scaled_access::insert_row(|i, data, accesses, expected| {
        check_indirect_call(
            &mut image,
            "insert_row",
            "rows",
            i,
            data,
            accesses,
            expected,
        )
    });
    println!(
        "W65C816 computed row, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 70 && clocks <= 200_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn invariant_index_reuses_the_key_and_keeps_early_exits() {
    let mut image = Image::compile_source("-O1", &["match_row", "keep"], scaled_access::SOURCE);
    let clocks = scaled_access::match_row(
        scaled_access::Search::Cached,
        |i, data, accesses, expected| {
            check_indirect_call(&mut image, "match_row", "rows", i, data, accesses, expected)
        },
    );
    println!(
        "W65C816 invariant index, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 34 && clocks <= 340_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn volatile_search_reads_each_candidate_and_key_in_order() {
    let mut image = Image::compile_source(
        "-O1",
        &["match_row", "last_match", "keep"],
        scaled_access::OBSERVED_SEARCH,
    );
    scaled_access::observed_searches(|name, i, data, reads, expected| {
        check_indirect_call(&mut image, name, "rows", i, data, reads, expected)
    });
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn countdown_at_sign_boundary_visits_each_byte_and_exits_with_zero() {
    let mut image = Image::compile_source("-O1", &["cap_rows", "keep"], scaled_access::SOURCE);
    let clocks = scaled_access::cap_rows(|i, data, accesses, expected| {
        check_indirect_call(&mut image, "cap_rows", "rows", i, data, accesses, expected)
    });
    println!(
        "W65C816 countdown, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 32 && clocks <= 26_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn volatile_latch_preserves_loop_bounds_and_read_order() {
    let mut image = Image::compile_source("-O1", &["capture", "keep"], scaled_access::SOURCE);
    assert_eq!(image.symbols["rows"] & 255, 253);
    let clocks = scaled_access::capture(|i, data, accesses, expected| {
        check_indirect_call(&mut image, "capture", "rows", i, data, accesses, expected)
    });
    println!("W65C816 latch, {} bytes, {clocks} clocks", image.code.len());
    assert!(image.code.len() <= 36 && clocks <= 69_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn competing_indices_preserve_every_iteration_and_exit() {
    let mut image = Image::compile_source("-O1", &["last_match", "keep"], scaled_access::SOURCE);
    assert_eq!(image.symbols["rows"] & 255, 253);
    let clocks =
        scaled_access::last_match(scaled_access::Search::Cached, |i, data, reads, expected| {
            check_indirect_call(&mut image, "last_match", "rows", i, data, reads, expected)
        });
    println!(
        "W65C816 competing indices, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 44 && clocks <= 97_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn indexed_operands_preserve_read_order_and_short_circuit_exits() {
    let mut image = Image::compile_source("-O1", &["mix", "keep"], scaled_access::SOURCE);
    assert_eq!(image.symbols["rows"] & 255, 253);
    let clocks = scaled_access::mix(|i, data, reads, expected| {
        check_indirect_call(&mut image, "mix", "rows", i, data, reads, expected)
    });
    println!(
        "W65C816 indexed operands, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 104 && clocks <= 35_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn constant_index_offsets_preserve_byte_wrap_and_page_carries() {
    let mut image = Image::compile_source("-O1", scaled_access::BIASED, scaled_access::SOURCE);
    assert_eq!(image.symbols["rows"] & 255, 253);
    let clocks = scaled_access::biased(|entry, i, data, accesses, result| {
        check_indirect_call(&mut image, entry, "rows", i, data, accesses, result)
    });
    println!(
        "W65C816 indexed offsets, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 46 && clocks <= 12_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn scaled_field_gaps_preserve_writes_in_both_directions() {
    let mut image = Image::compile_source("-O1", &["gaps", "keep"], scaled_access::SOURCE);
    assert_eq!(image.symbols["rows"] & 255, 253);
    let clocks = scaled_access::gaps(|i, data, expected, old| {
        check_indirect_call(&mut image, "gaps", "rows", i, data, expected, old)
    });
    println!(
        "W65C816 scaled field gaps, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 46 && clocks <= 20_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn scaled_access_preserves_field_order_across_both_pages() {
    for (padding, roots) in scaled_access::LAYOUTS {
        let mut image = Image::compile_source("-O1", roots, scaled_access::SOURCE);
        assert_eq!(image.symbols["rows"] & 255, usize::from(padding));
        let clocks = scaled_access::exercise(|entry, i, data, expected, result| {
            check_indirect_call(&mut image, entry, "rows", i, data, expected, result)
        });
        assert!(image.code.len() <= 110 && clocks < 48_000);
        println!(
            "W65C816 scaled fields, {} bytes, {clocks} clocks",
            image.code.len()
        );
    }
}

#[path = "../../../../compiler/tests/support/argument_loads.rs"]
mod argument_loads;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn bounded_argument_loads_preserve_nested_call_order() {
    let mut image = Image::compile_source("-O1", &["entry"], argument_loads::SOURCE);
    let clocks = argument_loads::exercise(|tag, data, reads, result| {
        check_indirect_call(&mut image, "entry", "rows", tag, data, reads, result)
    });
    println!(
        "W65C816 argument loads, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 124 && clocks <= 35_000);
}

#[path = "../../../../compiler/tests/support/bounded_call.rs"]
mod bounded_call;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn bounded_nested_store_preserves_the_snapshot_and_reloads_its_index() {
    let mut image = Image::compile_source("-O1", &["entry"], bounded_call::SOURCE);
    let clocks = bounded_call::exercise(|x, data, events, result| {
        check_indirect_call(&mut image, "entry", "table", x, data, events, result)
    });
    println!(
        "W65C816 bounded call, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 34 && clocks <= 65 * 65_536);
}

#[path = "../../../../compiler/tests/support/argument_tail.rs"]
mod argument_tail;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn packed_byte_tail_keeps_the_memory_prefix_across_a_nested_call() {
    for (roots, bytes) in [(&["entry"][..], 116), (&["entry", "poll"][..], 121)] {
        let mut image = Image::compile_source("-O1", roots, argument_tail::SOURCE);
        if roots.contains(&"poll") {
            assert_eq!(image.symbols["events"], 0x55);
            assert!((0xe0..0xf0).contains(&image.symbols["entry__arg0"]));
        }
        let clocks = argument_tail::exercise(|tag, data, events, result| {
            check_indirect_call(&mut image, "entry", "trace", tag, data, events, result)
        });
        println!(
            "W65C816 argument tail, {} bytes, {clocks} clocks",
            image.code.len()
        );
        assert!(image.code.len() <= bytes && clocks <= 308 * 65_536);
    }
}

#[path = "../../../../compiler/tests/support/argument_expressions.rs"]
mod argument_expressions;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn computed_arguments_retain_both_bytes_across_page_boundaries() {
    let mut image = Image::compile_source("-O1", &["sample"], argument_expressions::SOURCE);
    let clocks = argument_expressions::exercise(|tag, data, reads, result| {
        check_indirect_call(&mut image, "sample", "rows", tag, data, reads, result)
    });
    println!(
        "W65C816 argument expressions, {} bytes {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 100 && clocks <= 35_000);
}

#[path = "../../../../compiler/tests/support/parameter_copy.rs"]
mod parameter_copy;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn forward_copy_preserves_overlap_and_returns_the_final_index() {
    let mut image = Image::compile_source("-O1", &["move_bytes"], parameter_copy::SOURCE);
    let clocks = parameter_copy::exercise(|start, data, expected| {
        check_indirect_call(
            &mut image,
            "move_bytes",
            "stream",
            start,
            data,
            expected,
            48,
        )
    });
    assert!(image.code.len() <= 47 && clocks < 240_000);
    println!(
        "W65C816 forward copy, {} bytes, {clocks} clocks",
        image.code.len()
    );
}

#[path = "../../../../compiler/tests/support/indirect_index.rs"]
mod indirect_index;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn indirect_index_updates_bytes_and_words_in_bank_zero() {
    let mut image = Image::compile_source("-O1", &["adjust_samples"], indirect_index::SOURCE);
    let clocks = indirect_index::exercise(|shade, data, expected, result| {
        check_indirect_call(
            &mut image,
            "adjust_samples",
            "samples",
            shade,
            data,
            expected,
            result,
        )
    });
    assert!(image.code.len() <= 142 && clocks < 1_000_000);
    println!(
        "W65C816 indirect index, {} bytes, {clocks} clocks",
        image.code.len()
    );
}

#[path = "../../../../compiler/tests/support/byte_extract.rs"]
mod byte_extract;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn shifted_byte_windows_match_every_pair_of_input_bytes() {
    let (source, cases) = byte_extract::fixture();
    let roots = cases.iter().map(|c| c.name.as_str()).collect::<Vec<_>>();
    let mut image = Image::compile_source("-O1", &roots, &source);
    let mut clocks = 0;
    for case in &cases {
        let entry = image.symbols[&case.name].try_into().unwrap();
        let arg = image.symbols[&format!("{}__arg0", case.name)];
        let result = image.symbols[&format!("{}__result", case.name)];
        clocks += case.exercise(|x| {
            image.memory[arg..arg + case.width].copy_from_slice(&x.to_le_bytes()[..case.width]);
            image.execute(entry, (x ^ (x >> 16)) as u8, |cpu, mem| cpu.step(mem));
            (u32::from(image.memory[result]), image.cost.1)
        });
    }
    println!(
        "W65C816 byte windows {} bytes, {clocks} clocks",
        image.code.len()
    );
    // The byte-only selection takes 416 bytes and 56,885,248 clocks.
    // Require an improvement after the cost of REP and SEP.
    assert!(image.code.len() <= 352 && clocks <= 24 * 32 * 65_536);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn shifted_bytes_preserve_all_volatile_reads_full_results_and_sign_bits() {
    let source = include_str!("../../../../compiler/tests/fixtures/byte_extract_guards.c");
    for level in ["-O0", "-O1"] {
        let mut image = Image::compile_source(level, &["sample", "observed", "sign_fill"], source);
        let sample = image.routine("sample", 2, 1);
        let observed = image.routine("observed", 2, 2);
        let sign = image.routine("sign_fill", 2, 1);
        let address = super::WINDOW.start + 254;
        let word = 0x9483_7615u32;
        image.memory[address..address + 4].copy_from_slice(&word.to_le_bytes());
        assert_eq!(
            sample.run(&mut image, address as u32, 0xa5),
            (word >> 11) as u8 as u32 ^ 0xa5
        );
        let expected: Vec<_> = word
            .to_le_bytes()
            .into_iter()
            .enumerate()
            .map(|(i, v)| ('R', (address + i) as u32, v))
            .collect();
        assert_eq!(image.accesses, expected);
        for x in [0, 1, 15, 16, 0x1000, 0x7fff, 0x8000, 0xffff] {
            let y = x ^ 0x1000;
            let full = x >> 4;
            assert_eq!(
                observed.run(&mut image, x, y),
                full + (full & 255) + u32::from(y >= 16)
            );
            assert_eq!(
                sign.run(&mut image, x, y),
                u32::from(((x as i16 >> 11) as u8) ^ y as u8)
            );
        }
    }
}

#[path = "../../../../compiler/tests/support/field_args.rs"]
mod field_args;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn short_circuit_arguments_read_each_required_field_once() {
    let mut image = Image::compile_source("-O1", &["read_packet"], field_args::SOURCE);
    let clocks = field_args::exercise(|index, data, reads, result| {
        check_indirect_call(
            &mut image,
            "read_packet",
            "packets",
            index,
            data,
            reads,
            result,
        )
    });
    println!("65816 short circuit {} bytes {clocks:?}", image.code.len());
    assert!(image.code.len() < 83);
    field_args::check_cost(clocks, [87_046, 63_715, 34_462]);
}

#[path = "../../../../compiler/tests/support/record_arguments.rs"]
mod record_arguments;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn nested_record_arguments_keep_page_carries_and_ordered_accesses() {
    for entry in ["scan", "step"] {
        let mut image = Image::compile_source("-O1", &[entry], record_arguments::SOURCE);
        let clocks = record_arguments::exercise(|mask, data, events, result| {
            check_indirect_call(&mut image, entry, "samples", mask, data, events, result)
        });
        println!(
            "W65C816 record arguments {entry}, {} bytes {clocks} clocks",
            image.code.len()
        );
        assert!(image.code.len() <= 125 && clocks <= 325_000);
    }
}

#[path = "../../../../compiler/tests/support/packed_fields.rs"]
mod packed_fields;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn packed_fields_keep_the_carry_on_overlapping_paths() {
    let mut image = Image::compile_source("-O1", &packed_fields::NAMES, packed_fields::SOURCE);
    for name in packed_fields::NAMES {
        let routine = image.routine(name, 1, 2);
        packed_fields::exercise(name, |a, b| routine.run(&mut image, a, b));
    }
}

#[path = "../../../../compiler/tests/support/condition_join.rs"]
mod condition_join;

#[path = "../../../../compiler/tests/support/step_observer.rs"]
mod step_observer;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn step_observer_uses_updated_flags_without_touching_neighbors() {
    let mut image = Image::compile_source("-O1", &step_observer::ENTRIES, step_observer::SOURCE);
    let base = image.symbols["cells"];
    let port = image.symbols["device"];
    image.trace = port..port + 1;
    step_observer::exercise(|name, before, volatile| {
        image.memory[base..base + 4].copy_from_slice(&[11, before, 22, 33]);
        image.memory[port] = before;
        image.execute(image.symbols[name] as u16, before, |cpu, bus| cpu.step(bus));
        if volatile {
            let address = port as u32;
            assert_eq!(
                image.accesses,
                [
                    ('R', address, before),
                    ('W', address, before.wrapping_sub(1))
                ]
            );
        } else {
            assert!(image.accesses.is_empty());
        }
        (
            image.memory[image.symbols[&format!("{name}__result")]],
            image.memory[base..base + 4].try_into().unwrap(),
            image.memory[port],
        )
    });
    assert!(image.code.len() <= 70);
}

#[path = "../../../../compiler/tests/support/wrap_flags.rs"]
mod wrap_flags;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn unsigned_wrap_flags_match_binary_and_packed_decimal_order() {
    let mut image = Image::compile_source("-O1", &wrap_flags::ENTRIES, wrap_flags::SOURCE);
    let base = image.symbols["result"];
    let clocks = wrap_flags::exercise(|name, width, x, y| {
        image.memory[base..base + 2].copy_from_slice(&wrap_flags::SENTINEL);
        let routine = image.routine(name, width, 1);
        let value = routine.run(&mut image, x, y);
        let result = u16::from_le_bytes(image.memory[base..base + 2].try_into().unwrap());
        (value, result.into(), image.cost.1)
    });
    println!(
        "W65C816 wrap checks, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 372);
}

#[path = "../../../../compiler/tests/support/expand_bits.rs"]
mod expand_bits;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn expand_both_edge_bits_with_exactly_one_write_per_element() {
    let mut image = Image::compile_source("-O1", &["high_first", "low_first"], expand_bits::SOURCE);
    let start = image.symbols["out"];
    image.trace = start..start + 8;
    let clocks = expand_bits::exercise(|name, packed, color, row| {
        image
            .routine(name, 1, 0)
            .run(&mut image, packed.into(), color.into());
        assert_eq!(image.accesses.len(), row.len());
        for (i, &value) in row.iter().enumerate() {
            assert_eq!(image.accesses[i], ('W', (start + i) as u32, value));
        }
        image.cost.1
    });
    println!(
        "W65C816 bit rows, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 38);
}

#[path = "../../../../compiler/tests/support/page_walk.rs"]
mod page_walk;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn word_subscript_keeps_the_access_sequence_across_pages() {
    let mut image = Image::compile_source("-O1", &["find", "fill"], page_walk::SOURCE);
    let clocks = page_walk::exercise(|case| {
        let base = image.symbols[case.object];
        image.trace = base..base + case.data.len();
        image.memory[image.trace.clone()].copy_from_slice(&case.data);
        let routine = image.routine(case.entry, 2, 2);
        let answer = routine.run(&mut image, case.start, case.value);
        assert_eq!(answer, case.answer, "{}({})", case.entry, case.start);
        assert_eq!(image.accesses.len(), case.accesses.len());
        for (&op, (kind, offset, value)) in image.accesses.iter().zip(case.accesses) {
            assert_eq!(op, (kind, base as u32 + offset, value));
        }
        image.cost.1
    });
    println!(
        "W65C816 page walks, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 102 && clocks <= 7_000_000);
}

#[path = "../../../../compiler/tests/support/search_key.rs"]
mod search_key;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn descending_search_reuses_the_key_only_on_the_direct_retry() {
    let mut image = Image::compile_source("-O1", &["lookup"], search_key::SOURCE);
    let lookup = image.routine("lookup", 1, 1);
    let tags = image.symbols["tags"];
    let ranks = image.symbols["ranks"];
    let clocks = search_key::exercise(|keys, values, key, limit| {
        image.memory[tags..tags + keys.len()].copy_from_slice(keys);
        image.memory[ranks..ranks + values.len()].copy_from_slice(values);
        let found = lookup.run(&mut image, key.into(), limit.into());
        (found, image.cost.1)
    });
    println!(
        "W65C816 search, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 27 && clocks <= 1_600_000);
}

#[path = "../../../../compiler/tests/support/loop_fold.rs"]
mod loop_fold;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn infer_repeated_branch_calls_without_profile_hints() {
    let mut image = Image::compile_source("-O1", &["entry"], loop_fold::SOURCE);
    let routine = image.routine("entry", 1, 1);
    let clocks = loop_fold::exercise(|n, x| {
        let result = routine.run(&mut image, n.into(), x.into());
        (result, image.cost.1)
    });
    println!(
        "W65C816 loop calls, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 33 && clocks <= 3_200_000);
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn profiled_loop_calls_preserve_live_values_across_expansion() {
    let mut image = Image::compile_source("-O1", &["entry"], loop_fold::PROFILED);
    let routine = image.routine("entry", 1, 1);
    let clocks = loop_fold::exercise_profiled(|n, x| {
        let result = routine.run(&mut image, n.into(), x.into());
        (result, image.cost.1)
    });
    println!(
        "W65C816 profiled loop, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 66 && clocks < 6_500_000);
}

#[path = "../../../../compiler/tests/support/register_copies.rs"]
mod register_copies;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn merged_bytes_and_shared_indices_survive_all_branch_outcomes() {
    let mut image =
        Image::compile_source("-O1", &register_copies::ENTRIES, register_copies::SOURCE);
    for (name, data) in [
        ("slots", register_copies::slots()),
        ("marks", register_copies::marks()),
    ] {
        let start = image.symbols[name];
        image.memory[start..start + data.len()].copy_from_slice(&data);
    }
    register_copies::exercise(|entry, tag, value| {
        let routine = image.routine(entry, 1, 1);
        routine.run(&mut image, tag.into(), value.into())
    });
    assert!(image.code.len() <= 59, "{} bytes", image.code.len());
}

#[path = "../../../../compiler/tests/support/index_placement.rs"]
mod index_placement;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn direct_page_indexing_keeps_backedges_and_both_arms_of_a_join() {
    let mut image =
        Image::compile_source("-O1", &index_placement::ENTRIES, index_placement::SOURCE);
    let base = image.symbols["cells"];
    assert!(base < 256);
    let clocks = index_placement::exercise(|entry, tag, data, result, expected| {
        image.memory[base..base + data.len()].copy_from_slice(data);
        image.memory[image.symbols[&format!("{entry}__arg0")]] = tag;
        image.execute(image.symbols[entry] as u16, tag, |cpu, bus| cpu.step(bus));
        assert_eq!(
            image.memory[image.symbols[&format!("{entry}__result")]],
            result
        );
        assert_eq!(&image.memory[base..base + data.len()], expected);
        image.cost.1
    });
    println!(
        "W65C816 index placement, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 45);
}

#[path = "../../../../compiler/tests/support/memory_operands.rs"]
mod memory_operands;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn direct_operands_preserve_conditional_reads_and_captured_values() {
    let mut image =
        Image::compile_source("-O1", &memory_operands::ENTRIES, memory_operands::SOURCE);
    let clocks = memory_operands::exercise(|entry, tag, data, events, result| {
        check_indirect_call(&mut image, entry, "inputs", tag, data, events, result)
    });
    println!(
        "W65C816 direct operands, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 76 && clocks <= 145_000);
}

#[path = "../../../../compiler/tests/support/result_flags.rs"]
mod result_flags;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn branches_consume_proven_byte_return_flags() {
    let mut image = Image::compile_source("-O1", &result_flags::ENTRIES, result_flags::SOURCE);
    let clocks = result_flags::exercise(|entry, tag, data, events, result| {
        check_indirect_call(&mut image, entry, "inputs", tag, data, events, result)
    });
    println!(
        "W65C816 result flags, {} bytes, {clocks} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 70);
}

#[path = "../../../../compiler/tests/support/indexed_lookup.rs"]
mod indexed_lookup;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn indexed_load_preserves_each_read_write_and_early_exit() {
    let mut image = Image::compile_source("-O1", &["probe"], indexed_lookup::SOURCE);
    let cycles = indexed_lookup::exercise(|mask, data, expected, result| {
        check_indirect_call(&mut image, "probe", "cells", mask, data, expected, result)
    });
    println!(
        "W65C816 indexed lookup, {} bytes, {cycles} clocks",
        image.code.len()
    );
}

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn repeated_local_tests_preserve_conditional_reads() {
    let mut image = Image::compile_source("-O1", &["accept", "gate"], condition_join::SOURCE);
    let cycles = condition_join::exercise(|entry, tag, data, reads, result| {
        check_indirect_call(&mut image, entry, "inputs", tag, data, reads, result)
    });
    println!(
        "W65C816 local tests, {} bytes, {cycles} clocks",
        image.code.len()
    );
    assert!(image.code.len() <= 56 && cycles <= 94_000);
}

#[path = "../../../../compiler/tests/support/cursor_address.rs"]
mod cursor_address;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn cursor_address_preserves_each_byte_and_the_pointer_snapshot() {
    for level in ["-O0", "-O1"] {
        let mut image =
            Image::compile_source(level, &cursor_address::ENTRIES, cursor_address::SOURCE);
        let ptr = image.symbols["cursor"];
        let base = image.symbols["buffer"] as u16;
        let clocks = cursor_address::exercise(|case| {
            image.memory[ptr..ptr + 2].copy_from_slice(&(base + case.offset).to_le_bytes());
            let cost = check_indirect_call(
                &mut image,
                case.entry,
                "buffer",
                case.argument,
                case.data,
                &[case.access],
                case.result,
            );
            assert_eq!(image.memory[ptr..ptr + 2], (base + case.next).to_le_bytes());
            cost
        });
        println!(
            "W65C816 cursor {level}, {} bytes, {clocks} clocks",
            image.code.len()
        );
        image.memory[ptr..ptr + 2].copy_from_slice(&(ptr as u16).to_le_bytes());
        image.execute(image.symbols["replace"] as u16, 0, |cpu, bus| cpu.step(bus));
        assert_eq!(image.memory[ptr..ptr + 2], [0x7e, 0xa5]);
    }
}

#[path = "../../../../compiler/tests/support/returned_index.rs"]
mod returned_index;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn descending_calls_restore_the_index_on_each_continue() {
    let mut image = Image::compile_source("-O1", &returned_index::ENTRIES, returned_index::SOURCE);
    let base = image.symbols["trace"];
    let clocks = returned_index::exercise(|entry, tag, input, expected, result| {
        image.memory[base..base + input.len()].copy_from_slice(input);
        image.memory[image.symbols[&format!("{entry}__arg0")]] = tag;
        image.execute(image.symbols[entry] as u16, tag, |cpu, bus| cpu.step(bus));
        if let Some(byte) = result {
            assert_eq!(
                image.memory[image.symbols[&format!("{entry}__result")]],
                byte,
                "{entry}({tag})"
            );
        }
        assert_eq!(
            &image.memory[base..base + input.len()],
            expected,
            "{entry}({tag})"
        );
        image.cost.1
    });
    assert!(
        image.code.len() <= 68 && clocks < 640_000,
        "{} bytes, {clocks} clocks",
        image.code.len()
    );
}

#[path = "../../../../compiler/tests/support/compact_scratch.rs"]
mod compact_scratch;

#[test]
#[ignore = "requires cc8b with the 65816 target"]
fn recovered_direct_page_frames_keep_helper_and_array_disjoint() {
    let mut image = Image::compile_with_options(
        "-O1",
        &["tick"],
        compact_scratch::SOURCE,
        &["--auto-zp", "--zp-range", "64..104"],
    );
    let at = |key: &str| image.symbols[key];
    let timers = at("timers")..at("timers") + 16;
    let (entry, arg, result, saved) = (
        at("tick"),
        at("tick__arg0"),
        at("tick__result"),
        at("sample"),
    );
    assert!(image.zp.end <= 104 && image.zp.contains(&arg));
    assert!(image.zp.contains(&result) && image.ram.contains(&saved));
    compact_scratch::exercise(|n, initial| {
        image.memory[timers.clone()].copy_from_slice(initial);
        image.memory[arg] = n;
        image.execute(entry as u16, n, |cpu, bus| cpu.step(bus));
        (
            image.memory[result],
            image.memory[saved],
            image.memory[timers.clone()].try_into().unwrap(),
        )
    });
}
