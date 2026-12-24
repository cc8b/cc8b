//! Opt-in code-size outlining after ordinary machine cleanup. A shared helper
//! preserves all register/flag effects. Calls cost twelve cycles and a two-byte
//! stack entry, except where a tail jump can reuse the caller's return address.
//! The hardware stack page (including inactive bytes) is ABI-owned. Programs
//! inspecting it must leave outlining disabled.
use super::*;
use crate::targets::call_weights as weights;

const IRQ_HEADROOM: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Instruction {
    opcode: String,
    operand: String,
    bytes: usize,
}

fn split(line: &str) -> (&str, &str) {
    line.trim()
        .split_once(char::is_whitespace)
        .map_or((line.trim(), ""), |(a, b)| (a, b.trim()))
}

fn branch(op: &str) -> bool {
    matches!(
        op,
        "bcc" | "bcs" | "beq" | "bne" | "bmi" | "bpl" | "bvc" | "bvs"
    )
}

pub(super) fn call_weights(lines: &[&str]) -> Vec<usize> {
    use weights::Site;
    let routine = |name: &str| name.starts_with("__eb_fn_") || name.starts_with("__eb_outline_");
    weights::estimate(lines, |line| {
        if let Some(label) = line.trim().strip_suffix(':') {
            return if routine(label) {
                Site::Entry(label)
            } else {
                Site::Label(label)
            };
        }
        let (op, target) = split(line);
        if matches!(op, "jsr" | "jmp") && routine(target) {
            Site::Transfer(target)
        } else if op == "jmp" || branch(op) {
            Site::Branch(target)
        } else {
            Site::Other
        }
    })
}

/// If a call separates a cheap flag test from its branch, charge the
/// test's encoded width at that site. A JSR and RTS add twelve cycles
/// before either edge can execute.
pub(super) fn splits_test(lines: &[&str], end: usize) -> bool {
    let Some([test, next]) = lines.get(end.saturating_sub(1)..=end) else {
        return false;
    };
    matches!(split(test).0, "cmp" | "cpx" | "cpy" | "bit") && branch(split(next).0)
}

pub(in crate::targets) fn expression(text: &str) -> Option<(Option<String>, i64)> {
    let mut text = text.trim();
    while text.starts_with('(') && text.ends_with(')') {
        text = &text[1..text.len() - 1];
    }
    if text
        .bytes()
        .any(|b| b.is_ascii_whitespace() || matches!(b, b'(' | b')' | b',' | b':' | b'*'))
    {
        return None;
    }
    let initial = text.find(['+', '-']).unwrap_or(text.len());
    let (base, mut rest) = text.split_at(initial);
    let number = |s: &str| {
        if let Some(hex) = s.strip_prefix('$') {
            i64::from_str_radix(hex, 16).ok()
        } else {
            s.parse::<i64>().ok()
        }
    };
    let (symbol, mut offset) = if base.is_empty() {
        (None, 0)
    } else if let Some(n) = number(base) {
        (None, n)
    } else if base
        .bytes()
        .enumerate()
        .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
    {
        (Some(base.to_owned()), 0)
    } else {
        return None;
    };
    while !rest.is_empty() {
        let sign = rest.as_bytes()[0];
        rest = &rest[1..];
        let end = rest.find(['+', '-']).unwrap_or(rest.len());
        let n = number(&rest[..end])?;
        offset = if sign == b'+' {
            offset.checked_add(n)?
        } else if sign == b'-' {
            offset.checked_sub(n)?
        } else {
            return None;
        };
        rest = &rest[end..];
    }
    Some((symbol, offset))
}

fn render(symbol: Option<&str>, offset: i64) -> String {
    match symbol {
        None => offset.to_string(),
        Some(s) if offset == 0 => s.to_owned(),
        Some(s) => format!("{s}{offset:+}"),
    }
}

struct ObjectAccess {
    extent: usize,
    read_only: bool,
    direct_bytes: usize,
}

struct Facts {
    aliases: BTreeMap<String, usize>,
    objects: BTreeMap<String, ObjectAccess>,
    functions: BTreeSet<String>,
    frame_bytes: usize,
    zp_frames: bool,
}
impl Facts {
    fn new(program: &Program, frames: &[Frame]) -> Self {
        let aliases = symbols::frame_aliases(program, frames);
        Self {
            aliases,
            objects: program
                .objects
                .iter()
                .map(|o| {
                    // Price a ZP request at its shortest encoding. If this
                    // object falls back to BSS, every eliminated duplicate
                    // saves one additional byte. The plan comparison checks
                    // the absolute-address layout after tail folding too.
                    let direct_bytes = if o.placement == ObjectPlacement::ZeroPage {
                        2
                    } else {
                        3
                    };
                    let access = ObjectAccess {
                        extent: o.data.len(),
                        read_only: o.read_only,
                        direct_bytes,
                    };
                    (global_symbol(program, &o.name), access)
                })
                .collect(),
            functions: program
                .functions
                .iter()
                .map(|f| format!("__eb_fn_{}", f.name))
                .collect(),
            frame_bytes: frames.iter().map(|f| f.base + f.size).max().unwrap_or(0),
            zp_frames: false,
        }
    }
    fn atom(&self, text: &str) -> Option<(Option<String>, i64)> {
        let (symbol, mut offset) = expression(text)?;
        let symbol = if let Some(symbol) = symbol {
            if let Some(base) = self.aliases.get(&symbol) {
                offset = offset.checked_add(i64::try_from(*base).ok()?)?;
                Some("__eb_frames".to_owned())
            } else {
                Some(symbol)
            }
        } else {
            None
        };
        Some((symbol, offset))
    }
    /// JSR/RTS preserve Y, status and the compiler's zero-page pointers.
    /// Outlining reserves the entire hardware stack page, so a legal indirect
    /// access cannot observe the additional return address. Keep each actual
    /// read or write, including volatile ones, in its original order.
    fn indexed(&self, op: &str, operand: &str) -> Option<Instruction> {
        if !matches!(
            op,
            "lda" | "sta" | "adc" | "sbc" | "and" | "ora" | "eor" | "cmp"
        ) {
            return None;
        }
        let (base, index) = operand.rsplit_once(',')?;
        if let Some(inner) = base.strip_prefix('(') {
            let pointer = inner.strip_suffix(')')?;
            let (name, offset) = self.atom(pointer)?;
            let complete_pointer = match name.as_deref()? {
                "__eb_src" | "__eb_dst" => offset == 0,
                "__eb_frames" => {
                    self.zp_frames
                        && usize::try_from(offset).ok()?.checked_add(2)? <= self.frame_bytes
                }
                _ => false,
            };
            if index != "y" || !complete_pointer {
                return None;
            }
            return Some(Instruction {
                opcode: op.into(),
                operand: format!("({}),y", render(name.as_deref(), offset)),
                bytes: 2,
            });
        }
        // For absolute,X/Y require a full 256-byte window. A shortened
        // index range established during lowering is no longer available.
        let (name, offset) = self.atom(base)?;
        let object = self.objects.get(name.as_ref()?)?;
        if !matches!(index, "x" | "y")
            || object.direct_bytes != 3
            || op == "sta" && object.read_only
            || usize::try_from(offset).ok()?.checked_add(256)? > object.extent
        {
            return None;
        }
        Some(Instruction {
            opcode: op.into(),
            operand: format!("{},{index}", render(name.as_deref(), offset)),
            bytes: 3,
        })
    }

