//! Native Z80 lowering for the memory-aware C IR.
//!
//! The initial ABI uses static argument/result records and an overlaid acyclic
//! call-frame arena. Ordinary C snapshots are explicit; no CPU interpreter or
//! executable source ROM is emitted. Assembly uses documented Z80 instructions.
use crate::c99::{ir::*, verify};
use crate::targets::call_weights;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;
mod abi;
mod arguments;
mod cast;
mod layout;
mod machine;
pub use machine::timing::FunctionCost;
mod fill;
mod finish;
mod hoist;
mod inline;
mod outline;
mod placement;
mod private;
mod reroll;
mod rom;
pub use rom::{emit_rom_module, place_restart_calls, RestartLayout, RomLayout};
mod rotate;
mod rotate_shared;
mod share_frames;
mod stride;
mod suffix;
mod switch;
mod thread_jumps;
use layout::{Frame, Known};

fn expression(name: &str, offset: i16) -> String {
    if offset == 0 {
        name.into()
    } else {
        format!("{name}{offset:+}")
    }
}
fn plus(name: &str, byte: usize) -> String {
    if byte == 0 {
        name.into()
    } else {
        format!("{name}+{byte}")
    }
}
fn object_data(out: &mut String, object: &Object, program: &Program) {
    let reloc: BTreeMap<_, _> = object
        .relocations
        .iter()
        .map(|r| (usize::from(r.offset), r))
        .collect();
    let mut at = 0;
    while at < object.data.len() {
        if let Some(r) = reloc.get(&at) {
            writeln!(
                out,
                "    dw {}",
                expression(&layout::global(program, &r.symbol), r.addend)
            )
            .unwrap();
            at += 2;
        } else {
            let start = at;
            at += 1;
            while at < object.data.len() && at - start < 16 && !reloc.contains_key(&at) {
                at += 1;
            }
            writeln!(
                out,
                "    db {}",
                object.data[start..at]
                    .iter()
                    .map(u8::to_string)
                    .collect::<Vec<_>>()
                    .join(",")
            )
            .unwrap();
        }
    }
}

/// Emit complete Pasmo assembly with explicit image and RAM boundary symbols.
/// The linker separates the appended initialized-RAM image from ROM bytes.
#[derive(Clone, Copy, Debug)]
pub struct EmitOptions {
    /// Extract repeated leaves after selecting the final program layout.
    pub outline: bool,
    pub register_abi: bool,
    pub cfg_registers: bool,
    pub private_locals: bool,
    pub register_arithmetic: bool,
    pub instruction_combine: bool,
    pub copy_coalescing: bool,
    pub address_retention: bool,
    /// Use CPIR for bounded byte searches, including searches with a retry.
    pub block_search: bool,
    pub memory_updates: bool,
    pub rotate_fusion: bool,
    pub branch_fusion: bool,
    pub global_reuse: bool,
    pub variable_shifts: bool,
    pub expression_reuse: bool,
    pub aggregate_isolation: bool,
    pub spill_promotion: bool,
    pub spill_webs: bool,
    pub indexed_addressing: bool,
    pub indexed_trials: bool,
    pub switch_tables: bool,
    pub aggregate_returns: bool,
    pub word_promotion: bool,
    pub flag_reuse: bool,
    pub call_preservation: bool,
}
impl Default for EmitOptions {
    fn default() -> Self {
        Self::for_optimization(true)
    }
}

impl EmitOptions {
    /// Common O0/O1 presets for the compiler driver and interactive tools.
    /// O0 still runs required storage allocation and local cleanup.
    pub fn for_optimization(enabled: bool) -> Self {
        Self {
            outline: false,
            register_abi: enabled,
            cfg_registers: enabled,
            private_locals: enabled,
            register_arithmetic: enabled,
            instruction_combine: enabled,
            copy_coalescing: enabled,
            address_retention: enabled,
            block_search: enabled,
            memory_updates: enabled,
            rotate_fusion: enabled,
            branch_fusion: enabled,
            global_reuse: enabled,
            variable_shifts: enabled,
            expression_reuse: enabled,
            aggregate_isolation: enabled,
            spill_promotion: enabled,
            spill_webs: enabled,
            indexed_addressing: enabled,
            indexed_trials: enabled,
            switch_tables: enabled,
            aggregate_returns: enabled,
            word_promotion: enabled,
            flag_reuse: enabled,
            call_preservation: enabled,
        }
    }
}

pub fn emit(program: &Program) -> Result<String, String> {
    emit_with_options(program, EmitOptions::default())
}

pub fn emit_with_options(program: &Program, options: EmitOptions) -> Result<String, String> {
    Ok(emit_with_layout(program, options)?.assembly)
}

/// Keep the winning layout so tools can report the actual selected frames.
pub fn emit_with_layout(program: &Program, options: EmitOptions) -> Result<NativeOutput, String> {
    emit_with_profile(program, options, &crate::profile::Profile::default())
}

pub fn emit_with_profile(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
) -> Result<NativeOutput, String> {
    select_program(program, options, profile, TrialCache::default())
}

fn select_program(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    cache: TrialCache,
) -> Result<NativeOutput, String> {
    // Specialize surviving byte-result calls once. The layout trials should
    // compare the cost of passing fields before spending space at hot sites.
    let mut output = select_fields(program, options, profile, cache)?;
    if options.outline
        && options.register_abi
        && options.branch_fusion
        && options.instruction_combine
        && !program.roots.is_empty()
    {
        if let Some(code) = output.code() {
            let predicates = program
                .functions
                .iter()
                .filter(|f| program.is_private(f) && f.return_type.is_some_and(|ty| ty.size == 1))
                .map(|f| f.name.as_str())
                .collect();
            if let Some(faster) =
                machine::private_bytes(code, &predicates, |name| profile.protects(name))
            {
                output.assembly = output.assembly.replacen(code, &faster, 1);
            }
        }
    }
    Ok(output)
}

fn select_fields(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    mut cache: TrialCache,
) -> Result<NativeOutput, String> {
    let candidate = if options.register_abi && options.branch_fusion && options.address_retention {
        crate::c99::opt::deferred_fields(program, &mut cache.proofs, profile)
    } else {
        None
    };
    let Some(candidate) = candidate else {
        return select_image(program, options, profile, &mut cache);
    };
    let Ok(trial) = select_image(&candidate.program, options, profile, &mut cache) else {
        return select_image(program, options, profile, &mut cache);
    };
    if cache
        .rom
        .as_ref()
        .is_some_and(|rom| trial.ram_bytes > rom.ram.len())
    {
        return select_image(program, options, profile, &mut cache);
    }
    if !options.outline {
        return Ok(trial);
    }

    // Price both linked images. A new call graph can change spill placement
    // or sharing in other functions. Charge at most one extra body per hot
    // shared predicate. A single-use specialization has no growth allowance.
    let baseline = select_image(program, options, profile, &mut cache)?;
    let allowance = baseline
        .function_code_sizes()
        .map(|sizes| {
            candidate
                .duplicated
                .iter()
                .filter_map(|name| sizes.get(name))
                .sum::<usize>()
        })
        .unwrap_or(0);
    if matches!((trial.image_cost(&candidate.program), baseline.image_cost(program)),
        (Some((bytes, ram)), Some((old, old_ram))) if bytes <= old + allowance && ram <= old_ram)
    {
        Ok(trial)
    } else {
        Ok(baseline)
    }
}

fn select_image(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    cache: &mut TrialCache,
) -> Result<NativeOutput, String> {
    let mut output = select_layout(program, options, profile, cache)?;
    if options.block_search && options.address_retention && options.instruction_combine {
        if let Some(code) = output.code() {
            let byte_results = program
                .functions
                .iter()
                .filter(|f| f.return_type.is_some_and(|ty| ty.size == 1))
                .map(|f| f.name.as_str())
                .collect();
            if let Some(faster) = machine::block_search::apply(code, &byte_results) {
                output.assembly = output.assembly.replacen(code, &faster, 1);
            }
        }
    }
    Ok(output)
}

fn select_layout(
    program: &Program,
    options: EmitOptions,
    profile: &crate::profile::Profile,
    cache: &mut TrialCache,
) -> Result<NativeOutput, String> {
    let mut selected = select_dispatch(program, options, cache)?;
    let loop_trial =
        if options.cfg_registers && options.private_locals && options.register_arithmetic {
            selected.with_loops(cache)?
        } else {
            None
        };
    if !options.outline {
        if let Some(trial) = loop_trial {
            selected = selected.prefer(trial);
        }
        return Ok(selected.forwarded(cache).unwrap_or(selected).output);
    }

    let mut best = selected.output.clone().outlined(profile);
    if let Some(trial) = loop_trial {
        let image = trial.output.clone().outlined(profile);
        if matches!((image.image_cost(&trial.program), best.image_cost(program)),
            (Some((new, ram)), Some((old, old_ram))) if new <= old && ram <= old_ram)
        {
            selected = trial;
            best = image;
        }
    }
    if options.cfg_registers {
        let mut inline_base = program.clone();
        if let Some(shared) = crate::c99::merge::candidate(program, profile) {
            if let Ok(mut trial) = select_dispatch(&shared, options, cache) {
                if options.private_locals && options.register_arithmetic {
                    if let Ok(Some(lt)) = trial.with_loops(cache) {
                        let lt_img = lt.output.clone().outlined(profile);
                        let tr_img = trial.output.clone().outlined(profile);
                        if matches!((lt_img.image_cost(&lt.program), tr_img.image_cost(&shared)),
                            (Some((new, ram)), Some((old, old_ram))) if new <= old && ram <= old_ram)
                        {
                            trial = lt;
                        }
                    }
                }
                let image = trial.output.clone().outlined(profile);
                // The flat linker rounds the RAM reservation to a page.
                if matches!((image.image_cost(&trial.program), best.image_cost(&selected.program)),
                    (Some((new, ram)), Some((old, old_ram))) if new < old
                        && ram.div_ceil(256) <= old_ram.div_ceil(256))
                {
                    inline_base = shared;
                    selected = trial;
                    best = image;
                }
            }
        }
        if options.private_locals {
            if let Ok(Some(inlined)) = inline::optimize(&inline_base, options, cache) {
                if let Ok(mut trial) = select_dispatch(&inlined.program, options, cache) {
                    if options.register_arithmetic {
                        if let Ok(Some(lt)) = trial.with_loops(cache) {
                            let lt_img = lt.output.clone().outlined(profile);
                            let tr_img = trial.output.clone().outlined(profile);
                            if matches!((lt_img.image_cost(&lt.program), tr_img.image_cost(&trial.program)),
                                (Some((new, ram)), Some((old, old_ram))) if new <= old && ram <= old_ram)
                            {
                                trial = lt;
                            }
                        }
                    }
                    let image = trial.output.clone().outlined(profile);
                    if matches!((image.image_cost(&trial.program), best.image_cost(&selected.program)),
                        (Some((new, ram)), Some((old, old_ram))) if new < old
                            && ram.div_ceil(256) <= old_ram.div_ceil(256))
                    {
                        selected = trial;
                        best = image;
                    }
                }
            }
        }
    }

    // Removing even a single instruction can break a sequence shared by
    // many callers. Price both outlined images with the same profile.
    if let Some(trial) = selected.forwarded(cache) {
        let image = trial.output.clone().outlined(profile);
        if matches!((image.image_cost(&selected.program), best.image_cost(&selected.program)),
            (Some((new, ram)), Some((old, old_ram))) if new < old && ram <= old_ram)
        {
            best = image;
            selected = trial;
        }
    }

    // Only retry the winning IR and ABI. Frame addresses participate in
    // instruction selection, so changing equates after emission is unsafe.
    if let Some(trial) = selected.share_frames(cache) {
        let image = trial.outlined(profile);
        if matches!((image.image_cost(&selected.program), best.image_cost(&selected.program)),
            (Some((new, ram)), Some((old, old_ram))) if new < old && ram <= old_ram)
        {
            return Ok(image);
        }
    }
    Ok(best)
}

/// Keep the winning IR and its lowering options together. Only that layout
/// needs a second allocation trial for longer-lived initializer values.
struct Lowering {
    program: Program,
    options: EmitOptions,
    output: NativeOutput,
}

impl Lowering {
    fn prefer(self, candidate: Self) -> Self {
        if matches!((candidate.output.cost(), self.output.cost()),
            (Some((code, ram)), Some((old_code, old_ram))) if code <= old_code && ram <= old_ram)
        {
            candidate
        } else {
            self
        }
    }

    fn share_frames(&self, cache: &mut TrialCache) -> Option<NativeOutput> {
        if !self.options.private_locals {
            return None;
        }
        let code = self.output.code()?;
        let (program, mut frames) = prepare_emission(&self.program, self.options, cache).ok()?;
        if !share_frames::arrange(&program, &mut frames, code).ok()? {
            return None;
        }
        emit_placed(&program, self.options, cache, frames).ok()
    }

    fn forwarded(&self, cache: &mut TrialCache) -> Option<Self> {
        if !self.options.private_locals {
            return None;
        }
        // A pointer local may already have a cheaper strided addressing
        // plan. Discard growing functions before comparing entire images.
        let trial = crate::c99::opt::forwarded_locals(&self.program)?;
        let candidate = self.select_rewrites(trial, cache).ok()??;
        (candidate.output.assembly != self.output.assembly).then_some(candidate)
    }

    fn with_loops(&self, cache: &mut TrialCache) -> Result<Option<Self>, String> {
        let mut current: Option<Self> = None;
        for allow_new_locals in [true, false] {
            let base = current.as_ref().unwrap_or(self);
            let candidate = super::loops::optimize(&base.program, allow_new_locals);
            if candidate != base.program {
                verify::verify(&candidate)?;
                if let Some(mut trial) = base.select_rewrites(candidate, cache)? {
                    for (enabled, optimize) in [
                        (
                            self.options.global_reuse,
                            super::globals::optimize as fn(&Program) -> Program,
                        ),
                        (
                            self.options.expression_reuse,
                            super::cse::optimize as fn(&Program) -> Program,
                        ),
                    ] {
                        if enabled {
                            let reused = optimize(&trial.program);
                            if reused != trial.program {
                                verify::verify(&reused)?;
                                if let Some(next) = trial.select_rewrites(reused, cache)? {
                                    trial = next;
                                }
                            }
                        }
                    }
                    current = Some(trial);
                }
            }
        }
        Ok(current)
    }

    /// Keep rewrites only when their final native code and shared RAM do not grow.
    /// A long-lived captured value can increase register pressure, so judging IR
    /// instruction count alone would make a nominal optimization grow the binary.
    fn select_rewrites(
        &self,
        mut optimized: Program,
        cache: &mut TrialCache,
    ) -> Result<Option<Self>, String> {
        let original = &self.program;
        let baseline = &self.output;
        let Some(old_sizes) = baseline.function_code_sizes() else {
            return Ok(None);
        };
        // Revert growing functions independently, then relower to account for
        // shared helper and overlaid frame interactions.
        for _ in 0..12 {
            let candidate = emit_native(&optimized, self.options, cache)?;
            let Some(new_sizes) = candidate.function_code_sizes() else {
                return Ok(None);
            };
            let mut reverted = false;
            for (function, old) in optimized.functions.iter_mut().zip(&original.functions) {
                let grows = new_sizes
                    .get(&function.name)
                    .zip(old_sizes.get(&function.name))
                    .is_none_or(|(new, old)| new > old);
                if grows {
                    *function = old.clone();
                    reverted = true;
                }
            }
            if reverted {
                continue;
            }
            // Disjoint call paths share storage. Recover the excess only from
            // paths that exceed the budget, keeping rewrites that fit in slack.
            if candidate.ram_bytes > baseline.ram_bytes {
                let paths = layout::frame_path_sizes(&optimized, &candidate.frames)?;
                let peak = paths.iter().copied().max().unwrap_or(0);
                let budget = peak.saturating_sub(candidate.ram_bytes - baseline.ram_bytes);
                for ((function, old), path) in optimized
                    .functions
                    .iter_mut()
                    .zip(&original.functions)
                    .zip(paths)
                {
                    if path > budget
                        && candidate.frames[&function.name] > baseline.frames[&function.name]
                    {
                        *function = old.clone();
                        reverted = true;
                    }
                }
                if reverted {
                    continue;
                }
            }
            if matches!((candidate.cost(), baseline.cost()),
            (Some((code, ram)), Some((old_code, old_ram))) if code <= old_code && ram <= old_ram)
            {
                return Ok(Some(Self {
                    program: optimized,
                    output: candidate,
                    options: self.options,
                }));
            }
            break;
        }
        Ok(None)
    }
}

/// Keep the stack charge and helper dependencies of each trial with the
/// code that incurred them. Losing trials must not affect the caller.
struct FunctionBody {
    code: String,
    tables: String,
    helpers: BTreeSet<(char, u16, bool)>,
    spill_bytes: usize,
}

impl FunctionBody {
    fn bytes(&self) -> Option<usize> {
        machine::encoded_bytes(&self.code)?.checked_add(machine::encoded_bytes(&self.tables)?)
    }

    fn smaller_than(&self, other: &Self) -> bool {
        self.helpers.is_subset(&other.helpers)
            && matches!((self.bytes(), other.bytes()), (Some(new), Some(old)) if new < old)
    }
}

