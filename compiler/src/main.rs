use eightbit_c::targets::{mos6502, w65816, z80};
use eightbit_c::{compile_with_options, search, CompileOptions};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::ExitCode;

const HELP: &str = "cc8b: a bounded C compiler for 8-bit machines

Usage:
  cc8b [options] input.c output.asm
  cc8b [options] input.c -o output.asm

Options:
  --target CPU       6502 (default), 65816 (both ca65), or z80 (Pasmo)
  -O0, --no-opt      Disable optional optimization passes
  -O1               Enable optimization (default)
  --debug-contracts Check unproved assumptions at runtime (both compilation modes)
  --emit-checked-c   Emit ordinary C with typed contract checks for host testing
  --search MODE     Evolutionary compilation: size or speed (optional)
  --search-budget N Backend evaluations per function, 1..100000 (default 128)
  --seed N          Reproducible search seed, unsigned integer (default 1)
  --entry NAME      Export this root and remove unreachable functions (repeatable)
  --keep-all-functions  Preserve all definitions as exported roots
  --stats           Report bytes, instruction counts, known cycles or T-states and storage
  --no-register-allocation  Disable 6502/65816 allocation or Z80 CFG register passes
  --no-register-abi  Keep static memory arguments/results for private Z80 calls
  --no-private-locals  Disable Z80 nonescaping local promotion
  --no-register-arithmetic  Disable Z80 register arithmetic selection
  --no-instruction-combine  Disable Z80 instruction/address combining
  --no-copy-coalescing  Disable Z80 proven contiguous copy coalescing
  --no-address-retention  Disable Z80 private-memory and pointer retention
  --no-block-search       Disable Z80 CPIR selection for byte searches
  --no-memory-updates  Disable Z80 native memory update selection
  --no-rotate-fusion  Disable Z80 rotate/store/outgoing-bit fusion
  --no-branch-fusion  Disable Z80 conditional fallthrough folding
  --no-global-reuse  Disable Z80 ordinary global-value reuse
  --no-variable-shifts  Disable Z80 register runtime shifts
  --no-expression-reuse  Disable Z80 pure expression reuse
  --no-aggregate-isolation  Disable Z80 aggregate buffer isolation
  --no-spill-promotion  Disable Z80 private-byte register promotion
  --no-spill-webs  Allocate each Z80 spill byte as one lifetime
  --no-indexed-addressing  Disable Z80 IX field addressing
  --no-indexed-trials  Disable Z80 per-window IX cost trials
  --no-switch-tables  Disable native whole-program dense switch tables
  --no-aggregate-returns  Disable Z80 small aggregate register results
  --no-word-promotion  Disable Z80 private-word register promotion
  --no-flag-reuse  Disable Z80 redundant flag-test elimination
  --no-call-preservation  Assume Z80 calls clobber all registers
  --no-aggregate-copy  Disable 6502/65816 aggregate copy coalescing (whole-program only)
  --profile-use     Require an embedded profile for this target and enable outlining
  --no-profile      Ignore embedded profiles, even with --outline
  --outline         Share repeated leaves (whole-program only; 6502/65816 +12 cycles, Z80 +27 T-states per call)
  --whole-program   Compile aggregates, globals and calls with the static native ABI
  -DNAME[=VALUE]     Define a macro for whole-program preprocessing (repeatable)
  --link            Assemble/link a flat native .bin image and layout manifest
  --no-zp-frames    Keep call frames in ordinary RAM (6502/65816 --link)
  --auto-zp         Fit unmarked zero-initialized objects into spare zero page (6502/65816 --link)
  --zp-range A..B   Available zero page, exclusive end (6502/65816 --link, default 0x40..0xf0)
  -o, --output PATH  Write assembly to PATH ('-' writes to stdout)
  -h, --help        Show this help
  --version         Show compiler version

Use '-' as input to read stdin. The kernel subset supports byte/word scalar functions,
branches, loops, inlined helper calls and literal printf specialization.
Whole-program mode adds byte/word/32-bit integers, aggregates and direct calls.
65816 and Z80 always use this whole-program frontend. Both omit evolutionary
search and checked-C output. The 65816 aliases 65c816 and w65c816 select
the 65816 profile and define __CC8B_65816__ as 1.
No floating-point or 64-bit runtime is included. Unsupported types
and formats are errors. Roots default to main, or all functions if main is absent.
6502 kernel ABI: parameters at $20..$3f, scratch $40..$ef, result A or A/X.
The caller must reserve those addresses; this is not an OS-specific ABI.
Whole-program ABI uses exported static argument/result slots and rejects recursion.
65816 uses near JSR/RTS in bank zero. Enter and return in native mode
with E=0, M=X=1, D=DBR=PBR=0 and decimal mode clear.
Z80 exports static slots and uses registers for eligible private calls; no zero-page reserve.
Z80 keeps fixed native selection/cleanup at -O0; optional ABI/CFG passes are disabled.
At -O1 a matching whole-program profile automatically enables guided outlining.
Use --no-profile for a baseline, or --no-profile --outline for size alone.
6502/65816 outlining reserves the stack page ($0100..$01ff), including inactive bytes.
Programs inspecting that page must opt out. Outlining adds one bounded leaf-call level.
The emitted stack bound reserves 16 bytes for caller/interrupt use; this budget
must be honored by the target runtime, not assumed for arbitrary incoming SP.
";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Mos6502,
    W65C816,
    Z80,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProfileMode {
    Auto,
    Require,
    Ignore,
}