    fn instruction(&self, line: &str) -> Option<Instruction> {
        let (op, operand) = split(line);
        // Only compiler-generated functions and previously verified helpers.
        // Absolute addresses, local labels and runtime traps stay in place.
        if op == "jsr" && (self.functions.contains(operand) || numbered(operand, "__eb_outline_")) {
            return Some(Instruction {
                opcode: op.into(),
                operand: operand.into(),
                bytes: 3,
            });
        }
        if matches!(
            op,
            "tax"
                | "tay"
                | "txa"
                | "tya"
                | "inx"
                | "iny"
                | "dex"
                | "dey"
                | "clc"
                | "sec"
                | "clv"
                | "nop"
        ) && operand.is_empty()
        {
            return Some(Instruction {
                opcode: op.into(),
                operand: String::new(),
                bytes: 1,
            });
        }
        if matches!(op, "asl" | "lsr" | "rol" | "ror") && matches!(operand, "" | "a") {
            return Some(Instruction {
                opcode: op.into(),
                operand: "a".into(),
                bytes: 1,
            });
        }
        if let Some(value) = operand.strip_prefix('#') {
            if !matches!(
                op,
                "lda"
                    | "ldx"
                    | "ldy"
                    | "adc"
                    | "sbc"
                    | "and"
                    | "ora"
                    | "eor"
                    | "cmp"
                    | "cpx"
                    | "cpy"
            ) {
                return None;
            }
            let (kind, value) = if value.starts_with(['<', '>']) {
                (&value[..1], &value[1..])
            } else {
                ("", value)
            };
            let (symbol, offset) = self.atom(value)?;
            let operand = if symbol.is_none() {
                let n = if kind == ">" {
                    (offset >> 8) & 255
                } else if kind == "<" {
                    offset & 255
                } else {
                    if !(-128..=255).contains(&offset) {
                        return None;
                    }
                    offset & 255
                };
                format!("#{n}")
            } else if kind.is_empty() {
                return None;
            } else {
                format!("#{kind}({})", render(symbol.as_deref(), offset))
            };
            return Some(Instruction {
                opcode: op.into(),
                operand,
                bytes: 2,
            });
        }
        if operand.contains(',') {
            return self.indexed(op, operand);
        }
        if operand.starts_with('(')
            || !matches!(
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
                    | "asl"
                    | "lsr"
                    | "rol"
                    | "ror"
                    | "inc"
                    | "dec"
            )
        {
            return None;
        }
        let (symbol, offset) = self.atom(operand)?;
        let symbol = symbol?;
        let offset = usize::try_from(offset).ok()?;
        let write = matches!(
            op,
            "sta" | "stx" | "sty" | "asl" | "lsr" | "rol" | "ror" | "inc" | "dec"
        );
        let canonical = render(Some(&symbol), i64::try_from(offset).ok()?);
        let bytes = if symbol == "__eb_frames" {
            if offset >= self.frame_bytes {
                return None;
            }
            3
        } else if let Some(object) = self.objects.get(&symbol) {
            if offset >= object.extent || (write && object.read_only) {
                return None;
            }
            object.direct_bytes
        } else if scratch_byte(&canonical).is_some() {
            2
        } else {
            return None;
        };
        Some(Instruction {
            opcode: op.into(),
            operand: canonical,
            bytes,
        })
    }
}

/// Bound real emitted call/temporary-stack use, including runtime helpers.
/// Explicit switch successor sets make indirect dispatch auditable. Unknown
/// targets, unbalanced stack paths, recursion and positive stack cycles fail
/// closed. Reserve one extra JSR for the original leaf-only plan.
fn stack_bound(
    source: &str,
    program: &Program,
    indirect: &BTreeMap<String, Vec<String>>,
) -> Option<usize> {
    stack_required(source, program, indirect, 2)
}

