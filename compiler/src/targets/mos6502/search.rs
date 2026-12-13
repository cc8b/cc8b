//! Bounded evolutionary compilation of pure scalar functions.
//!
//! A genome controls topological instruction scheduling and operand order for
//! commutative operations. It never mutates constants, types, dependencies, or
//! observable operations. Every candidate therefore has the same defined C
//! semantics by construction; sampled execution is regression testing, not the
//! acceptance criterion. Future memory/call instructions require new legality
//! analysis before they may participate in this search.
//!
//! Fitness comes from the final machine code after the assembly optimizer. The
//! ordinary compilation is always retained, so search cannot worsen the chosen
//! objective. Fixed seeds, evaluation budgets, and stable tie breaks make both
//! successful searches and failures reproducible.

use crate::ir::{BinOp, Function, InstKind, Program, Type};
use crate::mos6502::{self, FunctionStats};
use std::collections::{BTreeSet, HashSet};

const POPULATION: usize = 16;
pub const MAX_BUDGET: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Objective {
    Size,
    Speed,
}

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Maximum actual backend evaluations per function, including the baseline.
    pub budget: usize,
    pub seed: u64,
    pub objective: Objective,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            budget: 128,
            seed: 1,
            objective: Objective::Size,
        }
    }
}

impl Options {
    /// Use the same objective inside instruction selection and when emitting the
    /// winning program, so a larger/faster lowering is not lost at either stage.
    pub fn selection_policy(&self) -> mos6502::SelectionPolicy {
        match self.objective {
            Objective::Size => mos6502::SelectionPolicy::Best,
            Objective::Speed => mos6502::SelectionPolicy::Fastest,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Report {
    pub name: String,
    pub evaluations: usize,
    pub proposals: usize,
    pub rejected: usize,
    pub requested_objective: Objective,
    /// Speed falls back explicitly to size when exact static cycles are unknown.
    pub effective_objective: Objective,
    pub baseline: FunctionStats,
    pub winner: FunctionStats,
}

#[derive(Clone, Debug)]
pub struct Output {
    pub program: Program,
    pub reports: Vec<Report>,
}

#[derive(Clone, Debug)]
struct Genome {
    priority: Vec<u32>,
    swap: Vec<bool>,
}

impl Genome {
    fn baseline(count: usize) -> Self {
        Self {
            priority: (0..count as u32).collect(),
            swap: vec![false; count],
        }
    }

    fn random(count: usize, rng: &mut Rng) -> Self {
        Self {
            priority: (0..count).map(|_| rng.next() as u32).collect(),
            swap: (0..count).map(|_| rng.next() & 1 != 0).collect(),
        }
    }

    fn breed(a: &Self, b: &Self, rng: &mut Rng) -> Self {
        let count = a.priority.len();
        let cut = rng.index(count + 1);
        let mut child = a.clone();
        child.priority[cut..].copy_from_slice(&b.priority[cut..]);
        child.swap[cut..].copy_from_slice(&b.swap[cut..]);
        // Change at least one gene; invalid schedules cannot result because the
        // scheduler only chooses instructions whose dependencies are available.
        for _ in 0..1 + rng.index(4) {
            let index = rng.index(count);
            child.priority[index] = rng.next() as u32;
            child.swap[index] = !child.swap[index];
        }
        child
    }
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        Self(if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        })
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn index(&mut self, count: usize) -> usize {
        (self.next() % count as u64) as usize
    }
}

#[derive(Clone)]
struct Individual {
    genome: Genome,
    function: Function,
    stats: FunctionStats,
    ordinal: usize,
}

/// The tie breaks are part of the reproducibility contract. Unknown cycles are
/// never reported as an estimate; they only sort after a known equal-size cost.
fn fitness(stats: &FunctionStats, objective: Objective) -> (u32, u32, u16) {
    let cycles = stats.cycles.unwrap_or(u32::MAX);
    match objective {
        Objective::Size => (stats.code_bytes, cycles, stats.scratch_bytes),
        Objective::Speed => (cycles, stats.code_bytes, stats.scratch_bytes),
    }
}

fn validate(function: &Function) -> Result<(), String> {
    if function.return_value >= function.instructions.len() {
        return Err("search requires a valid return value".into());
    }
    for (id, inst) in function.instructions.iter().enumerate() {
        if id != inst.dest || inst.kind.operands().iter().any(|&operand| operand >= id) {
            return Err("search requires dense SSA definitions before uses".into());
        }
        // Deliberately exhaustive: adding side effects to IR must trigger a
        // review of scheduling legality rather than silently allowing motion.
        match inst.kind {
            InstKind::Param(_)
            | InstKind::Const(_)
            | InstKind::Cast(_)
            | InstKind::Unary { .. }
            | InstKind::Binary { .. } => {}
        }
    }
    Ok(())
}

/// Ready-list scheduling preserves every dependency and then rebuilds dense
/// value IDs. Argument declarations and their ABI order are never reordered.
fn materialize(original: &Function, genome: &Genome) -> Function {
    let count = original.instructions.len();
    let mut pending = vec![0; count];
    let mut users = vec![Vec::new(); count];
    let mut ready = BTreeSet::new();
    for inst in &original.instructions {
        let operands = inst.kind.operands();
        pending[inst.dest] = operands.len();
        for source in operands {
            users[source].push(inst.dest);
        }
        if pending[inst.dest] == 0 {
            ready.insert((genome.priority[inst.dest], inst.dest));
        }
    }
    let mut output = original.clone();
    output.instructions.clear();
    let mut map = vec![0; count];
    while let Some((_, old_id)) = ready.pop_first() {
        let mut inst = original.instructions[old_id].clone();
        inst.dest = output.instructions.len();
        inst.kind = inst.kind.remap(&map);
        if genome.swap[old_id] {
            if let InstKind::Binary { op, lhs, rhs } = &mut inst.kind {
                if matches!(
                    op,
                    BinOp::Add | BinOp::Mul | BinOp::And | BinOp::Or | BinOp::Xor
                ) {
                    std::mem::swap(lhs, rhs);
                }
            }
        }
        map[old_id] = inst.dest;
        output.instructions.push(inst);
        for &user in &users[old_id] {
            pending[user] -= 1;
            if pending[user] == 0 {
                ready.insert((genome.priority[user], user));
            }
        }
    }
    debug_assert_eq!(output.instructions.len(), count);
    output.return_value = map[original.return_value];
    output
}

fn key(function: &Function) -> Vec<(Type, InstKind)> {
    function
        .instructions
        .iter()
        .map(|i| (i.ty, i.kind.clone()))
        .collect()
}

fn measure(
    function: &Function,
    arrays: &[crate::ir::Array],
    options: &Options,
) -> Result<FunctionStats, String> {
    let mut output = mos6502::emit_program_with_selection(
        &Program {
            functions: vec![function.clone()],
            arrays: arrays.to_vec(),
        },
        true,
        options.selection_policy(),
    )?;
    Ok(output.functions.remove(0))
}

fn search_function(
    original: &Function,
    arrays: &[crate::ir::Array],
    options: &Options,
) -> Result<(Function, Report), String> {
    if original.cfg.is_some() {
        // Pure-expression genomes cannot cross branches, stores, or output.
        // Keep the already optimized CFG until a CFG-aware genome is available.
        let stats = measure(original, arrays, options)?;
        return Ok((
            original.clone(),
            Report {
                name: original.name.clone(),
                evaluations: 1,
                proposals: 0,
                rejected: 0,
                requested_objective: options.objective,
                effective_objective: if stats.cycles.is_none() {
                    Objective::Size
                } else {
                    options.objective
                },
                baseline: stats.clone(),
                winner: stats,
            },
        ));
    }
    validate(original)?;
    let baseline = measure(original, arrays, options)?;
    let effective = if options.objective == Objective::Speed && baseline.cycles.is_none() {
        Objective::Size
    } else {
        options.objective
    };
    let mut report = Report {
        name: original.name.clone(),
        evaluations: 1,
        proposals: 0,
        rejected: 0,
        requested_objective: options.objective,
        effective_objective: effective,
        baseline: baseline.clone(),
        winner: baseline.clone(),
    };
    let mut population = vec![Individual {
        genome: Genome::baseline(original.instructions.len()),
        function: original.clone(),
        stats: baseline,
        ordinal: 0,
    }];
    // Constants and direct parameter returns have no choices to evolve. Avoid
    // burning even the bounded proposal budget on this common degenerate case.
    if original.instructions.len() == 1 {
        return Ok((original.clone(), report));
    }
    let mut seen = HashSet::new();
    seen.insert(key(original));
    // A stable per-name seed keeps unrelated function additions from perturbing
    // an existing search. HashSet is used only for membership, never iteration.
    let seed = original.name.bytes().fold(options.seed, |seed, c| {
        seed.wrapping_mul(0x100_0000_01b3) ^ u64::from(c)
    });
    let mut rng = Rng::new(seed);
    let proposal_limit = options.budget * 8;
    while report.evaluations < options.budget && report.proposals < proposal_limit {
        report.proposals += 1;
        let genome = if population.len() < 4 || report.proposals.is_multiple_of(8) {
            Genome::random(original.instructions.len(), &mut rng)
        } else {
            // Two-way tournaments favor successful parents without eliminating
            // diversity. One-point crossover is followed by small mutations.
            let a = rng.index(population.len()).min(rng.index(population.len()));
            let b = rng.index(population.len()).min(rng.index(population.len()));
            Genome::breed(&population[a].genome, &population[b].genome, &mut rng)
        };
        let function = materialize(original, &genome);
        if !seen.insert(key(&function)) {
            continue;
        }
        report.evaluations += 1;
        let stats = match measure(&function, arrays, options) {
            Ok(stats) => stats,
            // A schedule can exhaust finite zero page. It is not allowed to
            // replace a working baseline or abort the entire compilation.
            Err(_) => {
                report.rejected += 1;
                continue;
            }
        };
        population.push(Individual {
            genome,
            function,
            stats,
            ordinal: report.evaluations,
        });
        population.sort_by_key(|i| (fitness(&i.stats, effective), i.ordinal));
        population.truncate(POPULATION);
    }
    let winner = population.remove(0);
    report.winner = winner.stats;
    Ok((winner.function, report))
}

/// Recompile each function within its own budget, retaining the best result.
/// This currently searches scheduling and commutative choices only. It is not
/// arbitrary assembly synthesis, and does not promise a globally optimal result.
pub fn optimize_program(program: &Program, options: &Options) -> Result<Output, String> {
    if !(1..=MAX_BUDGET).contains(&options.budget) {
        return Err(format!("search budget must be between 1 and {MAX_BUDGET}"));
    }
    let mut output = Output {
        program: Program {
            functions: Vec::new(),
            arrays: program.arrays.clone(),
        },
        reports: Vec::new(),
    };
    for original in &program.functions {
        let (function, report) = search_function(original, &program.arrays, options)?;
        output.program.functions.push(function);
        output.reports.push(report);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{compile, ir};

    const SOURCE: &str = "uint16_t f(uint16_t a, uint16_t b) { uint16_t p=a+1u; uint16_t q=b+2u; uint16_t r=a^3u; uint16_t s=b^4u; return (p+q)^(r+s); }";

    #[test]
    fn genomes_preserve_dependencies_types_and_original_semantics() {
        let source =
            "uint16_t f(uint8_t a,uint8_t b){uint16_t p=a*17u;uint16_t q=b*31u;return ((p-q)>>3)^((p+q)<<1);}";
        let original = compile(source, true).unwrap();
        let f = &original.functions[0];
        let mut rng = Rng::new(42);
        for _ in 0..16 {
            let candidate = materialize(f, &Genome::random(f.instructions.len(), &mut rng));
            validate(&candidate).unwrap();
            assert_eq!(candidate.params, f.params);
            for a in 0..=255 {
                for b in [0, 1, 7, 127, 128, 254, 255] {
                    assert_eq!(ir::evaluate(&candidate, &[a, b]), ir::evaluate(f, &[a, b]));
                }
            }
        }
    }

    #[test]
    fn fixed_seed_reproduces_winner_and_respects_evaluation_budget() {
        let p = compile(SOURCE, true).unwrap();
        let options = Options {
            budget: 64,
            seed: 123,
            objective: Objective::Size,
        };
        let a = optimize_program(&p, &options).unwrap();
        let b = optimize_program(&p, &options).unwrap();
        assert_eq!(a.program, b.program);
        assert_eq!(a.reports[0].evaluations, b.reports[0].evaluations);
        assert_eq!(a.reports[0].evaluations, 64);
        assert!(a.reports[0].proposals <= 64 * 8);
        assert!(
            fitness(&a.reports[0].winner, Objective::Size)
                <= fitness(&a.reports[0].baseline, Objective::Size)
        );
        for x in [0, 1, 255, 256, 32767, 32768, 65535] {
            for y in [0, 1, 255, 256, 32767, 32768, 65535] {
                assert_eq!(
                    ir::evaluate(&a.program.functions[0], &[x, y]),
                    ir::evaluate(&p.functions[0], &[x, y])
                );
            }
        }
    }

    #[test]
    fn baseline_is_retained_and_degenerate_search_terminates() {
        let p = compile(SOURCE, true).unwrap();
        let one = optimize_program(
            &p,
            &Options {
                budget: 1,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(p, one.program);
        assert_eq!(one.reports[0].evaluations, 1);
        let constant = compile("uint8_t f(void){return 42;}", true).unwrap();
        let output = optimize_program(&constant, &Options::default()).unwrap();
        assert_eq!(constant, output.program);
        assert_eq!(output.reports[0].evaluations, 1);
        assert_eq!(output.reports[0].proposals, 0);
    }

    #[test]
    fn scheduling_reduces_live_word_storage_in_the_example() {
        let p = compile(include_str!("../../../examples/search_kernels.c"), true).unwrap();
        let output = optimize_program(
            &p,
            &Options {
                budget: 128,
                seed: 123,
                objective: Objective::Size,
            },
        )
        .unwrap();
        let report = &output.reports[0];
        assert!(report.winner.scratch_bytes < report.baseline.scratch_bytes);
        assert!(report.winner.code_bytes <= report.baseline.code_bytes);
        assert!(report.winner.cycles.unwrap() <= report.baseline.cycles.unwrap());
    }

    #[test]
    fn speed_uses_cycles_and_unknown_costs_fall_back_explicitly() {
        let p = compile(SOURCE, true).unwrap();
        let options = Options {
            budget: 32,
            objective: Objective::Speed,
            ..Options::default()
        };
        let output = optimize_program(&p, &options).unwrap();
        let report = &output.reports[0];
        assert_eq!(report.effective_objective, Objective::Speed);
        assert!(
            fitness(&report.winner, Objective::Speed)
                <= fitness(&report.baseline, Objective::Speed)
        );
        let variable = compile("uint16_t shift(uint16_t x,uint8_t n){return x>>n;}", true).unwrap();
        let output = optimize_program(&variable, &options).unwrap();
        assert_eq!(output.reports[0].effective_objective, Objective::Size);
        assert_eq!(output.reports[0].winner.cycles, None);
    }

    #[test]
    fn invalid_budgets_and_malformed_dependencies_are_errors() {
        let mut p = compile(SOURCE, true).unwrap();
        for budget in [0, MAX_BUDGET + 1, usize::MAX] {
            assert!(optimize_program(
                &p,
                &Options {
                    budget,
                    ..Options::default()
                }
            )
            .is_err());
        }
        p.functions[0].instructions[0].kind = InstKind::Cast(0);
        assert!(optimize_program(&p, &Options::default())
            .unwrap_err()
            .contains("definitions before uses"));
    }
}
