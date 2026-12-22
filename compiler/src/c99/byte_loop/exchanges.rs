//! Adjacent byte swaps are a single forward walk even for overlapping
//! ranges. Never combine through a second entry or a visible index store.

use super::*;

struct Region {
    local: Vec<bool>,
    incoming: HashMap<Label, usize>,
    escaped: HashSet<LocalId>,
}

impl Region {
    fn new(f: &Function) -> Self {
        let mut incoming = HashMap::new();
        for inst in &f.instructions {
            match inst {
                Inst::Jump(l) => *incoming.entry(*l).or_default() += 1,
                Inst::Branch { yes, no, .. } => {
                    for l in [yes, no] {
                        *incoming.entry(*l).or_default() += 1;
                    }
                }
                _ => {}
            }
        }
        Self {
            local: verify::single_use_values(f),
            incoming,
            escaped: crate::c99::opt::escaping_locals(f).0,
        }
    }

    fn scalar<'a>(&self, p: &Program, f: &'a Function, start: usize) -> Option<Plan<'a>> {
        if !matches!(
            f.instructions[start],
            Inst::Address {
                address: Address::Global(_),
                ..
            }
        ) {
            return None;
        }
        let mut stores = 0;
        for (at, inst) in f.instructions.iter().enumerate().skip(start).take(32) {
            if matches!(
                inst,
                Inst::Store {
                    volatile: false,
                    ..
                }
            ) {
                stores += 1;
                if stores == 2 {
                    let (source, dest) = transfer(f, None, &f.instructions[start..=at], |_| false)?;
                    let (Source::Bytes(a), Destination::Exchange(b)) = (source, dest) else {
                        return None;
                    };
                    for s in [a, b] {
                        let o = p.objects.iter().find(|o| o.name == s.name)?;
                        if o.read_only || s.offset >= o.data.len() {
                            return None;
                        }
                    }
                    return Some(Plan {
                        end: at + 1,
                        source,
                        dest,
                        len: 1,
                        write_back: None,
                    });
                }
            } else if !self.local[verify::destination(inst)?] {
                return None;
            }
        }
        None
    }
}

fn extend(a: &mut Plan<'_>, b: &Plan<'_>) -> Option<()> {
    let (Source::Bytes(x), Destination::Exchange(y)) = (a.source, a.dest) else {
        return None;
    };
    let after = |s: Slice<'_>, next: Slice<'_>| {
        s.name == next.name && s.offset + usize::from(a.len) == next.offset
    };
    if !matches!((b.source,b.dest),(Source::Bytes(u),Destination::Exchange(v)) if after(x,u) && after(y,v))
    {
        return None;
    }
    if matches!((a.write_back,b.write_back),(Some((x,_)),Some((y,_))) if x!=y) {
        return None;
    }
    a.len = a.len.checked_add(b.len)?;
    a.write_back = b.write_back.or(a.write_back);
    a.end = b.end;
    Some(())
}

pub(super) fn fuse<'a>(p: &Program, f: &'a Function, plans: &mut BTreeMap<usize, Plan<'a>>) {
    if !plans
        .values()
        .any(|plan| matches!(plan.dest, Destination::Exchange(_)))
    {
        return;
    }
    let facts = Region::new(f);
    let mut at = 0;
    while at < f.instructions.len() {
        let existing = plans.get(&at).copied();
        let Some(mut group) = existing.or_else(|| facts.scalar(p, f, at)) else {
            at += 1;
            continue;
        };
        let mut next = group.end;
        let mut loop_member = existing.is_some();
        let mut fused = false;
        while let Destination::Exchange(_) = group.dest {
            if loop_member {
                let Some(Inst::Label(exit)) = f.instructions.get(next) else {
                    break;
                };
                if facts.incoming.get(exit) != Some(&1) {
                    break;
                }
                next += 1;
            }
            if next >= f.instructions.len() {
                break;
            }
            let following = plans.get(&next).copied();
            let Some(part) = following.or_else(|| facts.scalar(p, f, next)) else {
                break;
            };
            if [group.write_back, part.write_back]
                .into_iter()
                .flatten()
                .any(|(id, _)| facts.escaped.contains(&id))
                || extend(&mut group, &part).is_none()
            {
                break;
            }
            loop_member = following.is_some();
            plans.remove(&next);
            next = group.end;
            fused = true;
        }
        if fused {
            plans.insert(at, group);
        }
        at = group.end;
    }
}
