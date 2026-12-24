//! Compare fully cleaned lowering candidates under one frame and calling convention.
//! The complete dispatch tables are charged to their function, even though the
//! 6502 linker keeps them in RODATA. Only the selected candidate contributes
//! machine edges, helper dependencies and optimization statistics.
use super::*;

#[path = "register_transfers.rs"]
mod transfers;

#[derive(Clone)]
pub(super) struct Candidate {
    pub text: String,
    pub switches: switch::Output,
    pub helpers: BTreeSet<String>,
}

#[derive(Clone, Copy)]
pub(super) enum Variant<'a> {
    Standard {
        tables: bool,
        transfers: &'a crate::c99::byte_loop::Plans<'a>,
    },
    Cursor(&'a crate::c99::cursor::Plan),
}

/// Preserve both listings until the linear body's register placement is
/// known. The final comparison also charges outlining and alignment.
pub(super) fn choose(
    program: &Program,
    f: &Function,
    frame: &Frame,
    writes: &[bool],
    calls: &CallEffects,
    options: EmitOptions,
    transfers: &crate::c99::byte_loop::Plans<'_>,
) -> Result<(Candidate, Option<Candidate>), String> {
    let lower = |layout: &Frame, variant| emit(program, f, layout, writes, calls, options, variant);
    let standard = |tables| lower(frame, Variant::Standard { tables, transfers });
    let first = standard(options.switch_tables)?;
    let (mut best, tables) = if first.switches.tables.is_empty() {
        (first, None)
    } else {
        let linear = standard(false)?;
        // Equality dispatch introduces no arithmetic helpers. An unfamiliar
        // difference is not a size proof.
        let keep = first.helpers == linear.helpers;
        (linear, keep.then_some(first))
    };
    // A cursor trial disables aggregate coalescing and would require
    // snapshots that no longer have storage in this frame.
    if options.register_allocation && frame.copies.is_empty() {
        if let Some((layout, plan)) = cursor::candidate(program, f, frame, writes) {
            if let Ok(trial) = lower(&layout, Variant::Cursor(&plan)) {
                if trial.helpers.is_subset(&best.helpers) && trial.smaller_than(&best) {
                    best = trial;
                }
            }
        }
    }
    Ok((best, tables))
}

#[derive(Default)]
pub(super) struct Cleanup {
    dead: register_dead::Stats,
    constants: register_constants::Stats,
    transfer_bytes: usize,
    transfer_cycles: usize,
}

/// Both the initial allocator and its later call-aware refinement can
/// introduce redundant transfers. After each edit, rebuild the exact CFG
/// with the caller's current ABI and callee summaries before continuing.
pub(super) fn cleanup_registers(
    lines: &mut Vec<String>,
    live: &mut register_liveness::Analysis,
    private: &impl Fn(&str) -> bool,
    mut update: impl FnMut(Vec<String>, &mut register_liveness::Analysis, &mut Vec<String>),
) -> Cleanup {
    let mut stats = Cleanup::default();
    // Deleting a dead result can expose another dead producer. Bound the
    // number of trips even when the input contains a very long chain.
    for _ in 0..4 {
        let dead = register_dead::optimize(lines, live, private);
        if dead.stats.instructions_removed != 0 {
            stats.dead.instructions_removed += dead.stats.instructions_removed;
            stats.dead.bytes_saved += dead.stats.bytes_saved;
            stats.dead.cycles_saved += dead.stats.cycles_saved;
            update(dead.lines, live, lines);
        } else if let Some(folded) = transfers::optimize(lines, live, private) {
            stats.transfer_bytes += folded.bytes;
            stats.transfer_cycles += folded.cycles;
            update(folded.lines, live, lines);
        } else if let Some((next, bytes)) = register_indices::coalesce(lines, live) {
            stats.transfer_bytes += bytes;
            stats.transfer_cycles += 2 * bytes;
            update(next, live, lines);
        } else {
            break;
        }
    }
    // Leave CLC/SEC in place until an entire step has had the chance
    // to become INX or DEC. Then solve carry and registers together.
    let constants = register_constants::optimize(lines, live);
    if constants.stats.bytes_saved != 0 {
        stats.constants = constants.stats;
        update(constants.lines, live, lines);
    }
    stats
}

