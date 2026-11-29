//! Problem quality gate (user feedback 2026-11-29): every served problem uses a real 7-bag
//! sequence, is not solved by random play, and PCs need at least 3 pieces.

use stacklab_engine::piece::bag_consistent;
use stacklab_engine::Ruleset;
use stacklab_opener::library::Library;
use stacklab_opener::loadout::OpenerLoadout;
use stacklab_training::policy::Policy;
use stacklab_training::problem::{Goal, Module};
use stacklab_training::service::ProblemService;
use stacklab_training::validator::{random_success_rate, verify, TRIVIAL_RANDOM_RATE};
use std::sync::Arc;

#[test]
fn generated_problems_pass_the_quality_gate() {
    let mut svc = ProblemService::new(Arc::new(Ruleset::tl_s2()), Policy::bundled());
    svc.loadout =
        Some(OpenerLoadout::new(&Library::bundled(), "TL-S2", "tki", "free-transition").unwrap());
    let mut report = Vec::new();
    for m in Module::ALL {
        for d in [900.0, 1200.0, 1500.0, 1800.0] {
            let (mut gen, mut valid) = (0, 0);
            for k in 0..12u64 {
                let Some(p) = svc.generate(m, d, 31 + k * 977) else {
                    continue;
                };
                gen += 1;
                let v = verify(&p);
                if v.valid {
                    valid += 1;
                    assert!(bag_consistent(&p.initial.queue));
                    assert!(random_success_rate(&p, 24) < TRIVIAL_RANDOM_RATE);
                    if let Goal::PerfectClear { within_pieces } = p.goal {
                        assert!(within_pieces >= 3, "{}", p.id);
                    }
                }
            }
            report.push(format!("{m:?} {d}: {valid}/{gen}"));
            // generators may still produce rejects (the service retries), but rarely
            assert!(
                gen == 0 || valid * 10 >= gen * 7,
                "{m:?} at {d}: only {valid}/{gen} valid"
            );
        }
    }
    eprintln!("{}", report.join("\n"));
}

#[test]
fn served_problems_are_always_valid() {
    let mut svc = ProblemService::new(Arc::new(Ruleset::tl_s2()), Policy::bundled());
    svc.loadout =
        Some(OpenerLoadout::new(&Library::bundled(), "TL-S2", "tki", "free-transition").unwrap());
    let profile = stacklab_training::adaptive::SkillProfile::new(&Policy::bundled());
    let mut rng = stacklab_engine::rng::Rng::new(3);
    for m in Module::ALL {
        for _ in 0..4 {
            let (p, _) = svc.next_for(&profile, m, &mut rng).expect("served");
            assert!(verify(&p).valid, "{}", p.id);
        }
    }
}