/// Hardware stack bound for emitted code, including external entry, IRQ margin
/// and any additional space a prospective optimization wants to reserve.
pub(super) fn stack_required(
    source: &str,
    program: &Program,
    indirect: &BTreeMap<String, Vec<String>>,
    reserve: usize,
) -> Option<usize> {
    let mut code = false;
    let mut instructions = Vec::<(String, String)>::new();
    let mut labels = BTreeMap::new();
    let mut gaps = BTreeSet::new();
    let mut lines = source.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if line.starts_with(".segment ") {
            gaps.insert(instructions.len());
            code = line == ".segment \"CODE\"";
            continue;
        }
        if !code {
            continue;
        }
        if let Some(label) = line.strip_suffix(':') {
            labels.insert(label.to_owned(), instructions.len());
            continue;
        }
        let (op, operand) = split(line);
        if op == "brk" {
            // contract_trap emits BRK, one padding byte and a jump back
            // to the same BRK. RTI restores the original stack and resumes
            // at PC+2, so there is no path back into the guarded code.
            // Check the physical lines before filtering out data directives.
            let mut tail = lines.clone();
            if !operand.is_empty() || tail.next()? != "nop" {
                return None;
            }
            let (jump, target) = split(tail.next()?);
            if jump != "jmp" || labels.get(target) != Some(&instructions.len()) {
                return None;
            }
        }
        if op.len() == 3 && op.bytes().all(|b| b.is_ascii_lowercase()) {
            instructions.push((op.to_owned(), operand.to_owned()));
        } else if !line.is_empty() && !line.starts_with(';') {
            gaps.insert(instructions.len());
        }
    }
    let mut entries: BTreeSet<String> = program
        .functions
        .iter()
        .map(|f| format!("__eb_fn_{}", f.name))
        .collect();
    for (op, operand) in &instructions {
        // A shared helper may be reached exclusively by terminal jumps.
        if op == "jsr" || (op == "jmp" && operand.starts_with("__eb_outline_")) {
            entries.insert(operand.clone());
        }
    }
    let mut starts: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    for name in entries {
        starts.entry(*labels.get(&name)?).or_default().push(name);
    }
    let starts: Vec<_> = starts.into_iter().collect();
    let mut owner = BTreeMap::new();
    for (i, (_, names)) in starts.iter().enumerate() {
        for name in names {
            owner.insert(name.clone(), i);
        }
    }
    let mut edges = vec![Vec::<(usize, usize)>::new(); starts.len()];
    let mut peaks = vec![0; starts.len()];
    for (region, (start, _)) in starts.iter().enumerate() {
        let end = starts.get(region + 1).map_or(instructions.len(), |x| x.0);
        if *start >= end {
            return None;
        }
        let mut depths = vec![None; end - start];
        let mut pending = vec![(*start, 0usize)];
        while let Some((at, depth)) = pending.pop() {
            if at < *start || at >= end {
                return None;
            }
            if let Some(old) = depths[at - start] {
                if old != depth {
                    return None;
                }
                continue;
            }
            depths[at - start] = Some(depth);
            let (op, operand) = &instructions[at];
            let after = match op.as_str() {
                "pha" | "php" => depth.checked_add(1)?,
                "pla" | "plp" => depth.checked_sub(1)?,
                "brk" => {
                    // Return PC and status, in addition to the normal IRQ
                    // allowance for the handler. Repeated traps do not nest.
                    peaks[region] = peaks[region].max(depth.checked_add(3)?);
                    continue;
                }
                "tsx" | "txs" | "rti" => return None,
                _ => depth,
            };
            peaks[region] = peaks[region].max(after);
            if op == "jsr" {
                edges[region].push((*owner.get(operand)?, after + 2));
            }
            let mut targets = Vec::new();
            match op.as_str() {
                "rts" => {
                    if after != 0 {
                        return None;
                    }
                }
                "jmp" if operand.starts_with('(') => {
                    let names = indirect.iter().find_map(|(name, targets)| {
                        (*labels.get(name)? == at).then_some(targets)
                    })?;
                    for name in names {
                        targets.push(*labels.get(name)?);
                    }
                }
                "jmp" => {
                    let target = *labels.get(operand)?;
                    if target < *start || target >= end {
                        if after != 0 {
                            return None;
                        }
                        edges[region].push((*owner.get(operand)?, 0));
                    } else {
                        targets.push(target);
                    }
                }
                "beq" | "bne" | "bcc" | "bcs" | "bmi" | "bpl" | "bvc" | "bvs" => {
                    targets.push(*labels.get(operand)?);
                    targets.push(at + 1);
                }
                _ => targets.push(at + 1),
            }
            for target in targets {
                // Multiple entries may share a suffix by fallthrough. Like
                // a tail JMP, it must inherit precisely the return address
                // of the caller. Never infer adjacency across data or gaps.
                if op != "jmp" && target == at + 1 {
                    if gaps.contains(&target) {
                        return None;
                    }
                    if target == end && after == 0 && region + 1 < starts.len() {
                        edges[region].push((region + 1, 0));
                        continue;
                    }
                }
                pending.push((target, after));
            }
        }
    }
    fn visit(
        node: usize,
        edges: &[Vec<(usize, usize)>],
        peaks: &[usize],
        active: &mut BTreeSet<usize>,
        done: &mut [Option<usize>],
    ) -> Option<usize> {
        if let Some(n) = done[node] {
            return Some(n);
        }
        if !active.insert(node) {
            return None;
        }
        let mut maximum = peaks[node];
        for &(callee, pushed) in &edges[node] {
            maximum = maximum.max(pushed.checked_add(visit(callee, edges, peaks, active, done)?)?);
        }
        active.remove(&node);
        done[node] = Some(maximum);
        Some(maximum)
    }
    let mut maximum = 0;
    let mut done = vec![None; starts.len()];
    for node in 0..starts.len() {
        maximum = maximum.max(visit(
            node,
            &edges,
            &peaks,
            &mut BTreeSet::new(),
            &mut done,
        )?);
    }
    let required = maximum.checked_add(2 + IRQ_HEADROOM + reserve)?;
    (required <= 256).then_some(required)
}

