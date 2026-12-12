//! Loop transforms are checked against original semantics, two ordinary C
//! compilers, guarded native execution, and independently written routines.
mod support;
use eightbit_c::{cfg, compile_with_options, ir, mos6502, parser, CompileOptions};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use support::{Cpu, MemoryAccess};
const DATA_BYTES: usize = 704;
const FUNCTIONS: &str = r#"
uint16_t count_sum(uint8_t n) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+i;}return s;
}
uint16_t countdown_sum(uint8_t n) {
    uint16_t s=0;while(n){n--;s=s+n;}return s;
}
uint16_t fill(uint8_t n,uint8_t v) {
    for(uint8_t i=0;i<n;i++){destination[i]=v;}return n;
}
uint16_t copy(uint8_t n) {
    for(uint8_t i=0;i<n;i++){destination[i]=source_bytes[i];}return n;
}
uint16_t sum(uint8_t n) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+source_bytes[i];}return s;
}
uint16_t fill_word_count(uint16_t n,uint8_t v) {
    for(uint16_t i=0;i<n;i++){destination[i]=v;}return n;
}
uint16_t stride_mul(uint8_t n,uint8_t v) {
    for(uint16_t i=0;i<n;i++){stride_bytes[i*3u]=v+i;}return n;
}
uint16_t stride_shift(uint8_t n,uint8_t v) {
    for(uint16_t i=0;i<n;i++){stride_bytes[i<<1]=v+i;}return n;
}
uint16_t invariant(uint8_t n,uint16_t salt) {
    uint16_t s=0;while(n){s=s+(uint16_t)((unsigned int)salt*3u+7u);n--;}return s;
}
uint16_t stable_local(uint8_t n,uint16_t salt) {
    uint16_t s=0;uint16_t base=salt+7u;
    while(n){s=s+(uint16_t)((unsigned int)base*3u);n--;}return s;
}
uint16_t byte_wrap(uint8_t x,uint8_t n) {
    while(n){x=x+1;n--;}return x;
}
uint16_t word_wrap(uint16_t x,uint8_t n) {
    while(n){x=x+1u;n--;}return x;
}
uint16_t word_borrow(uint16_t x,uint8_t n) {
    while(n){x=x-1u;n--;}return x;
}
int16_t signed_update(int16_t x,uint8_t n) {
    while(n){x=x+1;n--;}return x;
}
uint16_t reused_update(uint16_t x,uint8_t n) {
    uint16_t s=0;while(n){uint16_t before=x;x=x+1u;s=s+before+x;n--;}return s;
}
uint16_t compare_reused(uint8_t n,uint8_t limit) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){
        uint8_t test=i<limit;s=s+test;if(test){s=s+2u;}
    }return s;
}
uint16_t noncanonical(uint8_t n) {
    uint16_t i=0;uint16_t s=0;while(i<n){s=s+i*3u;if(i&1u){i=i+2u;}else{i=i+1u;}}return s;
}
uint16_t continue_break(uint8_t n,uint8_t stop) {
    uint16_t s=0;for(uint16_t i=0;i<n;i++){
        if(i==stop){break;}if(i&1u){continue;}s=s+i*3u;
    }return s;
}
uint16_t nested(uint8_t rows,uint8_t columns) {
    uint16_t s=0;for(uint16_t r=0;r<rows;r++){
        for(uint16_t c=0;c<columns;c++){s=s+r*3u+c;}
    }return s;
}
uint16_t array_mutation(uint8_t n,uint8_t seed) {
    uint16_t s=0;destination[0]=seed;
    while(n){uint8_t v=destination[0];destination[0]=v+1;s=s+v;n--;}return s;
}
uint16_t conditional_local(uint8_t n,uint16_t salt) {
    uint16_t s=0;for(uint16_t i=0;i<n;i++){
        if(i&1u){uint16_t v=salt+i;s=s+(uint16_t)((unsigned int)v*3u);}
    }return s;
}
int16_t zero_trip_neg(uint8_t n,int16_t x) {
    int16_t r=7;while(n){r=-x;n--;}return r;
}
int16_t zero_trip_add(uint8_t n,int16_t x) {
    int16_t r=9;while(n){r=x+1;n--;}return r;
}
uint16_t zero_trip_shift(uint8_t n,uint16_t x,uint16_t shift) {
    uint16_t r=5;while(n){r=(uint16_t)((unsigned int)x<<shift);n--;}return r;
}
uint16_t zero_trip_contract(uint8_t n,uint16_t x) {
    uint16_t s=0;while(n){/*@ assume(x<16u); @*/s=s+x;n--;}return x+s;
}
uint16_t volatile_alias(uint8_t n) {
    uint16_t s=0;while(n){uint8_t v=peek(0x7000u);poke(0x7001u,v);
        poke(0x7000u,v+1);s=s+peek(0x7001u);n--;}return s;
}
uint8_t next_byte(void) {uint8_t v=peek(0x7002u);poke(0x7002u,v+1);return v;}
uint16_t helper_effect(uint8_t n) {
    uint16_t s=0;while(n){s=s+next_byte();n--;}return s;
}
uint16_t volatile_stride(uint16_t x,uint8_t n) {
    uint16_t s=0;while(n){poke(0x7000u,(uint16_t)((unsigned int)x*3u));
        s=s+peek(0x7000u);x=x+1u;n--;}return s;
}
uint16_t after_update(uint16_t x,uint8_t n) {
    uint16_t s=0;while(n){x=x+1u;s=s+(uint16_t)((unsigned int)x*3u);n--;}return s;
}
uint16_t recurrence_word(uint16_t x,uint8_t n) {
    uint16_t s=0;while(n){s=s+(uint16_t)((unsigned int)x*3u);x=x+1u;n--;}return s+x;
}
uint16_t recurrence_shift(uint16_t x,uint8_t n) {
    uint16_t s=0;while(n){s=s+(uint16_t)((unsigned int)x<<2);x=x+1u;n--;}return s+x;
}
uint16_t variable_step(uint16_t x,uint16_t step,uint8_t n) {
    uint16_t s=0;while(n){s=s+(uint16_t)((unsigned int)x*3u);x=x+step;n--;}return s;
}
uint16_t narrowed_update(uint16_t x,uint8_t n) {
    while(n){x=(uint8_t)x+1u;n--;}return x;
}
uint16_t two_updates(uint16_t x,uint8_t n) {
    while(n){x=x+3u;x=x-1u;n--;}return x;
}
uint16_t effect_between_update(uint16_t x,uint8_t n) {
    while(n){uint16_t before=x;poke(0x7000u,before);x=before+1u;n--;}return x;
}
uint16_t compare_live(int16_t x,int16_t limit,uint8_t n) {
    uint16_t s=0;while(n){if(x<limit){s=s+(uint16_t)x;}else{s=s+(uint16_t)limit;}n--;}return s;
}
uint16_t layout_anchor(uint8_t slot) {return prefix_table[slot];}
/* Skipped returns keep padding parameters used in ordinary warning-clean C.
   Removing those branches exposes the same loop with different ABI offsets. */
