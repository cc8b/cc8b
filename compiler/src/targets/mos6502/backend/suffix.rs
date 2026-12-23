//! Reuse existing cold endings after outlining and switch dispatch. Jump to
//! an identical terminal sequence, or call an existing straight-line suffix
//! ending in RTS. The latter must remain a leaf even after all replacements.
use super::outline::{call_weights, expression, splits_test};
use crate::profile::Profile;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::fmt::Write;

const WINDOW: usize = 16;

#[derive(Default)]
struct Layout<'a> {
    aliases: HashMap<&'a str, i64>,
    objects: HashMap<&'a str, (usize, usize)>, // operand width and object extent
    labels: HashSet<&'a str>,
}

impl<'a> Layout<'a> {
    fn read(lines: &[&'a str]) -> Option<Self> {
        let mut layout = Self::default();
        let mut segment = "";
        let mut object = None;
        for line in lines {
            let text = line.trim();
            if let Some(name) = text.strip_prefix(".segment ") {
                segment = name;
                object = None;
            } else if segment == "\"CODE\"" {
                if let Some(name) = text.strip_suffix(':') {
                    layout.labels.insert(name);
                } else if text.starts_with('.') && !text.starts_with(".export ") {
                    // Alignment padding or conditional code could grow a
                    // relative branch span even when the code itself shrinks.
                    return None;
                }
            } else if let Some((name, offset)) = text.split_once(" = __eb_frames + ") {
                layout.aliases.insert(name, offset.parse().ok()?);
            } else {
                // In optional ZP blocks, use the smaller encoding. Falling
                // back to BSS then only increases the number of bytes saved.
                let width = match segment {
                    "\"ZEROPAGE\"" => 2,
                    "\"BSS\"" | "\"DATA\"" | "\"RODATA\"" => 3,
                    _ => continue,
                };
                let data = if let Some((name, value)) = text.split_once(':') {
                    layout.objects.insert(name, (width, 0));
                    object = Some(name);
                    value.trim()
                } else {
                    text
                };
                if let Some(name) = object {
                    let size = if let Some(n) = data.strip_prefix(".res ") {
                        n.parse::<usize>().ok()?
                    } else if let Some(items) = data.strip_prefix(".byte ") {
                        items.split(',').count()
                    } else if let Some(items) = data.strip_prefix(".word ") {
                        2 * items.split(',').count()
                    } else {
                        continue;
                    };
                    let extent = &mut layout.objects.get_mut(name)?.1;
                    *extent = extent.checked_add(size)?;
                }
            }
        }
        Some(layout)
    }

    // Keep symbolic operands until assembly. Canonicalize frame aliases for
    // matching only, never by substituting an address into the program.
    fn token(&self, line: &str) -> Option<(String, usize, bool)> {
        let (op, arg) = line.split_once(' ').unwrap_or((line, ""));
        if op == "jsr"
            && self.labels.contains(arg)
            && (arg.starts_with("__eb_fn_") || arg.starts_with("__eb_outline_"))
        {
            return Some((line.into(), 3, false));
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
        ) && arg.is_empty()
            || matches!(op, "asl" | "lsr" | "rol" | "ror") && matches!(arg, "" | "a")
        {
            return Some((line.into(), 1, true));
        }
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
                | "asl"
                | "lsr"
                | "rol"
                | "ror"
                | "inc"
                | "dec"
        ) {
            return None;
        }
        if let Some(imm) = arg.strip_prefix('#') {
            let (symbol, value) = expression(imm.strip_prefix(['<', '>']).unwrap_or(imm))?;
            let key = if symbol.is_none() && !imm.starts_with(['<', '>']) {
                format!("{op} #{value}")
            } else {
                line.into()
            };
            return Some((key, 2, true));
        }
        // Stack inspection, arbitrary addresses and indirect operations are
        // barriers. An indexed operation may be reused via a stack-free jump.
        if arg.starts_with('(') {
            return None;
        }
        let (base, index) = arg.split_once(',').unwrap_or((arg, ""));
        if !matches!(index, "" | "x" | "y") {
            return None;
        }
        let (symbol, mut offset) = expression(base)?;
        let name = symbol.as_deref()?;
        let name = if let Some(slot) = self.aliases.get(name) {
            offset = offset.checked_add(*slot)?;
            "__eb_frames"
        } else {
            name
        };
        let &(width, extent) = self.objects.get(name)?;
        if usize::try_from(offset).ok()? >= extent {
            return None;
        }
        Some((
            format!("{op} {name}+{offset},{index}"),
            width,
            index.is_empty(),
        ))
    }
}

