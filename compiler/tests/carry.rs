//! Carry elimination is checked against the unoptimized instruction stream,
//! including observable status flags, and against independent C/assembly oracles.
//! The emulated CPU runs only in the test harness.
mod support;

use eightbit_c::machine::{self, Directive, Instruction, Node, Opcode, Operand};
use eightbit_c::{compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::Cpu;

struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("carry-native-{}", std::process::id()));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!("Retained carry artifacts: {}", self.0.display());
        } else {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }
}
fn run(tool: &str, args: &[&Path]) {
    let result = Command::new(tool).args(args).output().unwrap();
    assert!(
        result.status.success(),
        "{tool}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
fn assemble(workspace: &Workspace, name: &str, source: &str) -> (Cpu, HashMap<String, u16>) {
    let assembly = workspace.file(&format!("{name}.s"));
    let object = workspace.file(&format!("{name}.o"));
    let binary = workspace.file(&format!("{name}.bin"));
    let labels = workspace.file(&format!("{name}.lbl"));
    let config = workspace.file("link.cfg");
    fs::write(&assembly, source).unwrap();
    fs::write(
        &config,
        "MEMORY { RAM: start=$8000,size=$7FFE,file=%O; }\nSEGMENTS { CODE: load=RAM,type=ro; }\n",
    )
    .unwrap();
    run("ca65", &[&assembly, Path::new("-o"), &object]);
    run(
        "ld65",
        &[
            Path::new("-C"),
            &config,
            Path::new("-o"),
            &binary,
            Path::new("-Ln"),
            &labels,
            &object,
        ],
    );
    let labels = fs::read_to_string(labels)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let fields: Vec<_> = line.split_whitespace().collect();
            (fields.len() == 3 && fields[0] == "al").then(|| {
                (
                    fields[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(fields[1], 16).unwrap(),
                )
            })
        })
        .collect();
    (Cpu::new(&fs::read(binary).unwrap(), 0x8000), labels)
}

#[derive(Default)]
struct Observed {
    calls: u64,
    min: Option<u64>,
    max: u64,
    total: u64,
}
impl Observed {
    fn record(&mut self, cpu: &Cpu) {
        let cycles = cpu.last_cycles();
        self.calls += 1;
        self.min = Some(self.min.map_or(cycles, |old| old.min(cycles)));
        self.max = self.max.max(cycles);
        self.total += cycles;
    }
    fn csv(&self, suite: &str, name: &str, variant: &str, bytes: u32) -> String {
        format!(
            "{suite},{name},{variant},{bytes},{},{},{},{}\n",
            self.calls,
            self.min.unwrap(),
            self.max,
            self.total
        )
    }
}

fn op(opcode: Opcode, operand: Operand) -> Node {
    Node::Instruction(Instruction { opcode, operand })
}
fn i(opcode: Opcode) -> Node {
    op(opcode, Operand::Implied)
}
fn a(opcode: Opcode) -> Node {
    op(opcode, Operand::Accumulator)
}
fn imm(opcode: Opcode, byte: u8) -> Node {
    op(opcode, Operand::Immediate(byte))
}
fn z(opcode: Opcode, byte: u8) -> Node {
    op(opcode, Operand::ZeroPage(byte))
}
fn j(opcode: Opcode, label: &str) -> Node {
    op(opcode, Operand::Label(label.into()))
}
fn label(name: &str) -> Node {
    Node::Label(name.into())
}
struct RawCase {
    name: &'static str,
    body: Vec<Node>,
    minimum_removed: usize,
    entry: &'static str,
}
fn raw_cases() -> Vec<RawCase> {
    use Opcode::*;
    let mut cases = Vec::new();
    let mut add = |name, minimum_removed, body| {
        cases.push(RawCase {
            name,
            body,
            minimum_removed,
            entry: "_raw",
        });
    };
    // Entry carry is unknown, even though the native C ABI establishes D=0.
    add("unknown_clear", 0, vec![z(Lda, 0x20), i(Clc), z(Adc, 0x21)]);
    add("unknown_set", 0, vec![z(Lda, 0x20), i(Sec), z(Sbc, 0x21)]);
    add(
        "repeated",
        2,
        vec![
            i(Clc),
            i(Clc),
            z(Lda, 0x20),
            z(Adc, 0x21),
            i(Sec),
            i(Sec),
            z(Sbc, 0x21),
        ],
    );
    // Both taken and fallthrough edges of the compare supply useful facts.
    add(
        "carry_branches",
        2,
        vec![
            z(Lda, 0x20),
            z(Cmp, 0x21),
            j(Bcc, "@less"),
            i(Sec),
            z(Sbc, 0x21),
            j(Jmp, "@done"),
            label("@less"),
            i(Clc),
            z(Adc, 0x21),
            label("@done"),
        ],
    );
    add(
        "same_diamond",
        1,
        vec![
            i(Clc),
            z(Lda, 0x20),
            imm(And, 1),
            j(Beq, "@right"),
            z(Ldx, 0x20),
            j(Jmp, "@join"),
            label("@right"),
            z(Ldx, 0x21),
            label("@join"),
            i(Clc),
            z(Adc, 0x21),
        ],
    );
    add(
        "conflicting_diamond",
        0,
        vec![
            z(Lda, 0x20),
            imm(And, 1),
            j(Beq, "@right"),
            i(Sec),
            j(Jmp, "@join"),
            label("@right"),
            i(Clc),
            label("@join"),
            i(Clc),
            z(Adc, 0x21),
        ],
    );
    // DEX preserves carry. A clear backedge must not hide the first unknown entry.
    add(
        "loop_unknown_entry",
        0,
        vec![
            z(Lda, 0x21),
            imm(And, 7),
            i(Tax),
            i(Inx),
            z(Lda, 0x20),
            label("@loop"),
            i(Clc),
            i(Dex),
            j(Bne, "@loop"),
            z(Adc, 0x21),
        ],
    );
    add(
        "loop_known_entry",
        1,
        vec![
            z(Lda, 0x21),
            imm(And, 7),
            i(Tax),
            i(Inx),
            z(Lda, 0x20),
            i(Clc),
            label("@loop"),
            i(Clc),
            i(Dex),
            j(Bne, "@loop"),
            z(Adc, 0x21),
        ],
    );
    add(
        "loop_conflicting_backedge",
        0,
        vec![
            z(Lda, 0x21),
            imm(And, 7),
            i(Tax),
            i(Inx),
            z(Lda, 0x20),
            i(Sec),
            label("@loop"),
            i(Clc),
            a(Rol),
            i(Dex),
            j(Bne, "@loop"),
        ],
    );
    // Every shift/rotate writes carry; rotate also consumes its incoming carry.
    add(
        "shift_rotate_kills",
        0,
        vec![
            z(Lda, 0x20),
            i(Clc),
            a(Asl),
            i(Clc),
            z(Adc, 0x21),
            i(Sec),
            a(Lsr),
            i(Sec),
            z(Sbc, 0x21),
            i(Clc),
            a(Rol),
            i(Clc),
            z(Adc, 0x21),
            i(Sec),
            a(Ror),
            i(Sec),
            z(Sbc, 0x21),
        ],
    );
    add(
        "compare_kills",
        0,
        vec![
            z(Lda, 0x20),
            i(Clc),
            z(Cmp, 0x21),
            i(Clc),
            z(Adc, 0x21),
            z(Ldx, 0x20),
            i(Sec),
            z(Cpx, 0x21),
            i(Sec),
            z(Sbc, 0x21),
            z(Ldy, 0x21),
            i(Clc),
            z(Cpy, 0x20),
            i(Clc),
            z(Adc, 0x20),
        ],
    );
    add(
        "external_call_kills",
        0,
        vec![
            i(Clc),
            j(Jsr, "_hook_set"),
            z(Lda, 0x20),
            i(Clc),
            z(Adc, 0x21),
            i(Sec),
            j(Jsr, "_hook_clear"),
            z(Lda, 0x20),
            i(Sec),
            z(Sbc, 0x21),
        ],
    );
    // The saved flags deliberately disagree with the fact before PLP. D stays 0.
    add(
        "plp_kills",
        0,
        vec![
            z(Lda, 0x20),
            imm(And, 1),
            imm(Ora, 0x20),
            i(Pha),
            i(Clc),
            i(Plp),
            i(Clc),
            z(Lda, 0x20),
            z(Adc, 0x21),
            i(Sec),
            i(Php),
            i(Clc),
            i(Plp),
            i(Sec),
            z(Sbc, 0x21),
        ],
    );
    // PHP makes flags observable; PHA/PLA must preserve carry knowledge.
    add(
        "stack_flags_observable",
        2,
        vec![
            z(Lda, 0x20),
            i(Clc),
            i(Php),
            i(Pla),
            z(Sta, 0x40),
            i(Clc),
            i(Sec),
            i(Php),
            i(Pla),
            z(Sta, 0x41),
            i(Pha),
            i(Pla),
            i(Sec),
            z(Lda, 0x20),
            z(Adc, 0x21),
        ],
    );
    add(
        "word_add_chain",
        0,
        vec![
            z(Lda, 0x20),
            i(Clc),
            z(Adc, 0x22),
            z(Sta, 0x40),
            z(Lda, 0x21),
            z(Adc, 0x23),
            i(Tax),
            z(Lda, 0x40),
        ],
    );
    add(
        "word_sub_chain",
        0,
        vec![
            z(Lda, 0x20),
            i(Sec),
            z(Sbc, 0x22),
            z(Sta, 0x40),
            z(Lda, 0x21),
            z(Sbc, 0x23),
            i(Tax),
            z(Lda, 0x40),
        ],
    );
    // @helper has a known-clear fallthrough AND a call with carry set. Treating
    // only the fallthrough as its predecessor miscompiles every even first arg.
    add(
        "local_call_entry",
        0,
        vec![
            z(Lda, 0x20),
            imm(And, 1),
            j(Bne, "@direct"),
            i(Sec),
            j(Jsr, "@helper"),
            j(Jmp, "@done"),
            label("@direct"),
            i(Clc),
            label("@helper"),
            i(Clc),
            z(Adc, 0x21),
            i(Rts),
            label("@done"),
        ],
    );
    // The callback is reached indirectly through its address, rather than a
    // branch or JSR operand. Its clear fallthrough is not the only predecessor:
    // the external dispatcher deliberately tail-calls it with carry set.
    add(
        "address_taken_entry",
        0,
        vec![
            z(Lda, 0x20),
            imm(And, 1),
            j(Bne, "@direct"),
            op(Lda, Operand::LowByte("@helper".into(), 0)),
            op(Ldx, Operand::HighByte("@helper".into(), 0)),
            j(Jsr, "_hook_dispatch"),
            j(Jmp, "@done"),
            label("@direct"),
            i(Clc),
            label("@helper"),
            i(Clc),
            z(Lda, 0x20),
            z(Adc, 0x21),
            // Code addresses may move after optimization. Normalize the pointer
            // scratch and X before comparing observable arithmetic state.
            imm(Ldx, 0),
            z(Stx, 0x46),
            z(Stx, 0x47),
            i(Rts),
            label("@done"),
        ],
    );
    // Directives consume no CPU bytes. A target across an optimizer region
    // boundary still has its jumping/calling predecessor, not just fallthrough.
    add(
        "jump_across_directive",
        0,
        vec![
            z(Lda, 0x20),
            i(Sec),
            j(Jmp, "@target"),
            Node::Directive(Directive::Segment("CODE".into())),
            i(Clc),
            label("@target"),
            i(Clc),
            z(Adc, 0x21),
        ],
    );
    add(
        "call_across_directive",
        0,
        vec![
            z(Lda, 0x20),
            i(Sec),
            j(Jsr, "@target"),
            j(Jmp, "@done"),
            Node::Directive(Directive::Segment("CODE".into())),
            i(Clc),
            label("@target"),
            i(Clc),
            z(Adc, 0x21),
            i(Rts),
            label("@done"),
        ],
    );
    // Nonlocal labels are alternate entry points with no incoming carry fact.
    cases.push(RawCase {
        name: "alternate_entry",
        body: vec![
            i(Clc),
            label("alternate"),
            i(Clc),
            z(Lda, 0x20),
            z(Adc, 0x21),
        ],
        minimum_removed: 0,
        entry: "_raw::alternate",
    });
    cases
}

fn raw_assembly(body: &[Node], entry: &str) -> String {
    // Wrappers are deliberately outside the region being optimized. Both carry
    // inputs reach the same optimized function. Capture all registers and flags
    // without changing them before PHP; the capture stores do not affect flags.
    let mut source = format!(
        ".setcpu \"6502\"\n.segment \"CODE\"\n.export _raw,_raw_end,_entry0,_entry1\n.proc _raw\n{}rts\n.endproc\n_raw_end:\n",
        machine::serialize(body)
    );
    for (suffix, carry) in [(0, "clc"), (1, "sec")] {
        source += &format!(
            ".proc _entry{suffix}\n{carry}\njsr {entry}\nsta $48\nstx $49\nsty $4a\nphp\npla\nsta $4b\nlda $48\nldx $49\nrts\n.endproc\n"
        );
    }
    source += ".proc _hook_set\nsec\nrts\n.endproc\n.proc _hook_clear\nclc\nrts\n.endproc\n";
    source += ".proc _hook_dispatch\nsta $46\nstx $47\nsec\njmp ($0046)\n.endproc\n";
    source
}

fn check_raw(workspace: &Workspace, report: &mut String) -> u64 {
    // Machine rows report body bytes but complete wrapper+body+capture cycles.
    // The wrapper is identical in each pair. C rows below time direct ABI calls.
    let mut executions = 0;
    for case in raw_cases() {
        let mut optimized = case.body.clone();
        let stats = machine::optimize(&mut optimized);
        assert!(
            stats.removed_instructions >= case.minimum_removed,
            "{}: {stats:?}",
            case.name
        );
        let original_cost = machine::cost(&case.body).unwrap();
        let optimized_cost = machine::cost(&optimized).unwrap();
        assert!(optimized_cost.bytes <= original_cost.bytes, "{}", case.name);
        let (mut before, before_labels) = assemble(
            workspace,
            &format!("{}-before", case.name),
            &raw_assembly(&case.body, case.entry),
        );
        let (mut after, after_labels) = assemble(
            workspace,
            &format!("{}-after", case.name),
            &raw_assembly(&optimized, case.entry),
        );
        // Including the final RTS, the structured cost must match linked code.
        for (labels, bytes) in [
            (&before_labels, original_cost.bytes),
            (&after_labels, optimized_cost.bytes),
        ] {
            assert_eq!(u32::from(labels["_raw_end"] - labels["_raw"]), bytes + 1);
        }
        let entries_before = [before_labels["_entry0"], before_labels["_entry1"]];
        let entries_after = [after_labels["_entry0"], after_labels["_entry1"]];
        let mut observations = [Observed::default(), Observed::default()];
        for first in 0..=255u8 {
            for second in 0..=255u8 {
                // Every byte pair is covered. The last two bytes additionally
                // exercise word arithmetic with independently varying halves.
                let args = [first, second, second, first];
                for carry in 0..2 {
                    before.memory[0x40..0x4c].fill(0xa5);
                    after.memory[0x40..0x4c].fill(0xa5);
                    let actual_before = before
                        .call_guarded(entries_before[carry], &args, 12)
                        .unwrap_or_else(|e| panic!("{} before {args:?} C={carry}: {e}", case.name));
                    let actual_after = after
                        .call_guarded(entries_after[carry], &args, 12)
                        .unwrap_or_else(|e| panic!("{} after {args:?} C={carry}: {e}", case.name));
                    assert_eq!(
                        actual_before.0, actual_after.0,
                        "{} {args:?} C={carry}",
                        case.name
                    );
                    assert_eq!(
                        &before.memory[0x40..0x4c],
                        &after.memory[0x40..0x4c],
                        "{} registers/status/scratch {args:?} C={carry}",
                        case.name
                    );
                    observations[0].record(&before);
                    observations[1].record(&after);
                    executions += 2;
                }
            }
        }
        assert_eq!(observations[0].calls, 131_072);
        assert_eq!(observations[1].calls, 131_072);
        report.push_str(&observations[0].csv(
            "machine",
            case.name,
            "before",
            original_cost.bytes + 1,
        ));
        report.push_str(&observations[1].csv(
            "machine",
            case.name,
            "after",
            optimized_cost.bytes + 1,
        ));
    }
    assert_eq!(executions, 21 * 65_536 * 2 * 2);
    executions
}

const SOURCE: &str = r#"
#include <stdint.h>
uint8_t guarded_sum(uint8_t a, uint8_t b) {
    if (a < b) { return (uint8_t)(a + b); }
    return (uint8_t)(a - b);
}
uint16_t carry_word(uint16_t a, uint16_t b) { return a + b; }
uint16_t carry_loop(uint16_t a, uint8_t n) {
    while (n) { a = (uint16_t)(a + 257u); n--; }
    return a;
}
"#;
struct Case {
    function: usize,
    args: [u16; 2],
    expected: u16,
}
fn c_cases(program: &ir::Program) -> Vec<Case> {
    let mut cases = Vec::new();
    let indexes: HashMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut add = |name: &str, a: u16, b: u16, expected: u16| {
        cases.push(Case {
            function: indexes[name],
            args: [a, b],
            expected,
        });
    };
    for a in 0..=255u16 {
        for b in 0..=255u16 {
            let expected = if a < b { a + b } else { a - b } & 255;
            add("guarded_sum", a, b, expected);
        }
    }
    for a in 0..=65535u16 {
        let b = a.rotate_left(5) ^ 0xa55a;
        add("carry_word", a, b, a.wrapping_add(b));
    }
    let boundaries = [
        0u16, 1, 127, 128, 255, 256, 257, 32767, 32768, 65279, 65280, 65534, 65535,
    ];
    for &a in &boundaries {
        for &b in &boundaries {
            add("carry_word", a, b, a.wrapping_add(b));
        }
        for n in 0..=255u16 {
            add("carry_loop", a, n, a.wrapping_add(n.wrapping_mul(257)));
        }
    }
    for a in 0..=255u16 {
        for n in 0..16u16 {
            add("carry_loop", a * 257, n, (a * 257).wrapping_add(n * 257));
        }
    }
    assert_eq!(cases.len(), 138_665);
    cases
}

fn host_oracles(workspace: &Workspace, program: &ir::Program, cases: &[Case]) {
    let mut source = format!("#include <stdio.h>\n{SOURCE}\nint main(int argc,char **argv){{\nif(argc!=3)return 1;\nFILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");\nif(!in||!out)return 2;\nuint8_t record[5];\nwhile(fread(record,1,5,in)==5){{\nuint16_t a=(uint16_t)(record[1]|((uint16_t)record[2]<<8));\nuint16_t b=(uint16_t)(record[3]|((uint16_t)record[4]<<8));\nuint16_t value=0;\nswitch(record[0]){{\n");
    for (index, f) in program.functions.iter().enumerate() {
        source += &format!("case {index}:value=(uint16_t){}(a,b);break;\n", f.name);
    }
    source += "default:return 3;}\nfputc(value&255,out);fputc(value>>8,out);\n}\nif(ferror(in)||ferror(out))return 4;\nfclose(in);return fclose(out)!=0;\n}\n";
    let input = workspace.file("host-input.bin");
    let file = workspace.file("host.c");
    let mut bytes = Vec::with_capacity(cases.len() * 5);
    for case in cases {
        bytes.push(case.function as u8);
        bytes.extend(case.args[0].to_le_bytes());
        bytes.extend(case.args[1].to_le_bytes());
    }
    fs::write(&input, bytes).unwrap();
    fs::write(&file, source).unwrap();
    for compiler in support::host_compilers() {
        let executable = workspace.file(&format!("host-{compiler}"));
        let output = workspace.file(&format!("host-{compiler}.bin"));
        run(
            compiler,
            &[
                Path::new("-std=c99"),
                Path::new("-O2"),
                Path::new("-Wall"),
                Path::new("-Wextra"),
                Path::new("-Werror"),
                &file,
                Path::new("-o"),
                &executable,
            ],
        );
        run(executable.to_str().unwrap(), &[&input, &output]);
        let bytes = fs::read(output).unwrap();
        assert_eq!(bytes.len(), cases.len() * 2);
        for (case, result) in cases.iter().zip(bytes.chunks_exact(2)) {
            assert_eq!(
                u16::from_le_bytes([result[0], result[1]]),
                case.expected,
                "{compiler} {}{:?}",
                program.functions[case.function].name,
                case.args
            );
        }
    }
}

fn check_c(workspace: &Workspace, report: &mut String) -> u64 {
    let parsed = parser::parse(SOURCE).unwrap();
    let cases = c_cases(&parsed);
    host_oracles(workspace, &parsed, &cases);
    let mut executions = 0;
    for (name, optimize, assembly, policy) in [
        ("o0", false, false, mos6502::SelectionPolicy::Generic),
        ("generic", true, true, mos6502::SelectionPolicy::Generic),
        ("best", true, true, mos6502::SelectionPolicy::Best),
    ] {
        let program = compile_with_options(
            SOURCE,
            &CompileOptions {
                optimize,
                debug_contracts: false,
                roots: None,
            },
        )
        .unwrap();
        let output = mos6502::emit_program_with_selection(&program, assembly, policy).unwrap();
        let (mut cpu, labels) = assemble(workspace, name, &output.assembly);
        let mut observed: HashMap<_, _> = program
            .functions
            .iter()
            .map(|f| (f.name.as_str(), Observed::default()))
            .collect();
        let stats: HashMap<_, _> = output
            .functions
            .iter()
            .map(|f| (f.name.as_str(), f))
            .collect();
        for case in &cases {
            let function = &parsed.functions[case.function];
            assert_eq!(
                ir::evaluate_program(&program, &function.name, &case.args).unwrap(),
                case.expected,
                "{name} IR {}{:?}",
                function.name,
                case.args
            );
            let mut args = Vec::new();
            for (value, parameter) in case.args.iter().zip(&function.params) {
                args.push(*value as u8);
                if parameter.ty.bits() == 16 {
                    args.push((value >> 8) as u8);
                }
            }
            let stat = stats[function.name.as_str()];
            let (value, _) = cpu
                .call_guarded(
                    labels[&format!("_{}", function.name)],
                    &args,
                    stat.scratch_bytes,
                )
                .unwrap_or_else(|e| panic!("{name} {}{:?}: {e}", function.name, case.args));
            assert_eq!(
                value & function.return_type.mask(),
                case.expected,
                "{name} {}{:?}",
                function.name,
                case.args
            );
            if let Some(cycles) = stat.cycles {
                assert_eq!(cpu.last_cycles(), u64::from(cycles));
            }
            observed
                .get_mut(function.name.as_str())
                .unwrap()
                .record(&cpu);
            executions += 1;
        }
        assert_eq!(
            observed.values().map(|o| o.calls).sum::<u64>(),
            cases.len() as u64
        );
        for function in &program.functions {
            report.push_str(&observed[function.name.as_str()].csv(
                "c",
                &function.name,
                name,
                stats[function.name.as_str()].code_bytes,
            ));
        }
    }
    let (mut cpu, labels) = assemble(
        workspace,
        "handwritten",
        include_str!("fixtures/carry_handwritten_6502.s"),
    );
    let mut observed: HashMap<_, _> = parsed
        .functions
        .iter()
        .map(|f| (f.name.as_str(), Observed::default()))
        .collect();
    for case in &cases {
        let function = &parsed.functions[case.function];
        let mut args = Vec::new();
        for (value, parameter) in case.args.iter().zip(&function.params) {
            args.push(*value as u8);
            if parameter.ty.bits() == 16 {
                args.push((value >> 8) as u8);
            }
        }
        let (value, _) = cpu
            .call_guarded(labels[&format!("_ref_{}", function.name)], &args, 2)
            .unwrap();
        assert_eq!(
            value & function.return_type.mask(),
            case.expected,
            "handwritten {}{:?}",
            function.name,
            case.args
        );
        observed
            .get_mut(function.name.as_str())
            .unwrap()
            .record(&cpu);
        executions += 1;
    }
    for function in &parsed.functions {
        let bytes = labels[&format!("_ref_{}_end", function.name)]
            - labels[&format!("_ref_{}", function.name)];
        report.push_str(&observed[function.name.as_str()].csv(
            "c",
            &function.name,
            "handwritten",
            u32::from(bytes),
        ));
    }
    assert_eq!(executions, 4 * cases.len() as u64);
    executions
}

#[test]
fn carry_flow_matches_native_status_c_and_handwritten_assembly() {
    let workspace = Workspace::new();
    let mut report = String::from(
        "suite,function,variant,code_bytes,calls,min_cycles,max_cycles,total_cycles\n",
    );
    let raw = check_raw(&workspace, &mut report);
    let c = check_c(&workspace, &mut report);
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("target/carry-costs.csv");
    fs::write(&path, report).unwrap();
    eprintln!(
        "Carry verification: {raw} raw + {c} C/handwritten = {} native executions; costs: {}",
        raw + c,
        path.display()
    );
}
