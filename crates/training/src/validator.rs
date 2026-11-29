//! ProblemValidator (spec 5.1/5.3): a problem is valid only if its witness, replayed as real
//! key inputs through the tick engine, satisfies the goal (finesse problems: with optimal cost).

use crate::problem::{fingerprint, Goal, Problem};
use crate::session::{AttemptSession, Status};
use stacklab_engine::replay::ruleset_by_version;

pub const VALIDATION_VERSION: &str = "V2";

/// A problem is rejected as trivial when random legal placements solve it this often.
pub const TRIVIAL_RANDOM_RATE: f64 = 0.25;
pub const TRIVIAL_PLAYOUTS: u32 = 24;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub valid: bool,
    pub validation_version: &'static str,
    pub reason: Option<String>,
}

pub fn verify(problem: &Problem) -> Verdict {
    let fail = |r: String| Verdict {
        valid: false,
        validation_version: VALIDATION_VERSION,
        reason: Some(r),
    };
    if ruleset_by_version(&problem.ruleset_version).is_none() {
        return fail(format!("unknown ruleset {}", problem.ruleset_version));
    }
    if fingerprint(problem.module, &problem.initial, &problem.goal) != problem.fingerprint {
        return fail("fingerprint mismatch".into());
    }
    // spec 3: pieces always come from a 7-bag (no impossible sequences such as OOO)
    if !stacklab_engine::piece::bag_consistent(&problem.initial.queue) {
        let q: String = problem.initial.queue.iter().map(|p| p.to_char()).collect();
        return fail(format!("queue {q} is not a 7-bag sequence"));
    }
    let s = match replay(problem, &problem.witness) {
        Ok(s) => s,
        Err(e) => return fail(e),
    };
    match s.status() {
        Status::Success => {}
        other => return fail(format!("witness does not solve the problem: {other:?}")),
    }
    let r = s.result();
    if let Goal::Finesse { .. } = problem.goal {
        if r.finesse_success != Some(true) {
            return fail(format!(
                "witness not optimal: inputs {:?}",
                r.inputs_per_piece
            ));
        }
    }
    // a training problem must need skill: reject it if random placements solve it often
    let rate = random_success_rate(problem, TRIVIAL_PLAYOUTS);
    if rate >= TRIVIAL_RANDOM_RATE {
        return fail(format!("trivial: random play solves {:.0}%", rate * 100.0));
    }
    Verdict {
        valid: true,
        validation_version: VALIDATION_VERSION,
        reason: None,
    }
}

/// Replays a witness through a fresh attempt session (real key inputs, tick engine).
pub fn replay(problem: &Problem, w: &crate::problem::Witness) -> Result<AttemptSession, String> {
    let mut s = AttemptSession::new(problem, w.handling)?;
    let spf = s.game().ruleset().timing.subframes_per_frame as u64;
    let mut inputs = w.inputs.clone();
    inputs.sort_by_key(|e| e.time);
    let mut i = 0;
    for _ in 0..w.frames + 60 {
        let end = (s.game().tick() + 1) * spf;
        let start = i;
        while i < inputs.len() && inputs[i].time < end {
            i += 1;
        }
        s.step(&inputs[start..i]);
        if *s.status() != Status::Running {
            break;
        }
    }
    Ok(s)
}

/// Share of `n` random playouts (uniformly random option and legal placement each piece)
/// that the attempt judge accepts. Deterministic for a given problem.
pub fn random_success_rate(problem: &Problem, n: u32) -> f64 {
    use crate::gen_common::GameSim;
    use stacklab_engine::movegen::placements;
    let Some(rs) = ruleset_by_version(&problem.ruleset_version) else {
        return 0.0;
    };
    let rules = stacklab_engine::MoveRules::from_ruleset(&rs);
    let mut rng = stacklab_engine::rng::Rng::new(problem.seed ^ 0x7a1d);
    let mut wins = 0;
    for _ in 0..n {
        let mut sim = GameSim::new(rs.clone(), problem.seed, &problem.initial);
        for _ in 0..24 {
            let opts = sim.options();
            if opts.is_empty() {
                break;
            }
            let (piece, hold) = opts[rng.below(opts.len() as u64) as usize];
            let pls = placements(sim.game.board(), piece, &rules);
            if pls.is_empty() {
                break;
            }
            let mut next = None;
            for _ in 0..4 {
                let pl = &pls[rng.below(pls.len() as u64) as usize];
                if let Some(s) = sim.play(pl, hold, &rules) {
                    next = Some(s);
                    break;
                }
            }
            let Some(s) = next else { break };
            sim = s;
            match replay(problem, &sim.witness()).map(|s| s.status().clone()) {
                Ok(Status::Running) => {}
                Ok(Status::Success) => {
                    wins += 1;
                    break;
                }
                _ => break,
            }
        }
    }
    wins as f64 / n.max(1) as f64
}