struct Options {
    target: Target,
    input: String,
    output: String,
    optimize: bool,
    debug_contracts: bool,
    checked_c: bool,
    stats: bool,
    search: Option<search::Options>,
    roots: Option<Vec<String>>,
    whole_program: bool,
    outline: bool,
    profile: ProfileMode,
    register_allocation: bool,
    register_abi: bool,
    z80_passes: z80::backend::EmitOptions,
    aggregate_copy: bool,
    defines: Vec<(String, String)>,
    link: bool,
    placement: mos6502::backend::Placement,
}

enum Action {
    Compile(Options),
    Help,
    Version,
}

fn parse_zero_page(s: &str) -> Result<mos6502::link::ZeroPage, String> {
    let bound = |value: &str| {
        match value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
        {
            Some(hex) => usize::from_str_radix(hex, 16),
            None => value.parse::<usize>(),
        }
        .map_err(|_| format!("invalid --zp-range bound '{value}' (use decimal or 0x hex)"))
    };
    let (start, end) = s
        .split_once("..")
        .ok_or("--zp-range requires START..END with an exclusive end")?;
    mos6502::link::ZeroPage::new(bound(start)?, bound(end)?)
}

fn parse_options(args: impl Iterator<Item = String>) -> Result<Action, String> {
    let mut args = args.peekable();
    let mut positional = Vec::new();
    let mut output = None;
    let mut target = "6502".to_string();
    let mut optimize = true;
    let mut debug_contracts = false;
    let mut checked_c = false;
    let mut stats = false;
    let mut search_objective = None;
    let mut search_options = search::Options::default();
    let mut search_tuning = false;
    let mut positional_only = false;
    let mut entries = Vec::new();
    let mut keep_all = false;
    let mut whole_program = false;
    let mut outline = false;
    let mut profile = ProfileMode::Auto;
    let mut register_allocation = true;
    let mut register_abi = true;
    let mut z80_passes = z80::backend::EmitOptions::default();
    let mut aggregate_copy = true;
    let mut defines = Vec::new();
    let mut link = false;
    let mut zp_frames = true;
    let mut zero_page = None;
    let mut auto_globals = false;
    while let Some(arg) = args.next() {
        if positional_only {
            positional.push(arg);
            continue;
        }
        match arg.as_str() {
            "--" => positional_only = true,
            "-h" | "--help" => return Ok(Action::Help),
            "--version" => return Ok(Action::Version),
            "-O0" | "--no-opt" => optimize = false,
            "-O1" => optimize = true,
            "--debug-contracts" => debug_contracts = true,
            "--emit-checked-c" => checked_c = true,
            "--stats" => stats = true,
            "--whole-program" => whole_program = true,
            "--outline" => outline = true,
            "--profile-use" | "--no-profile" => {
                let mode = if arg == "--profile-use" {
                    ProfileMode::Require
                } else {
                    ProfileMode::Ignore
                };
                if profile != ProfileMode::Auto && profile != mode {
                    return Err("--profile-use and --no-profile are mutually exclusive".into());
                }
                profile = mode;
            }
            "--no-register-allocation" => register_allocation = false,
            "--no-register-abi" => register_abi = false,
            "--no-private-locals" => z80_passes.private_locals = false,
            "--no-register-arithmetic" => z80_passes.register_arithmetic = false,
            "--no-instruction-combine" => z80_passes.instruction_combine = false,
            "--no-copy-coalescing" => z80_passes.copy_coalescing = false,
            "--no-address-retention" => z80_passes.address_retention = false,
            "--no-block-search" => z80_passes.block_search = false,
            "--no-memory-updates" => z80_passes.memory_updates = false,
            "--no-rotate-fusion" => z80_passes.rotate_fusion = false,
            "--no-branch-fusion" => z80_passes.branch_fusion = false,
            "--no-global-reuse" => z80_passes.global_reuse = false,
            "--no-variable-shifts" => z80_passes.variable_shifts = false,
            "--no-expression-reuse" => z80_passes.expression_reuse = false,
            "--no-aggregate-isolation" => z80_passes.aggregate_isolation = false,
            "--no-spill-promotion" => z80_passes.spill_promotion = false,
            "--no-spill-webs" => z80_passes.spill_webs = false,
            "--no-indexed-addressing" => z80_passes.indexed_addressing = false,
            "--no-indexed-trials" => z80_passes.indexed_trials = false,
            "--no-switch-tables" => z80_passes.switch_tables = false,
            "--no-aggregate-returns" => z80_passes.aggregate_returns = false,
            "--no-word-promotion" => z80_passes.word_promotion = false,
            "--no-call-preservation" => z80_passes.call_preservation = false,
            "--no-flag-reuse" => z80_passes.flag_reuse = false,
            "--no-aggregate-copy" => aggregate_copy = false,
            "--link" => link = true,
            "--no-zp-frames" => zp_frames = false,
            "--auto-zp" => auto_globals = true,
            "--zp-range" => {
                if zero_page.is_some() {
                    return Err("--zp-range may be supplied only once".into());
                }
                let range = args.next().ok_or("--zp-range requires START..END")?;
                zero_page = Some(parse_zero_page(&range)?);
            }
            "-D" => {
                let define = args.next().ok_or("-D needs a macro name")?;
                let (name, value) = define.split_once('=').unwrap_or((&define, "1"));
                defines.push((name.to_string(), value.to_string()));
            }
            "--entry" => {
                let name = args.next().ok_or("--entry needs a function name")?;
                if name.is_empty()
                    || !name.bytes().enumerate().all(|(i, b)| {
                        b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit())
                    })
                {
                    return Err("--entry needs a C function identifier".into());
                }
                if !entries.contains(&name) {
                    entries.push(name);
                }
            }
            "--keep-all-functions" => keep_all = true,
            "--search" => {
                search_objective = Some(match args.next().as_deref() {
                    Some("size") => search::Objective::Size,
                    Some("speed") => search::Objective::Speed,
                    _ => return Err("--search needs 'size' or 'speed'".into()),
                });
            }
            "--search-budget" => {
                search_tuning = true;
                search_options.budget = args
                    .next()
                    .ok_or("--search-budget needs an integer")?
                    .parse()
                    .map_err(|_| "--search-budget needs a positive integer")?;
                if !(1..=search::MAX_BUDGET).contains(&search_options.budget) {
                    return Err(format!(
                        "search budget must be between 1 and {}",
                        search::MAX_BUDGET
                    ));
                }
            }
            "--seed" => {
                search_tuning = true;
                search_options.seed = args
                    .next()
                    .ok_or("--seed needs an integer")?
                    .parse()
                    .map_err(|_| "--seed needs an unsigned 64-bit integer")?;
            }
            "--target" | "-t" => {
                target = args.next().ok_or("--target needs a target name")?;
            }
            "-o" | "--output" => {
                let value = args.next().ok_or("--output needs a file path")?;
                if output.replace(value).is_some() {
                    return Err("output path supplied more than once".into());
                }
            }
            "-" => positional.push(arg),
            _ if arg.starts_with("--target=") => target = arg[9..].to_string(),
            _ if arg.starts_with("-D") => {
                let define = &arg[2..];
                let (name, value) = define.split_once('=').unwrap_or((define, "1"));
                defines.push((name.to_string(), value.to_string()));
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option '{arg}'")),
            _ => positional.push(arg),
        }
    }
    let target = match target.to_ascii_lowercase().as_str() {
        "6502" | "mos6502" => Target::Mos6502,
        "65816" | "65c816" | "w65c816" => Target::W65C816,
        "z80" => Target::Z80,
        _ => {
            return Err(format!(
                "unknown target '{target}'; supported targets: 6502, 65816, z80"
            ))
        }
    };
    whole_program |= matches!(target, Target::Z80 | Target::W65C816);
    if target == Target::W65C816 {
        defines.insert(0, ("__CC8B_65816__".into(), "1".into()));
    }
    if target == Target::Z80 && !aggregate_copy {
        return Err("--no-aggregate-copy requires the 6502/65816 backend".into());
    }
    if !register_abi && target != Target::Z80 {
        return Err("--no-register-abi is currently a Z80-only option".into());
    }
    if target != Target::Z80
        && (!z80_passes.private_locals
            || !z80_passes.register_arithmetic
            || !z80_passes.instruction_combine
            || !z80_passes.copy_coalescing
            || !z80_passes.address_retention
            || !z80_passes.block_search
            || !z80_passes.memory_updates
            || !z80_passes.rotate_fusion
            || !z80_passes.branch_fusion
            || !z80_passes.global_reuse
            || !z80_passes.variable_shifts
            || !z80_passes.expression_reuse
            || !z80_passes.aggregate_isolation
            || !z80_passes.spill_promotion
            || !z80_passes.spill_webs
            || !z80_passes.indexed_trials
            || !z80_passes.indexed_addressing
            || !z80_passes.aggregate_returns
            || !z80_passes.word_promotion
            || !z80_passes.flag_reuse
            || !z80_passes.call_preservation)
    {
        return Err("--no-private-locals, --no-register-arithmetic, --no-instruction-combine, --no-copy-coalescing, --no-address-retention, --no-block-search, --no-memory-updates, --no-rotate-fusion, --no-branch-fusion, --no-global-reuse, --no-variable-shifts, --no-expression-reuse, --no-aggregate-isolation, --no-spill-promotion, --no-spill-webs, --no-indexed-addressing, --no-indexed-trials, --no-aggregate-returns, --no-word-promotion, --no-flag-reuse and --no-call-preservation are Z80-only options".into());
    }
    if search_tuning && search_objective.is_none() {
        return Err("--search-budget and --seed require --search size or --search speed".into());
    }
    if keep_all && !entries.is_empty() {
        return Err("--entry and --keep-all-functions are mutually exclusive".into());
    }
    if search_objective.is_some() && !optimize {
        return Err("--search requires optimization; remove -O0/--no-opt".into());
    }
    if !whole_program && !z80_passes.switch_tables {
        return Err("--no-switch-tables requires --whole-program on 6502".into());
    }
    if !whole_program && !defines.is_empty() {
        return Err("-D requires --whole-program".into());
    }
    if profile == ProfileMode::Require && !whole_program {
        return Err("--profile-use requires --whole-program on 6502".into());
    }
    if outline && !whole_program {
        return Err("--outline requires --whole-program".into());
    }
    if !register_allocation && !whole_program {
        return Err("--no-register-allocation requires --whole-program".into());
    }
    if !aggregate_copy && !whole_program {
        return Err("--no-aggregate-copy requires --whole-program".into());
    }
    if link && !whole_program {
        return Err("--link requires --whole-program".into());
    }
    if auto_globals && (!link || target == Target::Z80) {
        return Err("--auto-zp requires --target 6502 or 65816 and --link".into());
    }
    if zero_page.is_some() && (!link || target == Target::Z80) {
        return Err("--zp-range requires --target 6502 or 65816 and --link".into());
    }
    if !zp_frames && (!link || target == Target::Z80) {
        return Err("--no-zp-frames requires --target 6502 or 65816 and --link".into());
    }
    if whole_program && (checked_c || search_objective.is_some()) {
        return Err(
            "whole-program mode does not yet support checked C output or evolutionary selection"
                .into(),
        );
    }
    let expected = if output.is_some() { 1 } else { 2 };
    if positional.len() != expected {
        return Err("expected an input C path and an output assembly path (see --help)".into());
    }
    let input = positional.remove(0);
    let output = output.unwrap_or_else(|| positional.remove(0));
    if link
        && Path::new(&output)
            .extension()
            .is_none_or(|extension| extension != "bin")
    {
        return Err("--link output must be a .bin path".into());
    }
    if input != "-" && output != "-" {
        let mut artifacts = vec![Path::new(&output).to_path_buf()];
        if link {
            let extensions: &[&str] = match target {
                Target::Mos6502 | Target::W65C816 => {
                    &["asm", "o", "cfg", "map", "lbl", "data.bin", "json"]
                }
                Target::Z80 => &["asm", "lbl", "data.bin", "json"],
            };
            artifacts.extend(
                extensions
                    .iter()
                    .map(|extension| Path::new(&output).with_extension(extension)),
            );
        }
        let identical = artifacts.iter().any(|artifact| {
            Path::new(&input) == artifact
                || match (fs::canonicalize(&input), fs::canonicalize(artifact)) {
                    (Ok(a), Ok(b)) => a == b,
                    _ => false,
                }
        });
        if identical {
            return Err("input and output must be different files".into());
        }
    }
    Ok(Action::Compile(Options {
        target,
        input,
        output,
        optimize,
        debug_contracts,
        checked_c,
        stats,
        search: search_objective.map(|objective| search::Options {
            objective,
            ..search_options
        }),
        roots: if keep_all || !entries.is_empty() {
            Some(entries)
        } else {
            None
        },
        whole_program,
        outline,
        profile,
        register_allocation,
        register_abi,
        z80_passes,
        aggregate_copy,
        defines,
        link,
        placement: mos6502::backend::Placement {
            page: zero_page.unwrap_or_default(),
            zp_frames,
            auto_globals,
        },
    }))
}