uint16_t paint_lanes(uint16_t tag,uint8_t ink,uint8_t extent) {
    if(0u){return tag;}
    for(uint8_t cursor=0;cursor<extent;cursor++){shared[cursor]=ink;}
    return extent;
}
uint16_t clone_samples(uint16_t tag,uint8_t extent) {
    if(0u){return tag;}
    for(uint8_t slot=0;slot<extent;slot++){shared[slot]=permuted_input[slot];}
    return extent;
}
uint16_t tally_samples(uint8_t tag,uint8_t extent) {
    if(0u){return tag;}
    uint16_t total=0;
    for(uint8_t slot=0;slot<extent;slot++){total=total+permuted_input[slot];}
    return total;
}
uint16_t triangular(uint8_t extent,uint16_t tag) {
    if(0u){return tag;}
    uint16_t total=0;
    for(uint8_t slot=0;slot<extent;slot++){total=total+slot;}return total;
}
uint16_t while_paint(uint8_t ink,uint8_t extent) {
    uint8_t cursor=0;while(cursor<extent){shared[cursor]=ink;cursor++;}return extent;
}
uint16_t self_copy(uint8_t n) {
    for(uint8_t i=0;i<n;i++){shared[i]=shared[i];}return n;
}
uint16_t overlapping_forward(uint8_t n) {
    for(uint8_t i=0;i<n;i++){shared[i+1u]=shared[i];}return n;
}
uint16_t overlapping_backward(uint8_t n) {
    for(uint8_t i=0;i<n;i++){shared[255u-i]=shared[254u-i];}return n;
}
uint16_t sum_and_fill(uint8_t n,uint8_t ink) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){s=s+shared[i];shared[i]=ink;}return s;
}
uint16_t write_then_sum(uint8_t n,uint8_t ink) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){shared[i]=ink;s=s+shared[i];}return s;
}
uint16_t snapshot_store(uint8_t n,uint16_t value) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){
        uint16_t before=value;value=value+257u;shared[i]=(uint8_t)value;s=s+before+value;
    }return s^value;
}
uint16_t snapshot_branch(uint16_t value,uint8_t n,uint8_t flag) {
    uint16_t s=0;for(uint8_t i=0;i<n;i++){
        uint16_t before=value;if(flag){value=value+1u;}else{value=value+257u;}
        shared[i]=(uint8_t)before;s=s+before+value;
    }return s^value;
}
uint16_t byte_counter_word_limit(uint16_t limit) {
    uint8_t i=0;uint16_t s=0;while(i<limit){s=s+i;if(i==255u){break;}i++;}return s;
}
uint16_t signed_matrix(int16_t a,int16_t b,uint8_t n) {
    uint16_t s=0;while(n){s=s+(a==b)+((a!=b)<<1)+((a<b)<<2)+((a<=b)<<3)+((a>b)<<4)+((a>=b)<<5);n--;}
    return s;
}
uint16_t bounded_compare(uint16_t a,uint16_t b) {
    /*@ assume(a<256u && b<256u); @*/
    return (a==b)|((a!=b)<<1)|((a<b)<<2)|((a<=b)<<3)|((a>b)<<4)|((a>=b)<<5);
}
uint16_t nonnegative_compare(int16_t a,int16_t b,uint8_t n) {
    /*@ assume(a>=0 && a<256 && b>=0 && b<256); @*/
    uint16_t s=0;while(n){s=s+(a==b)+((a!=b)<<1)+((a<b)<<2)+((a<=b)<<3)+((a>b)<<4)+((a>=b)<<5);n--;}
    return s;
}
uint16_t masked_compare(uint16_t a,uint16_t b,uint8_t n) {
    uint16_t s=0;while(n){uint16_t x=a&255u;uint16_t y=b&127u;
        s=s+(x==y)+((x!=y)<<1)+((x<y)<<2)+((x<=y)<<3)+((x>y)<<4)+((x>=y)<<5);n--;}
    return s+a;
}
uint16_t byte_total(uint8_t n) {
    uint8_t total=0;for(uint8_t i=0;i<n;i++){total=total+permuted_input[i];}return total;
}
uint16_t seeded_total(uint16_t seed,uint8_t n) {
    uint16_t total=seed;for(uint8_t i=0;i<n;i++){total=total+permuted_input[i];}return total;
}
uint16_t counter_snapshot(uint8_t n,uint8_t ink) {
    uint8_t i=0;uint8_t before=i;while(i<n){shared[i]=ink;i++;}return before;
}
uint16_t word_truncated_total(uint8_t n) {
    uint16_t total=0;for(uint8_t i=0;i<n;i++){total=(uint8_t)(total+permuted_input[i]);}return total;
}
"#;
fn source() -> String {
    format!("#include <stdint.h>\n#include <eightbit.h>\nstatic const uint8_t prefix_table[3]={{11,33,77}};\nstatic const uint8_t source_bytes[256]={{{}}};\nuint8_t destination[256];\nuint8_t stride_bytes[192];\nstatic const uint8_t permuted_input[256]={{{}}};\nuint8_t shared[256]={{{}}};\n{FUNCTIONS}",
        (0..256).map(|i| ((i*73+19)&255).to_string()).collect::<Vec<_>>().join(","),
        (0..256).map(|i| ((i*29+227)&255).to_string()).collect::<Vec<_>>().join(","),
        (0..256).map(|i| ((i*41+13)&255).to_string()).collect::<Vec<_>>().join(","))
}
fn initial_data() -> Vec<u8> {
    let mut result = vec![0; 448];
    result.extend((0..256).map(|i| ((i * 41 + 13) & 255) as u8));
    result
}
fn readonly_bytes(program: &ir::Program) -> usize {
    program
        .arrays
        .iter()
        .filter(|a| a.read_only)
        .map(|a| a.values.len() * usize::from(a.element_type.bits() / 8))
        .sum()
}
const HOOK: &str = r#"
.segment "CODE"
.export __eightbit_assert_fail
.proc __eightbit_assert_fail
    sta $6000
    stx $6001
    lda #1
    sta $6002
    rts