/// With the size profile's hardware-stack ownership contract, a terminal
/// call can reuse its caller's return address. The original stack proof has
/// already rejected unknown targets, stack inspection and unbalanced pushes.
/// Keep labels/directives/comments as boundaries; no other entry may lose
/// its RTS. Registers, flags and memory effects are unchanged, while each
/// replacement saves one byte, nine cycles and one two-byte stack entry.
pub(super) fn tail_calls(source: String, program: &Program) -> (String, usize) {
    let lines: Vec<_> = source.lines().collect();
    let functions: BTreeSet<_> = program
        .functions
        .iter()
        .map(|function| format!("__eb_fn_{}", function.name))
        .collect();
    let mut code = false;
    let mut targets = BTreeSet::new();
    for line in &lines {
        let text = line.trim();
        if text.starts_with(".segment ") {
            code = text == ".segment \"CODE\"";
        } else if code {
            if let Some(label) = text.strip_suffix(':') {
                if functions.contains(label) || label.starts_with("__eb_") {
                    targets.insert(label);
                }
            }
        }
    }
    let mut output = String::new();
    let mut replacements = 0;
    let mut at = 0;
    code = false;
    while at < lines.len() {
        let text = lines[at].trim();
        if text.starts_with(".segment ") {
            code = text == ".segment \"CODE\"";
        }
        let (op, target) = split(lines[at]);
        if code
            && op == "jsr"
            && targets.contains(target)
            && lines.get(at + 1).is_some_and(|line| line.trim() == "rts")
        {
            writeln!(output, "    jmp {target}").unwrap();
            replacements += 1;
            at += 2;
        } else {
            writeln!(output, "{}", lines[at]).unwrap();
            at += 1;
        }
    }
    if replacements != 0 {
        writeln!(output, "; Size tail calls: {replacements} code bytes saved; -9 cycles/site; original stack bound retained.").unwrap();
    }
    (output, replacements)
}

pub(super) fn optimize(
    source: String,
    program: &Program,
    frames: &[Frame],
    indirect: &BTreeMap<String, Vec<String>>,
    profile: &crate::profile::Profile,
) -> String {
    let Some(stack) = stack_bound(&source, program, indirect) else {
        return format!("{source}; Size outlining declined: unknown/deep emitted stack use.\n");
    };
    let mut facts = Facts::new(program, frames);
    facts.zp_frames = source.contains("\nCC8B_ZP_FRAMES = 1\n");
    // Call-containing runs compete with the old leaves at overlapping sites.
    // Compare linked sizes after tail folding and keep the leaf plan for ties.
    let plain = plan(&source, &facts, indirect, profile, false);
    let mut bound = plain.as_ref().map(|_| stack);
    let (plain, bytes) = plain.unwrap_or_else(|| (source.clone(), 0));
    let (mut best, tails) = tail_calls(plain, program);
    let mut saved = bytes + tails;
    let mut estimate = selection::image_bytes(&best);
    // The second round can share a newly emitted JSR together with its setup.
    // Limit nesting, and recheck the whole graph after every substitution:
    // independently outlined callers and callees can be active simultaneously.
    for round in 0..2 {
        let input = if round == 0 { &source } else { &best };
        let Some((candidate, bytes)) = plan(input, &facts, indirect, profile, true) else {
            break;
        };
        let (candidate, tails) = tail_calls(candidate, program);
        // Compare the conservative (possibly ZP) plan with its own baseline,
        // then check the entire absolute-address image for custom adapters.
        let gain = bytes + tails + if round == 0 { 0 } else { saved };
        if gain <= saved {
            break;
        }
        let size = selection::image_bytes(&candidate);
        if !matches!((size, estimate), (Some((code, rom)), Some((old_code, old_rom)))
            if code < old_code && rom <= old_rom)
        {
            break;
        }
        let Some(required) = stack_required(&candidate, program, indirect, 0) else {
            break;
        };
        bound = Some(required);
        saved = gain;
        estimate = size;
        best = candidate;
    }
    if let Some(required) = bound {
        writeln!(best, "; Stack bound including entry, helpers and {IRQ_HEADROOM}-byte IRQ reserve: {required}/256.").unwrap();
    }
    best
}