// Whole-image trials often change just a few functions. Cache the expensive
// machine pass by all its inputs, including physical slot aliases, pinned
// values and callee clobbers. The cache belongs to one compilation only.
#[derive(PartialEq, Eq, Hash)]
struct CleanupKey {
    source: String,
    slots: BTreeMap<String, (usize, usize)>,
    pinned: BTreeSet<String>,
    options: machine::MachineOptions,
}
#[derive(Default)]
struct TrialCache {
    cleanup: HashMap<CleanupKey, String>,
    proofs: super::copy::ProofCache,
    rom: Option<RomLayout>,
}

fn select_dispatch(
    program: &Program,
    options: EmitOptions,
    cache: &mut TrialCache,
) -> Result<Lowering, String> {
    // Switch tables and their fallbacks are priced per function, including
    // table storage and helper requirements. A whole-program switch toggle
    // would repeat every ABI, frame and IR choice even without a table.
    verify::verify(program)?;
    if options.aggregate_returns
        && options.register_abi
        && program.functions.iter().any(|function| {
            function
                .return_type
                .is_some_and(|ty| matches!(ty.size, 3 | 5 | 6 | 7))
                && program.is_private(function)
        })
    {
        let mut baseline_options = options;
        baseline_options.aggregate_returns = false;
        let baseline = emit_layout_selected(program, baseline_options, cache)?;
        let candidate = emit_layout_selected(program, options, cache)?;
        return Ok(baseline.prefer(candidate));
    }
    emit_layout_selected(program, options, cache)
}

fn emit_layout_selected(
    program: &Program,
    options: EmitOptions,
    cache: &mut TrialCache,
) -> Result<Lowering, String> {
    if options.aggregate_isolation
        && program
            .functions
            .iter()
            .any(|function| function.values.iter().any(|ty| ty.size > 4))
    {
        // Separating bulk buffers can improve scalar allocation, but different
        // frame offsets can also change native instruction selection. Compare
        // complete emitted images, including all other enabled optimizations.
        let mut baseline_options = options;
        baseline_options.aggregate_isolation = false;
        let baseline = emit_selected(program, baseline_options, cache)?;
        let candidate = emit_selected(program, options, cache)?;
        return Ok(baseline.prefer(candidate));
    }
    emit_selected(program, options, cache)
}

fn emit_selected(
    program: &Program,
    options: EmitOptions,
    cache: &mut TrialCache,
) -> Result<Lowering, String> {
    let mut selected = Lowering {
        program: program.clone(),
        options,
        output: emit_native(program, options, cache)?,
    };
    // Select each pass against the previously accepted program. Rejection of
    // expression reuse must not discard profitable global-load reuse.
    for (enabled, optimize) in [
        (
            options.global_reuse,
            super::globals::optimize as fn(&Program) -> Program,
        ),
        (
            options.expression_reuse,
            super::cse::optimize as fn(&Program) -> Program,
        ),
    ] {
        if enabled {
            let candidate = optimize(&selected.program);
            let operations = |program: &Program| {
                program
                    .functions
                    .iter()
                    .flat_map(|f| &f.instructions)
                    .filter(|inst| !matches!(inst, Inst::Copy { .. }))
                    .count()
            };
            if operations(&candidate) < operations(&selected.program) {
                verify::verify(&candidate)?;
                if let Some(trial) = selected.select_rewrites(candidate, cache)? {
                    selected = trial;
                }
            }
        }
    }
    Ok(selected)
}

/// Pasmo source and static storage selected for this particular program.
#[derive(Clone)]
pub struct NativeOutput {
    pub assembly: String,
    /// Disjoint call paths can share frame storage. Do not sum these sizes.
    pub frames: BTreeMap<String, usize>,
    /// Initialized and zero-filled storage, including frames but excluding stack.
    pub ram_bytes: usize,
}

impl NativeOutput {
    /// Compare different size profiles from the same selected machine code.
    /// Each trial starts with a fresh copy of the unoutlined output.
    pub fn outlined(mut self, profile: &crate::profile::Profile) -> Self {
        if let Some(assembly) = outline::optimize(&self.assembly, profile) {
            self.assembly = assembly;
        }
        self
    }

    fn code(&self) -> Option<&str> {
        Some(
            self.assembly
                .split_once("__cc8b_code_start:\n")?
                .1
                .split_once("__cc8b_code_end:\n")?
                .0,
        )
    }

    /// Includes switch tables, arithmetic helpers and contract traps.
    pub fn code_bytes(&self) -> Option<usize> {
        machine::encoded_bytes(self.code()?)
    }

    fn cost(&self) -> Option<(usize, usize)> {
        Some((self.code_bytes()?, self.ram_bytes))
    }

    // A different IR program can introduce read-only initializer records.
    // CODE begins on a page boundary, so actual object alignment depends on
    // its size. Mutable initializers are identical in both candidates.
    fn image_cost(&self, program: &Program) -> Option<(usize, usize)> {
        let mut bytes = self.code_bytes()?;
        for object in program.objects.iter().filter(|o| o.read_only) {
            bytes = layout::align(bytes, usize::from(object.alignment)) + object.data.len();
        }
        Some((bytes, self.ram_bytes))
    }

    /// Charge each table to its owner. Shared helpers belong only to CODE.
    pub fn function_code_sizes(&self) -> Option<BTreeMap<String, usize>> {
        self.function_bodies()?
            .into_iter()
            .map(|(name, code)| Some((name, machine::encoded_bytes(&code)?)))
            .collect()
    }

    pub(super) fn function_frame_accesses(&self) -> Option<BTreeMap<String, usize>> {
        Some(
            self.function_bodies()?
                .into_iter()
                .map(|(name, code)| {
                    let count = code
                        .lines()
                        .filter(|line| {
                            let trimmed = line.trim();
                            line.contains("__eb_local_")
                                || line.contains("__eb_value_")
                                || trimmed.starts_with("push ")
                                || trimmed.starts_with("pop ")
                        })
                        .count();
                    (name, count)
                })
                .collect(),
        )
    }

    /// Static count includes shared helpers and excludes table data.
    pub fn code_instructions(&self) -> Option<usize> {
        let lines = self
            .code()?
            .lines()
            .map(machine::Line::parse)
            .collect::<Vec<_>>();
        Some(machine::timing::cost(&lines)?.instructions)
    }

    /// Function timings include the final RET. Paths with unknown execution
    /// counts require measurement in a runner.
    pub fn function_costs(&self) -> Option<BTreeMap<String, FunctionCost>> {
        self.function_bodies()?
            .into_iter()
            .map(|(name, code)| {
                Some((
                    name,
                    machine::timing::cost(
                        &code.lines().map(machine::Line::parse).collect::<Vec<_>>(),
                    )?,
                ))
            })
            .collect()
    }

    fn function_bodies(&self) -> Option<BTreeMap<String, String>> {
        let code = self.code()?;
        let mut functions = BTreeMap::<String, String>::new();
        let mut current = None;
        for line in code.lines() {
            if let Some(name) = line
                .strip_prefix("__eb_fn_")
                .and_then(|label| label.strip_suffix(':'))
            {
                current = Some(name.to_owned());
            } else if let Some(name) = line
                .strip_prefix("__eb_z80_switch_table_")
                .and_then(|label| label.strip_suffix(':'))
                .and_then(|label| label.rsplit_once('_'))
                .map(|(function, _)| function)
            {
                // Tables live after the function bodies but remain part of their
                // owning function's native cost, including IR rewrite selection.
                current = Some(name.to_owned());
            } else if (line.starts_with("__eb_z80_") || line.starts_with("__eb_contract_fail:"))
                && line.ends_with(':')
            {
                // Shared arithmetic/trap bodies are charged by the whole-image
                // guard, never accidentally appended to the final C function.
                current = None;
            }
            if let Some(name) = &current {
                let body = functions.entry(name.clone()).or_default();
                body.push_str(line);
                body.push('\n');
            }
        }
        Some(functions)
    }
}

fn narrow_partial_loads(program: &Program) -> Option<Program> {
    let mut updated = program.clone();
    let mut any_changed = false;
    for f in &mut updated.functions {
        let single = verify::single_use_values(f);
        let escaped = verify::escaped_values(f);
        let mut defs = vec![0usize; f.values.len()];
        for inst in &f.instructions {
            if let Some(d) = verify::destination(inst) {
                defs[d] += 1;
            }
        }
        let mut constants = vec![None; f.values.len()];
        let mut sole_user = vec![None; f.values.len()];
        for (idx, inst) in f.instructions.iter().enumerate() {
            if let Inst::Const { dst, value } = inst {
                if defs[*dst] == 1 && !escaped.contains(dst) {
                    constants[*dst] = Some(*value);
                }
            }
            for u in verify::uses(inst) {
                if single[u] {
                    sole_user[u] = Some(idx);
                }
            }
        }
        #[derive(Clone, Copy)]
        struct NarrowPlan {
            offset_bytes: u32,
            cast_at: usize,
            cast_dst: ValueId,
            skip_shr: Option<usize>,
        }
        let mut plans = BTreeMap::<usize, NarrowPlan>::new();
        let mut claimed_casts = BTreeSet::<usize>::new();
        for (at, inst) in f.instructions.iter().enumerate() {
            let Inst::Load {
                dst: load_dst,
                volatile: false,
                ..
            } = *inst
            else {
                continue;
            };
            let load_size = f.values[load_dst].size;
            if !single[load_dst] || !matches!(load_size, 2 | 4) {
                continue;
            }
            let Some(user_at) = sole_user[load_dst].filter(|&u| u > at) else {
                continue;
            };
            match f.instructions[user_at] {
                Inst::Cast {
                    dst: cast_dst,
                    src,
                    boolean: false,
                } if src == load_dst
                    && matches!(f.values[cast_dst].size, 1 | 2)
                    && f.values[cast_dst].size < load_size
                    && !claimed_casts.contains(&user_at) =>
                {
                    claimed_casts.insert(user_at);
                    plans.insert(
                        at,
                        NarrowPlan {
                            offset_bytes: 0,
                            cast_at: user_at,
                            cast_dst,
                            skip_shr: None,
                        },
                    );
                }
                Inst::Binary {
                    dst: shr_dst,
                    op: Binary::Shr,
                    lhs,
                    rhs,
                } if lhs == load_dst && single[shr_dst] => {
                    let Some(shift) = constants[rhs].filter(|&s| s > 0 && s % 8 == 0) else {
                        continue;
                    };
                    let offset_bytes = shift / 8;
                    let Some(cast_at) = sole_user[shr_dst].filter(|&u| u > user_at) else {
                        continue;
                    };
                    if let Inst::Cast {
                        dst: cast_dst,
                        src,
                        boolean: false,
                    } = f.instructions[cast_at]
                    {
                        let new_size = f.values[cast_dst].size;
                        if src == shr_dst
                            && matches!(new_size, 1 | 2)
                            && offset_bytes + u32::from(new_size) <= u32::from(load_size)
                            && !claimed_casts.contains(&cast_at)
                        {
                            claimed_casts.insert(cast_at);
                            plans.insert(
                                at,
                                NarrowPlan {
                                    offset_bytes,
                                    cast_at,
                                    cast_dst,
                                    skip_shr: Some(user_at),
                                },
                            );
                        }
                    }
                }
                _ => {}
            }
        }
        if plans.is_empty() {
            continue;
        }
        any_changed = true;
        let skip_shrs: BTreeSet<usize> = plans.values().filter_map(|p| p.skip_shr).collect();
        let cast_rewrites: BTreeMap<usize, (ValueId, ValueId)> = plans
            .iter()
            .map(|(&load_at, p)| (p.cast_at, (load_at, p.cast_dst)))
            .collect();
        let mut load_results = BTreeMap::<usize, ValueId>::new();
        let old = std::mem::take(&mut f.instructions);
        let mut code = Vec::with_capacity(old.len() + plans.len() * 2);
        for (idx, inst) in old.into_iter().enumerate() {
            if skip_shrs.contains(&idx) {
                continue;
            }
            if let Some(plan) = plans.get(&idx) {
                let Inst::Load { address, .. } = inst else {
                    unreachable!()
                };
                let final_addr = if plan.offset_bytes == 0 {
                    address
                } else {
                    let off_id = f.values.len();
                    f.values.push(ValueType::WORD);
                    code.push(Inst::Const {
                        dst: off_id,
                        value: plan.offset_bytes,
                    });
                    let sum_id = f.values.len();
                    f.values.push(ValueType::WORD);
                    code.push(Inst::Binary {
                        dst: sum_id,
                        op: Binary::Add,
                        lhs: address,
                        rhs: off_id,
                    });
                    sum_id
                };
                let narrow_id = f.values.len();
                f.values.push(f.values[plan.cast_dst]);
                code.push(Inst::Load {
                    dst: narrow_id,
                    address: final_addr,
                    volatile: false,
                });
                load_results.insert(idx, narrow_id);
                continue;
            }
            if let Some(&(load_at, cast_dst)) = cast_rewrites.get(&idx) {
                code.push(Inst::Copy {
                    dst: cast_dst,
                    src: load_results[&load_at],
                });
                continue;
            }
            code.push(inst);
        }
        f.instructions = code;
    }
    any_changed.then_some(updated)
}

fn emit_native(
    program: &Program,
    options: EmitOptions,
    cache: &mut TrialCache,
) -> Result<NativeOutput, String> {
    let (program, frames) = prepare_emission(program, options, cache)?;
    emit_placed(&program, options, cache, frames)
}

// Recreate the same IR and slot offsets for both frame placements.
fn prepare_emission<'a>(
    program: &'a Program,
    options: EmitOptions,
    cache: &mut TrialCache,
) -> Result<(std::borrow::Cow<'a, Program>, Vec<Frame>), String> {
    use std::borrow::Cow;
    let mut program = Cow::Borrowed(program);
    if options.spill_webs && options.instruction_combine {
        if let Some(narrowed) = narrow_partial_loads(&program) {
            program = Cow::Owned(narrowed);
        }
    }
    if options.copy_coalescing {
        program = Cow::Owned(super::copy::optimize(&program, &mut cache.proofs));
    }
    verify::verify(&program)?;
    let frames = layout::frames_with_aggregate_isolation(&program, options.aggregate_isolation)?;
    Ok((program, frames))
}

/// Preserve the relocation and induction variable for unit-stride
/// searches and recognized record walks. A different scaled subscript
/// can still use byte arithmetic inside a loop.
fn page_bounds(
    f: &Function,
    maxima: &[[Option<u32>; 2]],
    walks: &BTreeMap<usize, stride::Action>,
) -> Vec<[Option<u32>; 2]> {
    if maxima.len() != f.instructions.len() {
        return Vec::new();
    }
    let Ok(edges) = verify::successors(f) else {
        return Vec::new();
    };
    let mut bounds = maxima.to_vec();
    let mut start = bounds.len();
    for (at, next) in edges.iter().enumerate().rev() {
        for &to in next {
            if to <= at {
                start = start.min(to);
            }
        }
        if at < start {
            continue;
        }
        let scaled = match f.instructions[at] {
            Inst::WideningMul { .. } => !walks.contains_key(&at),
            Inst::Binary {
                op: Binary::Add,
                lhs,
                rhs,
                ..
            } if at > 0 => {
                matches!(f.instructions[at - 1], Inst::WideningMul { dst, .. } if dst == lhs || dst == rhs)
                    && !walks.contains_key(&(at - 1))
            }
            _ => false,
        };
        if !scaled {
            bounds[at] = [None; 2];
        }
    }
    bounds
}

