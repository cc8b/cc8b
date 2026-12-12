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
    /// Find an applicable profile for an optimized whole-program build.
    /// A different target or an entry-point subset with no profiled functions
    /// is an ordinary unprofiled build. Invalid metadata is still an error.
    pub fn discover(source: &str, target: &str, program: &Program) -> Result<Option<Self>, String> {
        Ok(Self::parse(source, target, program)?.filter(|p| !p.hot.is_empty()))
    }

    /// Require a matching profile, for builds that must reproduce a trained image.
    pub fn from_source(source: &str, target: &str, program: &Program) -> Result<Self, String> {
        let profile = Self::parse(source, target, program)?
            .ok_or_else(|| format!("missing embedded cc8b-profile for {target}"))?;
        if profile.hot.is_empty() {
            return Err(format!("{target} profile has no matching functions"));
        }
        Ok(profile)
    }

    /// The accepted YAML subset is a mapping of targets to block lists of
    /// C identifiers. Resolve names only after entry-point pruning and inlining.
    fn parse(source: &str, target: &str, program: &Program) -> Result<Option<Self>, String> {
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
            return Ok(None);
        }
        let names: BTreeSet<_> = program.functions.iter().map(|f| f.name.as_str()).collect();
        let listed = hot.len();
        hot.retain(|s| names.contains(s.as_str()));
        Ok(Some(Self {
            unmatched: listed - hot.len(),
            hot,
        }))
    }

    /// Use exclusive cycles, including all visits in loops. Keep the smallest
    /// set covering four fifths of self time and include all ties. This is an
    /// offline starting point, never an implicit update during compilation.
    pub fn train<'a>(functions: impl IntoIterator<Item = (&'a str, u64)>) -> Self {
        Self::train_for_coverage(functions, 80).expect("80 is a valid percentage")
    }

    /// Try a different balance without changing any runtime assumptions.
    /// Coverage is measured in exclusive clocks, never instruction counts.
    pub fn train_for_coverage<'a>(
        functions: impl IntoIterator<Item = (&'a str, u64)>,
        percent: u8,
    ) -> Result<Self, String> {
        if !(1..=100).contains(&percent) {
            return Err("profile coverage must be in 1..=100".into());
        }
        let mut rows: Vec<_> = functions.into_iter().filter(|(_, n)| *n != 0).collect();
        rows.sort_unstable_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let total: u128 = rows.iter().map(|(_, n)| u128::from(*n)).sum();
        let mut selected = Self::default();
        let (mut covered, mut last) = (0u128, 0);
        for (name, n) in rows {
            if covered * 100 >= total * u128::from(percent) && last != n {
                break;
            }
            selected.hot.insert(name.into());
            covered += u128::from(n);
            last = n;
        }
        Ok(selected)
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
        let program =
            crate::c99::compile("void a(void) {} void b(void) {}", &[], &[], true).unwrap();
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
        let p = Profile::from_source(source, "z80", &program).unwrap();
        assert!(p.protects("a") && !p.protects("b"));
        assert_eq!(p.unmatched, 1);
        assert!(Profile::from_source(source, "6502", &program)
            .unwrap()
            .protects("b"));
        assert_eq!(Profile::discover(source, "z80", &program).unwrap(), Some(p));
        assert_eq!(Profile::discover(source, "other", &program).unwrap(), None);
        let stale = source.replace("  - b", "  - removed");
        assert_eq!(Profile::discover(&stale, "6502", &program).unwrap(), None);
        assert!(Profile::from_source(&stale, "6502", &program).is_err());
        let orphan = source.replace("cc8b-profile\n\"z80", "cc8b-profile\n  - orphan\n\"z80");
        assert!(Profile::from_source(&orphan, "z80", &program).is_err());
        assert!(Profile::from_source(&source.repeat(2), "z80", &program).is_err());
        assert!(
            Profile::from_source(&source.replace("  - harness", "  - a"), "z80", &program).is_err()
        );
        assert!(Profile::from_source("// /* cc8b-profile\n", "z80", &program).is_err());
    }
    #[test]
    fn coverage_uses_clocks_and_keeps_all_ties_at_the_boundary() {
        let rows = [("d", 0), ("a", 68), ("b", 13), ("c", 13), ("e", 6)];
        let at = |percent| Profile::train_for_coverage(rows, percent).unwrap();
        assert_eq!(at(68).yaml("z80"), "\"z80\":\n  - \"a\"\n");
        assert_eq!(at(69).hot.len(), 3);
        assert_eq!(at(80), Profile::train(rows));
        assert_eq!(at(100).hot.len(), 4);
        for bad in [0, 101] {
            assert!(Profile::train_for_coverage(rows, bad).is_err());
        }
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