fn numbered(name: &str, prefix: &str) -> bool {
    name.strip_prefix(prefix)
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

fn plan(
    source: &str,
    facts: &Facts,
    indirect: &BTreeMap<String, Vec<String>>,
    profile: &crate::profile::Profile,
    allow_calls: bool,
) -> Option<(String, usize)> {
    // Some private block boundaries have no incoming edges after cleanup.
    // Inspect relocations, table entries and the machine switch graph, too.
    let mut referenced = BTreeSet::new();
    if allow_calls {
        for line in source.lines().filter(|l| !l.ends_with(':')) {
            referenced.extend(
                line.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .filter(|name| name.contains("__block") || name.contains("__internal")),
            );
        }
        for (site, targets) in indirect {
            referenced.insert(site.as_str());
            referenced.extend(targets.iter().map(String::as_str));
        }
    }
    let mut lines = Vec::new();
    let mut owner = "";
    let mut code = false;
    let mut unique = Vec::<Instruction>::new();
    let mut ids = BTreeMap::new();
    let mut parsed = Vec::new();
    let mut hot = false;
    for line in source.lines() {
        if line.trim().starts_with(".segment ") {
            code = line.trim() == ".segment \"CODE\"";
        }
        if let Some(name) = line
            .strip_prefix("__eb_fn_")
            .and_then(|s| s.strip_suffix(':'))
        {
            owner = name;
            hot = profile.protects(name);
        } else if line.starts_with("__eb_") && line.ends_with(':') {
            owner = "";
            hot = false;
        }
        if allow_calls && code && !hot && !owner.is_empty() {
            if let Some(label) = line.strip_suffix(':') {
                if label
                    .strip_prefix(owner)
                    .is_some_and(|s| numbered(s, "__block") || numbered(s, "__internal"))
                    && !referenced.contains(label)
                {
                    continue;
                }
            }
        }
        lines.push(line);
        let item = if code && !hot {
            facts
                .instruction(line)
                .filter(|inst| allow_calls || inst.opcode != "jsr")
        } else {
            None
        };
        parsed.push(item.map(|item| {
            if let Some(&id) = ids.get(&item) {
                id
            } else {
                let id = unique.len();
                ids.insert(item.clone(), id);
                unique.push(item);
                id
            }
        }));
    }
    // Aliases have already been canonicalized. If a linker can place the
    // frames in zero page, price direct accesses at their shorter encoding.
    // A profitable replacement must shrink at each site in both layouts.
    let zp_frames = source.contains(".ifdef CC8B_ZP_FRAMES\n");
    let sizes: Vec<_> = unique
        .iter()
        .map(|inst| {
            if zp_frames
                && (inst.operand == "__eb_frames" || inst.operand.starts_with("__eb_frames+"))
            {
                2
            } else {
                inst.bytes
            }
        })
        .collect();
    let tail_return = |at: usize| lines.get(at).is_some_and(|line| line.trim() == "rts");
    let weights = call_weights(&lines);
    let planned = crate::outline::plan_if(&parsed, &sizes, tail_return, |group| {
        let last = group.starts[0] + group.length - 1;
        let Some(token) = parsed[last] else {
            return false;
        };
        // The helper's final JSR/RTS folds to a tail JMP. Its caller
        // reuses the original return trip, including on the second pass.
        if unique[token].opcode == "jsr" {
            return true;
        }
        let mut calls = 0;
        let mut split_bytes = 0;
        for &at in &group.starts {
            let end = at + group.length;
            if !tail_return(end) {
                calls += weights[at];
                if splits_test(&lines, end) {
                    split_bytes += sizes[token];
                }
            }
        }
        group.saved >= crate::outline::minimum_saving(calls, split_bytes)
    });
    let mut replacements = BTreeMap::new();
    let mut helpers = String::new();
    let mut groups = 0;
    let mut total_saved = 0;
    let mut total_sites = 0;
    let mut serial = 0;
    let mut kind = "leaves";
    // A second round starts with all of the first round's labels in scope.
    // Check identifiers once instead of searching the whole assembly per site.
    let occupied: BTreeSet<_> = source
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|name| numbered(name, "__eb_outline_"))
        .collect();
    for group in planned {
        let first = group.starts[0];
        let label = loop {
            let label = format!("__eb_outline_{serial}");
            serial += 1;
            if !occupied.contains(label.as_str()) {
                break label;
            }
        };
        writeln!(helpers, "{label}:").unwrap();
        for id in &parsed[first..first + group.length] {
            let inst = &unique[id.expect("outlined instruction")];
            if inst.opcode == "jsr" {
                kind = "helpers";
            }
            writeln!(
                helpers,
                "    {}{}{}",
                inst.opcode,
                if inst.operand.is_empty() { "" } else { " " },
                inst.operand
            )
            .unwrap();
        }
        helpers.push_str("    rts\n");
        groups += 1;
        total_saved += group.saved;
        total_sites += group.starts.len();
        for start in group.starts {
            replacements.insert(start, (start + group.length, label.clone()));
        }
    }
    if groups == 0 {
        return None;
    }
    let mut output = String::new();
    let mut i = 0;
    while i < lines.len() {
        if let Some((end, label)) = replacements.get(&i) {
            i = *end;
            if tail_return(i) {
                writeln!(output, "    jmp {label}").unwrap();
                i += 1;
            } else {
                writeln!(output, "    jsr {label}").unwrap();
            }
        } else {
            writeln!(output, "{}", lines[i]).unwrap();
            i += 1;
        }
    }
    writeln!(output,".segment \"CODE\"\n; Size outlining: {groups} {kind}, {total_sites} sites, {total_saved} code bytes saved; +12 cycles/call or +3 cycles/tail jump.").unwrap();
    output.push_str(&helpers);
    Some((output, total_saved))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn program() -> Program {
        Program {
            objects: vec![
                Object {
                    placement: Default::default(),
                    name: "data".into(),
                    data: vec![0; 8],
                    relocations: vec![],
                    read_only: false,
                    alignment: 1,
                },
                Object {
                    placement: Default::default(),
                    name: "other".into(),
                    data: vec![0; 8],
                    relocations: vec![],
                    read_only: true,
                    alignment: 1,
                },
            ],
            functions: vec![Function {
                name: "entry".into(),
                params: vec![0],
                return_type: None,
                locals: vec![Local {
                    name: "x".into(),
                    size: 2,
                    alignment: 1,
                    volatile: false,
                }],
                values: vec![],
                instructions: vec![Inst::Return(None)],
            }],
            roots: vec!["entry".into()],
        }
    }
    fn frame() -> Frame {
        Frame {
            locals: vec![0],
            size: 4,
            result: 2,
            ..Frame::default()
        }
    }
    fn call_program(names: &[&str]) -> Program {
        let mut p = program();
        for name in names {
            let mut f = p.functions[0].clone();
            f.name = (*name).into();
            p.functions.push(f);
        }
        p
    }

    #[test]
    fn shared_helpers_pay_for_incoming_calls_tail_jumps_and_local_loops() {
        let lines = [
            "__eb_fn_entry:",
            " jsr __eb_outline_0",
            " jsr __eb_outline_0",
            " jmp __eb_outline_0",
            "__eb_outline_0:",
            "outer:",
            "inner:",
            " dex",
            " bne inner",
            " bne outer",
            " rts",
            "__eb_fn_next:",
            " bcc outer",
        ];
        assert_eq!(
            call_weights(&lines),
            [1, 1, 1, 1, 3, 6, 6, 6, 6, 3, 3, 1, 1]
        );
    }

    #[test]
    fn repeated_call_cost_reaches_a_leaf_through_a_tail_jump() {
        let lines = [
            "__eb_fn_leaf:",
            " lda item",
            " rts",
            "__eb_fn_outer:",
            "again:",
            " jsr __eb_fn_wrapper",
            " bne again",
            " jsr __eb_fn_once",
            " rts",
            "__eb_fn_wrapper:",
            " jmp __eb_fn_leaf",
            "__eb_fn_once:",
            " jsr __eb_fn_leaf",
            " rts",
        ];
        // Both direct sites contribute to the leaf, but the cold caller
        // does not inherit the weight of its callee.
        assert_eq!(
            call_weights(&lines),
            [4, 4, 4, 1, 2, 2, 1, 1, 1, 2, 2, 1, 1, 1]
        );
    }

    #[test]
    fn keep_short_predicates_with_the_branch_but_share_larger_runs() {
        let run = |extra: &str| {
            let mut text = String::from(".segment \"CODE\"\n__eb_fn_entry:\n");
            for i in 0..12 {
                writeln!(
                    text,
                    "retry{i}:\n{extra} lda __eb_obj_data\n cmp #2\n bne retry{i}"
                )
                .unwrap();
            }
            text.push_str(" rts\n");
            optimize(
                text,
                &program(),
                &[frame()],
                &BTreeMap::new(),
                &Default::default(),
            )
        };
        assert_eq!(run("").matches(" cmp #2\n bne").count(), 12);
        assert_eq!(
            run(" sta __eb_obj_data+1\n")
                .matches("jsr __eb_outline_")
                .count(),
            12
        );
    }

    #[test]
    fn optional_zero_page_frames_must_pay_even_at_two_bytes_per_access() {
        let mut body = String::from(".segment \"CODE\"\n__eb_fn_entry:\n");
        for n in 0..3 {
            writeln!(body, "copy{n}:\n lda entry__arg0\n sta __eb_frames+1").unwrap();
        }
        body.push_str(" rts\n");
        let run = |input| {
            optimize(
                input,
                &program(),
                &[frame()],
                &BTreeMap::new(),
                &Default::default(),
            )
        };
        assert!(run(body.clone()).contains("jsr __eb_outline_"));
        let zp = format!(".ifdef CC8B_ZP_FRAMES\n.segment \"ZEROPAGE\"\n.endif\n{body}");
        assert_eq!(run(zp.clone()), zp);
    }
    #[test]
    fn zero_page_global_call_sites_must_pay_even_with_absolute_fallback() {
        let mut p = call_program(&["leaf"]);
        let mut source = String::from(
            ".segment \"BSS\"\n__eb_obj_data:\n .res 8\n.segment \"CODE\"\n__eb_fn_entry:\n",
        );
        let run = |p: &Program, body: &str| {
            let text = format!("{body} rts\n__eb_fn_leaf:\n adc #1\n rts\n");
            optimize(
                text,
                p,
                &[frame(), frame()],
                &BTreeMap::new(),
                &Default::default(),
            )
        };
        // Three 6-byte copies pay for a helper in BSS. At 5 bytes per
        // copy in ZP the same trial breaks even and must be declined.
        let site = " jsr __eb_fn_leaf\n sta __eb_obj_data+1\n php\n plp\n";
        source.push_str(&site.repeat(3));
        assert!(run(&p, &source).contains("jsr __eb_outline_"));
        p.objects[0].placement = ObjectPlacement::ZeroPage;
        assert!(!run(&p, &source).contains("__eb_outline_"));
        // A fourth site pays in either layout. No symbol is hardcoded to
        // an address, even if a custom adapter keeps this object in BSS.
        source.push_str(site);
        let out = run(&p, &source);
        assert_eq!(out.matches("jsr __eb_outline_").count(), 4);
        assert_eq!(out.matches("sta __eb_obj_data+1").count(), 1);
        assert!(out.contains("2 code bytes saved"), "{out}");
    }
    #[test]
    fn sharing_charges_nested_calls_and_falls_back_at_stack_limit() {
        let p = call_program(&["relay", "leaf"]);
        let mut source = String::from(".segment \"CODE\"\n");
        for (caller, callee) in [("entry", "relay"), ("relay", "leaf")] {
            writeln!(source, "__eb_fn_{caller}:").unwrap();
            for i in 0..3 {
                writeln!(
                    source,
                    "{caller}_site{i}:\n lda #1\n jsr __eb_fn_{callee}\n sta __eb_obj_data"
                )
                .unwrap();
            }
            source.push_str(" rts\n");
        }
        source.push_str("__eb_fn_leaf:\n");
        let edges = BTreeMap::new();
        let frames = [frame(), frame(), frame()];
        // Two simultaneous JSRs become four. The extra two stack entries
        // cannot be charged as a single leaf, even with a leaf-only fallback.
        for pushes in [230, 231] {
            let body = format!(
                "{source}{}{} rts\n",
                " pha\n".repeat(pushes),
                " pla\n".repeat(pushes)
            );
            assert_eq!(stack_required(&body, &p, &edges, 0), Some(22 + pushes));
            let out = optimize(body.clone(), &p, &frames, &edges, &Default::default());
            if pushes == 230 {
                assert_eq!(stack_required(&out, &p, &edges, 0), Some(256));
                assert_eq!(out.matches("jsr __eb_fn_").count(), 2);
                assert!(out.contains("256/256."), "{out}");
            } else {
                assert_eq!(out, body);
            }
        }
    }
    #[test]
    fn shared_terminal_call_reuses_return_and_keeps_branch_and_table_entries() {
        let p = call_program(&["leaf"]);
        let mut source = String::from(
            ".segment \"CODE\"\n__eb_fn_entry:\n bcc entry__block1\n bne entry__block2\n",
        );
        for i in 0..3 {
            writeln!(source, "entry__block{i}:\n lda #5\nentry__internal{i}:\n ldx #7\n ldy #8\n jsr __eb_fn_leaf\n rts").unwrap();
        }
        source
            .push_str("__eb_fn_leaf:\n adc #1\n rts\n.segment \"RODATA\"\n .word entry__block0\n");
        let edges = BTreeMap::new();
        let frames = [frame(), frame()];
        let out = optimize(source.clone(), &p, &frames, &edges, &Default::default());
        assert_eq!(out.matches("jmp __eb_outline_").count(), 3, "{out}");
        assert_eq!(out.matches("jmp __eb_fn_leaf").count(), 1, "{out}");
        assert_eq!(stack_required(&out, &p, &edges, 0), Some(18));
        for i in 0..3 {
            assert!(out.contains(&format!("entry__block{i}:")));
            assert!(!out.contains(&format!("entry__internal{i}:")));
        }
        let profile = crate::profile::Profile::from_source(
            "/* cc8b-profile\n6502:\n  - entry\n*/",
            "6502",
            &p,
        )
        .unwrap();
        let hot = optimize(source, &p, &frames, &edges, &profile);
        assert!(!hot.contains("__eb_outline_"));
        assert_eq!(hot.matches("jmp __eb_fn_leaf").count(), 3);
    }
    #[test]
    fn absolute_indexed_sharing_checks_the_entire_window_and_preserves_the_index() {
        let mut program = program();
        for object in &mut program.objects {
            object.data.resize(257, 0);
        }
        let facts = Facts::new(&program, &[frame()]);
        let load = facts.instruction("lda __eb_obj_data+1+0,x").unwrap();
        assert_eq!(load.operand, "__eb_obj_data+1,x");
        assert_eq!(load.bytes, 3);
        assert_ne!(Some(load), facts.instruction("lda __eb_obj_data+1,y"));
        assert!(facts.instruction("sta __eb_obj_data,y").is_some());
        assert!(facts.instruction("sta __eb_obj_other,y").is_none());
        assert!(facts.instruction("lda __eb_obj_data+2,x").is_none());
        assert!(facts.instruction("lda __eb_obj_data-1,x").is_none());
    }

    #[test]
    fn indirect_sharing_requires_a_complete_zero_page_pointer() {
        let mut facts = Facts::new(&program(), &[frame()]);
        assert!(facts.instruction("lda (entry__arg0),y").is_none());
        facts.zp_frames = true;
        let load = facts.instruction("lda (entry__arg0),y").unwrap();
        assert_eq!(load.operand, "(__eb_frames),y");
        assert_eq!(load.bytes, 2);
        assert!(facts.instruction("sta (__eb_frames+2),y").is_some());
        for line in [
            "lda (__eb_frames+3),y",
            "lda (__eb_frames-1),y",
            "lda (__eb_src+1),y",
            "lda (__eb_dst,x)",
            "lda ($ff),y",
            "ldx (__eb_src),y",
            "sta (__eb_obj_data),y",
        ] {
            assert!(facts.instruction(line).is_none(), "{line}");
        }
    }

    #[test]
    fn bounded_memory_and_symbolic_relocations() {
        let facts = Facts::new(&program(), &[frame()]);
        for line in [
            "lda $01fc",
            "sta ($10),y",
            "lda __eb_obj_data,x",
            "sta __eb_obj_other",
            "lda __eb_obj_data+8",
            "lda __eb_frames-1",
            "lda __eb_frames+4",
            "jsr anywhere",
            "jsr __eb_fn_absent",
            "jsr __eb_fn_entry+1",
            "jsr __eb_outline_fake",
            "jsr $1234",
            "pha",
            "tsx",
            "jmp somewhere",
        ] {
            assert!(facts.instruction(line).is_none(), "{line}");
        }
        for line in [
            "lda __eb_obj_data+7",
            "lda __eb_obj_other",
            "sta __eb_frames+3",
            "sta __eb_src+1",
            "sta (__eb_dst),y",
            "lda (__eb_src),y",
        ] {
            assert!(facts.instruction(line).is_some(), "{line}");
        }
        assert_eq!(
            facts.instruction("lda entry__arg0+1"),
            facts.instruction("lda __eb_frames+1")
        );
        assert_eq!(
            facts.instruction("lda #<(entry__arg0+1)"),
            facts.instruction("lda #<(__eb_frames+1)")
        );
        assert_ne!(
            facts.instruction("lda #<(__eb_obj_data+3)"),
            facts.instruction("lda #<(__eb_obj_other+3)")
        );
        assert_ne!(
            facts.instruction("lda #>(__eb_obj_data+3)"),
            facts.instruction("lda #<(__eb_obj_data+3)")
        );
    }
    #[test]
    fn repeated_regions_are_relocated_and_nonoverlapping() {
        let source=".segment \"CODE\"\n__eb_fn_entry:\n    lda entry__arg0\n    sta __eb_obj_data\n    lda entry__arg0+1\n    sta __eb_obj_data+1\nfirst:\n    lda __eb_frames\n    sta __eb_obj_data\n    lda __eb_frames+1\n    sta __eb_obj_data+1\nsecond:\n    lda entry__local0\n    sta __eb_obj_data\n    lda entry__local0+1\n    sta __eb_obj_data+1\n    rts\n";
        let result = optimize(
            source.into(),
            &program(),
            &[frame()],
            &BTreeMap::new(),
            &Default::default(),
        );
        assert_eq!(result.matches("jsr __eb_outline_").count(), 2);
        assert_eq!(result.matches("jmp __eb_outline_").count(), 1);
        assert!(result.contains("1 leaves, 3 sites, 15 code bytes saved"));
        assert_eq!(result.matches("sta __eb_obj_data\n").count(), 1);
        assert!(result.contains("lda __eb_frames+1"));
    }

    #[test]
    fn terminal_known_calls_reuse_the_existing_return_address() {
        let source =
            ".segment \"CODE\"\n__eb_fn_entry:\n jsr __eb_leaf\n rts\n__eb_leaf:\n lda #1\n rts\n";
        assert_eq!(stack_bound(source, &program(), &BTreeMap::new()), Some(22));
        let result = optimize(
            source.into(),
            &program(),
            &[frame()],
            &BTreeMap::new(),
            &Default::default(),
        );
        assert!(result.contains("__eb_fn_entry:\n    jmp __eb_leaf\n__eb_leaf:"));
        assert!(result.contains("Size tail calls: 1 code bytes saved; -9 cycles/site"));
        assert_eq!(stack_bound(&result, &program(), &BTreeMap::new()), Some(20));
    }

    #[test]
    fn tail_calls_keep_labels_unknown_targets_and_stack_failures_conservative() {
        for between in [
            "entry_return:\n",
            ".export entry_return\nentry_return:\n",
            "; boundary\n",
            "\n",
        ] {
            let source = format!(".segment \"CODE\"\n__eb_fn_entry:\n jsr __eb_leaf\n{between} rts\n__eb_leaf:\n rts\n");
            let result = optimize(
                source,
                &program(),
                &[frame()],
                &BTreeMap::new(),
                &Default::default(),
            );
            assert!(result.contains("jsr __eb_leaf"), "{between}");
        }
        for body in [
            "jsr missing\nrts",
            "jsr __eb_fn_entry\nrts",
            "pha\njsr __eb_leaf\nrts",
        ] {
            let source = format!(".segment \"CODE\"\n__eb_fn_entry:\n{body}\n__eb_leaf:\nrts\n");
            let result = optimize(
                source,
                &program(),
                &[frame()],
                &BTreeMap::new(),
                &Default::default(),
            );
            assert!(result.contains("outlining declined"), "{body}");
            assert!(!result.contains("Size tail calls:"));
        }
        let data = ".segment \"RODATA\"\njsr __eb_leaf\nrts\n.segment \"CODE\"\n__eb_fn_entry:\nrts\n__eb_leaf:\nrts\n";
        assert!(tail_calls(data.into(), &program())
            .0
            .contains("jsr __eb_leaf\nrts"));
    }
    #[test]
    fn stack_bound_includes_live_pushes_and_nested_calls() {
        let source=".segment \"CODE\"\n__eb_fn_entry:\n php\n jsr child\n plp\n rts\nchild:\n pha\n php\n plp\n pla\n rts\n";
        assert_eq!(stack_bound(source, &program(), &BTreeMap::new()), Some(25));
        for body in [
            "tsx\n rts",
            "pla\n rts",
            "pha\n rts",
            "jmp (__eb_src)",
            "jsr __eb_fn_entry\n rts",
            "jsr unknown\n rts",
            "again:\n pha\n bne again\n pla\n rts",
        ] {
            let source = format!(".segment \"CODE\"\n__eb_fn_entry:\n{body}\n");
            assert_eq!(
                stack_bound(&source, &program(), &BTreeMap::new()),
                None,
                "{body}"
            );
            assert!(optimize(
                source,
                &program(),
                &[frame()],
                &BTreeMap::new(),
                &Default::default()
            )
            .contains("outlining declined"));
        }
    }
    #[test]
    fn contiguous_entry_points_share_the_callers_return_address() {
        let bound = |prefix, suffix| {
            let source = format!(
                ".segment \"CODE\"\n__eb_fn_entry:\n jsr first\n jsr next\n rts\n\
                 first:\n {prefix}\nnext:\n {suffix}\n"
            );
            stack_bound(&source, &program(), &BTreeMap::new())
        };
        // Entry, interrupt reserve, outline reserve, one JSR and one PHP.
        assert_eq!(bound("clc", "php\n plp\n rts"), Some(23));
        assert_eq!(bound("clc\n ; shared entry", "rts"), Some(22));
        for prefix in [
            "pha",
            "clc\n .byte 0",
            "clc\n .byte 0\n nop",
            "clc\n .segment \"CODE\"",
        ] {
            assert_eq!(bound(prefix, "rts"), None, "{prefix}");
        }
        assert_eq!(bound("clc", "jsr first\n rts"), None);
        assert_eq!(bound("clc", "pha\n rts"), None);
        assert_eq!(bound("clc", "nop"), None);
    }
    #[test]
    fn terminal_guard_accounts_for_brk_and_requires_the_exact_return_path() {
        let prefix =
            ".segment \"CODE\"\n__eb_fn_entry:\n jsr child\n rts\nchild:\n pha\n bne ok\ntrap:\n";
        let bound = |body| {
            let source = format!("{prefix}{body}\nok:\n pla\n rts\n");
            stack_bound(&source, &program(), &BTreeMap::new())
        };
        // Entry + IRQ margin + outline reserve + JSR + PHA + BRK.
        assert_eq!(bound("brk\n nop\n jmp trap"), Some(26));
        for body in [
            "brk",
            "brk\n nop\n jmp ok",
            "brk\n jmp trap",
            "brk\n .byte 1\n nop\n jmp trap",
            "brk\n nop\n .byte 1\n jmp trap",
            "brk\n nop\n jmp missing",
        ] {
            assert_eq!(bound(body), None, "{body}");
        }
    }
    #[test]
    fn near_limit_call_chain_declines_extra_leaf() {
        for (links, expected) in [(0, Some(20)), (118, Some(256)), (119, None)] {
            let mut source = String::from(".segment \"CODE\"\n__eb_fn_entry:\n");
            for n in 0..links {
                writeln!(source, "jsr chain{n}\nrts\nchain{n}:").unwrap();
            }
            source.push_str("rts\n");
            assert_eq!(stack_bound(&source, &program(), &BTreeMap::new()), expected);
        }
    }
    #[test]
    fn known_indirect_switch_has_explicit_successors() {
        let source=".segment \"CODE\"\n__eb_fn_entry:\ndispatch:\n jmp (__eb_src)\na:\n php\n plp\n rts\nb:\n rts\n";
        let edges = BTreeMap::from([("dispatch".into(), vec!["a".into(), "b".into()])]);
        assert_eq!(stack_bound(source, &program(), &edges), Some(21));
        assert_eq!(stack_bound(source, &program(), &BTreeMap::new()), None);
    }
    #[test]
    fn readonly_code_symbols_and_unbounded_addends_do_not_alias_data() {
        let facts = Facts::new(&program(), &[frame()]);
        for line in [
            "lda __eb_fn_entry",
            "sta __eb_obj_data-1",
            "sta __eb_obj_data+65536",
            "lda __eb_obj_data+9223372036854775807+1",
            "lda #<(__eb_obj_data+3*2)",
        ] {
            assert!(facts.instruction(line).is_none(), "{line}");
        }
        // Relocations can name code and arbitrary addends without accessing it.
        assert!(facts.instruction("lda #>(__eb_fn_entry+2)").is_some());
        assert!(facts.instruction("lda #<(__eb_obj_data-1)").is_some());
    }
}