fn emit_placed(
    program: &Program,
    options: EmitOptions,
    cache: &mut TrialCache,
    mut frames: Vec<Frame>,
) -> Result<NativeOutput, String> {
    // One use pays for the whole helper already. Inline that body and save
    // its CALL/RET. With multiple possible uses, keep sharing the body.
    let inline_byte_product = options.register_arithmetic
        && program
            .functions
            .iter()
            .flat_map(|f| {
                f.instructions.iter().filter(|inst| match inst {
                    Inst::WideningMul { .. } => true,
                    Inst::Binary {
                        dst,
                        op: Binary::Mul,
                        ..
                    } => f.values[*dst].size == 1,
                    _ => false,
                })
            })
            .take(2)
            .count()
            == 1;
    let forward_copies = if options.copy_coalescing {
        super::copy::forward_plans(program, &mut cache.proofs)
    } else {
        BTreeMap::new()
    };
    let abis = abi::plan_with_aggregates(program, options.register_abi, options.aggregate_returns);
    let bounded_loads = options.register_abi && options.instruction_combine;
    // The flat image also fixes its RAM origin. Only ROM data and code
    // labels still depend on the assembler's final placement.
    let page_offsets = options.register_arithmetic && options.address_retention;
    let stack = layout::stack_required(program)?;
    let mut out=String::from("; Generated by cc8b: native Z80, byte/word/32-bit C; static nonrecursive ABI.\n; All registers and flags are caller-clobbered. Initialize DATA and BSS before entry.\n");
    writeln!(
        out,
        "__cc8b_stack_required equ {stack}\n__cc8b_stack_caller_allowance equ 16"
    )
    .unwrap();
    let ram_origin = cache
        .rom
        .as_ref()
        .map_or(0x200, |map| usize::from(map.ram.start));
    let mut ram = ram_origin;
    let mut fixed_bases = BTreeMap::new();
    let data_origin = ram;
    let initialized: Vec<_> = program
        .objects
        .iter()
        .filter(|o| !o.read_only && (o.data.iter().any(|&b| b != 0) || !o.relocations.is_empty()))
        .collect();
    for o in &initialized {
        ram = layout::align(ram, usize::from(o.alignment));
        if page_offsets {
            fixed_bases.insert(layout::global(program, &o.name), ram as u16);
        }
        writeln!(out, "{} equ {ram}", layout::global(program, &o.name)).unwrap();
        ram += o.data.len();
    }
    let data_end = ram;
    let bss_origin = ram;
    for o in program
        .objects
        .iter()
        .filter(|o| !o.read_only && o.data.iter().all(|&b| b == 0) && o.relocations.is_empty())
    {
        if let Some(range) = cache
            .rom
            .as_ref()
            .and_then(|map| map.fixed_bss.get(&o.name))
        {
            fixed_bases.insert(layout::global(program, &o.name), range.start);
            writeln!(
                out,
                "{} equ {}",
                layout::global(program, &o.name),
                range.start
            )
            .unwrap();
            continue;
        }
        ram = layout::align(ram, usize::from(o.alignment));
        if page_offsets {
            fixed_bases.insert(layout::global(program, &o.name), ram as u16);
        }
        writeln!(out, "{} equ {ram}", layout::global(program, &o.name)).unwrap();
        ram += o.data.len();
    }
    ram = layout::align(ram, layout::arena_alignment(program));
    let arena = ram;
    let mut arena_size = 0;
    for (f, frame) in program.functions.iter().zip(&mut frames) {
        frame.base += arena;
        arena_size = arena_size.max(frame.base - arena + frame.size);
        for (id, &at) in frame.locals.iter().enumerate() {
            writeln!(out, "{} equ {}", layout::local(f, id), frame.base + at).unwrap();
        }
        for (id, at) in frame.values.iter().enumerate() {
            if let Some(at) = at {
                writeln!(out, "{} equ {}", layout::value(f, id), frame.base + at).unwrap();
            }
        }
        for (i, &local) in f.params.iter().enumerate() {
            writeln!(
                out,
                "__eb_arg_{}_{i} equ {}",
                f.name,
                frame.base + frame.locals[local]
            )
            .unwrap();
        }
        writeln!(
            out,
            "__eb_result_{} equ {}",
            f.name,
            frame.base + frame.result
        )
        .unwrap();
    }
    ram += arena_size;
    let math = program
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .any(|i| {
            matches!(
                i,
                Inst::WideningMul { .. }
                    | Inst::Binary {
                        op: Binary::Mul | Binary::Div | Binary::Mod,
                        ..
                    }
            )
        });
    if math {
        for name in ["__eb_math_l", "__eb_math_r", "__eb_math_q"] {
            writeln!(out, "{name} equ {ram}").unwrap();
            ram += 4;
        }
        for name in ["__eb_math_sign_q", "__eb_math_sign_r"] {
            writeln!(out, "{name} equ {ram}").unwrap();
            ram += 1;
        }
    }
    let traps = program
        .functions
        .iter()
        .flat_map(|f| &f.instructions)
        .any(|i| matches!(i, Inst::Guard { .. } | Inst::Trap { .. }));
    if traps {
        writeln!(out, "__eb_contract_site equ {ram}").unwrap();
        ram += 2;
    }
    if ram > usize::from(u16::MAX) || (cache.rom.is_none() && ram >= 0xff00) {
        return Err(format!(
            "Z80 static RAM layout does not fit: {} bytes",
            ram - ram_origin
        ));
    }
    writeln!(
        out,
        "__cc8b_ram_origin equ {ram_origin}\n__cc8b_ram_end equ {ram}"
    )
    .unwrap();
    writeln!(
        out,
        "__cc8b_data_origin equ {data_origin}\n__cc8b_data_end equ {data_end}"
    )
    .unwrap();
    writeln!(
        out,
        "__cc8b_bss_origin equ {bss_origin}\n__cc8b_bss_end equ {ram}"
    )
    .unwrap();
    if cache.rom.is_none() {
        writeln!(out, "    org {}", layout::align(ram, 256)).unwrap();
    }
    writeln!(out, "__cc8b_code_start:").unwrap();
    let mut protected_ram: Option<Vec<std::ops::Range<u16>>> = cache.rom.as_ref().map(|map| {
        let mut ranges = vec![map.ram.clone()];
        ranges.extend(map.fixed_bss.values().cloned());
        ranges
    });
    // In a flat image, placement is now final too. A write outside
    // the entire RAM allocation cannot overwrite a private frame slot.
    // Use the same checked, nonwrapping range proof as the ROM backend.
    if protected_ram.is_none() && ram > ram_origin {
        protected_ram = Some(vec![ram_origin as u16..ram as u16, 0xff00..0xffff]);
    }
    let bounded_writes = if options.address_retention || options.spill_promotion {
        cache
            .proofs
            .bounded_writes_with_rom(program, protected_ram.as_deref())
    } else {
        BTreeSet::new()
    };
    let facts = (bounded_loads || page_offsets || options.copy_coalescing).then(|| {
        cache
            .proofs
            .selection_facts(program, protected_ram.as_deref())
    });
    let fixed_bases = std::sync::Arc::new(fixed_bases);
    let global_sizes = std::sync::Arc::new(
        program
            .objects
            .iter()
            .map(|obj| (layout::global(program, &obj.name), obj.data.len()))
            .collect::<BTreeMap<_, _>>(),
    );
    let names: HashMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut needed = BTreeSet::new();
    let mut dispatch_tables = String::new();
    // A caller may use only facts from each callee's final selected body.
    // Emit in dependency order but keep the original binary layout below.
    let (graph, order) = layout::call_order(program)?;
    let mut spill_depth = vec![0; program.functions.len()];
    let mut captures_hl = BTreeSet::new();
    let mut entry_copies = machine::hot_words::EntryCopies::default();
    let mut preserved = vec![BTreeSet::new(); program.functions.len()];
    let mut bodies = vec![(String::new(), String::new()); program.functions.len()];
    for id in order {
        let f = &program.functions[id];
        let mut private_values: BTreeMap<String, (usize, usize)> = frames[id]
            .values
            .iter()
            .enumerate()
            .filter_map(|(value, slot)| {
                slot.map(|at| {
                    (
                        layout::value(f, value),
                        (frames[id].base + at, usize::from(f.values[value].size)),
                    )
                })
            })
            .collect();
        let private_function = program.is_private(f);
        let safe_locals = private::locals(f, &frames[id], private_function);
        let non_escaped_root = options.outline
            && !program.roots.is_empty()
            && !program
                .objects
                .iter()
                .any(|o| o.relocations.iter().any(|r| r.symbol == f.name))
            && !program.functions.iter().any(|caller| {
                caller.instructions.iter().any(|inst| {
                    matches!(inst, Inst::Address { address: Address::Global(name), .. }
                        if name == &f.name)
                })
            });
        let private_frame =
            (private_function || non_escaped_root) && private::isolated(f, &frames[id]);
        for &local in &abis[id].private_parameters {
            // An unbounded local-derived read can also observe neighboring
            // parameter records. Apply the same proof to the older ABI pass.
            if !safe_locals.contains(&local) {
                continue;
            }
            private_values.insert(
                layout::local(f, local),
                (
                    frames[id].base + frames[id].locals[local],
                    usize::from(f.locals[local].size),
                ),
            );
        }
        if options.private_locals {
            for local in safe_locals {
                private_values.insert(
                    layout::local(f, local),
                    (
                        frames[id].base + frames[id].locals[local],
                        usize::from(f.locals[local].size),
                    ),
                );
            }
        }
        let pinned: BTreeSet<_> = verify::escaped_values(f)
            .into_iter()
            .map(|value| layout::value(f, value))
            .collect();
        let machine_options = machine::MachineOptions {
            global_sizes: global_sizes.clone(),
            fixed_bases: fixed_bases.clone(),
            private_frame,
            cfg_registers: options.cfg_registers,
            instruction_combine: options.instruction_combine,
            address_retention: options.address_retention,
            block_search: options.block_search,
            memory_updates: options.memory_updates,
            branch_fusion: options.branch_fusion,
            spill_promotion: options.spill_promotion,
            spill_webs: options.spill_webs,
            indexed_addressing: options.indexed_addressing,
            indexed_trials: options.indexed_trials,
            word_promotion: options.word_promotion,
            flag_reuse: options.flag_reuse,
            ordinary_loads: options.global_reuse
                && !f.instructions.iter().any(|inst| {
                    matches!(
                        inst,
                        Inst::Load { volatile: true, .. }
                            | Inst::Store { volatile: true, .. }
                            | Inst::FarLoad { .. }
                            | Inst::FarStore { .. }
                            | Inst::Vram { .. }
                    )
                }),

            isolated_frame: private_frame && bounded_writes.contains(&f.name),
            return_registers: abis[id].return_registers(),
            calls: graph[id]
                .iter()
                .map(|&callee| {
                    (
                        format!("__eb_fn_{}", program.functions[callee].name),
                        machine::CallAbi {
                            argument_registers: abis[callee].argument_registers(),
                        },
                    )
                })
                .collect(),
            call_preserved: graph[id]
                .iter()
                .copied()
                .filter(|&callee| !preserved[callee].is_empty())
                .map(|callee| {
                    (
                        format!("__eb_fn_{}", program.functions[callee].name),
                        preserved[callee].clone(),
                    )
                })
                .collect(),
        };
        // Compare fully cleaned bodies under the same frame layout and ABI.
        // Table dispatch clobbers HL/DE: a shorter dispatch can still lose once
        // the arms have to reload a value formerly kept live in those pairs.
        // Each candidate owns its helper set so rejected lowering cannot pull
        // an otherwise unused arithmetic routine into the final image.
        let walks = if options.register_arithmetic
            && options.private_locals
            && machine_options.isolated_frame
        {
            let walks = stride::plans(program, f, &frames[id]);
            if walks.is_empty() && private_function && !forward_copies.contains_key(&f.name) {
                facts
                    .and_then(|facts| facts.loads.get(&f.name))
                    .and_then(|loads| stride::rebased(program, f, &frames[id], &fixed_bases, loads))
                    .unwrap_or_default()
            } else {
                walks
            }
        } else {
            BTreeMap::new()
        };
        let transfers = if options.copy_coalescing {
            let reads = facts.and_then(|facts| facts.loads.get(&f.name));
            crate::c99::byte_loop::plans(program, f, |at| {
                reads.is_some_and(|set| set.contains(&at))
            })
        } else {
            BTreeMap::new()
        };
        let arguments = facts
            .filter(|_| bounded_loads)
            .and_then(|facts| facts.loads.get(&f.name))
            .map(|loads| {
                arguments::plans(
                    f,
                    &frames[id],
                    loads,
                    &names,
                    &abis,
                    options.indexed_addressing,
                )
            })
            .unwrap_or_default();
        let page_maxima = facts
            .filter(|_| page_offsets)
            .and_then(|facts| facts.operand_maxima.get(&f.name))
            .map_or_else(Vec::new, |bounds| page_bounds(f, bounds, &walks));
        // Every alternative has the same child bound. A rejected body's
        // saves must neither consume budget nor inflate the reported stack.
        let child = graph[id].iter().map(|&c| spill_depth[c]).max().unwrap_or(0);
        let budget = 256 - stack - child;
        let mut emit_body = |switch_tables,
                             strides: &BTreeMap<usize, stride::Action>,
                             inputs: &arguments::Plans|
         -> Result<_, String> {
            let mut helpers = BTreeSet::new();
            let mut e = Emitter {
                out: String::new(),
                function: f,
                frame: &frames[id],
                program,
                frames: &frames,
                names: &names,
                labels: 0,
                helpers: &mut helpers,
                abis: &abis,
                abi: &abis[id],
                register_abi: options.register_abi,
                cfg_registers: options.cfg_registers,
                register_arithmetic: options.register_arithmetic,
                inline_byte_product,
                compact_product: options.outline,
                spill_webs: options.spill_webs,
                rotate_fusion: options.rotate_fusion,
                variable_shifts: options.variable_shifts,
                switch_tables,
                isolated_frame: machine_options.isolated_frame,
                forward_copies: forward_copies.get(&f.name),
                fixed_bases: &fixed_bases,
                operand_maxima: &page_maxima,
            };
            // A rebased loop must emit every planned access. A bulk
            // transfer or reroll may otherwise consume its address adds.
            let rebase = matches!(strides.get(&0), Some(stride::Action::Rebase { .. }));
            let tables = e.function(
                options.copy_coalescing && !rebase,
                strides,
                inputs,
                &transfers,
            )?;
            let cache_slots = if machine_options.isolated_frame {
                private_values
                    .iter()
                    .map(|(k, &(addr, sz))| (k.clone(), (0x10_0000 + (addr - frames[id].base), sz)))
                    .collect()
            } else {
                private_values.clone()
            };
            let key = CleanupKey {
                source: e.out,
                slots: cache_slots,
                pinned: pinned.clone(),
                options: machine_options.clone(),
            };
            let mut body = cache
                .cleanup
                .entry(key)
                .or_insert_with_key(|k| {
                    machine::clean_with_options(&k.source, &k.slots, &k.pinned, &k.options)
                })
                .clone();
            // A cursor saved only across a call can beat a multiply after
            // allocation even when the raw frame accesses look larger.
            let spill_bytes = machine::stack_spills::allocate(
                &mut body,
                &private_values,
                &pinned,
                budget,
                &machine_options,
                (options.call_preservation && options.cfg_registers).then_some(&captures_hl),
            );
            if options.instruction_combine && options.cfg_registers {
                if let Some(cleaned) =
                    machine::finish_transfers(&body, &private_values, &pinned, &machine_options)
                {
                    body = cleaned;
                }
            }
            Ok(FunctionBody {
                code: body,
                tables,
                helpers,
                spill_bytes,
            })
        };
        let mut emit_function = |switch_tables| -> Result<_, String> {
            let plain = arguments::Plans::default();
            let no_walks = BTreeMap::new();
            let mut best = emit_body(switch_tables, &no_walks, &plain)?;
            for (walk, args) in [(false, true), (true, false), (true, true)] {
                if walk && walks.is_empty() || args && arguments.omitted.is_empty() {
                    continue;
                }
                let trial = emit_body(
                    switch_tables,
                    if walk { &walks } else { &no_walks },
                    if args { &arguments } else { &plain },
                )?;
                if trial.tables == best.tables && trial.smaller_than(&best) {
                    best = trial;
                }
            }
            Ok(best)
        };
        let mut selected = emit_function(options.switch_tables)?;
        if !selected.tables.is_empty() {
            let baseline = emit_function(false)?;
            if !selected.smaller_than(&baseline) {
                selected = baseline;
            } else if let Some((body, table)) = machine::relative_table::compress(
                &selected.code,
                &selected.tables,
                &machine_options,
            ) {
                selected.code = body;
                selected.tables = table;
            }
        }
        spill_depth[id] = child + selected.spill_bytes;
        if options.call_preservation && options.cfg_registers {
            let arguments = abis[id].argument_registers();
            if options.indexed_addressing && options.address_retention && !program.roots.is_empty()
            {
                entry_copies.observe(
                    &selected.code,
                    &private_values,
                    &pinned,
                    &machine_options,
                    &captures_hl,
                );
                if private_function && arguments.contains("h") && arguments.contains("l") {
                    entry_copies.register(format!("__eb_fn_{}", f.name), &selected.code);
                }
            }
            if arguments.contains("h")
                && arguments.contains("l")
                && machine::hot_words::returns_argument(
                    &selected.code,
                    &private_values,
                    &pinned,
                    &machine_options,
                    &captures_hl,
                )
            {
                captures_hl.insert(format!("__eb_fn_{}", f.name));
            }
            let writes = machine::clobbered_registers(&selected.code, &machine_options);
            preserved[id] = machine::PHYSICAL
                .into_iter()
                .filter(|&r| !writes.contains(r))
                .map(str::to_owned)
                .collect();
        }
        bodies[id] = (selected.code, selected.tables);
        needed.extend(selected.helpers);
    }
    if let Some(extra) = spill_depth.into_iter().max().filter(|&n| n != 0) {
        out = out.replacen(
            &format!("__cc8b_stack_required equ {stack}\n"),
            &format!("__cc8b_stack_required equ {}\n", stack + extra),
            1,
        );
    }
    for (mut body, tables) in bodies {
        entry_copies.finish(&mut body);
        out.push_str(&body);
        dispatch_tables.push_str(&tables);
    }
    emit_helpers(&mut out, &needed, options);
    if traps {
        out.push_str("__eb_contract_fail:\n    halt\n    jp __eb_contract_fail\n");
    }
    out.push_str(&dispatch_tables);
    out.push_str("__cc8b_code_end:\n__cc8b_rodata_start:\n");
    for o in program.objects.iter().filter(|o| o.read_only) {
        if o.alignment > 1 {
            writeln!(out, "    defs (0-$) & {},0", o.alignment - 1).unwrap();
        }
        writeln!(out, "{}:", layout::global(program, &o.name)).unwrap();
        object_data(&mut out, o, program);
    }
    out.push_str("__cc8b_rodata_end:\n__cc8b_data_image_start:\n");
    let mut pos = data_origin;
    for o in initialized {
        let next = layout::align(pos, usize::from(o.alignment));
        if next > pos {
            writeln!(out, "    defs {},0", next - pos).unwrap();
        }
        object_data(&mut out, o, program);
        pos = next + o.data.len();
    }
    out.push_str("__cc8b_data_image_end:\n");
    Ok(NativeOutput {
        assembly: out,
        ram_bytes: ram - data_origin,
        frames: program
            .functions
            .iter()
            .zip(&frames)
            .map(|(function, frame)| (function.name.clone(), frame.size))
            .collect(),
    })
}