fn run(options: Options) -> Result<(), String> {
    let source = if options.input == "-" {
        let mut source = String::new();
        io::stdin()
            .read_to_string(&mut source)
            .map_err(|error| format!("stdin: {error}"))?;
        source
    } else {
        fs::read_to_string(&options.input).map_err(|error| format!("{}: {error}", options.input))?
    };
    if options.whole_program {
        use mos6502::backend;
        let program = eightbit_c::c99::compile_with_options(
            &source,
            &options.defines,
            options.roots.as_deref(),
            options.optimize,
            options.debug_contracts,
        )
        .map_err(|error| format!("{}: {error}", options.input))?;
        let cpu = match options.target {
            Target::Z80 => "z80",
            Target::Mos6502 => "6502",
            Target::W65C816 => "65816",
        };
        use eightbit_c::profile::Profile;
        let profile = match options.profile {
            ProfileMode::Require => Profile::from_source(&source, cpu, &program).map(Some),
            ProfileMode::Auto if options.optimize => Profile::discover(&source, cpu, &program),
            ProfileMode::Ignore | ProfileMode::Auto => Ok(None),
        }
        .map_err(|e| format!("{}: {e}", options.input))?;
        if let Some(selected) = &profile {
            if options.stats {
                eprintln!("{cpu} profile: {}", selected.summary());
            }
        }
        // Keep the unprofiled default unchanged, including its stack budget.
        let outline = options.outline || profile.is_some();
        let profile = profile.unwrap_or_default();
        let assembly = match options.target {
            Target::Mos6502 | Target::W65C816 => {
                let passes = backend::EmitOptions {
                    outline,
                    register_allocation: options.optimize && options.register_allocation,
                    aggregate_copy: options.optimize && options.aggregate_copy,
                    switch_tables: options.optimize && options.z80_passes.switch_tables,
                };
                if options.link {
                    let flat = if options.target == Target::W65C816 {
                        w65816::emit_placed(
                            &program,
                            passes,
                            &profile,
                            options.optimize,
                            options.placement,
                        )?
                    } else {
                        backend::emit_placed(&program, passes, &profile, options.placement)?
                    };
                    if let Some(spill) = flat.frame_spill {
                        eprintln!(
                            "cc8b: warning: {cpu} ZERO PAGE OVERFLOW\n  Call frames need {} bytes. Only {} bytes remain after scratch, globals and alignment.\n  All call frames moved to ordinary RAM. Code size and execution time may increase.",
                            spill.required, spill.available
                        );
                    }
                    flat.assembly
                } else if options.target == Target::W65C816 {
                    w65816::emit_65816_with_profile(
                        &program,
                        passes,
                        &profile,
                        false,
                        options.optimize,
                    )?
                } else {
                    backend::emit_with_profile(&program, passes, &profile)?
                }
            }
            Target::Z80 => {
                let mut passes = options.z80_passes;
                passes.register_abi = options.register_abi;
                passes.cfg_registers = options.register_allocation;
                passes.call_preservation &= passes.cfg_registers;
                if !options.optimize {
                    passes = z80::backend::EmitOptions::for_optimization(false);
                }
                passes.outline = outline;
                let native = z80::backend::emit_with_profile(&program, passes, &profile)?;
                if options.stats {
                    if let Some(costs) = native.function_costs() {
                        for (name, cost) in costs {
                            eprintln!(
                                "{name}: {} code bytes; {} instructions; T-states {}",
                                cost.bytes,
                                cost.instructions,
                                cycle_text(cost.t_states)
                            );
                        }
                    }
                    if let (Some(bytes), Some(count)) =
                        (native.code_bytes(), native.code_instructions())
                    {
                        eprintln!("Z80 CODE: {bytes} bytes; {count} static instructions including shared helpers");
                    }
                }
                native.assembly
            }
        };
        let report_size = |linked_bytes: Option<usize>| {
            let stats = match options.target {
                Target::Mos6502 => backend::image_stats(&assembly),
                Target::W65C816 => w65816::image_stats_65816(&assembly),
                Target::Z80 => None, // Reported by the Z80 emitter above.
            };
            if let Some((estimate, _, count)) = stats {
                let bytes = linked_bytes.unwrap_or(estimate);
                eprintln!("{cpu} CODE: {bytes} bytes; {count} static instructions; measure cycles on the executed path");
            }
        };
        if options.stats {
            if !options.link {
                report_size(None);
            }
            eprintln!(
                "whole program: {} functions, {} objects, {} object bytes; static nonrecursive ABI",
                program.functions.len(),
                program.objects.len(),
                program.objects.iter().map(|o| o.data.len()).sum::<usize>()
            );
        }
        if options.link {
            let report = match options.target {
                Target::Mos6502 | Target::W65C816 => {
                    let (report, bytes) = mos6502::link::build_in(
                        &assembly,
                        Path::new(&options.output),
                        &program.roots,
                        options.placement.page,
                    )?;
                    if options.stats {
                        report_size(Some(bytes));
                    }
                    report
                }
                Target::Z80 => {
                    z80::link::build(&assembly, Path::new(&options.output), &program.roots)?
                }
            };
            eprintln!("{report}");
            return Ok(());
        }
        if options.output == "-" {
            io::stdout()
                .write_all(assembly.as_bytes())
                .map_err(|e| format!("stdout: {e}"))?;
        } else {
            fs::write(&options.output, assembly).map_err(|e| format!("{}: {e}", options.output))?;
        }
        return Ok(());
    }
    let mut program = compile_with_options(
        &source,
        &CompileOptions {
            optimize: options.optimize,
            debug_contracts: options.debug_contracts,
            roots: options.roots,
        },
    )
    .map_err(|diagnostic| format!("{}:{}", options.input, diagnostic.render(&source)))?;
    if options.checked_c {
        if options.search.is_some() {
            return Err("--emit-checked-c cannot be combined with native code search".into());
        }
        let checked = eightbit_c::contracts::checked_c(&source)
            .map_err(|diagnostic| format!("{}:{}", options.input, diagnostic.render(&source)))?;
        if options.output == "-" {
            io::stdout()
                .write_all(checked.as_bytes())
                .map_err(|e| format!("stdout: {e}"))?;
        } else {
            fs::write(&options.output, checked).map_err(|e| format!("{}: {e}", options.output))?;
        }
        return Ok(());
    }
    let reports = if let Some(search_options) = options.search {
        let searched = search::optimize_program(&program, &search_options)?;
        program = searched.program;
        searched.reports
    } else {
        Vec::new()
    };
    if !options.stats {
        for report in &reports {
            if report.requested_objective != report.effective_objective {
                eprintln!(
                    "_{} search: speed fell back to size because static cycles are unknown",
                    report.name
                );
            }
        }
    }
    let policy = if !options.optimize {
        mos6502::SelectionPolicy::Generic
    } else {
        options
            .search
            .map_or(mos6502::SelectionPolicy::Best, |options| {
                options.selection_policy()
            })
    };
    let output = mos6502::emit_program_with_selection(&program, options.optimize, policy)?;
    if options.output == "-" {
        io::stdout()
            .write_all(output.assembly.as_bytes())
            .map_err(|error| format!("stdout: {error}"))?;
    } else {
        fs::write(&options.output, &output.assembly)
            .map_err(|error| format!("{}: {error}", options.output))?;
    }
    if options.stats {
        if output.data_bytes != 0 {
            eprintln!("{} initialized array bytes (separate from instruction bytes and zero-page scratch)", output.data_bytes);
        }
        for report in reports {
            let objective = match report.effective_objective {
                search::Objective::Size => "size",
                search::Objective::Speed => "speed",
            };
            let fallback = if report.requested_objective != report.effective_objective {
                "; speed fell back to size because static cycles are unknown"
            } else {
                ""
            };
            let baseline_cycles = cycle_text(report.baseline.cycles);
            let winner_cycles = cycle_text(report.winner.cycles);
            eprintln!(
                "_{} search: {} backend evaluations; {} proposals; {} rejected; objective {}; {} -> {} bytes; cycles {} -> {}; scratch {} -> {} bytes{}",
                report.name, report.evaluations, report.proposals, report.rejected, objective,
                report.baseline.code_bytes, report.winner.code_bytes,
                baseline_cycles, winner_cycles,
                report.baseline.scratch_bytes, report.winner.scratch_bytes, fallback
            );
        }
        for function in output.functions {
            let cycles = cycle_text(function.cycles);
            eprintln!(
                "_{}: {} instruction bytes; cycles {}; arguments {} bytes; scratch {} bytes; selected {} bytes; {} static instructions; assembly removed {} instructions; lowering {} (candidate {}, {} considered)",
                function.name,
                function.code_bytes,
                cycles,
                function.argument_bytes,
                function.scratch_bytes,
                function.selected_code_bytes,
                function.instructions,
                function.assembly_instructions_removed,
                function.selection_name,
                function.selected_candidate,
                function.selection_candidates
            );
        }
    }
    Ok(())
}