.endproc
"#;
struct Workspace(PathBuf);
impl Workspace {
    fn new() -> Self {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join(format!("loops-{}", std::process::id()));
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
            eprintln!("Retained loop artifacts: {}", self.0.display());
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
fn assemble(
    workspace: &Workspace,
    name: &str,
    assembly: &str,
) -> (Cpu, HashMap<String, u16>, Vec<u8>, usize) {
    let asm = workspace.file(&format!("{name}.s"));
    let object = workspace.file(&format!("{name}.o"));
    let binary = workspace.file(&format!("{name}.bin"));
    let symbols = workspace.file(&format!("{name}.lbl"));
    let data = workspace.file(&format!("{name}-data.bin"));
    let config = workspace.file(&format!("{name}.cfg"));
    fs::write(&asm, assembly).unwrap();
    fs::write(&config,format!("MEMORY {{ RAM: start=$8000,size=$7FFE,file=%O; VARS: start=$4000,size=$1000,file=\"{}\"; }}\nSEGMENTS {{ CODE: load=RAM,type=ro; RODATA: load=RAM,type=ro,optional=yes; DATA: load=VARS,type=rw,optional=yes; }}\n",data.display())).unwrap();
    run("ca65", &[&asm, Path::new("-o"), &object]);
    let hook = workspace.file(&format!("{name}-hook.s"));
    let hook_object = workspace.file(&format!("{name}-hook.o"));
    let mut args = vec![
        Path::new("-C"),
        &config,
        Path::new("-o"),
        &binary,
        Path::new("-Ln"),
        &symbols,
        &object,
    ];
    if assembly.contains(".import __eightbit_assert_fail") {
        fs::write(&hook, HOOK).unwrap();
        run("ca65", &[&hook, Path::new("-o"), &hook_object]);
        args.push(&hook_object);
    }
    run("ld65", &args);
    let bytes = fs::read(binary).unwrap();
    let data = fs::read(data).unwrap_or_default();
    let labels = fs::read_to_string(symbols)
        .unwrap()
        .lines()
        .filter_map(|line| {
            let c: Vec<_> = line.split_whitespace().collect();
            (c.len() == 3 && c[0] == "al").then(|| {
                (
                    c[2].trim_start_matches('.').to_owned(),
                    u16::from_str_radix(c[1], 16).unwrap(),
                )
            })
        })
        .collect();
    let mut cpu = Cpu::new(&bytes, 0x8000);
    if !data.is_empty() {
        cpu.allow_user_memory(0x4000, data.len()).unwrap();
    }
    cpu.allow_user_memory(0x6000, 3).unwrap();
    cpu.allow_user_memory(0x7000, 3).unwrap();
    cpu.trace_user_memory(true);
    (cpu, labels, data, bytes.len())
}
#[derive(Clone)]
struct Observed {
    calls: usize,
    min: u64,
    max: u64,
    scratch: u16,
}
impl Default for Observed {
    fn default() -> Self {
        Self {
            calls: 0,
            min: u64::MAX,
            max: 0,
            scratch: 0,
        }
    }
}
impl Observed {
    fn record(&mut self, cpu: &Cpu) {
        self.calls += 1;
        self.min = self.min.min(cpu.last_cycles());
        self.max = self.max.max(cpu.last_cycles());
        self.scratch = self.scratch.max(cpu.last_scratch_bytes());
    }
}
struct Variant {
    name: String,
    program: ir::Program,
    cpu: Cpu,
    labels: HashMap<String, u16>,
    initial: Vec<u8>,
    stats: HashMap<String, mos6502::FunctionStats>,
    observed: HashMap<String, Observed>,
    debug: bool,
    readonly_start: u16,
}
impl Variant {
    fn new(
        workspace: &Workspace,
        name: &str,
        program: ir::Program,
        assembly_opt: bool,
        policy: mos6502::SelectionPolicy,
        debug: bool,
    ) -> Self {
        let output = mos6502::emit_program_with_selection(&program, assembly_opt, policy).unwrap();
        if let mos6502::SelectionPolicy::Candidate(candidate) = policy {
            for stats in &output.functions {
                assert_eq!(
                    stats.selected_candidate, candidate,
                    "forced candidate must exist for {}",
                    stats.name
                );
            }
        }
        let hook = output.assembly.contains(".import __eightbit_assert_fail");
        if !debug {
            assert!(!hook);
        }
        let (cpu, labels, initial, len) = assemble(workspace, name, &output.assembly);
        let readonly = readonly_bytes(&program);
        assert_eq!(
            len,
            output
                .functions
                .iter()
                .map(|s| s.code_bytes as usize)
                .sum::<usize>()
                + readonly
                + if hook { 12 } else { 0 }
        );
        assert_eq!(initial, initial_data());
        assert_eq!(output.data_bytes, (DATA_BYTES + readonly) as u32);
        for (index, stats) in output.functions.iter().enumerate() {
            let start = usize::from(labels[&format!("_{}", stats.name)]);
            let end = output.functions.get(index + 1).map_or(
                0x8000 + len - readonly - if hook { 12 } else { 0 },
                |next| usize::from(labels[&format!("_{}", next.name)]),
            );
            assert_eq!(
                end - start,
                stats.code_bytes as usize,
                "{name} {} linked function size",
                stats.name
            );
        }
        Self {
            name: name.into(),
            program,
            cpu,
            labels,
            initial,
            debug,
            readonly_start: (0x8000 + len - readonly) as u16,
            observed: output
                .functions
                .iter()
                .map(|s| (s.name.clone(), Observed::default()))
                .collect(),
            stats: output
                .functions
                .into_iter()
                .map(|s| (s.name.clone(), s))
                .collect(),
        }
    }
    fn call(&mut self, function: &ir::Function, args: &[u16]) -> (u16, Option<u16>) {
        self.cpu.memory[0x4000..0x4000 + DATA_BYTES].copy_from_slice(&self.initial);
        self.cpu.memory[0x6000..0x6003].fill(0);
        self.cpu.memory[0x7000..0x7003].copy_from_slice(&[5, 7, 11]);
        let mut encoded = Vec::new();
        for (value, param) in args.iter().zip(&function.params) {
            encoded.push(*value as u8);
            if param.ty.bits() == 16 {
                encoded.push((value >> 8) as u8);
            }
        }
        let result = self
            .cpu
            .call_guarded(
                self.labels[&format!("_{}", function.name)],
                &encoded,
                self.stats[&function.name].scratch_bytes,
            )
            .unwrap_or_else(|e| panic!("{} {}{args:?}: {e}", self.name, function.name));
        let site = (self.cpu.memory[0x6002] != 0)
            .then(|| u16::from_le_bytes([self.cpu.memory[0x6000], self.cpu.memory[0x6001]]));
        if site.is_none() {
            if let Some(cycles) = self.stats[&function.name].cycles {
                assert_eq!(
                    self.cpu.last_cycles(),
                    u64::from(cycles),
                    "{} {} static cycles",
                    self.name,
                    function.name
                );
            }
            self.observed
                .get_mut(&function.name)
                .unwrap()
                .record(&self.cpu);
        }
        (result.0 & function.return_type.mask(), site)
    }
}

struct Case {
    name: &'static str,
    args: Vec<u16>,
}
fn cases() -> Vec<Case> {
    let mut result = Vec::new();
    let mut add = |name, args: &[u16]| {
        result.push(Case {
            name,
            args: args.to_vec(),
        })
    };
    for n in 0..=255u16 {
        for name in [
            "count_sum",
            "countdown_sum",
            "copy",
            "sum",
            "volatile_alias",
        ] {
            add(name, &[n]);
        }
        for v in [0, 127, 255] {
            add("fill", &[n, v]);
        }
        add("paint_lanes", &[0xa55a, (n * 17) & 255, n]);
        add("clone_samples", &[0x5aa5, n]);
        add("tally_samples", &[213, n]);
        add("triangular", &[n, 0xcafe]);
        add("while_paint", &[n ^ 255, n]);
        add("byte_total", &[n]);
        add("seeded_total", &[65500, n]);
        add("counter_snapshot", &[n, n ^ 255]);
        add("word_truncated_total", &[n]);
        for name in ["self_copy", "overlapping_forward", "overlapping_backward"] {
            add(name, &[n]);
        }
    }
    for slot in 0..3 {
        add("layout_anchor", &[slot]);
    }
    for n in 0..=256u16 {
        add("fill_word_count", &[n, 173]);
    }
    for n in 0..=64u16 {
        add("noncanonical", &[n]);
        for v in [0, 127, 255] {
            add("stride_mul", &[n, v]);
            add("stride_shift", &[n, v]);
        }
        for stop in [0, 1, 2, 7, 31, 63, 64, 255] {
            add("continue_break", &[n, stop]);
        }
    }
    let words = [0, 1, 127, 128, 255, 256, 257, 32767, 32768, 65534, 65535];
    for n in 0..=8u16 {
        for x in words {
            for name in [
                "word_wrap",
                "word_borrow",
                "reused_update",
                "after_update",
                "narrowed_update",
                "two_updates",
                "effect_between_update",
                "recurrence_word",
                "recurrence_shift",
            ] {
                add(name, &[x, n]);
            }
            if n <= 4 {
                add("volatile_stride", &[x, n]);
            }
            for step in [0, 1, 2, 255, 65535] {
                if n <= 4 {
                    add("variable_step", &[x, step, n]);
                }
            }
        }
        for x in [0, 1, 127, 128, 254, 255] {
            add("byte_wrap", &[x, n]);
        }
        for x in [-32768i16, -32767, -256, -1, 0, 1, 255, 32759] {
            add("signed_update", &[x as u16, n]);
        }
        for columns in 0..=8 {
            add("nested", &[n, columns]);
        }
    }
    for n in 0..=16u16 {
        add("helper_effect", &[n]);
        for x in [0, 1, 127, 128, 254, 255] {
            add("array_mutation", &[n, x]);
        }
        for limit in [0, 1, 7, 15, 16, 255] {
            add("compare_reused", &[n, limit]);
        }
        for salt in [0, 1, 255, 256, 65535] {
            add("conditional_local", &[n, salt]);
            add("snapshot_store", &[n, salt]);
            for flag in [0, 1, 255] {
                add("snapshot_branch", &[salt, n, flag]);
            }
        }
    }
    for n in [0, 1, 2, 7, 127, 128, 254, 255] {
        for ink in [0, 1, 127, 128, 255] {
            add("sum_and_fill", &[n, ink]);
            add("write_then_sum", &[n, ink]);
        }
    }
    for limit in [0, 1, 127, 128, 254, 255, 256, 257, 32767, 32768, 65535] {
        add("byte_counter_word_limit", &[limit]);
    }
    for n in [0, 1, 2, 3, 7, 16, 32] {
        for salt in words {
            add("invariant", &[n, salt]);
            add("stable_local", &[n, salt]);
        }
    }
    for x in [
        -32768i16, -32767, -256, -129, -128, -1, 0, 1, 127, 128, 255, 256, 32766, 32767,
    ] {
        add("zero_trip_neg", &[0, x as u16]);
        add("zero_trip_add", &[0, x as u16]);
        for n in [1, 2, 4] {
            if x != -32768 {
                add("zero_trip_neg", &[n, x as u16]);
            }
            if x != 32767 {
                add("zero_trip_add", &[n, x as u16]);
            }
        }
        for y in [
            -32768i16, -32767, -256, -129, -128, -1, 0, 1, 127, 128, 255, 256, 32766, 32767,
        ] {
            for n in [0, 1, 3] {
                add("compare_live", &[x as u16, y as u16, n]);
                add("signed_matrix", &[x as u16, y as u16, n]);
            }
        }
    }
    for x in words {
        for shift in [0, 1, 7, 8, 15, 16, 31, 255, 65535] {
            add("zero_trip_shift", &[0, x, shift]);
            if shift < 16 {
                for n in [1, 3] {
                    add("zero_trip_shift", &[n, x, shift]);
                }
            }
        }
        add("zero_trip_contract", &[0, x]);
    }
    for x in 0..16 {
        for n in [1, 2, 7] {
            add("zero_trip_contract", &[n, x]);
        }
    }
    let bytes = [0, 1, 2, 7, 15, 16, 63, 64, 127, 128, 129, 254, 255];
    for a in bytes {
        for b in bytes {
            add("bounded_compare", &[a, b]);
            for n in [0, 1, 3] {
                add("nonnegative_compare", &[a, b, n]);
            }
        }
    }
    for a in words {
        for b in words {
            for n in [0, 1, 3] {
                add("masked_compare", &[a, b, n]);
            }
        }
    }
    result
}

fn host_oracle(
    workspace: &Workspace,
    source: &str,
    cases: &[Case],
    original: &ir::Program,
) -> Vec<u8> {
    let mut driver=format!("#include <stdio.h>\n{source}\nint main(int argc,char **argv){{if(argc!=3)return 1;FILE *in=fopen(argv[1],\"rb\"),*out=fopen(argv[2],\"wb\");if(!in||!out)return 2;uint8_t record[7];while(fread(record,1,7,in)==7){{uint16_t args[3];for(uint8_t i=0;i<3;i++)args[i]=(uint16_t)(record[1+2*i]|((uint16_t)record[2+2*i]<<8));uint16_t result=0;for(uint16_t i=0;i<256;i++)destination[i]=0;for(uint16_t i=0;i<192;i++)stride_bytes[i]=0;for(uint16_t i=0;i<256;i++)shared[i]=(uint8_t)(i*41u+13u);eightbit_memory[0x7000]=5;eightbit_memory[0x7001]=7;eightbit_memory[0x7002]=11;switch(record[0]){{\n");
    for (i, function) in original.functions.iter().enumerate() {
        let args = function
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                format!(
                    "({})args[{i}]",
                    match p.ty {
                        ir::Type::U8 => "uint8_t",
                        ir::Type::U16 => "uint16_t",
                        ir::Type::I16 => "int16_t",
                        _ => unreachable!(),
                    }
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        driver += &format!(
            "case {i}:result=(uint16_t){}({args});break;\n",
            function.name
        );
    }
    driver+="default:return 3;}fputc(result&255,out);fputc(result>>8,out);for(uint16_t i=0;i<256;i++)fputc(destination[i],out);for(uint16_t i=0;i<192;i++)fputc(stride_bytes[i],out);for(uint16_t i=0;i<256;i++)fputc(shared[i],out);for(uint16_t i=0x7000;i<0x7003;i++)fputc(eightbit_memory[i],out);}if(ferror(in)||ferror(out))return 4;fclose(in);return fclose(out)!=0;}\n";
    let path = workspace.file("host.c");
    fs::write(&path, driver).unwrap();
    let input = workspace.file("host-input.bin");
    let mut records = Vec::new();
    for case in cases {
        records.push(
            original
                .functions
                .iter()
                .position(|f| f.name == case.name)
                .unwrap() as u8,
        );
        for i in 0..3 {
            records.extend(case.args.get(i).copied().unwrap_or(0).to_le_bytes());
        }
    }
    fs::write(&input, records).unwrap();
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let include = manifest.join("include");
    let runtime = manifest.join("runtime/memory.c");
    let mut oracle = None;
    for compiler in support::host_compilers() {
        let executable = workspace.file(compiler);
        let output = workspace.file(&format!("{compiler}-output.bin"));
        run(
            compiler,
            &[
                Path::new("-std=c99"),
                Path::new("-O2"),
                Path::new("-Wall"),
                Path::new("-Wextra"),
                Path::new("-Werror"),
                Path::new("-I"),
                &include,
                &path,
                &runtime,
                Path::new("-o"),
                &executable,
            ],
        );
        run(executable.to_str().unwrap(), &[&input, &output]);
        let bytes = fs::read(output).unwrap();
        if let Some(expected) = &oracle {
            assert_eq!(&bytes, expected, "ordinary Clang/GCC results");
        } else {
            oracle = Some(bytes);
        }
    }
    oracle.unwrap()
}
fn volatile_trace(case: &Case) -> Vec<MemoryAccess> {
    let mut result = Vec::new();
    match case.name {
        "volatile_alias" => {
            let mut v = 5u8;
            for _ in 0..case.args[0] {
                result.extend([
                    MemoryAccess::Read {
                        address: 0x7000,
                        value: v,
                    },
                    MemoryAccess::Write {
                        address: 0x7001,
                        value: v,
                    },
                    MemoryAccess::Write {
                        address: 0x7000,
                        value: v.wrapping_add(1),
                    },
                    MemoryAccess::Read {
                        address: 0x7001,
                        value: v,
                    },
                ]);
                v = v.wrapping_add(1);
            }
        }
        "helper_effect" => {
            let mut v = 11u8;
            for _ in 0..case.args[0] {
                result.extend([
                    MemoryAccess::Read {
                        address: 0x7002,
                        value: v,
                    },
                    MemoryAccess::Write {
                        address: 0x7002,
                        value: v.wrapping_add(1),
                    },
                ]);
                v = v.wrapping_add(1);
            }
        }
        "volatile_stride" => {
            let mut x = case.args[0];
            for _ in 0..case.args[1] {
                let v = x.wrapping_mul(3) as u8;
                result.extend([
                    MemoryAccess::Write {
                        address: 0x7000,
                        value: v,
                    },
                    MemoryAccess::Read {
                        address: 0x7000,
                        value: v,
                    },
                ]);
                x = x.wrapping_add(1);
            }
        }
        "effect_between_update" => {
            let mut x = case.args[0];
            for _ in 0..case.args[1] {
                result.push(MemoryAccess::Write {
                    address: 0x7000,
                    value: x as u8,
                });
                x = x.wrapping_add(1);
            }
        }
        _ => {}
    }
    result
}

// Independent dynamic costs: add the NMOS branch/page penalties to the
// already checked binary-entry hand formulas. Offsets start at the first
// actual body instruction, with no CLD prefix. The register-high alternative
// avoids two high-byte memory accesses and increments X only on a low-byte carry.
fn check_counted_cost(variant: &Variant, case: &Case) {
    let stats = &variant.stats[case.name];
    let (bytes, scratch) = match stats.selection_name.as_str() {
        "counted-byte-fill" => (21, 0),
        "counted-byte-copy" => (22, 0),
        "counted-index-sum" => (34, 2),
        "counted-byte-sum" => (36, 2),
        "counted-index-sum-register" => (29, 1),
        "counted-byte-sum-register" => (31, 1),
        _ => return,
    };
    assert_eq!(
        (
            stats.code_bytes,
            stats.scratch_bytes,
            variant.cpu.last_scratch_bytes()
        ),
        (bytes, scratch, scratch),
        "{} {} counted plan cost",
        variant.name,
        case.name
    );
    let count_index = match case.name {
        "paint_lanes" => 2,
        "clone_samples" | "tally_samples" | "while_paint" => 1,
        "count_sum" | "fill" | "copy" | "sum" | "triangular" | "self_copy" => 0,
        _ => panic!("unexpected counted near-match {}", case.name),
    };
    let n = u64::from(case.args[count_index]);
    let entry = variant.labels[&format!("_{}", case.name)];
    let crossing =
        |after: u16, target: u16| u64::from((entry + after) & 0xff00 != (entry + target) & 0xff00);
    let source = match case.name {
        "copy" | "sum" => Some("source_bytes"),
        "clone_samples" | "tally_samples" => Some("permuted_input"),
        "self_copy" => Some("shared"),
        _ => None,
    };
    let source_base = source.map(|name| {
        let array = variant
            .program
            .arrays
            .iter()
            .find(|a| a.name == name)
            .unwrap();
        let offset = variant
            .program
            .arrays
            .iter()
            .filter(|a| a.read_only == array.read_only)
            .take_while(|a| a.name != name)
            .map(|a| a.values.len() * usize::from(a.element_type.bits() / 8))
            .sum::<usize>();
        (if array.read_only {
            variant.readonly_start
        } else {
            0x4000
        }) + offset as u16
    });
    let read_penalty = source_base.map_or(0, |base| {
        (0..n).filter(|i| u64::from(base & 255) + i >= 256).count() as u64
    });
    if case.name == "self_copy" {
        let base = source_base.unwrap();
        let values = &variant
            .program
            .arrays
            .iter()
            .find(|a| a.name == "shared")
            .unwrap()
            .values;
        let expected = (0..n as usize)
            .flat_map(|i| {
                let address = base + i as u16;
                let value = values[i] as u8;
                [
                    MemoryAccess::Read { address, value },
                    MemoryAccess::Write { address, value },
                ]
            })
            .collect::<Vec<_>>();
        assert_eq!(
            variant.cpu.memory_accesses(),
            expected,
            "{} ordered self-copy body",
            variant.name
        );
    }
    let cycles = match stats.selection_name.as_str() {
        "counted-byte-fill" => {
            if n == 0 {
                19 + crossing(6, 16)
            } else {
                20 + 13 * n + (n - 1) * crossing(16, 8)
            }
        }
        "counted-byte-copy" => {
            if n == 0 {
                19 + crossing(6, 17)
            } else {
                17 + 17 * n + (n - 1) * crossing(17, 6) + read_penalty
            }
        }
        "counted-index-sum" | "counted-byte-sum" => {
            let array = source.is_some();
            let done = if array { 31 } else { 29 };
            if n == 0 {
                28 + crossing(12, done)
            } else {
                26 + (if array { 28 } else { 26 }) * n + (n - 1) * crossing(done, 12) + read_penalty
            }
        }
        "counted-index-sum-register" | "counted-byte-sum-register" => {
            let array = source.is_some();
            let done = if array { 28 } else { 26 };
            let carry_branch = if array { 22 } else { 20 };
            let total = if let Some(name) = source {
                variant
                    .program
                    .arrays
                    .iter()
                    .find(|a| a.name == name)
                    .unwrap()
                    .values
                    .iter()
                    .take(n as usize)
                    .map(|x| u64::from(*x))
                    .sum()
            } else {
                n * n.saturating_sub(1) / 2
            };
            let carries = total / 256;
            if n == 0 {
                24 + crossing(12, done)
            } else {
                22 + (if array { 23 } else { 21 }) * n
                    + carries
                    + (n - 1) * crossing(done, 12)
                    + (n - carries) * crossing(carry_branch, carry_branch + 1)
                    + read_penalty
            }
        }
        _ => unreachable!(),
    };
    assert_eq!(
        variant.cpu.last_cycles(),
        cycles,
        "{} {}{:?} independent counted cycles",
        variant.name,
        case.name,
        case.args
    );
}

#[test]
fn loops_match_host_original_ir_native_and_independent_routines() {
    let workspace = Workspace::new();
    let source = source();
    let original = parser::parse(&source).unwrap();
    let cases = cases();
    let host = host_oracle(&workspace, &source, &cases, &original);
    assert_eq!(host.len(), cases.len() * (2 + DATA_BYTES + 3));
    let mut variants = Vec::new();
    for (name, optimize, assembly_opt, debug) in [
        ("o0", false, false, false),
        ("c-opt", true, false, false),
        ("o1", true, true, false),
        ("generic", true, true, false),
        ("fastest", true, true, false),
        ("debug", true, true, true),
    ] {
        let program = compile_with_options(
            &source,
            &CompileOptions {
                optimize,
                debug_contracts: debug,
                roots: None,
            },
        )
        .unwrap();
        variants.push(Variant::new(
            &workspace,
            name,
            program,
            assembly_opt,
            if name == "generic" {
                mos6502::SelectionPolicy::Generic
            } else if name == "fastest" {
                mos6502::SelectionPolicy::Fastest
            } else if assembly_opt {
                mos6502::SelectionPolicy::Best
            } else {
                mos6502::SelectionPolicy::Generic
            },
            debug,
        ));
    }
    let optimized = variants.iter().find(|v| v.name == "o1").unwrap();
    let counts = optimized
        .stats
        .iter()
        .map(|(name, s)| (name.clone(), s.selection_candidates))
        .collect::<HashMap<_, _>>();
    let optimized_program = optimized.program.clone();
    for candidate in 0..*counts.values().max().unwrap() {
        let program = ir::Program {
            functions: optimized_program
                .functions
                .iter()
                .filter(|f| counts[&f.name] > 1 && counts[&f.name] > candidate)
                .cloned()
                .collect(),
            arrays: optimized_program.arrays.clone(),
        };
        if !program.functions.is_empty() {
            variants.push(Variant::new(
                &workspace,
                &format!("candidate-{candidate}"),
                program,
                true,
                mos6502::SelectionPolicy::Candidate(candidate),
                false,
            ));
        }
    }
    let hand_source = format!(
        "{}\n.segment \"DATA\"\n.repeat 256,I\n.byte (I*41+13)&255\n.endrepeat\n",
        include_str!("fixtures/loops_handwritten_6502.s")
    );
    let (mut hand, hand_labels, hand_initial, _) = assemble(&workspace, "hand", &hand_source);
    assert_eq!(hand_initial.len(), DATA_BYTES);
    let specs = [
        ("count_sum", 34u16, 2u16),
        ("fill", 21, 0),
        ("copy", 22, 0),
        ("sum", 36, 2),
    ];
    let mut hand_observed: HashMap<&str, Observed> = specs
        .iter()
        .map(|(name, _, _)| (*name, Observed::default()))
        .collect();
    for (name, bytes, _) in specs {
        assert_eq!(
            hand_labels[&format!("_ref_{name}_end")] - hand_labels[&format!("_ref_{name}")],
            bytes,
            "independent hand {name} byte count"
        );
    }
    let mut native_calls = 0usize;
    for (case, record) in cases.iter().zip(host.chunks_exact(2 + DATA_BYTES + 3)) {
        let expected = u16::from_le_bytes([record[0], record[1]]);
        let function = original
            .functions
            .iter()
            .find(|f| f.name == case.name)
            .unwrap();
        let mut memory = [0u8; 65536];
        memory[0x7000..0x7003].copy_from_slice(&[5, 7, 11]);
        let execution =
            cfg::execute_program_with_memory(&original, case.name, &case.args, &mut memory)
                .unwrap_or_else(|e| panic!("original {}{:?}: {e:?}", case.name, case.args));
        assert_eq!(
            execution.return_value, expected,
            "original {}{:?}",
            case.name, case.args
        );
        assert_eq!(&memory[0x7000..0x7003], &record[2 + DATA_BYTES..]);
        let trace = volatile_trace(case);
        for variant in &mut variants {
            if !variant.stats.contains_key(case.name) {
                continue;
            }
            memory.fill(0);
            memory[0x7000..0x7003].copy_from_slice(&[5, 7, 11]);
            let execution = cfg::execute_program_with_memory(
                &variant.program,
                case.name,
                &case.args,
                &mut memory,
            )
            .unwrap_or_else(|e| {
                panic!(
                    "transformed {} {}{:?}: {e:?}",
                    variant.name, case.name, case.args
                )
            });
            assert_eq!(
                execution.return_value, expected,
                "transformed {} {}{:?}",
                variant.name, case.name, case.args
            );
            assert_eq!(&memory[0x7000..0x7003], &record[2 + DATA_BYTES..]);
            assert_eq!(
                variant.call(function, &case.args),
                (expected, None),
                "native {} {}{:?}",
                variant.name,
                case.name,
                case.args
            );
            native_calls += 1;
            check_counted_cost(variant, case);
            assert_eq!(
                &variant.cpu.memory[0x4000..0x4000 + DATA_BYTES],
                &record[2..2 + DATA_BYTES],
                "DATA {} {}{:?}",
                variant.name,
                case.name,
                case.args
            );
            assert_eq!(
                &variant.cpu.memory[0x7000..0x7003],
                &record[2 + DATA_BYTES..]
            );
            let actual_trace = variant
                .cpu
                .memory_accesses()
                .iter()
                .filter(|access| match access {
                    MemoryAccess::Read { address, .. } | MemoryAccess::Write { address, .. } => {
                        (0x7000..0x7003).contains(address)
                    }
                })
                .cloned()
                .collect::<Vec<_>>();
            assert_eq!(
                actual_trace, trace,
                "volatile order {} {}{:?}",
                variant.name, case.name, case.args
            );
        }
        if let Some((_, _, scratch)) = specs.iter().find(|(name, _, _)| *name == case.name) {
            hand.memory[0x4000..0x4000 + DATA_BYTES].copy_from_slice(&hand_initial);
            let args = case.args.iter().map(|x| *x as u8).collect::<Vec<_>>();
            let actual = hand
                .call_guarded(hand_labels[&format!("_ref_{}", case.name)], &args, *scratch)
                .unwrap();
            native_calls += 1;
            assert_eq!(actual.0, expected, "hand {}{:?}", case.name, case.args);
            assert_eq!(
                &hand.memory[0x4000..0x4000 + DATA_BYTES],
                &record[2..2 + DATA_BYTES]
            );
            let n = u64::from(case.args[0]);
            let cycles = match case.name {
                "count_sum" => {
                    if n == 0 {
                        28
                    } else {
                        26 + 26 * n
                    }
                }
                "fill" => {
                    if n == 0 {
                        19
                    } else {
                        20 + 13 * n
                    }
                }
                "copy" => {
                    if n == 0 {
                        19
                    } else {
                        17 + 17 * n
                    }
                }
                "sum" => {
                    if n == 0 {
                        28
                    } else {
                        26 + 28 * n
                    }
                }
                _ => unreachable!(),
            };
            assert_eq!(
                hand.last_cycles(),
                cycles,
                "hand independent cycle formula {}{:?}",
                case.name,
                case.args
            );
            hand_observed.get_mut(case.name).unwrap().record(&hand);
        }
    }
    // A false assumption in a skipped body is valid; entering that body must
    // trap before the body runs. This detects speculative LICM of contracts.
    for variant in variants.iter_mut().filter(|v| v.debug) {
        let function = original
            .functions
            .iter()
            .find(|f| f.name == "zero_trip_contract")
            .unwrap();
        for x in [16, 255, 256, 65535] {
            let (_, site) = variant.call(function, &[1, x]);
            native_calls += 1;
            assert!(site.is_some());
            assert_eq!(
                &variant.cpu.memory[0x4000..0x4000 + DATA_BYTES],
                &variant.initial
            );
            assert_eq!(&variant.cpu.memory[0x7000..0x7003], &[5, 7, 11]);
        }
        for (name, args) in [
            ("bounded_compare", vec![256, 0]),
            ("bounded_compare", vec![65535, 0]),
            ("bounded_compare", vec![0, 256]),
            ("bounded_compare", vec![0, 65535]),
            ("nonnegative_compare", vec![65535, 0, 0]),
            ("nonnegative_compare", vec![0, 65535, 1]),
            ("nonnegative_compare", vec![256, 0, 1]),
            ("nonnegative_compare", vec![0, 256, 1]),
        ] {
            assert!(cfg::execute_program(&original, name, &args).is_err());
            let function = original.functions.iter().find(|f| f.name == name).unwrap();
            let (_, site) = variant.call(function, &args);
            native_calls += 1;
            assert!(site.is_some());
            assert_eq!(
                &variant.cpu.memory[0x4000..0x4000 + DATA_BYTES],
                &variant.initial
            );
            assert_eq!(&variant.cpu.memory[0x7000..0x7003], &[5, 7, 11]);
        }
    }
    let mut report = String::from(
        "function,mode,code_bytes,min_cycles,max_cycles,allocated_scratch,written_scratch,calls,selected_candidate,selection_name,available_candidates\n",
    );
    for function in &original.functions {
        for variant in &variants {
            let Some(stats) = variant.stats.get(&function.name) else {
                continue;
            };
            let observed = &variant.observed[&function.name];
            if observed.calls > 0 {
                report += &format!(
                    "{},{},{},{},{},{},{},{},{},{},{}\n",
                    function.name,
                    variant.name,
                    stats.code_bytes,
                    observed.min,
                    observed.max,
                    stats.scratch_bytes,
                    observed.scratch,
                    observed.calls,
                    stats.selected_candidate,
                    stats.selection_name,
                    stats.selection_candidates
                );
            }
        }
        if let Some((_, bytes, scratch)) = specs.iter().find(|(name, _, _)| *name == function.name)
        {
            let observed = &hand_observed[function.name.as_str()];
            report += &format!(
                "{},hand,{bytes},{},{},{scratch},{},{},,,\n",
                function.name, observed.min, observed.max, observed.scratch, observed.calls
            );
        }
    }
    // These ceilings preserve the measured milestone without claiming an
    // optimal loop allocator. The hand rows remain independent lower baselines.
    // Small cycle allowances accommodate branch and table page placement.
    let optimized = variants.iter().find(|v| v.name == "o1").unwrap();
    let unoptimized = variants.iter().find(|v| v.name == "o0").unwrap();
    for (name, bytes, scratch, cycles) in [
        ("count_sum", 29, 1, 5998),
        ("fill", 21, 0, 3598),
        ("copy", 22, 0, 4898),
        ("sum", 31, 1, 6798),
        ("paint_lanes", 21, 0, 3598),
        ("clone_samples", 22, 0, 4898),
        ("tally_samples", 31, 1, 6798),
        ("triangular", 29, 1, 5998),
        ("while_paint", 21, 0, 3598),
        ("self_copy", 22, 0, 4898),
        ("stride_mul", 104, 12, 5998),
        ("stride_shift", 104, 12, 5998),
    ] {
        let stats = &optimized.stats[name];
        let observed = &optimized.observed[name];
        assert!(
            stats.code_bytes <= bytes,
            "{name} code-size ceiling: {}>{bytes}",
            stats.code_bytes
        );
        assert!(stats.scratch_bytes <= scratch, "{name} scratch ceiling");
        assert!(
            observed.max <= cycles,
            "{name} cycle ceiling: {}>{cycles}",
            observed.max
        );
        assert!(stats.code_bytes < unoptimized.stats[name].code_bytes);
        assert!(observed.max < unoptimized.observed[name].max);
        let fastest = variants.iter().find(|v| v.name == "fastest").unwrap();
        assert!(fastest.stats[name].code_bytes <= bytes);
        assert!(fastest.stats[name].scratch_bytes <= scratch);
        assert!(fastest.observed[name].max <= cycles);
    }
    fs::write(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("target/loop-costs.csv"),
        report,
    )
    .unwrap();
    println!("Loop corpus: {} original-defined transactions, {native_calls} guarded native executions across {} compiled modes plus four independent hand routines",cases.len(),variants.len());
}