struct Emitter<'a> {
    out: String,
    function: &'a Function,
    frame: &'a Frame,
    program: &'a Program,
    frames: &'a [Frame],
    names: &'a HashMap<&'a str, usize>,
    labels: usize,
    helpers: &'a mut BTreeSet<(char, u16, bool)>,
    abis: &'a [abi::FunctionAbi],
    abi: &'a abi::FunctionAbi,
    register_abi: bool,
    cfg_registers: bool,
    register_arithmetic: bool,
    inline_byte_product: bool,
    compact_product: bool,
    spill_webs: bool,
    rotate_fusion: bool,
    variable_shifts: bool,
    switch_tables: bool,
    isolated_frame: bool,
    forward_copies: Option<&'a super::copy::Plan>,
    fixed_bases: &'a BTreeMap<String, u16>,
    operand_maxima: &'a [[Option<u32>; 2]],
}
impl Emitter<'_> {
    fn line(&mut self, op: &str, arg: impl AsRef<str>) {
        writeln!(self.out, "    {op} {}", arg.as_ref()).unwrap();
    }
    fn label(&mut self, label: &str) {
        writeln!(self.out, "{label}:").unwrap();
    }
    fn fresh(&mut self) -> String {
        self.labels += 1;
        format!("__eb_label_{}_z{}", self.function.name, self.labels)
    }
    fn block(&self, n: usize) -> String {
        format!("__eb_label_{}_b{n}", self.function.name)
    }
    fn size(&self, v: usize) -> usize {
        usize::from(self.function.values[v].size)
    }
    fn slot(&self, v: usize, byte: usize) -> String {
        plus(&layout::value(self.function, v), byte)
    }
    fn immediate(&self, v: usize, byte: usize) -> Option<String> {
        match &self.frame.known[v] {
            Some(Known::Constant(n)) => Some(if byte < 4 {
                ((n >> (byte * 8)) & 255).to_string()
            } else {
                "0".into()
            }),
            Some(Known::Address(name, offset)) => Some(if byte == 0 {
                format!("LOW ({})", expression(name, *offset))
            } else if byte == 1 {
                format!("HIGH ({})", expression(name, *offset))
            } else {
                "0".into()
            }),
            None => None,
        }
    }
    fn load_a(&mut self, v: usize, byte: usize) {
        if let Some(value) = self.immediate(v, byte) {
            self.line("ld", format!("a,{value}"));
        } else {
            self.line("ld", format!("a,({})", self.slot(v, byte)));
        }
    }
    fn store_a(&mut self, v: usize, byte: usize) {
        self.line("ld", format!("({}),a", self.slot(v, byte)));
    }
    fn load_pair(&mut self, v: usize, pair: &str) {
        self.load_pair_at(v, pair, 0);
    }
    fn load_pair_at(&mut self, v: usize, pair: &str, byte: usize) {
        match &self.frame.known[v] {
            Some(Known::Constant(n)) => {
                self.line("ld", format!("{pair},{}", (n >> (byte * 8)) & 65535))
            }
            Some(Known::Address(name, offset)) => self.line(
                "ld",
                format!(
                    "{pair},{}",
                    if byte == 0 {
                        expression(name, *offset)
                    } else {
                        "0".into()
                    }
                ),
            ),
            None => self.line("ld", format!("{pair},({})", self.slot(v, byte))),
        }
    }
    fn direct(&self, v: usize) -> Option<String> {
        match &self.frame.known[v] {
            Some(Known::Constant(n)) => Some((n & 65535).to_string()),
            Some(Known::Address(name, offset)) => Some(expression(name, *offset)),
            None => None,
        }
    }
    fn value_to_memory(&mut self, v: usize, address: &str, size: usize) {
        if size == 4 && address.starts_with(&self.slot(v, 0)) {
            // Address-taken snapshots may overlap a destination. Capture both
            // words before publishing either one in that exceptional case.
            self.load_pair_at(v, "de", 0);
            self.load_pair_at(v, "bc", 2);
            self.line("ld", format!("({address}),de"));
            self.line("ld", format!("({}),bc", plus(address, 2)));
        } else if size == 2 || size == 4 {
            for byte in (0..size).step_by(2) {
                self.load_pair_at(v, "hl", byte);
                self.line("ld", format!("({}),hl", plus(address, byte)));
            }
        } else if size > 4 && self.frame.known[v].is_none() {
            self.line("ld", format!("hl,{}", self.slot(v, 0)));
            self.line("ld", format!("de,{address}"));
            self.line("ld", format!("bc,{size}"));
            self.line("ldir", "");
        } else {
            for byte in 0..size {
                self.load_a(v, byte);
                self.line("ld", format!("({}),a", plus(address, byte)));
            }
        }
    }
    fn zero(&mut self, dst: usize) {
        let size = self.size(dst);
        if self.register_arithmetic && self.spill_webs && matches!(size, 2 | 4) {
            self.line("ld", "hl,0");
            for byte in (0..size).step_by(2) {
                self.line("ld", format!("({}),hl", self.slot(dst, byte)));
            }
        } else {
            self.line("xor", "a");
            for byte in 0..size {
                self.store_a(dst, byte);
            }
        }
    }
    fn copy(&mut self, dst: usize, src: usize) {
        if dst != src {
            self.value_to_memory(src, &self.slot(dst, 0), self.size(dst));
        }
    }
    fn test(&mut self, value: usize) {
        if self.size(value) == 1 {
            self.load_a(value, 0);
            self.line("or", "a");
        } else {
            self.load_pair(value, "hl");
            self.line("ld", "a,h");
            self.line("or", "l");
            if self.size(value) == 4 {
                self.load_pair_at(value, "hl", 2);
                self.line("or", "h");
                self.line("or", "l");
            }
        }
    }
    fn boolean(&mut self, dst: usize) {
        self.store_a(dst, 0);
        if self.size(dst) > 1 {
            self.line("ld", "a,0");
            for byte in 1..self.size(dst) {
                self.store_a(dst, byte);
            }
        }
    }
    fn normalize(&mut self, dst: usize, src: usize, invert: bool) {
        if self.register_arithmetic && self.spill_webs {
            if self.size(src) == 1 {
                self.load_a(src, 0);
            } else {
                self.test(src);
            }
            if invert {
                self.line("sub", "1");
            } else {
                self.line("add", "a,255");
            }
            self.line("ld", "a,0");
            self.line("adc", "a,a");
            self.boolean(dst);
            return;
        }
        self.test(src);
        let end = self.fresh();
        self.line("ld", format!("a,{}", u8::from(invert)));
        self.line("jp", format!("z,{end}"));
        self.line("ld", format!("a,{}", u8::from(!invert)));
        self.label(&end);
        self.boolean(dst);
    }
    fn load(&mut self, dst: usize, address: usize) {
        let size = self.size(dst);
        if let Some(address) = self.direct(address) {
            if self.register_arithmetic && size == 4 {
                // A DWORD load is one complete snapshot. Capture its low and
                // high words before any destination write, including aliases.
                self.line("ld", format!("hl,({address})"));
                self.line("ld", format!("de,({})", plus(&address, 2)));
                self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                self.line("ld", format!("({}),de", self.slot(dst, 2)));
            } else if size == 4 && address.starts_with(&self.slot(dst, 0)) {
                self.line("ld", format!("de,({address})"));
                self.line("ld", format!("bc,({})", plus(&address, 2)));
                self.line("ld", format!("({}),de", self.slot(dst, 0)));
                self.line("ld", format!("({}),bc", self.slot(dst, 2)));
            } else if size == 2 || size == 4 {
                for byte in (0..size).step_by(2) {
                    self.line("ld", format!("hl,({})", plus(&address, byte)));
                    self.line("ld", format!("({}),hl", self.slot(dst, byte)));
                }
            } else if size > 4 {
                self.line("ld", format!("hl,{address}"));
                self.line("ld", format!("de,{}", self.slot(dst, 0)));
                self.line("ld", format!("bc,{size}"));
                self.line("ldir", "");
            } else {
                for byte in 0..size {
                    self.line("ld", format!("a,({})", plus(&address, byte)));
                    self.store_a(dst, byte);
                }
            }
        } else {
            self.load_pair(address, "hl");
            if size > 4 {
                self.line("ld", format!("de,{}", self.slot(dst, 0)));
                self.line("ld", format!("bc,{size}"));
                self.line("ldir", "");
            } else if size == 2 || size == 4 {
                for (byte, reg) in ["e", "d", "c", "b"].iter().take(size).enumerate() {
                    self.line("ld", format!("{reg},(hl)"));
                    if byte + 1 < size {
                        self.line("inc", "hl");
                    }
                }
                self.line("ld", format!("({}),de", self.slot(dst, 0)));
                if size == 4 {
                    self.line("ld", format!("({}),bc", self.slot(dst, 2)));
                }
            } else {
                for byte in 0..size {
                    self.line("ld", "a,(hl)");
                    self.store_a(dst, byte);
                    if byte + 1 < size {
                        self.line("inc", "hl");
                    }
                }
            }
        }
    }
    fn store(&mut self, address: usize, src: usize) {
        let size = self.size(src);
        if let Some(address) = self.direct(address) {
            self.value_to_memory(src, &address, size);
        } else if size > 4 {
            self.load_pair(address, "de");
            self.line("ld", format!("hl,{}", self.slot(src, 0)));
            self.line("ld", format!("bc,{size}"));
            self.line("ldir", "");
        } else if size == 2 || size == 4 {
            self.load_pair(address, "hl");
            self.load_pair(src, "de");
            if size == 4 {
                self.load_pair_at(src, "bc", 2);
            }
            for (byte, reg) in ["e", "d", "c", "b"].iter().take(size).enumerate() {
                self.line("ld", format!("(hl),{reg}"));
                if byte + 1 < size {
                    self.line("inc", "hl");
                }
            }
        } else {
            self.load_pair(address, "hl");
            for byte in 0..size {
                self.load_a(src, byte);
                self.line("ld", "(hl),a");
                if byte + 1 < size {
                    self.line("inc", "hl");
                }
            }
        }
    }
    /// If a placed RAM base plus the greatest possible byte offset stays
    /// in one page, only L needs arithmetic. Keep the symbolic base for
    /// constants and for any address whose final placement is unknown.
    fn page_offset(&mut self, at: usize, dst: usize, lhs: usize, rhs: usize) -> bool {
        let Some(maxima) = self.operand_maxima.get(at) else {
            return false;
        };
        let (index, base, offset, max) = match (&self.frame.known[lhs], &self.frame.known[rhs]) {
            (Some(Known::Address(base, offset)), None) => (rhs, base, offset, maxima[1]),
            (None, Some(Known::Address(base, offset))) => (lhs, base, offset, maxima[0]),
            _ => return false,
        };
        let (Some(address), Some(max)) = (self.fixed_bases.get(base), max) else {
            return false;
        };
        let [lo, hi] = address.wrapping_add_signed(*offset).to_le_bytes();
        if max > u32::from(u8::MAX - lo) {
            return false;
        }
        self.load_a(index, 0);
        if lo != 0 {
            self.line("add", format!("a,{lo}"));
        }
        self.line("ld", "l,a");
        self.line("ld", format!("h,{hi}"));
        self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        true
    }

    fn arithmetic(&mut self, at: usize, dst: usize, op: Binary, lhs: usize, rhs: usize) {
        let size = self.size(dst);
        if op == Binary::Add && size == 2 && self.page_offset(at, dst, lhs, rhs) {
            return;
        }
        let mut lhs = lhs;
        let mut rhs = rhs;
        // Keep the computed term in HL. A relocatable base is an immediate
        // too, so the displacement combiner can fold (p - origin) + base.
        if matches!(op, Binary::Add | Binary::And | Binary::Or | Binary::Xor)
            && self.frame.known[lhs].is_some()
            && self.frame.known[rhs].is_none()
        {
            std::mem::swap(&mut lhs, &mut rhs);
        }
        if self.spill_webs
            && size == 2
            && op == Binary::Add
            && matches!(self.frame.known[rhs], Some(Known::Address(..)))
            && self.frame.known[lhs].is_none()
            && self.function.instructions.iter().any(|i| {
                matches!(
                    i,
                    Inst::Cast {
                        dst,
                        src,
                        boolean: false
                    } if *dst == lhs
                        && self.size(*src) == 1
                        && !self.function.values[*src].signed
                )
            })
        {
            // Keep zero-extended byte indices in DE (E=idx, D=0) and load the
            // table base into HL so ADD HL,DE preserves DE for subsequent lookups.
            std::mem::swap(&mut lhs, &mut rhs);
        }
        if let Some(Known::Constant(n)) = self.frame.known[rhs] {
            let mask = if size == 4 {
                u32::MAX
            } else {
                (1u32 << (size * 8)) - 1
            };
            if n == 0 {
                if op == Binary::And {
                    self.zero(dst);
                    return;
                }
                if matches!(op, Binary::Add | Binary::Sub | Binary::Or | Binary::Xor) {
                    self.copy(dst, lhs);
                    return;
                }
            }
            if n == mask && op == Binary::And {
                self.copy(dst, lhs);
                return;
            }
            if n == mask && op == Binary::Or {
                self.line("ld", "a,255");
                for byte in 0..size {
                    self.store_a(dst, byte);
                }
                return;
            }
            if size == 2 && matches!(op, Binary::Add | Binary::Sub) {
                let delta = if op == Binary::Add {
                    n as i16
                } else {
                    (n as i16).wrapping_neg()
                };
                if (-3..=3).contains(&delta) {
                    self.load_pair(lhs, "hl");
                    for _ in 0..delta.unsigned_abs() {
                        self.line(if delta > 0 { "inc" } else { "dec" }, "hl");
                    }
                    self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                    return;
                }
                if self.register_arithmetic && self.spill_webs {
                    // Keep a word displacement intact until after folding
                    // against symbolic bases. Word arithmetic is modulo 65536.
                    self.load_pair(lhs, "hl");
                    self.line("ld", format!("de,{}", delta as u16));
                    self.line("add", "hl,de");
                    self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                    return;
                }
            }
        }
        if matches!(size, 2 | 4) && matches!(op, Binary::Add | Binary::Sub) {
            for byte in (0..size).step_by(2) {
                self.load_pair_at(lhs, "hl", byte);
                self.load_pair_at(rhs, "de", byte);
                if op == Binary::Add {
                    self.line(if byte == 0 { "add" } else { "adc" }, "hl,de");
                } else {
                    if byte == 0 {
                        self.line("or", "a");
                    }
                    self.line("sbc", "hl,de");
                }
                self.line("ld", format!("({}),hl", self.slot(dst, byte)));
            }
            return;
        }
        if self.register_arithmetic
            && self.spill_webs
            && matches!(size, 2 | 4)
            && matches!(op, Binary::And | Binary::Or | Binary::Xor)
        {
            let mnemonic = match op {
                Binary::And => "and",
                Binary::Or => "or",
                Binary::Xor => "xor",
                _ => unreachable!(),
            };
            if let Some(Known::Constant(n)) = self.frame.known[rhs] {
                for byte in (0..size).step_by(2) {
                    self.load_pair_at(lhs, "hl", byte);
                    for (sub, reg) in [(0usize, "l"), (1usize, "h")] {
                        let imm = (n >> ((byte + sub) * 8)) & 255;
                        if (op == Binary::And && imm == 0) || (op == Binary::Or && imm == 255) {
                            self.line("ld", format!("{reg},{imm}"));
                        } else if (op == Binary::And && imm == 255)
                            || (matches!(op, Binary::Or | Binary::Xor) && imm == 0)
                        {
                        } else if op == Binary::Xor && imm == 255 {
                            self.line("ld", format!("a,{reg}"));
                            self.line("cpl", "");
                            self.line("ld", format!("{reg},a"));
                        } else {
                            self.line("ld", format!("a,{reg}"));
                            self.line(mnemonic, imm.to_string());
                            self.line("ld", format!("{reg},a"));
                        }
                    }
                    self.line("ld", format!("({}),hl", self.slot(dst, byte)));
                }
            } else {
                for byte in (0..size).step_by(2) {
                    self.load_pair_at(lhs, "hl", byte);
                    self.load_pair_at(rhs, "de", byte);
                    self.line("ld", "a,l");
                    self.line(mnemonic, "e");
                    self.line("ld", "l,a");
                    self.line("ld", "a,h");
                    self.line(mnemonic, "d");
                    self.line("ld", "h,a");
                    self.line("ld", format!("({}),hl", self.slot(dst, byte)));
                }
            }
            return;
        }
        for byte in 0..size {
            if let Some(Known::Constant(n)) = self.frame.known[rhs] {
                let n = (n >> (byte * 8)) & 255;
                if (op == Binary::And && n == 0) || (op == Binary::Or && n == 255) {
                    self.line("ld", format!("a,{n}"));
                    self.store_a(dst, byte);
                    continue;
                }
                if (op == Binary::And && n == 255)
                    || (matches!(op, Binary::Or | Binary::Xor) && n == 0)
                {
                    self.load_a(lhs, byte);
                    self.store_a(dst, byte);
                    continue;
                }
                if op == Binary::Xor && n == 255 {
                    self.load_a(lhs, byte);
                    self.line("cpl", "");
                    self.store_a(dst, byte);
                    continue;
                }
            }
            let rhs_operand = if let Some(value) = self.immediate(rhs, byte) {
                value
            } else {
                self.load_a(rhs, byte);
                self.line("ld", "c,a");
                "c".into()
            };
            self.load_a(lhs, byte);
            match op {
                Binary::Add => self.line(
                    if byte == 0 { "add" } else { "adc" },
                    format!("a,{rhs_operand}"),
                ),
                Binary::Sub => {
                    if byte == 0 {
                        self.line("sub", rhs_operand)
                    } else {
                        self.line("sbc", format!("a,{rhs_operand}"))
                    }
                }
                Binary::And => self.line("and", rhs_operand),
                Binary::Or => self.line("or", rhs_operand),
                Binary::Xor => self.line("xor", rhs_operand),
                _ => unreachable!(),
            }
            self.store_a(dst, byte);
        }
    }
    /// Leave equality in Z or an ordered result in carry. Neither the
    /// conditional branch nor a materialized boolean needs a three-way split.
    fn comparison_flags(&mut self, op: Binary, lhs: usize, rhs: usize) -> &'static str {
        let ty = self.function.values[lhs];
        let size = self.size(lhs);
        let constant = |v: usize| match self.frame.known[v] {
            Some(Known::Constant(k)) => Some(k),
            _ => None,
        };
        let equality = matches!(op, Binary::Eq | Binary::Ne);
        let (lhs, rhs, k, low, condition) = if equality {
            let condition = if op == Binary::Eq { "z" } else { "nz" };
            if constant(rhs) == Some(0) || constant(lhs) == Some(0) {
                self.test(if constant(rhs) == Some(0) { lhs } else { rhs });
                return condition;
            }
            let (lhs, rhs) = if constant(lhs).is_some() {
                (rhs, lhs)
            } else {
                (lhs, rhs)
            };
            (lhs, rhs, constant(rhs), 0, condition)
        } else {
            let order = crate::c99::ordering::order(op, lhs, rhs, ty, constant);
            (
                order.lhs,
                order.rhs,
                order.constant,
                order.low,
                if order.less { "c" } else { "nc" },
            )
        };

        let signed = ty.signed && !equality;
        if self.register_arithmetic && size == 4 && !signed && !equality && k.is_none() {
            // Unsigned ordering needs only the final borrow. LD preserves
            // carry between halves. DE and BC match the low and high words
            // of an indirect dword load, so both can be forwarded.
            self.load_pair(lhs, "hl");
            self.load_pair(rhs, "de");
            self.line("or", "a");
            self.line("sbc", "hl,de");
            self.load_pair_at(lhs, "hl", 2);
            self.load_pair_at(rhs, "bc", 2);
            self.line("sbc", "hl,bc");
        } else if self.register_arithmetic
            && self.spill_webs
            && size == 2
            && low == 0
            && !signed
            && !equality
        {
            // Only the final borrow is needed. LD leaves the low-byte
            // borrow intact and the whole left operand survives either
            // branch. This costs 16 T instead of 19 with a register pair,
            // or 22 T instead of 29 with an immediate threshold.
            self.load_pair(lhs, "hl");
            let (lo, hi) = if let Some(bound) = k {
                ((bound as u8).to_string(), ((bound >> 8) as u8).to_string())
            } else {
                self.load_pair(rhs, "de");
                ("e".into(), "d".into())
            };
            self.line("ld", "a,l");
            self.line("sub", lo);
            self.line("ld", "a,h");
            self.line("sbc", format!("a,{hi}"));
        } else if size == 2 && low == 0 {
            self.load_pair(lhs, "hl");
            if let Some(k) = k {
                let bound = k as u16 ^ if signed { 0x8000 } else { 0 };
                self.line("ld", format!("de,{bound}"));
            } else {
                self.load_pair(rhs, "de");
            }
            if signed {
                self.line("ld", "a,h");
                self.line("xor", "128");
                self.line("ld", "h,a");
                if k.is_none() {
                    self.line("ld", "a,d");
                    self.line("xor", "128");
                    self.line("ld", "d,a");
                }
            }
            self.line("or", "a");
            self.line("sbc", "hl,de");
        } else {
            let done = (size > low + 1).then(|| self.fresh());
            for byte in (low..size).rev() {
                let bias = signed && byte + 1 == size;
                let operand = if let Some(k) = k {
                    let n = (k >> (8 * byte)) as u8;
                    (if bias { n ^ 128 } else { n }).to_string()
                } else {
                    self.load_a(rhs, byte);
                    if bias {
                        self.line("xor", "128");
                    }
                    self.line("ld", "c,a");
                    "c".to_string()
                };
                self.load_a(lhs, byte);
                if bias {
                    self.line("xor", "128");
                }
                self.line("cp", operand);
                if byte != low {
                    self.line("jp", format!("nz,{}", done.as_ref().unwrap()));
                }
            }
            if let Some(done) = done {
                self.label(&done);
            }
        }
        condition
    }

    fn compare(&mut self, dst: usize, op: Binary, lhs: usize, rhs: usize) {
        if self.register_arithmetic && self.spill_webs && matches!(op, Binary::Eq | Binary::Ne) {
            if self.frame.known[rhs] == Some(Known::Constant(0)) {
                self.normalize(dst, lhs, op == Binary::Eq);
                return;
            }
            if self.frame.known[lhs] == Some(Known::Constant(0)) {
                self.normalize(dst, rhs, op == Binary::Eq);
                return;
            }
            if self.size(lhs) == 1 {
                if let Some(imm) = self.immediate(rhs, 0) {
                    self.load_a(lhs, 0);
                    self.line("sub", imm);
                } else if let Some(imm) = self.immediate(lhs, 0) {
                    self.load_a(rhs, 0);
                    self.line("sub", imm);
                } else {
                    self.load_a(rhs, 0);
                    self.line("ld", "c,a");
                    self.load_a(lhs, 0);
                    self.line("sub", "c");
                }
                if op == Binary::Eq {
                    self.line("sub", "1");
                } else {
                    self.line("add", "a,255");
                }
                self.line("ld", "a,0");
                self.line("adc", "a,a");
                self.boolean(dst);
                return;
            }
        }
        let condition = self.comparison_flags(op, lhs, rhs);
        // LD preserves flags. Shift a single carry into an otherwise zero
        // byte, or increment only for the matching equality condition.
        self.line("ld", "a,0");
        if matches!(condition, "c" | "nc") {
            if condition == "nc" {
                self.line("ccf", "");
            }
            self.line("rla", "");
        } else {
            let done = self.fresh();
            let skip = if condition == "z" { "nz" } else { "z" };
            self.line("jp", format!("{skip},{done}"));
            self.line("inc", "a");
            self.label(&done);
        }
        self.boolean(dst);
    }
    fn compare_branch(&mut self, op: Binary, lhs: usize, rhs: usize, yes: &str, no: &str) {
        // Compare the low bytes first. Either exit keeps both pointer
        // values intact. Finish loading both operands before branching.
        let condition = if self.register_arithmetic
            && self.spill_webs
            && self.size(lhs) == 2
            && matches!(op, Binary::Eq | Binary::Ne)
            && self.frame.known[lhs].is_none()
            && self.frame.known[rhs].is_none()
        {
            self.load_pair(lhs, "hl");
            self.load_pair(rhs, "de");
            self.line("ld", "a,l");
            self.line("cp", "e");
            self.line(
                "jp",
                format!("nz,{}", if op == Binary::Ne { yes } else { no }),
            );
            self.line("ld", "a,h");
            self.line("cp", "d");
            if op == Binary::Eq {
                "z"
            } else {
                "nz"
            }
        } else {
            self.comparison_flags(op, lhs, rhs)
        };
        self.line("jp", format!("{condition},{yes}"));
        self.line("jp", no);
    }
    /// Constant counts split into a byte permutation and at most seven bit
    /// steps. Copy direction preserves snapshots even when dst == src.
    fn constant_shift(&mut self, dst: usize, src: usize, count: u32, left: bool) {
        let size = self.size(dst);
        if count >= (size * 8) as u32 {
            self.zero(dst);
            return;
        }
        if self.register_arithmetic && count != 0 {
            if !left && count >= (size as u32 - 1) * 8 {
                self.high_byte_shift(dst, src, count as usize % 8);
                return;
            }
            if size == 4 {
                self.register_word_shift(dst, src, count as usize, left);
                return;
            }
        }
        let bytes = count as usize / 8;
        let bits = count as usize % 8;
        if bytes == 0 {
            self.copy(dst, src);
        } else if self.register_arithmetic && self.spill_webs && size == 2 && left && bytes == 1 {
            if self.frame.known[src].is_some() {
                self.load_a(src, 0);
                self.line("ld", "h,a");
            } else {
                self.load_pair(src, "hl");
                self.line("ld", "h,l");
            }
            self.line("ld", "l,0");
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        } else if left {
            for byte in (bytes..size).rev() {
                self.load_a(src, byte - bytes);
                self.store_a(dst, byte);
            }
            self.line("xor", "a");
            for byte in 0..bytes {
                self.store_a(dst, byte);
            }
        } else {
            for byte in 0..size - bytes {
                self.load_a(src, byte + bytes);
                self.store_a(dst, byte);
            }
            if self.function.values[src].signed {
                self.load_a(src, size - 1);
                self.line("add", "a,a");
                self.line("sbc", "a,a");
            } else {
                self.line("xor", "a");
            }
            for byte in size - bytes..size {
                self.store_a(dst, byte);
            }
        }
        if bits == 0 {
            return;
        }
        let signed = self.function.values[src].signed;
        if size == 1 {
            self.load_a(dst, 0);
            if left || bits <= 4 {
                for _ in 0..bits {
                    self.line(
                        if left {
                            "add"
                        } else if signed {
                            "sra"
                        } else {
                            "srl"
                        },
                        if left { "a,a" } else { "a" },
                    );
                }
            } else {
                let repeat = self.fresh();
                self.line("ld", format!("b,{bits}"));
                self.label(&repeat);
                self.line(if signed { "sra" } else { "srl" }, "a");
                self.line("dec", "b");
                self.line("jp", format!("nz,{repeat}"));
            }
            self.store_a(dst, 0);
        } else if size == 2 {
            self.load_pair(dst, "hl");
            if left || bits <= 2 {
                for _ in 0..bits {
                    if left {
                        self.line("add", "hl,hl");
                    } else {
                        self.line(if signed { "sra" } else { "srl" }, "h");
                        self.line("rr", "l");
                    }
                }
            } else {
                let repeat = self.fresh();
                self.line("ld", format!("b,{bits}"));
                self.label(&repeat);
                self.line(if signed { "sra" } else { "srl" }, "h");
                self.line("rr", "l");
                self.line("dec", "b");
                self.line("jp", format!("nz,{repeat}"));
            }
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        } else {
            let repeat = self.fresh();
            if bits > 1 {
                self.line("ld", format!("b,{bits}"));
                self.label(&repeat);
            }
            self.shift_step(dst, left, signed);
            if bits > 1 {
                self.line("dec", "b");
                self.line("jp", format!("nz,{repeat}"));
            }
        }
    }
    fn shift_accumulator_right(&mut self, count: usize) {
        match count {
            0 => {}
            1 => self.line("srl", "a"),
            _ => {
                let forward = count > 4;
                for _ in 0..count.min(8 - count) {
                    self.line(if forward { "rlca" } else { "rrca" }, "");
                }
                self.line("and", (255u16 >> count).to_string());
            }
        }
    }

    /// Once a constant right shift discards all lower source bytes, only the
    /// original high byte is demanded. In particular x>>31 is a one-bit
    /// extraction, not a seven-iteration shift of a four-byte temporary.
    fn high_byte_shift(&mut self, dst: usize, src: usize, count: usize) {
        let size = self.size(dst);
        let signed = self.function.values[src].signed;
        if self.spill_webs && size == 2 && self.frame.known[src].is_none() {
            self.load_pair(src, "hl");
            if count == 0 && !signed {
                self.line("ld", "l,h");
                self.line("ld", "h,0");
                self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                return;
            }
            self.line("ld", "a,h");
        } else {
            self.load_a(src, size - 1);
        }
        if signed && count == 7 {
            self.line("add", "a,a");
            self.line("sbc", "a,a");
        } else if !signed {
            self.shift_accumulator_right(count);
        } else {
            for _ in 0..count {
                self.line("sra", "a");
            }
        }
        if self.spill_webs && size == 2 {
            self.line("ld", "l,a");
            if signed && count != 7 {
                self.line("add", "a,a");
                self.line("sbc", "a,a");
                self.line("ld", "h,a");
            } else if signed {
                self.line("ld", "h,a");
            } else {
                self.line("ld", "h,0");
            }
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
            return;
        }
        self.store_a(dst, 0);
        if size > 1 {
            if signed && count != 7 {
                self.line("add", "a,a");
                self.line("sbc", "a,a");
            } else if !signed {
                self.line("xor", "a");
            }
            for byte in 1..size {
                self.store_a(dst, byte);
            }
        }
    }
    /// Capture a complete DWORD in DE:HL before publishing any destination
    /// byte. Register permutations therefore also support dst == src.
    fn register_word_shift(&mut self, dst: usize, src: usize, count: usize, left: bool) {
        self.load_pair(src, "hl");
        self.load_pair_at(src, "de", 2);
        let bytes = count / 8;
        let bits = count % 8;
        let signed = self.function.values[src].signed;
        let registers = ["l", "h", "e", "d"];
        if !left && signed && bytes != 0 {
            self.line("ld", "a,d");
            self.line("add", "a,a");
            self.line("sbc", "a,a");
        }
        if left {
            for byte in (bytes..4).rev() {
                if bytes != 0 {
                    self.line(
                        "ld",
                        format!("{},{}", registers[byte], registers[byte - bytes]),
                    );
                }
            }
            if bytes >= 2 {
                self.line("ld", "hl,0");
                if bytes == 3 {
                    self.line("ld", "e,0");
                }
            } else if bytes == 1 {
                self.line("ld", "l,0");
            }
        } else {
            for byte in 0..4 - bytes {
                if bytes != 0 {
                    self.line(
                        "ld",
                        format!("{},{}", registers[byte], registers[byte + bytes]),
                    );
                }
            }
            if signed {
                for &register in &registers[4 - bytes..] {
                    self.line("ld", format!("{register},a"));
                }
            } else if bytes >= 2 {
                self.line("ld", "de,0");
                if bytes == 3 {
                    self.line("ld", "h,0");
                }
            } else if bytes == 1 {
                self.line("ld", "d,0");
            }
        }
        let repeat = self.fresh();
        if bits > 1 {
            self.line("ld", format!("b,{bits}"));
            self.label(&repeat);
        }
        if bits != 0 {
            if left {
                self.line("add", "hl,hl");
                self.line("rl", "e");
                self.line("rl", "d");
            } else {
                self.line(if signed { "sra" } else { "srl" }, "d");
                self.line("rr", "e");
                self.line("rr", "h");
                self.line("rr", "l");
            }
        }
        if bits > 1 {
            self.line("djnz", &repeat);
        }
        self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        self.line("ld", format!("({}),de", self.slot(dst, 2)));
    }
    fn shift_step(&mut self, dst: usize, left: bool, signed: bool) {
        let size = self.size(dst);
        self.line(
            "ld",
            format!("hl,{}", self.slot(dst, if left { 0 } else { size - 1 })),
        );
        for step in 0..size {
            self.line(
                if left {
                    if step == 0 {
                        "sla"
                    } else {
                        "rl"
                    }
                } else if step == 0 {
                    if signed {
                        "sra"
                    } else {
                        "srl"
                    }
                } else {
                    "rr"
                },
                "(hl)",
            );
            if step + 1 < size {
                self.line(if left { "inc" } else { "dec" }, "hl");
            }
        }
    }
    fn shift(&mut self, dst: usize, src: usize, count: usize, left: bool) {
        if let Some(Known::Constant(count)) = self.frame.known[count] {
            self.constant_shift(dst, src, count, left);
            return;
        }
        if self.variable_shifts && matches!(self.size(dst), 1 | 2 | 4) {
            self.register_variable_shift(dst, src, count, left);
            return;
        }
        let end = self.fresh();
        let zero = self.fresh();
        let repeat = self.fresh();
        for byte in 1..self.size(count) {
            self.load_a(count, byte);
            self.line("or", "a");
            self.line("jp", format!("nz,{zero}"));
        }
        self.load_a(count, 0);
        self.line("cp", (self.size(dst) * 8).to_string());
        self.line("jp", format!("nc,{zero}"));
        self.line("ld", "b,a");
        // Capture count before the destination is written: the memory-aware IR
        // permits a mutable destination to also be an operand.
        self.copy(dst, src);
        self.line("ld", "a,b");
        self.line("or", "a");
        self.line("jp", format!("z,{end}"));
        self.label(&repeat);
        self.shift_step(dst, left, self.function.values[src].signed);
        self.line("dec", "b");
        self.line("jp", format!("nz,{repeat}"));
        self.line("jp", &end);
        self.label(&zero);
        self.zero(dst);
        self.label(&end);
    }
    /// Keep runtime shifts in registers. Besides avoiding a RAM access on each
    /// step, this avoids materializing a temporary's address, which otherwise
    /// pins every overlaid value occupying those physical bytes in the function.
    fn register_variable_shift(&mut self, dst: usize, src: usize, count: usize, left: bool) {
        let size = self.size(dst);
        let zero = self.fresh();
        let repeat = self.fresh();
        let publish = self.fresh();
        for byte in 1..self.size(count) {
            self.load_a(count, byte);
            self.line("or", "a");
            self.line("jp", format!("nz,{zero}"));
        }
        self.load_a(count, 0);
        self.line("cp", (size * 8).to_string());
        self.line("jp", format!("nc,{zero}"));
        self.line("ld", "b,a");
        // Count and the complete source are captured before publication; the
        // destination can be either operand or overlap an addressed snapshot.
        if size == 1 {
            self.load_a(src, 0);
            self.line("ld", "c,a");
        } else {
            self.load_pair(src, "hl");
            if size == 4 {
                self.load_pair_at(src, "de", 2);
            }
        }
        self.line("ld", "a,b");
        self.line("or", "a");
        self.line("jp", format!("z,{publish}"));
        self.label(&repeat);
        let signed = self.function.values[src].signed;
        if size == 1 {
            self.line(
                if left {
                    "sla"
                } else if signed {
                    "sra"
                } else {
                    "srl"
                },
                "c",
            );
        } else if left {
            self.line("add", "hl,hl");
            if size == 4 {
                self.line("rl", "e");
                self.line("rl", "d");
            }
        } else {
            let high = if size == 4 { "d" } else { "h" };
            self.line(if signed { "sra" } else { "srl" }, high);
            if size == 4 {
                self.line("rr", "e");
                self.line("rr", "h");
            }
            self.line("rr", "l");
        }
        self.line("djnz", repeat);
        self.line("jp", &publish);
        self.label(&zero);
        // Match the IR's total shift semantics, including signed right shift:
        // counts outside the operand width produce zero, not sign fill.
        if size == 1 {
            self.line("ld", "c,0");
        } else {
            self.line("ld", "hl,0");
            if size == 4 {
                self.line("ld", "de,0");
            }
        }
        self.label(&publish);
        if size == 1 {
            self.line("ld", "a,c");
            self.store_a(dst, 0);
        } else {
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
            if size == 4 {
                self.line("ld", format!("({}),de", self.slot(dst, 2)));
            }
        }
    }
    fn rotate(&mut self, dst: usize, src: usize, left: u8) {
        let size = self.size(dst);
        if self.register_arithmetic && size == 4 {
            self.register_word_rotate(dst, src, left);
            return;
        }
        let width = size * 8;
        let forward = usize::from(left) <= width / 2;
        let count = if forward {
            usize::from(left)
        } else {
            width - usize::from(left)
        };
        if size == 1 {
            self.load_a(src, 0);
            for _ in 0..count {
                self.line(if forward { "rlca" } else { "rrca" }, "");
            }
            self.store_a(dst, 0);
            return;
        }
        let bytes = count / 8;
        let bits = count % 8;
        if bytes == 0 {
            self.copy(dst, src);
        } else if size == 2 {
            self.load_pair(src, "hl");
            self.line("ld", "a,h");
            self.line("ld", "h,l");
            self.line("ld", "l,a");
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        } else {
            let bytes = if forward { bytes } else { size - bytes };
            self.load_pair(src, "hl");
            self.load_pair_at(src, "de", 2);
            if bytes == 2 {
                self.line("ld", format!("({}),de", self.slot(dst, 0)));
                self.line("ld", format!("({}),hl", self.slot(dst, 2)));
            } else {
                // Preserve all four source bytes in pairs before permuting;
                // the destination may be the source's own mutable snapshot.
                if bytes == 1 {
                    self.line("ld", "c,d");
                    self.line("ld", "b,l");
                    self.line("ld", "d,e");
                    self.line("ld", "e,h");
                } else {
                    self.line("ld", "c,h");
                    self.line("ld", "b,e");
                    self.line("ld", "e,d");
                    self.line("ld", "d,l");
                }
                self.line("ld", format!("({}),bc", self.slot(dst, 0)));
                self.line("ld", format!("({}),de", self.slot(dst, 2)));
            }
        }
        if bits == 0 {
            return;
        }
        if size == 2 {
            self.load_pair(dst, "hl");
            let repeat = self.fresh();
            if bits > 2 {
                self.line("ld", format!("b,{bits}"));
                self.label(&repeat);
            }
            for _ in 0..if bits > 2 { 1 } else { bits } {
                self.line("ld", if forward { "a,h" } else { "a,l" });
                self.line(if forward { "rlca" } else { "rrca" }, "");
                self.line(
                    if forward { "rl" } else { "rr" },
                    if forward { "l" } else { "h" },
                );
                self.line(
                    if forward { "rl" } else { "rr" },
                    if forward { "h" } else { "l" },
                );
            }
            if bits > 2 {
                self.line("dec", "b");
                self.line("jp", format!("nz,{repeat}"));
            }
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        } else {
            let repeat = self.fresh();
            if bits > 1 {
                self.line("ld", format!("b,{bits}"));
                self.label(&repeat);
            }
            self.load_a(dst, if forward { size - 1 } else { 0 });
            self.line(if forward { "rlca" } else { "rrca" }, "");
            self.line(
                "ld",
                format!("hl,{}", self.slot(dst, if forward { 0 } else { size - 1 })),
            );
            for byte in 0..size {
                self.line(if forward { "rl" } else { "rr" }, "(hl)");
                if byte + 1 < size {
                    self.line(if forward { "inc" } else { "dec" }, "hl");
                }
            }
            if bits > 1 {
                self.line("dec", "b");
                self.line("jp", format!("nz,{repeat}"));
            }
        }
    }
    fn register_word_rotate(&mut self, dst: usize, src: usize, left: u8) {
        self.load_pair(src, "hl");
        self.load_pair_at(src, "de", 2);
        let forward = left <= 16;
        let count = usize::from(if forward { left } else { 32 - left });
        match count / 8 {
            1 if forward => {
                for operands in ["a,d", "d,e", "e,h", "h,l", "l,a"] {
                    self.line("ld", operands);
                }
            }
            1 => {
                for operands in ["a,l", "l,h", "h,e", "e,d", "d,a"] {
                    self.line("ld", operands);
                }
            }
            2 => self.line("ex", "de,hl"),
            _ => {}
        }
        let bits = count % 8;
        let repeat = self.fresh();
        if bits > 1 {
            self.line("ld", format!("b,{bits}"));
            self.label(&repeat);
        }
        if bits != 0 {
            self.line("ld", if forward { "a,d" } else { "a,l" });
            self.line(if forward { "rlca" } else { "rrca" }, "");
            if forward {
                self.line("adc", "hl,hl");
                self.line("rl", "e");
                self.line("rl", "d");
            } else {
                for register in ["d", "e", "h", "l"] {
                    self.line("rr", register);
                }
            }
        }
        if bits > 1 {
            self.line("djnz", &repeat);
        }
        self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        self.line("ld", format!("({}),de", self.slot(dst, 2)));
    }
    fn constant_multiply(
        &mut self,
        dst: usize,
        src: usize,
        constant: u32,
        widening: Option<usize>,
    ) -> bool {
        let widen = widening.is_some();
        let size = self.size(dst);
        if constant == 0 {
            self.zero(dst);
            return true;
        }
        if constant == 1 {
            if widen {
                self.cast(dst, src, false);
            } else {
                self.copy(dst, src);
            }
            return true;
        }
        // Both factors are unsigned. Every intermediate in a binary
        // addition chain is at most the exact product. Use the range
        // at this definition, never a later bound on a mutable value.
        let narrow = widening
            .is_some_and(|at| crate::c99::range::product_fits_byte(self.operand_maxima, at));
        if constant.is_power_of_two() && !narrow {
            if widen {
                self.cast(dst, src, false);
                self.constant_shift(dst, dst, constant.trailing_zeros(), true);
            } else {
                self.constant_shift(dst, src, constant.trailing_zeros(), true);
            }
            return true;
        }
        if size > 2 {
            return false;
        }
        // Binary addition chains keep the original multiplicand in C/DE and
        // accumulate in A/HL. Constant strides never call software multiply.
        let byte = size == 1 || narrow;
        if byte {
            self.load_a(src, 0);
            if !constant.is_power_of_two() {
                self.line("ld", "c,a");
            }
        } else {
            if widen {
                self.load_a(src, 0);
                self.line("ld", "l,a");
                self.line("ld", "h,0");
            } else {
                self.load_pair(src, "hl");
            }
            self.line("ld", "d,h");
            self.line("ld", "e,l");
        }
        for bit in (0..31 - constant.leading_zeros()).rev() {
            self.line("add", if byte { "a,a" } else { "hl,hl" });
            if constant & (1 << bit) != 0 {
                self.line("add", if byte { "a,c" } else { "hl,de" });
            }
        }
        if size == 1 {
            self.store_a(dst, 0);
        } else {
            if narrow {
                self.line("ld", "l,a");
                self.line("ld", "h,0");
            }
            self.line("ld", format!("({}),hl", self.slot(dst, 0)));
        }
        true
    }
    fn math(&mut self, dst: usize, op: Binary, lhs: usize, rhs: usize, widening: Option<usize>) {
        let widen = widening.is_some();
        if op == Binary::Mul {
            let constant = if let Some(Known::Constant(n)) = self.frame.known[rhs] {
                Some((lhs, n))
            } else if let Some(Known::Constant(n)) = self.frame.known[lhs] {
                Some((rhs, n))
            } else {
                None
            };
            if let Some((src, n)) = constant {
                if self.constant_multiply(dst, src, n, widening) {
                    return;
                }
            }
        }
        if self.register_arithmetic && op == Binary::Mul && (widen || self.size(dst) == 1) {
            // All inputs are snapshots. Capture the multiplicand before A,
            // then let the shared eight-step routine return the exact product.
            self.load_a(rhs, 0);
            self.line("ld", "e,a");
            self.line("ld", "d,0");
            self.load_a(lhs, 0);
            if self.inline_byte_product {
                let name = self.fresh();
                emit_byte_product(&mut self.out, &name, self.compact_product);
            } else {
                self.helpers.insert(('w', 2, false));
                self.line("call", "__eb_z80_w2u");
            }
            if widen {
                self.line("ld", format!("({}),hl", self.slot(dst, 0)));
            } else {
                self.line("ld", "a,l");
                self.store_a(dst, 0);
            }
            return;
        }
        let size = if widen { 2 } else { self.size(dst) };
        for (v, name) in [(lhs, "__eb_math_l"), (rhs, "__eb_math_r")] {
            if !widen {
                self.value_to_memory(v, name, size);
            } else {
                self.load_a(v, 0);
                self.line("ld", format!("({name}),a"));
                self.line("xor", "a");
                self.line("ld", format!("({name}+1),a"));
            }
        }
        let signed = !widen && self.function.values[lhs].signed && op != Binary::Mul;
        let kind = if widen {
            'w'
        } else if op == Binary::Mul {
            'm'
        } else {
            'd'
        };
        self.helpers.insert((kind, size as u16, signed));
        self.line(
            "call",
            format!("__eb_z80_{kind}{size}{}", if signed { "s" } else { "u" }),
        );
        let name = if op == Binary::Mul || op == Binary::Mod {
            "__eb_math_q"
        } else {
            "__eb_math_l"
        };
        if size == 2 || size == 4 {
            for byte in (0..size).step_by(2) {
                self.line("ld", format!("hl,({})", plus(name, byte)));
                self.line("ld", format!("({}),hl", self.slot(dst, byte)));
            }
        } else {
            self.line("ld", format!("a,({name})"));
            self.store_a(dst, 0);
        }
    }
    fn guard(&mut self, flags: &str, site: u32) -> Result<(), String> {
        let pass = self.fresh();
        self.line("jp", format!("{flags},{pass}"));
        self.trap(site)?;
        self.label(&pass);
        Ok(())
    }
    fn trap(&mut self, site: u32) -> Result<(), String> {
        if site == 0 || site > 65535 {
            return Err("Z80 contract site does not fit a nonzero word".into());
        }
        self.line("ld", format!("hl,{site}"));
        self.line("ld", "(__eb_contract_site),hl");
        self.line("jp", "__eb_contract_fail");
        Ok(())
    }
    fn pair_register(low: &str, high: &str) -> Option<&'static str> {
        match (low, high) {
            ("l", "h") => Some("hl"),
            ("e", "d") => Some("de"),
            ("c", "b") => Some("bc"),
            _ => None,
        }
    }
    fn receive_arguments(&mut self) {
        // A captures first because the remaining byte registers use A when
        // publishing non-pair parameter objects. Pair stores preserve it.
        let parts = self.abi.arguments.clone();
        for &(parameter, byte, reg) in parts.iter().filter(|part| part.2 == "a") {
            let local = layout::local(self.function, self.function.params[parameter]);
            self.line("ld", format!("({}),{reg}", plus(&local, byte)));
        }
        let mut at = 0;
        while at < parts.len() {
            let (parameter, byte, reg) = parts[at];
            if reg == "a" {
                at += 1;
                continue;
            }
            let pair = parts
                .get(at + 1)
                .and_then(|&(next_parameter, next_byte, next_reg)| {
                    (next_parameter == parameter && next_byte == byte + 1)
                        .then(|| Self::pair_register(reg, next_reg))
                        .flatten()
                });
            let local = layout::local(self.function, self.function.params[parameter]);
            if let Some(pair) = pair {
                self.line("ld", format!("({}),{pair}", plus(&local, byte)));
                at += 2;
            } else {
                self.line("ld", format!("a,{reg}"));
                self.line("ld", format!("({}),a", plus(&local, byte)));
                at += 1;
            }
        }
    }
    fn pass_arguments(&mut self, id: usize, args: &[usize]) {
        let callee = &self.program.functions[id];
        let abi = &self.abis[id];
        for (parameter, &src) in args.iter().enumerate() {
            if !abi.in_registers(parameter) {
                let address = (self.frames[id].base
                    + self.frames[id].locals[callee.params[parameter]])
                    .to_string();
                self.value_to_memory(
                    src,
                    &address,
                    usize::from(callee.locals[callee.params[parameter]].size),
                );
            }
        }
        let parts = abi.arguments.clone();
        let mut at = 0;
        while at < parts.len() {
            let (parameter, byte, reg) = parts[at];
            if reg == "a" {
                at += 1;
                continue;
            }
            let pair = parts
                .get(at + 1)
                .and_then(|&(next_parameter, next_byte, next_reg)| {
                    (next_parameter == parameter && next_byte == byte + 1)
                        .then(|| Self::pair_register(reg, next_reg))
                        .flatten()
                });
            if let Some(pair) = pair {
                self.load_pair_at(args[parameter], pair, byte);
                at += 2;
            } else {
                self.load_a(args[parameter], byte);
                self.line("ld", format!("{reg},a"));
                at += 1;
            }
        }
        for &(parameter, byte, _) in parts.iter().filter(|part| part.2 == "a") {
            self.load_a(args[parameter], byte);
        }
    }
    /// A small aggregate uses complete pairs, with its odd trailing byte in
    /// A. Ordered direct accesses avoid both return-buffer LDIR copies while
    /// retaining the original byte order for volatile aggregate memory.
    fn aggregate_result_memory(&mut self, address: &str, size: u16, load: bool) {
        for (word, pair) in ["hl", "de", "bc"]
            .into_iter()
            .take(usize::from(size / 2))
            .enumerate()
        {
            let memory = format!("({})", plus(address, word * 2));
            self.line(
                "ld",
                if load {
                    format!("{pair},{memory}")
                } else {
                    format!("{memory},{pair}")
                },
            );
        }
        if size & 1 != 0 {
            let memory = format!("({})", plus(address, usize::from(size - 1)));
            self.line(
                "ld",
                if load {
                    format!("a,{memory}")
                } else {
                    format!("{memory},a")
                },
            );
        }
    }

    fn capture_result(&mut self, id: usize, dst: usize) {
        match self.abis[id].result {
            Some(1) => self.store_a(dst, 0),
            Some(2) => self.line("ld", format!("({}),hl", self.slot(dst, 0))),
            Some(4) => {
                self.line("ld", format!("({}),hl", self.slot(dst, 0)));
                self.line("ld", format!("({}),de", self.slot(dst, 2)));
            }
            Some(size @ (3 | 5 | 6 | 7)) => {
                for (word, pair) in ["hl", "de", "bc"]
                    .into_iter()
                    .take(usize::from(size / 2))
                    .enumerate()
                {
                    self.line("ld", format!("({}),{pair}", self.slot(dst, word * 2)));
                }
                if size & 1 != 0 {
                    self.store_a(dst, usize::from(size - 1));
                }
            }
            _ => {
                let address = format!("__eb_result_{}", self.program.functions[id].name);
                let size = self.size(dst);
                if size > 4 {
                    self.line("ld", format!("hl,{address}"));
                    self.line("ld", format!("de,{}", self.slot(dst, 0)));
                    self.line("ld", format!("bc,{size}"));
                    self.line("ldir", "");
                } else if size == 2 || size == 4 {
                    for byte in (0..size).step_by(2) {
                        self.line("ld", format!("hl,({})", plus(&address, byte)));
                        self.line("ld", format!("({}),hl", self.slot(dst, byte)));
                    }
                } else {
                    for byte in 0..size {
                        self.line("ld", format!("a,({})", plus(&address, byte)));
                        self.store_a(dst, byte);
                    }
                }
            }
        }
    }
    fn byte_loop(&mut self, plan: &crate::c99::byte_loop::Plan<'_>) {
        use crate::c99::byte_loop::{Destination, Slice, Source};
        let addr = |s: Slice| format!("__eb_obj_{}+{}", s.name, s.offset);
        match (plan.dest, plan.source) {
            (Destination::Port(a), source) => {
                // LDIR would advance the destination after every write.
                let step = self.fresh();
                match source {
                    Source::Bytes(s) => self.line("ld", format!("hl,{}", addr(s))),
                    Source::Fill(n) => self.line("ld", format!("a,{n}")),
                    Source::Parameter(_) => unreachable!("indirect sources require a named buffer"),
                }
                self.line("ld", format!("b,{}", plan.len));
                self.label(&step);
                if matches!(source, Source::Bytes(_)) {
                    self.line("ld", "a,(hl)");
                    self.line("inc", "hl");
                }
                self.line("ld", format!("({a}),a"));
                self.line("djnz", step);
            }
            (Destination::Exchange(d), Source::Bytes(s)) => {
                let repeat = self.fresh();
                self.line("ld", format!("hl,{}", addr(s)));
                self.line("ld", format!("de,{}", addr(d)));
                self.line("ld", format!("b,{}", plan.len));
                self.label(&repeat);
                self.line("ld", "c,(hl)");
                self.line("ld", "a,(de)");
                self.line("ld", "(hl),a");
                self.line("ld", "a,c");
                self.line("ld", "(de),a");
                self.line("inc", "hl");
                self.line("inc", "de");
                self.line("djnz", repeat);
            }
            (Destination::Exchange(_), _) => {
                unreachable!("exchange requires two buffers")
            }
            (Destination::Bytes(d), Source::Fill(n)) => {
                let step = self.fresh();
                self.line("ld", format!("hl,{}", addr(d)));
                self.line("ld", format!("b,{}", plan.len));
                self.label(&step);
                self.line("ld", format!("(hl),{n}"));
                self.line("inc", "hl");
                self.line("djnz", step);
            }
            (Destination::Bytes(d), source) => {
                match source {
                    Source::Bytes(s) => self.line("ld", format!("hl,{}", addr(s))),
                    Source::Parameter(id) => {
                        self.line("ld", format!("hl,({})", layout::local(self.function, id)))
                    }
                    Source::Fill(_) => unreachable!("handled by the fill loop"),
                }
                self.line("ld", format!("de,{}", addr(d)));
                self.line("ld", format!("bc,{}", plan.len));
                self.line("ldir", "");
            }
        }
        if let Some((local, value)) = plan.write_back {
            self.line("ld", format!("a,{value}"));
            self.line("ld", format!("({}),a", layout::local(self.function, local)));
        }
    }

    fn function(
        &mut self,
        coalesce: bool,
        strides: &BTreeMap<usize, stride::Action>,
        inputs: &arguments::Plans,
        transfers: &crate::c99::byte_loop::Plans<'_>,
    ) -> Result<String, String> {
        let rerolled = if coalesce {
            crate::c99::reroll::plans(self.program, self.function)
        } else {
            BTreeMap::new()
        };
        let rotation_plan = if self.rotate_fusion {
            rotate::plan(self.program, self.function, self.frame)
        } else {
            rotate::Plan::default()
        };
        let shifts = if self.rotate_fusion {
            crate::c99::conditional_shift::plans(
                self.program,
                self.function,
                self.frame,
                &rotation_plan,
            )
        } else {
            BTreeMap::new()
        };
        self.label(&format!("__eb_fn_{}", self.function.name));
        self.receive_arguments();
        let escaped = verify::escaped_values(self.function);
        let mut uses = vec![0usize; self.function.values.len()];
        for inst in &self.function.instructions {
            for value in verify::uses(inst) {
                uses[value] += 1;
            }
        }
        let aggregate_copies = if coalesce {
            crate::c99::aggregate_copy::plans(self.program, self.function, self.frame, &uses)
        } else {
            BTreeMap::new()
        };
        let switches = if self.switch_tables {
            switch::plans(self.function, &self.frame.known, &uses)
        } else {
            BTreeMap::new()
        };
        let omitted: BTreeSet<_> = switches
            .values()
            .flat_map(|plan| plan.omitted.iter().copied())
            .collect();
        let mut switch_output = switch::Output::default();
        let fill_counts = if self.register_arithmetic {
            crate::c99::range::fill_counts(self.function, self.program)
        } else {
            HashMap::new()
        };
        let mut skip_until = 0;
        let mut skip = None;
        for (at, inst) in self.function.instructions.iter().enumerate() {
            if skip == Some(at)
                || at < skip_until
                || omitted.contains(&at)
                || inputs.omitted.contains(&at)
            {
                continue;
            }
            match strides.get(&at) {
                Some(stride::Action::Rebase { slot, base }) => {
                    self.line("ld", format!("hl,({slot})"));
                    self.line("ld", format!("de,{base}"));
                    self.line("add", "hl,de");
                    self.line("ld", format!("({slot}),hl"));
                }
                Some(stride::Action::Address { dst, cursor }) => {
                    self.copy(*dst, *cursor);
                    continue;
                }
                Some(stride::Action::OffsetByte { dst, cursor, bias }) => {
                    self.load_a(*cursor, 0);
                    self.line("sub", bias.to_string());
                    self.store_a(*dst, 0);
                    continue;
                }
                Some(stride::Action::Seed { slot, initial }) => {
                    // Fallthrough only. The back edge targets the label below.
                    self.line("ld", format!("hl,{initial}"));
                    self.line("ld", format!("({slot}),hl"));
                }
                Some(stride::Action::Advance {
                    slot,
                    stride,
                    result,
                    store,
                }) => {
                    self.line("ld", format!("hl,({slot})"));
                    self.line("ld", format!("de,{stride}"));
                    self.line("add", "hl,de");
                    self.line("ld", format!("({}),hl", self.slot(*result, 0)));
                    skip_until = *store;
                    continue;
                }
                None => {}
            }
            if let Some(plan) = switches.get(&at) {
                self.switch_dispatch(plan, &mut switch_output);
                skip_until = plan.end + 1;
                continue;
            }
            if let Some(plan) = rerolled.get(&at) {
                self.reroll(plan);
                skip_until = plan.end;
                continue;
            }
            if let Some(plan) = transfers.get(&at).filter(|_| coalesce) {
                self.byte_loop(plan);
                skip_until = plan.end;
                continue;
            }
            if let Some(copy) = aggregate_copies.get(&at) {
                self.load_pair(copy.source, "hl");
                self.load_pair(copy.output, "de");
                self.line("ld", format!("bc,{}", copy.size));
                self.line("ldir", "");
                skip = Some(at + 1);
                continue;
            }
            if self.fused_rotation(at, &rotation_plan) {
                continue;
            }
            if let Some(plan) = shifts.get(&at) {
                // A stride action can initialize a hidden cursor at a
                // label. Never skip a competing lowering in this region.
                if strides.range(at..plan.end).next().is_none() {
                    self.conditional_shift(plan);
                    skip_until = plan.end;
                    continue;
                }
            }
            if let Some(plan) = self.forward_copies {
                if let Some(update) = plan.updates.get(&at) {
                    self.load_pair(update.address, "hl");
                    for byte in 0..usize::from(update.bytes) {
                        // INC HL preserves the carry from the preceding DAA.
                        if byte != 0 {
                            self.line("inc", "hl");
                        }
                        self.load_a(update.rhs, byte);
                        self.line(if byte == 0 { "add" } else { "adc" }, "a,(hl)");
                        self.line("daa", "");
                        self.line("ld", "(hl),a");
                    }
                    continue;
                }
                if let Some(copy) = plan.copies.get(&at) {
                    // The plan proves the original consecutive byte read/write
                    // order, including forward overlap and 16-bit wrap. Keep
                    // that order with LDIR rather than an aggregate snapshot.
                    self.load_pair(copy.source, "hl");
                    self.load_pair(copy.destination, "de");
                    self.line("ld", format!("bc,{}", copy.bytes));
                    self.line("ldir", "");
                    continue;
                }
                if plan.skip.contains(&at) {
                    continue;
                }
            }
            if let Inst::Load { dst, address, .. } = inst {
                let size = self.size(*dst) as u16;
                if matches!(size, 3 | 5 | 6 | 7)
                    && self.abi.result == Some(size)
                    && uses[*dst] == 1
                    && !escaped.contains(dst)
                {
                    let next = (at + 1..self.function.instructions.len()).find(|&i| {
                        verify::destination(&self.function.instructions[i])
                            .is_none_or(|v| self.frame.known[v].is_none())
                    });
                    if let Some(next) = next.filter(|&next|
                        matches!(self.function.instructions[next], Inst::Return(Some(value)) if value == *dst)) {
                        if let Some(address) = self.direct(*address) {
                            self.aggregate_result_memory(&address, size, true);
                            self.line("ret", "");
                            skip = Some(next);
                            continue;
                        }
                    }
                }
            }
            if self.register_arithmetic
                && matches!(
                    inst,
                    Inst::Cast { .. }
                        | Inst::Binary {
                            op: Binary::Add,
                            ..
                        }
                )
            {
                let sum = crate::c99::extract::shifted_sum(
                    self.function,
                    at,
                    self.operand_maxima,
                    |v| uses[v] == 1 && !escaped.contains(&v) && self.frame.known[v].is_none(),
                    |v| match self.frame.known[v] {
                        Some(Known::Constant(value)) => Some(value),
                        _ => None,
                    },
                );
                if let Some(plan) = sum.filter(|plan| self.frame.known[plan.dst].is_none()) {
                    self.shifted_sum(&plan);
                    skip_until = plan.end;
                    continue;
                }
            }
            if let Inst::Binary { dst, op, lhs, rhs } = inst {
                if self.register_arithmetic && *op == Binary::Shr {
                    let window = crate::c99::extract::shifted_byte(
                        self.function,
                        at,
                        |v| uses[v] == 1 && !escaped.contains(&v),
                        |v| match self.frame.known[v] {
                            Some(Known::Constant(count)) => Some(count),
                            _ => None,
                        },
                    );
                    if window.is_some_and(|w| self.shifted_byte(w)) {
                        skip = Some(at + 1);
                        continue;
                    }
                }
                if uses[*dst] == 1
                    && !escaped.contains(dst)
                    && matches!(
                        op,
                        Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge
                    )
                {
                    let next = (at + 1..self.function.instructions.len()).find(|&i| {
                        verify::destination(&self.function.instructions[i])
                            .is_none_or(|v| self.frame.known[v].is_none())
                    });
                    if let Some(next) = next {
                        match self.function.instructions[next] {
                            Inst::Branch { condition, yes, no } if condition == *dst => {
                                self.compare_branch(
                                    *op,
                                    *lhs,
                                    *rhs,
                                    &self.block(yes),
                                    &self.block(no),
                                );
                                skip = Some(next);
                                continue;
                            }
                            Inst::Guard { condition, site } if condition == *dst => {
                                // Use the comparison flags before any narrowing supplied by
                                // the guard. Failure still reports the original site.
                                let flags = self.comparison_flags(*op, *lhs, *rhs);
                                self.guard(flags, site)?;
                                skip = Some(next);
                                continue;
                            }
                            _ => {}
                        }
                    }
                }
            }
            if verify::destination(inst).is_some_and(|dst| self.frame.known[dst].is_some()) {
                continue;
            }
            match inst {
                Inst::Const { dst, value } => {
                    let size = self.size(*dst);
                    if *value == 0 {
                        self.zero(*dst);
                    } else if self.register_arithmetic && self.spill_webs && matches!(size, 2 | 4) {
                        for byte in (0..size).step_by(2) {
                            self.line("ld", format!("hl,{}", (*value >> (byte * 8)) & 65535));
                            self.line("ld", format!("({}),hl", self.slot(*dst, byte)));
                        }
                    } else {
                        for byte in 0..size {
                            self.line("ld", format!("a,{}", (value >> (byte * 8)) & 255));
                            self.store_a(*dst, byte);
                        }
                    }
                }
                Inst::Address { dst, address } => {
                    let name = match address {
                        Address::Global(name) => layout::global(self.program, name),
                        Address::Local(id) => layout::local(self.function, *id),
                        Address::Value(id) => layout::value(self.function, *id),
                    };
                    self.line("ld", format!("hl,{name}"));
                    self.line("ld", format!("({}),hl", self.slot(*dst, 0)));
                }
                Inst::Copy { dst, src } => self.copy(*dst, *src),
                Inst::Cast { dst, src, boolean } => self.cast(*dst, *src, *boolean),
                Inst::Load { dst, address, .. } => self.load(*dst, *address),
                Inst::Store { address, src, .. } => self.store(*address, *src),
                Inst::FarLoad { .. } | Inst::FarStore { .. } => {
                    return Err(
                        "far memory requires --target 65816 or CC8B_FAR_MAPPED with eb_far_bank"
                            .into(),
                    );
                }
                Inst::Vram { .. } => {
                    return Err(
                        "CC8B_VIDEO_X16 needs the 6502 target; on Z80 supply eb_vram_bank instead"
                            .into(),
                    );
                }
                Inst::Fill {
                    address,
                    value,
                    count,
                } => {
                    self.fill(*address, *value, *count, fill_counts.get(&at).copied());
                    if self.fill_end(at, *address, *count) {
                        skip = Some(at + 1);
                    }
                }
                Inst::Unary { dst, op, src } => match op {
                    Unary::LogicalNot => self.normalize(*dst, *src, true),
                    Unary::Not => {
                        for byte in 0..self.size(*dst) {
                            self.load_a(*src, byte);
                            self.line("cpl", "");
                            self.store_a(*dst, byte);
                        }
                    }
                    Unary::Neg => {
                        for byte in 0..self.size(*dst) {
                            self.load_a(*src, byte);
                            self.line("ld", "c,a");
                            if byte == 0 {
                                self.line("xor", "a");
                            } else {
                                self.line("ld", "a,0");
                            }
                            self.line("sbc", "a,c");
                            self.store_a(*dst, byte);
                        }
                    }
                },
                Inst::Binary { dst, op, lhs, rhs } => match op {
                    Binary::Add | Binary::Sub | Binary::And | Binary::Or | Binary::Xor => {
                        self.arithmetic(at, *dst, *op, *lhs, *rhs)
                    }
                    Binary::Eq | Binary::Ne | Binary::Lt | Binary::Le | Binary::Gt | Binary::Ge => {
                        self.compare(*dst, *op, *lhs, *rhs)
                    }
                    Binary::Shl | Binary::Shr => self.shift(*dst, *lhs, *rhs, *op == Binary::Shl),
                    Binary::Mul | Binary::Div | Binary::Mod => {
                        self.math(*dst, *op, *lhs, *rhs, None)
                    }
                },
                Inst::Rotate { dst, src, left } => self.rotate(*dst, *src, *left),
                Inst::WideningMul { dst, lhs, rhs } => {
                    self.math(*dst, Binary::Mul, *lhs, *rhs, Some(at))
                }
                Inst::BcdAdd {
                    dst,
                    lhs,
                    rhs,
                    bytes,
                } => {
                    for byte in 0..usize::from(*bytes) {
                        self.load_a(*rhs, byte);
                        self.line("ld", "c,a");
                        self.load_a(*lhs, byte);
                        self.line(if byte == 0 { "add" } else { "adc" }, "a,c");
                        self.line("daa", "");
                        self.store_a(*dst, byte);
                    }
                    if self.size(*dst) > usize::from(*bytes) {
                        self.line("ld", "a,0");
                        for byte in usize::from(*bytes)..self.size(*dst) {
                            self.store_a(*dst, byte);
                        }
                    }
                }
                Inst::Label(id) => self.label(&self.block(*id)),
                Inst::Jump(id) => self.line("jp", self.block(*id)),
                Inst::Branch { condition, yes, no } => {
                    self.test(*condition);
                    self.line("jp", format!("nz,{}", self.block(*yes)));
                    self.line("jp", self.block(*no));
                }
                Inst::Refine { .. } => {}
                Inst::Contract { .. } => return Err("unresolved Z80 source contract".into()),
                Inst::Guard { condition, site } => {
                    self.test(*condition);
                    self.guard("nz", *site)?;
                }
                Inst::Trap { site } => self.trap(*site)?,
                Inst::Call {
                    dst,
                    function,
                    args,
                } => {
                    let id = self.names[function.as_str()];
                    if !inputs.emit(self, at, id) {
                        self.pass_arguments(id, args);
                    }
                    let next = (at + 1..self.function.instructions.len()).find(|&i| {
                        verify::destination(&self.function.instructions[i])
                            .is_none_or(|v| self.frame.known[v].is_none())
                    });
                    let tail = self.register_abi
                        && next.is_some_and(|next| match &self.function.instructions[next] {
                            Inst::Return(None) => dst.is_none(),
                            Inst::Return(Some(value)) => {
                                dst == &Some(*value)
                                    && !escaped.contains(value)
                                    && self.abi.result.is_some()
                                    && self.abi.result == self.abis[id].result
                            }
                            _ => false,
                        });
                    if tail {
                        self.line("jp", format!("__eb_fn_{function}"));
                        skip = next;
                    } else {
                        self.line("call", format!("__eb_fn_{function}"));
                        if let Some(dst) = dst {
                            let size = self.size(*dst) as u16;
                            let direct_store =
                                next.and_then(|next| match self.function.instructions[next] {
                                    Inst::Store { address, src, .. }
                                        if src == *dst
                                            && uses[*dst] == 1
                                            && !escaped.contains(dst)
                                            && matches!(size, 3 | 5 | 6 | 7)
                                            && self.abis[id].result == Some(size) =>
                                    {
                                        self.direct(address).map(|address| (next, address))
                                    }
                                    _ => None,
                                });
                            if let Some((next, address)) = direct_store {
                                self.aggregate_result_memory(&address, size, false);
                                skip = Some(next);
                            } else {
                                self.capture_result(id, *dst);
                            }
                        }
                    }
                }
                Inst::Return(value) => {
                    if let Some(src) = value {
                        match self.abi.result {
                            Some(1) => self.load_a(*src, 0),
                            Some(2) => self.load_pair(*src, "hl"),
                            Some(4) => {
                                self.load_pair(*src, "hl");
                                self.load_pair_at(*src, "de", 2);
                            }
                            Some(size @ (3 | 5 | 6 | 7)) => {
                                for (word, pair) in ["hl", "de", "bc"]
                                    .into_iter()
                                    .take(usize::from(size / 2))
                                    .enumerate()
                                {
                                    self.load_pair_at(*src, pair, word * 2);
                                }
                                if size & 1 != 0 {
                                    self.load_a(*src, usize::from(size - 1));
                                }
                            }
                            _ if self.cfg_registers && self.size(*src) == 4 => {
                                // Capture the complete result before its public
                                // memory publication. This preserves both pair
                                // facts across the alias barrier of that store.
                                self.load_pair(*src, "hl");
                                self.load_pair_at(*src, "de", 2);
                                let result = format!("__eb_result_{}", self.function.name);
                                self.line("ld", format!("({result}),hl"));
                                self.line("ld", format!("({result}+2),de"));
                            }
                            _ => self.value_to_memory(
                                *src,
                                &format!("__eb_result_{}", self.function.name),
                                self.size(*src),
                            ),
                        }
                    }
                    self.line("ret", "");
                }
            }
        }
        Ok(switch_output.tables)
    }
}