pub(super) fn share(source: &str, profile: &Profile, stack: usize) -> Option<(String, usize)> {
    if stack > 256 || source.contains("__eb_suffix_") {
        return None;
    }
    let lines: Vec<_> = source.lines().collect();
    let layout = Layout::read(&lines)?;
    let mut cold = false;
    let mut code = false;
    let mut ids = HashMap::new();
    let mut costs = Vec::new();
    let mut tokens = Vec::with_capacity(lines.len());
    let mut exits = vec![None; lines.len() + 1];
    for (i, line) in lines.iter().enumerate() {
        let text = line.trim();
        if let Some(name) = text.strip_prefix(".segment ") {
            code = name == "\"CODE\"";
        } else if let Some(label) = text.strip_suffix(':') {
            if let Some(name) = label.strip_prefix("__eb_fn_") {
                cold = !profile.protects(name);
            } else if label.starts_with("__eb_") && !label.starts_with("__eb_label_") {
                cold = label.starts_with("__eb_outline_");
            }
        }
        let mut token = None;
        if code && cold {
            if text == "rts"
                || text
                    .strip_prefix("jmp ")
                    .is_some_and(|s| layout.labels.contains(s))
            {
                exits[i] = Some(text);
            } else if let Some((key, width, leaf)) = layout.token(text) {
                token = Some(*ids.entry(key).or_insert_with(|| {
                    costs.push((width, leaf));
                    costs.len() - 1
                }));
            }
        }
        tokens.push(token);
    }

    // Group donors by the complete suffix and its exit. Retain all equivalent
    // sites but enqueue only one choice per receiver, avoiding a quadratic
    // list of pairs for common short return paths.
    let mut donors = HashMap::<_, Vec<_>>::new();
    for (end, exit) in exits.iter().enumerate() {
        let Some(exit) = *exit else { continue };
        for start in (end.saturating_sub(WINDOW)..end).rev() {
            if tokens[start].is_none() {
                break;
            }
            donors
                .entry((&tokens[start..end], exit))
                .or_default()
                .push(start);
        }
    }
    let weights = call_weights(&lines);
    let mut options = Vec::new();
    for at in 0..lines.len() {
        let mut bytes = 0;
        let mut leaf = true;
        for end in at + 1..=lines.len().min(at + WINDOW) {
            let Some(id) = tokens[end - 1] else { break };
            bytes += costs[id].0;
            leaf &= costs[id].1;
            let key = &tokens[at..end];
            if let Some(exit) = exits[end] {
                let size = bytes + if exit == "rts" { 1 } else { 3 };
                if size > 3 && donors[&(key, exit)].len() > 1 {
                    options.push((Reverse(size), false, Reverse(at), end));
                }
            }
            if leaf
                && bytes > 3
                && stack <= 254
                && exits[end] != Some("rts")
                && donors.contains_key(&(key, "rts"))
            {
                let split = if splits_test(&lines, end) {
                    costs[id].0
                } else {
                    0
                };
                if bytes - 3 >= crate::outline::minimum_saving(weights[at], split) {
                    options.push((Reverse(bytes), true, Reverse(at), end));
                }
            }
        }
    }
    options.sort_unstable();
    let mut keep = vec![false; lines.len()];
    let mut removed = vec![false; lines.len()];
    let mut plan = HashMap::new();
    let mut labels = HashSet::new();
    let mut calls = 0;
    let mut saved = 0;
    for (Reverse(size), call, Reverse(at), end) in options {
        let stop = end + usize::from(!call);
        if keep[at..stop].contains(&true) || removed[at..stop].contains(&true) {
            continue;
        }
        let exit = if call { "rts" } else { exits[end]? };
        let length = end - at + 1; // retain the donor's exit as well
        let Some(&donor) = donors[&(&tokens[at..end], exit)]
            .iter()
            .find(|&&d| (d >= stop || d + length <= at) && !removed[d..d + length].contains(&true))
        else {
            continue;
        };
        keep[donor..donor + length].fill(true);
        removed[at..stop].fill(true);
        labels.insert(donor);
        calls += usize::from(call);
        saved += size - 3;
        plan.insert(at, (stop, donor, call));
    }
    if plan.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < lines.len() {
        if labels.contains(&i) {
            writeln!(out, "__eb_suffix_{i}:").unwrap();
        }
        if let Some(&(stop, donor, call)) = plan.get(&i) {
            let op = if call { "jsr" } else { "jmp" };
            writeln!(out, "    {op} __eb_suffix_{donor}").unwrap();
            i = stop;
        } else {
            writeln!(out, "{}", lines[i]).unwrap();
            i += 1;
        }
    }
    // Leaf donors cannot acquire calls, so new return addresses never nest.
    let required = stack + if calls == 0 { 0 } else { 2 };
    writeln!(
        out,
        "; Suffix sharing: {calls} leaf calls, {} tail jumps, at least {saved} code bytes saved.",
        plan.len() - calls
    )
    .unwrap();
    Some((out, required))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = ".segment \"CODE\"\n";

    #[test]
    fn decline_a_one_byte_saving_that_splits_a_test_or_nests_a_common_call() {
        let source = format!(
            "{CODE}__eb_fn_entry:\n lda #4\n cmp #5\n bcs done\ndone:\n rts\n__eb_fn_tail:\n lda #4\n cmp #5\n rts\n"
        );
        assert!(share(&source, &Profile::default(), 16).is_none());
        let arithmetic = source.replace("cmp", "adc");
        assert!(share(&arithmetic, &Profile::default(), 16).is_some());
        let nested = arithmetic.replace(
            "__eb_fn_entry:\n",
            "__eb_fn_entry:\n jsr __eb_outline_0\n jsr __eb_outline_0\n jmp __eb_outline_0\n__eb_outline_0:\n",
        );
        assert!(share(&nested, &Profile::default(), 16).is_none());
    }

    #[test]
    fn calls_cold_returning_suffixes_only_when_one_more_word_fits() {
        let source = format!("{CODE}__eb_fn_entry:\n lda #$04\n adc #5\n bcs done\ndone:\n rts\n__eb_fn_tail:\n lda #4\n adc #5\n rts\n");
        let (text, stack) = share(&source, &Profile::default(), 254).unwrap();
        assert_eq!(stack, 256);
        assert!(text.contains("jsr __eb_suffix_"));
        assert_eq!(text.matches("adc #5").count(), 1);
        assert!(text.contains(" bcs done\ndone:\n rts"));
        assert!(share(&source, &Profile::default(), 255).is_none());
        for hot in ["entry", "tail"] {
            assert!(share(&source, &Profile::train([(hot, 1)]), 16).is_none());
        }
        assert!(share(&text, &Profile::default(), 254).is_none());
    }

    #[test]
    fn a_terminal_transfer_can_share_existing_calls_at_the_stack_limit() {
        let body = " jsr __eb_fn_work\n jmp finish\n";
        let source = format!(
            "{CODE}__eb_fn_entry:\n{body}other:\n{body}finish:\n rts\n__eb_fn_work:\n rts\n"
        );
        let (out, stack) = share(&source, &Profile::default(), 256).unwrap();
        assert_eq!(stack, 256);
        assert_eq!(out.matches("jsr __eb_fn_work").count(), 1);
        assert!(out.contains("jmp __eb_suffix_"));
        let different = source.replacen("jmp finish", "jmp other", 1);
        assert!(share(&different, &Profile::default(), 16).is_none());
        // A call *into* a non-leaf donor would need a fresh graph proof.
        let call = source
            .replace("jmp finish", "rts")
            .replacen(" rts", " inx", 1);
        assert!(share(
            &call.replace("jsr", "lda #3\n jsr"),
            &Profile::default(),
            16
        )
        .is_none());
    }

    #[test]
    fn frame_aliases_pay_in_every_enabled_layout() {
        let source = format!(".segment \"BSS\"\n__eb_frames: .res 8\nentry__arg0 = __eb_frames + 1\n{CODE}__eb_fn_entry:\n lda entry__arg0+1\n tax\n inx\n rts\n__eb_fn_tail:\n lda __eb_frames+2\n tax\n rts\n");
        let (out, stack) = share(&source, &Profile::default(), 24).unwrap();
        assert_eq!(stack, 26);
        assert!(out.contains("jsr __eb_suffix_"));
        let zp = source.replace(
            "__eb_frames:",
            ".ifdef CC8B_ZP_FRAMES\n.segment \"ZEROPAGE\"\n.endif\n__eb_frames:",
        );
        assert!(share(&zp, &Profile::default(), 24).is_none());
        let absolute = source
            .replace("entry__arg0+1", "__eb_frames+8")
            .replace("__eb_frames+2", "__eb_frames+8");
        assert!(share(&absolute, &Profile::default(), 24).is_none());
    }

    #[test]
    fn holds_leaf_donors_fixed_across_overlaps_and_preserves_noncode() {
        let data = ".segment \"RODATA\"\nblob:\n .byte 1,2,3\n";
        let source = format!("{data}{CODE}__eb_fn_first:\n lda #1\n adc #2\n eor #3\n tax\n rts\n__eb_fn_second:\n adc #2\n eor #3\n tay\n rts\n__eb_outline_0:\n lda #1\n adc #2\n eor #3\n rts\n");
        let (out, bound) = share(&source, &Profile::default(), 32).unwrap();
        assert_eq!(bound, 34);
        assert!(out.starts_with(data));
        assert_eq!(out.matches("jsr __eb_suffix_").count(), 2);
        assert_eq!(out.matches("adc #2").count(), 1);
        assert_eq!(out.matches("eor #3").count(), 1);
    }

    #[test]
    fn unknown_addresses_stack_ops_and_alignment_are_barriers() {
        for middle in [
            "pha",
            "tsx",
            "lda $01fc",
            "lda (__eb_src),y",
            "lda #<(*+1)",
            "bne other",
        ] {
            let block = format!(" lda #2\n {middle}\n tax\n");
            let source = format!("{CODE}__eb_fn_entry:\n{block} inx\nother:\n{block} rts\n");
            assert!(
                share(&source, &Profile::default(), 20).is_none(),
                "{middle}"
            );
        }
        let aligned = format!("{CODE}__eb_fn_entry:\n lda #2\n adc #3\n rts\n.align 16\nother:\n lda #2\n adc #3\n rts\n");
        assert!(share(&aligned, &Profile::default(), 20).is_none());
    }
}
