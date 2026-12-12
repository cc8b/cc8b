//! A profile controls code placement only. Never infer a C value, a loop
//! bound or an unreachable path from the absence of a measured execution.
pub mod control;
use crate::c99::ir::Program;
use std::collections::BTreeSet;
use std::fmt::Write;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Profile {
    hot: BTreeSet<String>,
    unmatched: usize,
}

impl Profile {
    /// Parse the target's list from ordinary C block comments. The accepted
    /// YAML subset is a mapping of targets to block lists of C identifiers.
    /// There are no external files, anchors, aliases or executable directives.
    pub fn from_source(source: &str, target: &str, program: &Program) -> Result<Self, String> {
        let names = program.functions.iter().map(|f| f.name.as_str()).collect();
        Self::select(source, target, &names)
    }

    fn select(source: &str, target: &str, names: &BTreeSet<&str>) -> Result<Self, String> {
        let mut targets = BTreeSet::new();
        let mut hot = BTreeSet::new();
        for block in crate::c99::preprocess::profile_comments(source)? {
            let mut active = None;
            let mut seen = BTreeSet::new();
            for row in block.lines().map(str::trim_end) {
                if row.is_empty() || row.trim_start().starts_with('#') {
                    continue;
                }
                if let Some(key) = row.strip_suffix(':') {
                    let cpu = key
                        .strip_prefix('"')
                        .and_then(|s| s.strip_suffix('"'))
                        .unwrap_or(key);
                    if cpu.is_empty()
                        || !cpu.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
                    {
                        return Err(format!("invalid cc8b-profile target {key:?}"));
                    }
                    if !targets.insert(cpu.to_owned()) {
                        return Err(format!("duplicate {cpu} cc8b-profile"));
                    }
                    active = Some(cpu == target);
                    seen.clear();
                    continue;
                }
                let invalid = || format!("invalid cc8b-profile entry {row:?}");
                let item = row.strip_prefix("  - ").ok_or_else(invalid)?;
                let name = item
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(item);
                if name.is_empty()
                    || !name.bytes().enumerate().all(|(i, b)| {
                        b == b'_' || b.is_ascii_alphabetic() || i > 0 && b.is_ascii_digit()
                    })
                {
                    return Err(invalid());
                }
                if !seen.insert(name) {
                    return Err(format!("duplicate cc8b-profile function {name}"));
                }
                if active.ok_or_else(invalid)? {
                    hot.insert(name.to_owned());
                }
            }
        }
        if !targets.contains(target) {
            return Err(format!("missing embedded cc8b-profile for {target}"));
        }
        let listed = hot.len();
        hot.retain(|s| names.contains(s.as_str()));
        if hot.is_empty() {
            return Err(format!("{target} profile has no matching functions"));
        }
        Ok(Self {
            unmatched: listed - hot.len(),
            hot,
        })
    }

    /// Use exclusive cycles, including all visits in loops. Keep the smallest
    /// set covering four fifths of self time and include all ties. This is an
    /// offline starting point, never an implicit update during compilation.
    pub fn train<'a>(functions: impl IntoIterator<Item = (&'a str, u64)>) -> Self {
        let mut rows: Vec<_> = functions.into_iter().filter(|(_, n)| *n != 0).collect();
        rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let total: u128 = rows.iter().map(|(_, n)| u128::from(*n)).sum();
        let mut selected = Self::default();
        let (mut covered, mut last) = (0u128, 0);
        for (name, n) in rows {
            if covered * 5 >= total * 4 && last != n {
                break;
            }
            selected.hot.insert(name.into());
            covered += u128::from(n);
            last = n;
        }
        selected
    }

    /// Offline pruning. Render the entire image for each trial. A hint can
    /// affect sharing in other functions, even if its own code never moves.
    pub fn reduce(
        &self,
        mut render: impl FnMut(&Self) -> Result<String, String>,
    ) -> Result<Self, String> {
        let wanted = render(self)?;
        let mut result = self.clone();
        loop {
            let before = result.hot.len();
            for name in result.hot.clone() {
                result.hot.remove(&name);
                if render(&result)? != wanted {
                    result.hot.insert(name);
                }
            }
            if result.hot.len() == before {
                return Ok(result);
            }
        }
    }

    /// Only decisions are serialized. Counters, addresses and sample sizes
    /// belong in a separate report, never in the source of a normal build.
    pub fn yaml(&self, target: &str) -> String {
        if self.hot.is_empty() {
            return String::new();
        }
        let mut out = format!("\"{target}\":\n");
        for name in &self.hot {
            writeln!(out, "  - \"{name}\"").unwrap();
        }
        out
    }

    pub fn summary(&self) -> String {
        format!(
            "{} hot functions protected from outlining, {} outside the reachable set",
            self.hot.len(),
            self.unmatched
        )
    }

    pub(crate) fn protects(&self, name: &str) -> bool {
        self.hot.contains(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_matching_target_comment_is_used() {
        let names = BTreeSet::from(["a", "b"]);
        let source = r#"
        const char *s = "/* cc8b-profile */";
        // /* cc8b-profile
        /* cc8b-profile
"z80":
  - "a"
  - harness
"6502":
  - b
*/
"#;
        let p = Profile::select(source, "z80", &names).unwrap();
        assert!(p.protects("a") && !p.protects("b"));
        assert_eq!(p.unmatched, 1);
        assert!(Profile::select(source, "6502", &names)
            .unwrap()
            .protects("b"));
        let orphan = source.replace("cc8b-profile\n\"z80", "cc8b-profile\n  - orphan\n\"z80");
        assert!(Profile::select(&orphan, "z80", &names).is_err());
        assert!(Profile::select(&source.repeat(2), "z80", &names).is_err());
        assert!(Profile::select(&source.replace("  - harness", "  - a"), "z80", &names).is_err());
        assert!(Profile::select("// /* cc8b-profile\n", "z80", &names).is_err());
    }
    #[test]
    fn training_is_order_independent_and_ties_are_not_split() {
        let rows = [("b", 13), ("a", 68), ("d", 6), ("c", 13)];
        let p = Profile::train(rows);
        assert_eq!(p, Profile::train(rows.into_iter().rev()));
        assert!(p.protects("a") && p.protects("b") && p.protects("c") && !p.protects("d"));
        assert_eq!(Profile::train([("a", 80), ("b", 20)]).hot.len(), 1);
        assert_eq!(
            Profile::train([("a", u64::MAX), ("b", u64::MAX)]).hot.len(),
            2
        );
        let minimal = p.reduce(|s| Ok(s.protects("b").to_string())).unwrap();
        assert_eq!(minimal.yaml("z80"), "\"z80\":\n  - \"b\"\n");
        assert!(p.reduce(|_| Err("bad build".into())).is_err());
    }
}