// A * zero-extended DE -> HL. Each ADD shifts out one multiplier bit
// while accumulating the product in the remaining bits of HL.
fn emit_byte_product(out: &mut String, name: &str, compact: bool) {
    // DE holds a zero-extended byte, so D is already zero. There is at
    // most one such body per image. Speed builds can spend 24 bytes once
    // to free B and remove all eight DJNZs, with no new allocation trial.
    writeln!(out, "    ld h,a\n    ld l,d").unwrap();
    if compact {
        writeln!(out, "    ld b,8\n{name}_repeat:").unwrap();
    }
    for i in 0..if compact { 1 } else { 8 } {
        writeln!(
            out,
            "    add hl,hl\n    jr nc,{name}_skip{i}\n    add hl,de\n{name}_skip{i}:"
        )
        .unwrap();
    }
    if compact {
        writeln!(out, "    djnz {name}_repeat").unwrap();
    }
}

/// Small shared bounded arithmetic routines. Scratch belongs to the compiler;
/// no C call occurs while these operands are live. All loops have 8/16/32 steps.
fn emit_helpers(out: &mut String, needed: &BTreeSet<(char, u16, bool)>, options: EmitOptions) {
    fn line(out: &mut String, op: &str, arg: impl AsRef<str>) {
        writeln!(out, "    {op} {}", arg.as_ref()).unwrap();
    }
    fn label(out: &mut String, name: &str) {
        writeln!(out, "{name}:").unwrap();
    }
    fn negate(out: &mut String, name: &str, size: usize) {
        for byte in 0..size {
            line(out, "ld", format!("a,({})", plus(name, byte)));
            line(out, "ld", "c,a");
            if byte == 0 {
                line(out, "xor", "a");
            } else {
                line(out, "ld", "a,0");
            }
            line(out, "sbc", "a,c");
            line(out, "ld", format!("({}),a", plus(name, byte)));
        }
    }
    for &(kind, width, signed) in needed {
        let size = usize::from(width);
        let name = format!("__eb_z80_{kind}{size}{}", if signed { "s" } else { "u" });
        label(out, &name);
        if options.register_arithmetic && kind == 'w' {
            emit_byte_product(out, &name, options.outline);
            line(out, "ret", "");
            continue;
        }
        if signed {
            line(out, "ld", format!("a,(__eb_math_l+{})", size - 1));
            line(out, "and", "128");
            line(out, "ld", "(__eb_math_sign_q),a");
            line(out, "ld", "(__eb_math_sign_r),a");
            let left = format!("{name}_left");
            line(out, "jp", format!("z,{left}"));
            negate(out, "__eb_math_l", size);
            label(out, &left);
            line(out, "ld", format!("a,(__eb_math_r+{})", size - 1));
            line(out, "and", "128");
            let right = format!("{name}_right");
            line(out, "jp", format!("z,{right}"));
            line(out, "ld", "a,(__eb_math_sign_q)");
            line(out, "xor", "128");
            line(out, "ld", "(__eb_math_sign_q),a");
            negate(out, "__eb_math_r", size);
            label(out, &right);
        }
        line(out, "xor", "a");
        for byte in 0..size {
            line(out, "ld", format!("({}),a", plus("__eb_math_q", byte)));
        }
        line(
            out,
            "ld",
            format!("b,{}", if kind == 'w' { 8 } else { size * 8 }),
        );
        let repeat = format!("{name}_repeat");
        label(out, &repeat);
        if kind == 'm' || kind == 'w' {
            line(out, "ld", format!("hl,__eb_math_r+{}", size - 1));
            for byte in 0..size {
                line(out, if byte == 0 { "srl" } else { "rr" }, "(hl)");
                if byte + 1 < size {
                    line(out, "dec", "hl");
                }
            }
            let skip = format!("{name}_skip");
            line(out, "jp", format!("nc,{skip}"));
            for byte in 0..size {
                line(out, "ld", format!("a,({})", plus("__eb_math_l", byte)));
                line(out, "ld", "c,a");
                line(out, "ld", format!("a,({})", plus("__eb_math_q", byte)));
                line(out, if byte == 0 { "add" } else { "adc" }, "a,c");
                line(out, "ld", format!("({}),a", plus("__eb_math_q", byte)));
            }
            label(out, &skip);
            line(out, "ld", "hl,__eb_math_l");
            for byte in 0..size {
                line(out, if byte == 0 { "sla" } else { "rl" }, "(hl)");
                if byte + 1 < size {
                    line(out, "inc", "hl");
                }
            }
        } else {
            // The quotient shares the shifted dividend. The carry out of the
            // remainder is an extra bit: if set, subtraction is mandatory even
            // when the truncated remainder compares less than the divisor.
            line(out, "ld", "hl,__eb_math_l");
            for byte in 0..size {
                line(out, if byte == 0 { "sla" } else { "rl" }, "(hl)");
                if byte + 1 < size {
                    line(out, "inc", "hl");
                }
            }
            line(out, "ld", "hl,__eb_math_q");
            for byte in 0..size {
                line(out, "rl", "(hl)");
                if byte + 1 < size {
                    line(out, "inc", "hl");
                }
            }
            let subtract = format!("{name}_subtract");
            let skip = format!("{name}_skip");
            line(out, "jp", format!("c,{subtract}"));
            for byte in (0..size).rev() {
                line(out, "ld", format!("a,({})", plus("__eb_math_r", byte)));
                line(out, "ld", "c,a");
                line(out, "ld", format!("a,({})", plus("__eb_math_q", byte)));
                line(out, "cp", "c");
                line(out, "jp", format!("c,{skip}"));
                line(out, "jp", format!("nz,{subtract}"));
            }
            label(out, &subtract);
            for byte in 0..size {
                line(out, "ld", format!("a,({})", plus("__eb_math_r", byte)));
                line(out, "ld", "c,a");
                line(out, "ld", format!("a,({})", plus("__eb_math_q", byte)));
                if byte == 0 {
                    line(out, "sub", "c");
                } else {
                    line(out, "sbc", "a,c");
                }
                line(out, "ld", format!("({}),a", plus("__eb_math_q", byte)));
            }
            line(out, "ld", "hl,__eb_math_l");
            line(out, "inc", "(hl)");
            label(out, &skip);
        }
        line(out, "dec", "b");
        line(out, "jp", format!("nz,{repeat}"));
        if signed {
            for (value, flag, suffix) in [
                ("__eb_math_l", "__eb_math_sign_q", "quotient"),
                ("__eb_math_q", "__eb_math_sign_r", "remainder"),
            ] {
                line(out, "ld", format!("a,({flag})"));
                line(out, "or", "a");
                let done = format!("{name}_{suffix}");
                line(out, "jp", format!("z,{done}"));
                negate(out, value, size);
                label(out, &done);
            }
        }
        line(out, "ret", "");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_walk_pricing_includes_only_the_selected_call_saves() {
        // Inspect instruction selection before the independent IR loop
        // rewrite. Both address products fit in a byte. Only the six-shift
        // case is larger than a cursor saved around the predicate call.
        for (stride, count, extra) in [(16, 8, 0), (64, 4, 2)] {
            let source = format!(
                r#"
                #include <stdint.h>
                typedef struct {{ uint8_t tag, x, y, weight, data[{stride}-4]; }} Row;
                Row rows[{count}];
                uint8_t limit;
                static uint8_t matches(const Row *p) {{
                    uint8_t d = p->y - p->x;
                    return d < limit && (p->weight ^ p->y) == limit;
                }}
                static uint8_t lookup(void) {{
                    uint8_t i;
                    for (i = 0; i < {count}; ++i) {{
                        Row *p = &rows[i];
                        if (!(p->tag & 1)) continue;
                        if (matches(p)) return i;
                    }}
                    return 255;
                }}
                uint8_t run(void) {{ return lookup(); }}
                "#
            );
            let program = crate::c99::compile(&source, &[], &["run".into()], true).unwrap();
            let options = EmitOptions {
                call_preservation: false,
                ..Default::default()
            };
            let image = emit_native(&program, options, &mut TrialCache::default()).unwrap();
            let body = &image.function_bodies().unwrap()["lookup"];
            let save = "push hl\n    call __eb_fn_matches\n    pop hl";
            assert_eq!(body.contains(save), extra != 0, "{body}");
            let stack = layout::stack_required(&program).unwrap() + extra;
            assert!(image
                .assembly
                .lines()
                .any(|line| line == format!("__cc8b_stack_required equ {stack}")));
        }
    }

    #[test]
    fn exact_z80_timing_needs_the_instruction_form_and_a_single_path() {
        fn cost(source: &str) -> FunctionCost {
            let code = source.lines().map(machine::Line::parse).collect::<Vec<_>>();
            machine::timing::cost(&code).unwrap()
        }
        // Same size, same instruction count, different execution time.
        let literal = cost("ld hl,1000\nret");
        let read = cost("ld hl,(1000)\nret");
        assert_eq!(
            (literal.bytes, literal.instructions, literal.t_states),
            (4, 2, Some(20))
        );
        assert_eq!(
            (read.bytes, read.instructions, read.t_states),
            (4, 2, Some(26))
        );
        let update = cost("ld a,(1000)\ninc a\nand 15\nld (1000),a\nret");
        assert_eq!(
            (update.bytes, update.instructions, update.t_states),
            (10, 5, Some(47))
        );
        let indexed = cost("ld ix,(1000)\nld a,(ix+2)\ninc (ix-1)\nret");
        assert_eq!(
            (indexed.bytes, indexed.instructions, indexed.t_states),
            (11, 4, Some(72))
        );
        let table = cost("jp (hl) ; cc8b targets: one,two\ntable:\ndw one,two");
        assert_eq!(
            (table.bytes, table.instructions, table.t_states),
            (5, 1, None)
        );
        for code in [
            "jr nz,exit\nexit:\nret",
            "call f\nret",
            "ret z\nret",
            "ldir\nret",
            "nop\ndw 0\nret",
            "ret\nnop\nret",
            "nop",
        ] {
            assert_eq!(cost(code).t_states, None, "{code}");
        }
    }

    fn cleanup(source: &str) -> String {
        machine::clean(
            source,
            &[
                ("__eb_value_f_0".into(), (1024, 2)),
                ("__eb_value_f_1".into(), (1025, 2)),
            ]
            .into_iter()
            .collect(),
            &BTreeSet::new(),
        )
    }

    #[test]
    fn private_snapshot_forwarding_removes_only_redundant_roundtrips() {
        let source="    ld a,7\n    ld (__eb_value_f_0),a\n    ld a,(__eb_value_f_0)\n    ld (__eb_obj_output),a\n";
        assert_eq!(cleanup(source), "    ld a,7\n    ld (__eb_obj_output),a\n");
        let source="    ld hl,123\n    ld (__eb_value_f_0),hl\n    ld hl,(__eb_value_f_0)\n    ld (__eb_obj_output),hl\n";
        assert_eq!(
            cleanup(source),
            "    ld hl,123\n    ld (__eb_obj_output),hl\n"
        );
    }

    #[test]
    fn user_volatile_names_do_not_make_them_compiler_temporaries() {
        let source="    ld a,7\n    ld (__eb_obj_status_value1),a\n    ld a,(__eb_obj_status_value1)\n    ld a,(__eb_obj_status_value1)\n";
        assert_eq!(cleanup(source), source);
    }

    #[test]
    fn aliases_control_flow_and_unknown_instructions_invalidate_facts() {
        for barrier in [
            "ld (hl),b",
            "ld (__eb_value_f_1),a",
            "call __eb_fn_other",
            "join:",
            "ex de,hl",
        ] {
            let source=format!("    ld hl,123\n    ld (__eb_value_f_0),hl\n    {barrier}\n    ld hl,(__eb_value_f_0)\n    ld (__eb_obj_output),hl\n    ld de,__eb_value_f_1\n");
            assert!(
                cleanup(&source).contains("ld hl,(__eb_value_f_0)"),
                "{barrier}"
            );
        }
    }

    #[test]
    fn addressed_private_snapshot_keeps_its_store() {
        let source="    ld a,7\n    ld (__eb_value_f_0),a\n    ld hl,__eb_value_f_0\n    call __eb_fn_read\n";
        assert_eq!(cleanup(source), source);
    }

    #[test]
    fn escaped_comparison_result_is_written_before_branching() {
        let p = Program {
            functions: vec![Function {
                name: "f".into(),
                params: vec![],
                return_type: Some(ValueType::WORD),
                locals: vec![],
                values: vec![ValueType::WORD; 5],
                instructions: vec![
                    Inst::Const { dst: 0, value: 3 },
                    Inst::Const { dst: 1, value: 4 },
                    Inst::Address {
                        dst: 3,
                        address: Address::Value(2),
                    },
                    Inst::Binary {
                        dst: 2,
                        op: Binary::Lt,
                        lhs: 0,
                        rhs: 1,
                    },
                    Inst::Branch {
                        condition: 2,
                        yes: 0,
                        no: 1,
                    },
                    Inst::Label(0),
                    Inst::Jump(1),
                    Inst::Label(1),
                    Inst::Load {
                        dst: 4,
                        address: 3,
                        volatile: false,
                    },
                    Inst::Return(Some(4)),
                ],
            }],
            roots: vec!["f".into()],
            ..Program::default()
        };
        let assembly = emit(&p).unwrap();
        assert!(assembly.contains("ld (__eb_value_f_2),a"));
        assert!(assembly.contains("ld hl,(__eb_value_f_2)"));
    }

    #[test]
    fn nonzero_constant_pointer_offsets_are_immediate_addresses() {
        let p = Program {
            objects: vec![Object {
                placement: Default::default(),
                name: "table".into(),
                data: vec![0; 8],
                relocations: vec![],
                read_only: false,
                alignment: 1,
            }],
            functions: vec![Function {
                name: "f".into(),
                params: vec![],
                return_type: Some(ValueType::WORD),
                locals: vec![],
                values: vec![ValueType::WORD; 3],
                instructions: vec![
                    Inst::Address {
                        dst: 0,
                        address: Address::Global("table".into()),
                    },
                    Inst::Const { dst: 1, value: 3 },
                    Inst::Binary {
                        dst: 2,
                        op: Binary::Add,
                        lhs: 0,
                        rhs: 1,
                    },
                    Inst::Return(Some(2)),
                ],
            }],
            roots: vec!["f".into()],
        };
        let assembly = emit(&p).unwrap();
        assert!(assembly.contains("ld hl,__eb_obj_table+3"));
        assert!(!assembly.contains("ld hl,(__eb_obj_table+3)"));
    }

    #[test]
    fn readonly_alignment_is_explicit_and_padding_remains_in_rom() {
        let mut p=crate::c99::compile("#include <stdint.h>\nconst uint8_t table[2]={1,2}; uint8_t f(void) { return table[0]; }",&[],&["f".into()],false).unwrap();
        p.objects[0].alignment = 16;
        assert!(emit(&p)
            .unwrap()
            .contains("defs (0-$) & 15,0\n__eb_obj_table:"));
    }
}
