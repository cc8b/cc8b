//! Offline profile reduction for optimized, whole-program builds. Never writes
//! the input file. A normal build needs only the selected comment in the C file.
use eightbit_c::{c99, profile::Profile, z80};
use std::{collections::BTreeMap, env, fs, process::ExitCode};

fn weights<'a>(csv: &'a str, cpu: &str) -> Result<BTreeMap<&'a str, u64>, String> {
    let mut rows = csv.lines();
    if rows.next() != Some("function,code_bytes,self_cycles,target") {
        return Err("expected function,code_bytes,self_cycles,target".into());
    }
    let mut result = BTreeMap::new();
    for (i, row) in rows.enumerate() {
        let mut fields = row.split(',');
        let error = || format!("invalid or duplicate {cpu} profile row {}", i + 2);
        let name = fields.next().ok_or_else(error)?;
        let _bytes = fields
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(error)?;
        let cycles = fields
            .next()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(error)?;
        if name.is_empty()
            || fields.next() != Some(cpu)
            || fields.next().is_some()
            || result.insert(name, cycles).is_some()
        {
            return Err(error());
        }
    }
    Ok(result)
}

fn coverage(args: &[String]) -> Result<(u8, &[String]), String> {
    if args.first().is_none_or(|flag| flag != "--coverage") {
        return Ok((80, args));
    }
    let percent = args
        .get(1)
        .and_then(|n| n.parse::<u8>().ok())
        .filter(|n| (1..=100).contains(n))
        .ok_or("--coverage requires a percentage in 1..=100")?;
    Ok((percent, &args[2..]))
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    let (percent, args) = coverage(&args)?;
    let [cpu, path, csv, roots @ ..] = args else {
        return Err(
            "usage: train_profile [--coverage N] <6502|z80> source.c hot-functions.csv entry [entry ...]".into(),
        );
    };
    if !matches!(cpu.as_str(), "6502" | "z80") || roots.is_empty() {
        return Err("specify target 6502 or z80 and at least one entry point".into());
    }
    let read = |path: &str| fs::read_to_string(path).map_err(|e| format!("{path}: {e}"));
    let csv = read(csv)?;
    let counts = weights(&csv, cpu)?;
    let program = c99::compile(&read(path)?, &[], roots, true)?;
    // Exclude replay-only wrappers and runtime helpers before computing coverage.
    let candidate = Profile::train_for_coverage(
        program
            .functions
            .iter()
            .filter_map(|f| counts.get(f.name.as_str()).map(|&n| (f.name.as_str(), n))),
        percent,
    )?;
    if candidate == Profile::default() {
        return Err("no positive samples in reachable C functions".into());
    }
    // Z80 instruction selection is independent of outlining. Reuse the same
    // unoutlined program for every trial to avoid repeating register allocation.
    let reduced = if cpu == "z80" {
        let native = z80::backend::emit_with_layout(&program, Default::default())?;
        candidate.reduce(|p| Ok(native.clone().outlined(p).assembly))?
    } else {
        let options = c99::backend::EmitOptions {
            outline: true,
            ..Default::default()
        };
        candidate.reduce(|p| c99::backend::emit_with_profile(&program, options, p))?
    };
    let yaml = reduced.yaml(cpu);
    if yaml.is_empty() {
        eprintln!("No hints affect this build. Omit the profile and --profile-use.");
    } else {
        print!("/* cc8b-profile\n{yaml}*/\n");
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn coverage_is_optional_and_strict() {
        let args = ["--coverage".into(), "68".into(), "z80".into()];
        assert_eq!(coverage(&args).unwrap(), (68, &args[2..]));
        assert_eq!(coverage(&args[2..]).unwrap(), (80, &args[2..]));
        assert!(coverage(&args[..1]).is_err());
        for s in ["0", "101", "1.5", "z80"] {
            assert!(coverage(&["--coverage".into(), s.into()]).is_err());
        }
    }

    #[test]
    fn reject_wrong_cpu_and_ambiguous_counts() {
        let csv = "function,code_bytes,self_cycles,target\nstep,14,137,z80\n";
        assert_eq!(weights(csv, "z80").unwrap()["step"], 137);
        assert!(weights(csv, "6502").is_err());
        assert!(weights(&format!("{csv}step,14,20,z80"), "z80").is_err());
        assert!(weights(&csv.replace("137", "-2"), "z80").is_err());
    }
}