fn emit(
    program: &Program,
    f: &Function,
    frame: &Frame,
    writes: &[bool],
    calls: &CallEffects,
    options: EmitOptions,
    variant: Variant<'_>,
) -> Result<Candidate, String> {
    let mut out = String::new();
    let mut helpers = BTreeSet::new();
    let mut e = Emitter {
        program,
        calls,
        function: f,
        frame,
        text: String::new(),
        serial: 0,
        helpers: &mut helpers,
        pointers: [None, None],
        global_writes: writes,
        global_write: false,
        // The native 65816 word selector consumes the compact byte loop.
        // Reserve the NMOS expansion allowance only for its speed builds.
        expansion_budget: if frame.speed {
            SPEED_EXPANSION_BYTES
        } else {
            0
        },
    };
    let switches = e.function(options.aggregate_copy, variant)?;
    // Ordinary global accesses need explicit provenance: their symbol
    // alone cannot distinguish an ordinary read from a volatile cast.
    let annotated = register_globals::annotate(&e.text, f);
    let mut text = peephole::optimize(&annotated, f, frame, &switches.edges);
    if options.register_allocation {
        let private = register_flow::eligible_bytes(&peephole::private_bytes(f, frame), f, frame);
        // Every edit can change line indices, register uses and CFG edges.
        // Recompute the same analysis from each newly selected listing.
        let analyze = |lines: &[String]| {
            register_liveness::analyze(
                lines,
                &switches.edges,
                &calls.inputs,
                calls.signatures[&f.name].return_live(),
            )
        };
        let listing = |text: &str| {
            let lines: Vec<_> = text.lines().map(str::to_owned).collect();
            let live = analyze(&lines);
            (lines, live)
        };
        let (mut lines, mut live) = listing(&text);
        // Address identities belong to this frame. Listing edits only change
        // instructions and liveness, never the locations of the symbols.
        let facts = &register_alloc::Facts::new(program, f, frame);
        let private_slot = |arg: &str| match facts.location(arg, false) {
            Some(register_alloc::Location::Frame(byte)) if private.contains(&byte) => Some(byte),
            _ => None,
        };
        if let Some(folded) = super::shift_branch::optimize(&lines, &live, &private_slot, &|op| {
            facts.indirect_frame_pointer(op)
        }) {
            text = peephole::optimize(&folded.join("\n"), f, frame, &switches.edges);
            (lines, live) = listing(&text);
        }
        if let Some(folded) = register_distance::optimize(&lines, &live, &private, facts, f) {
            text = folded.join("\n");
            text.push('\n');
            lines = folded;
            live = analyze(&lines);
        }
        // The page proof uses the original header and conditional high
        // step. Loop rotation moves the test to the latch, so hoist first.
        if let Some(advanced) =
            register_pages::optimize(&lines, &live, &private, &|e| facts.access(e))
        {
            lines = advanced;
            text = lines.join("\n");
            text.push('\n');
            live = analyze(&lines);
        }
        if let Some(rotated) = register_loops::optimize(&lines, &live, &private, facts, f, frame) {
            text = rotated;
            (lines, live) = listing(&text);
        }
        let pointers = pointer_flow::optimize(&lines, &private, &live, facts, f);
        if pointers.stats.stores_removed != 0 {
            let stats = pointers.stats;
            writeln!(out,
                "; pointer-flow {}: {} stores and {} loads removed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.stores_removed, stats.loads_removed,
                stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            text = peephole::optimize(&pointers.lines.join("\n"), f, frame, &switches.edges);
            (lines, live) = listing(&text);
        }
        let promote = |stage,
                       out: &mut String,
                       lines: &[String],
                       live: &register_liveness::Analysis,
                       eligible: &BTreeSet<usize>| {
            if eligible.is_empty() {
                return None;
            }
            let plan = register_promotion::optimize(lines, eligible, live, facts, f);
            let stats = plan.stats;
            if stats.bytes_promoted == 0 {
                return None;
            }
            writeln!(out,
                "; register-{stage} {}: {} bytes in X/Y, {} instructions replaced, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.bytes_promoted, stats.instructions_replaced,
                stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            Some(peephole::optimize(
                &plan.lines.join("\n"),
                f,
                frame,
                &switches.edges,
            ))
        };
        let indices = register_promotion::index_bytes(&live, &private, facts);
        if let Some(promoted) = promote("indices", &mut out, &lines, &live, &indices) {
            text = promoted;
            (lines, live) = listing(&text);
        }
        let ordinary_loads = register_globals::ordinary_loads(f);
        if !indices.is_empty() && ordinary_loads {
            if let Some(cached) = index_reuse::optimize(&lines, &live, facts, &private) {
                text = cached.join("\n");
                text.push('\n');
                lines = cached;
                live = analyze(&lines);
            }
        }
        let forward = |out: &mut String, lines: &[String], live: &register_liveness::Analysis| {
            let retained = register_flow::optimize(lines, &private, live, facts);
            let stats = retained.stats;
            if stats.loads_removed == 0 && stats.stores_removed == 0 {
                return None;
            }
            writeln!(out,
                "; register-flow {}: {} loads and {} stores removed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.loads_removed, stats.stores_removed, stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            Some(peephole::optimize(
                &retained.lines.join("\n"),
                f,
                frame,
                &switches.edges,
            ))
        };
        if let Some(retained) = forward(&mut out, &lines, &live) {
            text = retained;
            (lines, live) = listing(&text);
        }
        // Only reserve a register for a guard if the new CFG actually
        // eliminates private traffic. Do this before assigning whole ranges.
        if let Some(trial) = register_flow::guarded_values(&lines, &private, &live, facts) {
            if let Some(retained) = forward(&mut out, &trial, &analyze(&trial)) {
                text = retained;
                (lines, live) = listing(&text);
            }
        }
        if let Some(pairs) = register_flow::pairs::optimize(&lines, &private, &live, facts) {
            let stats = pairs.stats;
            writeln!(out,
                "; register-pairs {}: {} private slots bypassed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.stores_removed, stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            text = peephole::optimize(&pairs.lines.join("\n"), f, frame, &switches.edges);
            (lines, live) = listing(&text);
        }
        // Orient ALU operands before choosing a register for a scalar. A
        // memory-only use can otherwise prevent promotion of every access.
        let selected = register_select::optimize(&lines, &private, &live, facts);
        if selected.stats.commuted_operations != 0 {
            let stats = selected.stats;
            writeln!(out,
                "; register-selection {}: {} commuted operations, {} loads removed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.commuted_operations, stats.loads_removed,
                stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            text = peephole::optimize(&selected.lines.join("\n"), f, frame, &switches.edges);
            (lines, live) = listing(&text);
        }
        if let Some(promoted) = promote("promotion", &mut out, &lines, &live, &private) {
            text = promoted;
            (lines, live) = listing(&text);
        }
        let allocated = register_alloc::optimize(&lines, &private, &live, facts);
        if allocated.stats.allocated_ranges != 0 {
            let stats = allocated.stats;
            writeln!(out,
                "; register-allocation {}: {} ranges, {} stores removed, {} loads replaced, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.allocated_ranges, stats.stores_removed,
                stats.loads_replaced, stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            text = peephole::optimize(&allocated.lines.join("\n"), f, frame, &switches.edges);
            (lines, live) = listing(&text);
        }
        // Frame symbols may name a local, a temporary, or an ABI alias.
        // Resolve all of them against the same physical exclusion set.
        let private_byte = |arg: &str| facts.private_byte(arg, &private);
        // A transfer folded into STX/STY can leave A intact across a store.
        // Reuse the live listing. Only successful forwarding can expose a
        // second cleanup and neither round generates another layout.
        for round in 0..2 {
            let cleanup =
                cleanup_registers(&mut lines, &mut live, &private_byte, |next, live, lines| {
                    text = peephole::optimize(&next.join("\n"), f, frame, &switches.edges);
                    (*lines, *live) = listing(&text);
                });
            if cleanup.constants.bytes_saved != 0 {
                let stats = cleanup.constants;
                writeln!(out,
                "; register-constants {}: {} loads removed, {} transfers, {} steps, {} carry setups removed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.loads_removed, stats.transfers, stats.steps, stats.carry_setups_removed,
                stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            }
            if cleanup.dead.instructions_removed != 0 {
                writeln!(out,
                "; register-dead {}: {} instructions removed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, cleanup.dead.instructions_removed,
                cleanup.dead.bytes_saved, cleanup.dead.cycles_saved,
            ).unwrap();
            }
            if cleanup.transfer_bytes == 0 {
                break;
            }
            writeln!(out, "; register-transfers {}: {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, cleanup.transfer_bytes, cleanup.transfer_cycles).unwrap();
            if round == 1 {
                break;
            }
            let Some(retained) = forward(&mut out, &lines, &live) else {
                break;
            };
            text = retained;
            (lines, live) = listing(&text);
        }
        if let Some(folded) = register_countdown::optimize(
            &lines,
            &live,
            &private,
            &|e| facts.access(e),
            frame.speed,
            ordinary_loads,
        ) {
            text = folded.join("\n");
            text.push('\n');
            lines = folded;
            live = analyze(&lines);
        }
        let globals = register_globals::optimize(&lines, &live, facts, f);
        if globals.stats.loads_removed != 0 {
            let stats = globals.stats;
            writeln!(out,
                "; register-globals {}: {} loads removed, {} bytes and {} static cycles saved before cleanup/outlining",
                f.name, stats.loads_removed, stats.bytes_saved, stats.cycles_saved,
            ).unwrap();
            text = peephole::optimize(&globals.lines.join("\n"), f, frame, &switches.edges);
        }
    }
    // Only the local pass needs the nonvolatile-access annotations.
    // Call summaries still need the separate bounds proofs below.
    out.push_str(
        &text
            .replace(" ; cc8b:ordinary-global-load", "")
            .replace(" ; cc8b:ordinary-global-store", ""),
    );
    Ok(Candidate {
        text: out,
        switches,
        helpers,
    })
}

impl Candidate {
    /// Keep proved global accesses on the selected body through call
    /// analysis. Strip them from both images before matching instructions
    /// for outlining or relocation.
    pub(super) fn append_to(&self, assembly: &mut String) {
        self.append_text(assembly, &self.text);
    }

    pub(super) fn append_text(&self, assembly: &mut String, text: &str) {
        assembly.push_str(
            &text
                .replace(" ; cc8b:global-store", "")
                .replace(" ; cc8b:global-load", ""),
        );
        assembly.push_str(&self.switches.tables);
    }

    fn smaller_than(&self, other: &Self) -> bool {
        matches!((self.bytes(), other.bytes()), (Some(new), Some(old)) if new < old)
    }

    /// Fail closed if an unfamiliar emitter form cannot be sized. Instruction
    /// sizing follows native address-mode rules; table directives
    /// are counted separately, rather than treated as executable instructions.
    pub fn bytes(&self) -> Option<usize> {
        let mut total = body_bytes(self.text.lines())?;
        for line in self.switches.tables.lines() {
            let code = line.trim();
            if code.is_empty() || code.ends_with(':') || code.starts_with(".segment ") {
                continue;
            }
            total += code.strip_prefix(".byte ")?.split(',').count();
        }
        Some(total)
    }
}

/// Encoded length of an instruction sequence without any data directives.
pub(super) fn body_bytes<'a>(lines: impl Iterator<Item = &'a str>) -> Option<usize> {
    let mut total = 0;
    for line in lines {
        let code = line.split(';').next()?.trim();
        if !code.is_empty() && !code.ends_with(':') {
            total += instruction_bytes(code)?;
        }
    }
    Some(total)
}

/// Size the native addressing mode, including ca65's zero-page selection.
/// Absolute,Y accumulator operations have no zero-page encoding; only LDX/STX
/// can use zero-page,Y. Counting those as two bytes would bias the table trial.
pub(in crate::targets) fn instruction_bytes(code: &str) -> Option<usize> {
    instruction_bytes_in(code, &BTreeSet::new())
}

pub(super) fn instruction_bytes_in(code: &str, direct: &BTreeSet<String>) -> Option<usize> {
    let (op, operand) = code
        .split_once(char::is_whitespace)
        .map_or((code, ""), |(op, operand)| (op, operand.trim()));
    if !matches!(
        op,
        "lda"
            | "ldx"
            | "ldy"
            | "sta"
            | "stx"
            | "sty"
            | "adc"
            | "sbc"
            | "and"
            | "ora"
            | "eor"
            | "cmp"
            | "cpx"
            | "cpy"
            | "bit"
            | "inc"
            | "dec"
            | "asl"
            | "lsr"
            | "rol"
            | "ror"
            | "tax"
            | "tay"
            | "txa"
            | "tya"
            | "tsx"
            | "txs"
            | "inx"
            | "iny"
            | "dex"
            | "dey"
            | "clc"
            | "sec"
            | "cld"
            | "sed"
            | "cli"
            | "sei"
            | "clv"
            | "pha"
            | "php"
            | "pla"
            | "plp"
            | "nop"
            | "brk"
            | "rts"
            | "rti"
            | "jmp"
            | "jsr"
            | "beq"
            | "bne"
            | "bcc"
            | "bcs"
            | "bmi"
            | "bpl"
            | "bvc"
            | "bvs"
    ) {
        return None;
    }
    if matches!(op, "jmp" | "jsr") {
        return Some(3);
    }
    if matches!(
        op,
        "beq" | "bne" | "bcc" | "bcs" | "bmi" | "bpl" | "bvc" | "bvs"
    ) {
        return Some(2);
    }
    if operand.is_empty() || operand == "a" && matches!(op, "asl" | "lsr" | "rol" | "ror") {
        return Some(1);
    }
    if matches!(op, "lda" | "sta") {
        if let Some(bytes) = long_access_bytes(operand) {
            return Some(bytes);
        }
    }
    if operand.starts_with('#') || operand.starts_with('(') {
        return Some(2);
    }
    let (base, index) = operand
        .strip_suffix(",x")
        .map(|base| (base, "x"))
        .or_else(|| operand.strip_suffix(",y").map(|base| (base, "y")))
        .unwrap_or((operand, ""));
    let (symbol, offset) = outline::expression(base)?;
    let zp = match symbol.as_deref() {
        None => (0..256).contains(&offset),
        // These are the emitter's bounded scratch objects. Large offsets are
        // not emitted and are deliberately rejected, rather than assuming an
        // arbitrary target adapter's zero-page base.
        Some(
            "__eb_a" | "__eb_b" | "__eb_r" | "__eb_src" | "__eb_dst" | "__eb_len" | "__eb_tmp"
            | "__eb_sign",
        ) => {
            if !(0..4).contains(&offset) {
                return None;
            }
            true
        }
        Some(name) => direct.contains(name),
    };
    if index == "y" {
        return match op {
            "ldx" | "stx" if zp => Some(2),
            "lda" | "sta" | "adc" | "sbc" | "and" | "ora" | "eor" | "cmp" | "ldx" => Some(3),
            _ => None,
        };
    }
    if index == "x"
        && !matches!(
            op,
            "lda"
                | "ldy"
                | "sta"
                | "sty"
                | "adc"
                | "sbc"
                | "and"
                | "ora"
                | "eor"
                | "cmp"
                | "inc"
                | "dec"
                | "asl"
                | "lsr"
                | "rol"
                | "ror"
        )
    {
        return None;
    }
    Some(if zp { 2 } else { 3 })
}

/// Mirror the flat linker's CODE/RODATA placement without invoking an external
/// assembler during C emission. The ROM starts on a 256-byte boundary. Object
/// alignments fit in a byte, so their power-of-two boundaries divide that base.
/// Other syntax fails closed; no code/data payload is silently omitted.
pub(super) fn image_bytes(text: &str) -> Option<(usize, usize)> {
    let (code, image, _) = image_stats(text)?;
    Some((code, image))
}

/// Complete layouts can charge every selected object and overlay alias at
/// its real width. Unplaced candidates and external adapters retain the
/// conservative absolute width for symbols with optional placement.
pub(super) fn placed_bytes(text: &str, direct: &BTreeSet<String>) -> Option<(usize, usize)> {
    let (code, rom, _) = measure(text, |line| instruction_bytes_in(line, direct))?;
    Some((code, rom))
}

/// CODE bytes, aligned image bytes and static instruction count.
pub fn image_stats(text: &str) -> Option<(usize, usize, usize)> {
    measure(text, instruction_bytes)
}

/// Each CPU supplies its own instruction widths. Sections and linker
/// alignment follow the same near-memory layout.
pub(in crate::targets) fn measure(
    text: &str,
    mut width: impl FnMut(&str) -> Option<usize>,
) -> Option<(usize, usize, usize)> {
    let mut instructions = 0;
    let mut segment = "";
    let (mut code_size, mut rodata_size, mut rodata_align) = (0usize, 0usize, 1usize);
    for line in text.lines() {
        let line = line.split(';').next()?.trim();
        if let Some(name) = line.strip_prefix(".segment ") {
            segment = name;
            continue;
        }
        if !matches!(segment, "\"CODE\"" | "\"RODATA\"") {
            continue;
        }
        if line.is_empty() || line.ends_with(':') || line.starts_with(".export ") {
            continue;
        }
        if segment == "\"CODE\"" {
            let bytes = width(line)?;
            code_size += bytes;
            instructions += usize::from(bytes != 0);
            continue;
        }
        if let Some(n) = line.strip_prefix(".align ") {
            let n = n.parse::<usize>().ok()?;
            if !n.is_power_of_two() || n > 256 {
                return None;
            }
            rodata_size = rodata_size.next_multiple_of(n);
            rodata_align = rodata_align.max(n);
        } else if let Some(values) = line.strip_prefix(".byte ") {
            rodata_size += values.split(',').count();
        } else if let Some(values) = line.strip_prefix(".word ") {
            rodata_size += 2 * values.split(',').count();
        } else {
            return None;
        }
    }
    Some((
        code_size,
        code_size.next_multiple_of(rodata_align) + rodata_size,
        instructions,
    ))
}

#[cfg(test)]
mod tests {
    use super::instruction_bytes;
    use super::placed_bytes;
    use std::collections::BTreeSet;

    #[test]
    fn whole_index_step_wins_before_branch_carry_cleanup() {
        use super::register_liveness::analyze;
        use crate::machine::StateSet;

        let mut lines: Vec<_> = ["bcs done", "txa", "clc", "adc #1", "tax", "done:", "rts"]
            .into_iter()
            .map(String::from)
            .collect();
        let graph =
            |body: &[String]| analyze(body, &Default::default(), &Default::default(), StateSet::X);
        let mut live = graph(&lines);
        super::cleanup_registers(&mut lines, &mut live, &|_| false, |next, live, lines| {
            *live = graph(&next);
            *lines = next;
        });
        let body: Vec<_> = lines.iter().map(|s| s.trim()).collect();
        assert_eq!(body, ["bcs done", "inx", "done:", "rts"]);
    }

    #[test]
    fn final_price_distinguishes_placed_objects_aliases_and_index_modes() {
        let body = r#".segment "CODE"
            lda __eb_obj_selected+1,x
            lda __eb_obj_selected,y
            ldx __eb_obj_selected,y
            sta __eb_obj_spilled,x
            sty entry__local0
            adc __eb_frames+2
            rts
            .segment "RODATA"
            .align 4
            .byte 0,1
"#;
        let mut page = BTreeSet::new();
        assert_eq!(placed_bytes(body, &page), Some((19, 22)));
        page.insert("__eb_obj_selected".to_owned());
        assert_eq!(placed_bytes(body, &page), Some((17, 22)));
        page.extend(["entry__local0".to_owned(), "__eb_frames".to_owned()]);
        assert_eq!(placed_bytes(body, &page), Some((15, 18)));
        let invalid = body.replace("ldx __eb_obj_selected,y", "ldx __eb_obj_selected,x");
        assert_eq!(placed_bytes(&invalid, &page), None);
    }

    #[test]
    fn indexed_numeric_and_scratch_modes_use_native_widths() {
        for address in ["128", "$80", "$0080+0", "127+1", "__eb_a"] {
            for op in ["lda", "sta", "adc", "sbc", "and", "ora", "eor", "cmp"] {
                assert_eq!(instruction_bytes(&format!("{op} {address},y")), Some(3));
                assert_eq!(instruction_bytes(&format!("{op} {address},x")), Some(2));
            }
            for op in ["ldx", "stx"] {
                assert_eq!(instruction_bytes(&format!("{op} {address},y")), Some(2));
            }
        }
        assert_eq!(instruction_bytes("lda 256,x"), Some(3));
        assert_eq!(instruction_bytes("lda $00ff+1"), Some(3));
        assert_eq!(instruction_bytes("lda $0100-1"), Some(2));
        assert_eq!(instruction_bytes("lda __eb_a+256"), None);
        assert_eq!(instruction_bytes("ldx 256,y"), Some(3));
        assert_eq!(instruction_bytes("lda (__eb_src),y"), Some(2));
        assert_eq!(instruction_bytes("jmp (__eb_dst)"), Some(3));
        assert_eq!(instruction_bytes("asl 128,y"), None);
    }
}