fn cycle_text(cycles: Option<u32>) -> String {
    cycles.map_or_else(|| "data-dependent".to_string(), |n| n.to_string())
}

fn main() -> ExitCode {
    let action = match parse_options(env::args().skip(1)) {
        Ok(action) => action,
        Err(error) => {
            eprintln!("cc8b: {error}");
            return ExitCode::from(2);
        }
    };
    match action {
        Action::Help => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Action::Version => {
            println!("cc8b {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Action::Compile(options) => match run(options) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("cc8b: {error}");
                ExitCode::from(1)
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn options(args: &[&str]) -> Result<Action, String> {
        parse_options(args.iter().map(|arg| arg.to_string()))
    }
    #[test]
    fn page_ranges_are_checked_before_compilation() {
        for s in ["0..256", "0x40..0xF0", "235..0X100"] {
            assert!(parse_zero_page(s).is_ok(), "{s}");
        }
        for s in [
            "0",
            "..256",
            "0..",
            "1..0",
            "28..28",
            "0..257",
            "0..20",
            "-1..256",
            "0xXX..0xf0",
            "0..1..2",
        ] {
            assert!(parse_zero_page(s).is_err(), "{s}");
        }
        for args in [
            vec!["--whole-program", "--zp-range", "0..256", "a.c", "a.asm"],
            vec![
                "--whole-program",
                "--link",
                "--target",
                "z80",
                "--zp-range",
                "0..256",
                "a.c",
                "a.bin",
            ],
            vec![
                "--whole-program",
                "--link",
                "--zp-range",
                "20..80",
                "--zp-range",
                "40..160",
                "a.c",
                "a.bin",
            ],
        ] {
            assert!(
                options(&args).err().unwrap().contains("--zp-range"),
                "{args:?}"
            );
        }
    }

    #[test]
    fn automatic_page_placement_requires_a_known_flat_layout() {
        for args in [
            vec!["--whole-program", "--auto-zp", "a.c", "a.asm"],
            vec![
                "--whole-program",
                "--link",
                "--target",
                "z80",
                "--auto-zp",
                "a.c",
                "a.bin",
            ],
        ] {
            assert!(
                options(&args).err().unwrap().contains("--auto-zp"),
                "{args:?}"
            );
        }
    }

    #[test]
    fn accepts_explicit_output_and_target() {
        let Action::Compile(result) =
            options(&["--target", "6502", "--stats", "-O0", "a.c", "-o", "b.asm"]).unwrap()
        else {
            panic!()
        };
        assert_eq!(result.input, "a.c");
        assert_eq!(result.output, "b.asm");
        assert!(result.stats);
        assert!(!result.optimize);
    }
    #[test]
    fn rejects_unknown_and_ambiguous_invocations() {
        assert!(options(&["--target", "6809", "a.c", "b.asm"])
            .err()
            .unwrap()
            .contains("unknown target"));
        assert!(options(&["a.c", "a.c"]).is_err());
        assert!(options(&["a.c", "b.asm", "-o", "c.asm"]).is_err());
        assert!(options(&["--target"]).is_err());
        assert!(options(&["--unknown"]).is_err());
    }
    #[test]
    fn aliases_select_native_65816_and_shared_whole_program_passes() {
        for target in ["65816", "65C816", "W65c816"] {
            let Action::Compile(result) = options(&[
                "-t",
                target,
                "-DFIRST=3",
                "--link",
                "--no-aggregate-copy",
                "--no-register-allocation",
                "--no-switch-tables",
                "--debug-contracts",
                "--entry",
                "tick",
                "driver.c",
                "driver.bin",
            ])
            .unwrap() else {
                panic!()
            };
            assert_eq!(result.target, Target::W65C816);
            assert!(result.whole_program && result.link && result.debug_contracts);
            assert!(!result.aggregate_copy && !result.register_allocation);
            assert!(!result.z80_passes.switch_tables);
            assert_eq!(result.roots, Some(vec!["tick".to_owned()]));
            assert_eq!(
                result.defines,
                [
                    ("__CC8B_65816__".into(), "1".into()),
                    ("FIRST".into(), "3".into())
                ]
            );
        }
        for flag in [
            "--no-register-abi",
            "--no-indexed-trials",
            "--emit-checked-c",
        ] {
            assert!(options(&["--target=65816", flag, "a.c", "a.asm"]).is_err());
        }
        assert!(options(&["--target=65816", "--search", "size", "a.c", "a.asm"]).is_err());
        for path in [
            "a.asm",
            "a.o",
            "a.cfg",
            "a.map",
            "a.lbl",
            "a.data.bin",
            "a.json",
        ] {
            assert!(
                options(&["--target=65816", "--link", path, "a.bin"]).is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn z80_uses_shared_whole_program_frontend_and_rejects_6502_passes() {
        let Action::Compile(result) =
            options(&["--target=Z80", "--link", "-DVALUE=42", "a.c", "b.bin"]).unwrap()
        else {
            panic!()
        };
        assert_eq!(result.target, Target::Z80);
        assert!(result.whole_program && result.link);
        assert!(
            options(&["--target", "z80", "--no-aggregate-copy", "a.c", "b.asm"])
                .err()
                .unwrap()
                .contains("6502/65816")
        );
        assert!(options(&["--target", "z80", "--outline", "a.c", "b.asm"]).is_ok());
        for args in [vec!["--search", "size"], vec!["--emit-checked-c"]] {
            let mut all = vec!["--target", "z80"];
            all.extend(args);
            all.extend(["a.c", "b.asm"]);
            assert!(options(&all).is_err());
        }
    }
    #[test]
    fn z80_abi_and_cfg_register_passes_can_be_disabled_independently() {
        for (flags, abi, cfg) in [
            (vec![], true, true),
            (vec!["--no-register-abi"], false, true),
            (vec!["--no-register-allocation"], true, false),
            (
                vec!["--no-register-abi", "--no-register-allocation"],
                false,
                false,
            ),
        ] {
            let mut args = vec!["--target", "z80"];
            args.extend(flags);
            args.extend(["a.c", "b.asm"]);
            let Action::Compile(result) = options(&args).unwrap() else {
                panic!()
            };
            assert_eq!(result.register_abi, abi);
            assert_eq!(result.register_allocation, cfg);
            assert!(result.whole_program);
        }
        assert!(options(&["--no-register-abi", "a.c", "b.asm"])
            .err()
            .unwrap()
            .contains("Z80-only"));
    }
    #[test]
    fn z80_rom_comparison_passes_have_independent_controls() {
        for (index, flag) in [
            "--no-private-locals",
            "--no-register-arithmetic",
            "--no-instruction-combine",
            "--no-copy-coalescing",
            "--no-address-retention",
            "--no-block-search",
            "--no-memory-updates",
            "--no-rotate-fusion",
            "--no-branch-fusion",
            "--no-global-reuse",
            "--no-variable-shifts",
            "--no-expression-reuse",
            "--no-aggregate-isolation",
            "--no-spill-promotion",
            "--no-spill-webs",
            "--no-indexed-addressing",
            "--no-indexed-trials",
            "--no-switch-tables",
            "--no-aggregate-returns",
            "--no-word-promotion",
            "--no-flag-reuse",
            "--no-call-preservation",
        ]
        .into_iter()
        .enumerate()
        {
            let Action::Compile(result) =
                options(&["--target", "z80", flag, "a.c", "b.asm"]).unwrap()
            else {
                panic!()
            };
            let passes = result.z80_passes;
            for (slot, enabled) in [
                passes.private_locals,
                passes.register_arithmetic,
                passes.instruction_combine,
                passes.copy_coalescing,
                passes.address_retention,
                passes.block_search,
                passes.memory_updates,
                passes.rotate_fusion,
                passes.branch_fusion,
                passes.global_reuse,
                passes.variable_shifts,
                passes.expression_reuse,
                passes.aggregate_isolation,
                passes.spill_promotion,
                passes.spill_webs,
                passes.indexed_addressing,
                passes.indexed_trials,
                passes.switch_tables,
                passes.aggregate_returns,
                passes.word_promotion,
                passes.flag_reuse,
                passes.call_preservation,
            ]
            .into_iter()
            .enumerate()
            {
                assert_eq!(enabled, slot != index);
            }
            let error = options(&[flag, "a.c", "b.asm"]).err().unwrap();
            if flag == "--no-switch-tables" {
                assert!(error.contains("--whole-program"));
                let Action::Compile(mos) =
                    options(&["--whole-program", flag, "a.c", "b.asm"]).unwrap()
                else {
                    panic!()
                };
                assert!(!mos.z80_passes.switch_tables);
            } else {
                assert!(error.contains("Z80-only"));
            }
        }
    }
    #[test]
    fn outlining_requires_explicit_whole_program_profile() {
        assert!(options(&["--outline", "a.c", "a.asm"]).is_err());
        let Action::Compile(default) = options(&["--whole-program", "a.c", "a.asm"]).unwrap()
        else {
            panic!()
        };
        assert!(!default.outline);
        let Action::Compile(size) =
            options(&["--whole-program", "--outline", "-O0", "a.c", "a.asm"]).unwrap()
        else {
            panic!()
        };
        assert!(size.outline && !size.optimize);
    }
    #[test]
    fn register_allocation_can_be_disabled_for_controlled_comparisons() {
        assert!(options(&["--no-register-allocation", "a.c", "a.asm"]).is_err());
        let Action::Compile(default) = options(&["--whole-program", "a.c", "a.asm"]).unwrap()
        else {
            panic!()
        };
        assert!(default.register_allocation);
        let Action::Compile(disabled) = options(&[
            "--whole-program",
            "--no-register-allocation",
            "a.c",
            "a.asm",
        ])
        .unwrap() else {
            panic!()
        };
        assert!(!disabled.register_allocation);
    }
    #[test]
    fn explicit_bss_frames_require_a_flat_6502_or_65816_image() {
        assert!(options(&["--whole-program", "--no-zp-frames", "core.c", "core.asm"]).is_err());
        for cpu in ["6502", "65816", "z80"] {
            let result = options(&[
                "--target",
                cpu,
                "--whole-program",
                "--link",
                "--no-zp-frames",
                "core.c",
                "core.bin",
            ]);
            assert_eq!(result.is_ok(), cpu != "z80");
        }
    }
    #[test]
    fn whole_program_defines_and_linking_are_explicit() {
        let Action::Compile(result) = options(&[
            "--whole-program",
            "--link",
            "-DSMALL_DEVICE",
            "-D",
            "NDEBUG=1",
            "--entry",
            "device_poll",
            "core.c",
            "core.bin",
        ])
        .unwrap() else {
            panic!()
        };
        assert!(result.whole_program && result.link);
        assert_eq!(
            result.defines,
            [
                ("SMALL_DEVICE".into(), "1".into()),
                ("NDEBUG".into(), "1".into())
            ]
        );
        assert_eq!(result.roots, Some(vec!["device_poll".into()]));
        assert!(options(&["-DX", "core.c", "core.asm"]).is_err());
        assert!(options(&["--link", "core.c", "core.bin"]).is_err());
        assert!(options(&["--whole-program", "--link", "core.c", "core.asm"]).is_err());
        assert!(options(&["--whole-program", "--search", "size", "core.c", "core.asm"]).is_err());
    }
}
