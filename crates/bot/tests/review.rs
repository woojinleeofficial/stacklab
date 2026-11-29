//! Match review: a clumsy bot's round yields finesse / placement moments, every moment turns
//! into a valid drill starting from that exact game state, and a perfect replay of the drill
//! witness succeeds.

use stacklab_bot::league::play_round_observed;
use stacklab_bot::review::{drill, review, MomentKind};
use stacklab_bot::BotConfig;
use stacklab_engine::Ruleset;
use stacklab_training::validator::{replay, verify};
use std::sync::Arc;

#[test]
fn review_finds_moments_and_drills_replay_them() {
    let rs = Arc::new(Ruleset::tl_s2());
    // B1 makes many mistakes: a good review subject
    let (_, _, _, rep) =
        play_round_observed(&BotConfig::preset("B1"), &BotConfig::preset("L2"), &rs, 42);
    let r = review(&rep, 0).expect("review");
    assert!(r.pieces > 5, "{r:?}");
    assert!(r.finesse_judged > 0);
    assert!(
        !r.moments.is_empty(),
        "a clumsy player has something to redo"
    );
    let mut kinds = (0, 0);
    for m in &r.moments {
        match m.kind {
            MomentKind::Finesse { used, optimal, .. } => {
                assert!(used > optimal);
                kinds.0 += 1;
            }
            MomentKind::Placement { new_holes, .. } => {
                assert!(new_holes > 0);
                kinds.1 += 1;
            }
        }
        assert_eq!(
            m.state.queue[0],
            if m.used_hold {
                m.state.queue[0]
            } else {
                m.placed.piece
            }
        );
        let p = drill(m, &rep.ruleset_version).expect("drill");
        let v = verify(&p);
        // drills start from real states: the witness must solve them
        let s = replay(&p, &p.witness).unwrap();
        assert_eq!(
            *s.status(),
            stacklab_training::session::Status::Success,
            "{:?} {:?}",
            m.kind,
            v.reason
        );
    }
    eprintln!(
        "pieces {} finesse {}/{} moments finesse {} placement {}",
        r.pieces, r.finesse_ok, r.finesse_judged, kinds.0, kinds.1
    );
}

/// A player that always uses the fewest key presses: no finesse moments.
#[test]
fn an_optimal_player_has_no_finesse_moments() {
    use stacklab_engine::game::{Handling, InputEvent};
    use stacklab_engine::replay::VersusReplay;
    use stacklab_engine::versus::Versus;
    use stacklab_engine::MoveRules;
    use stacklab_training::finesse::{optimal_costs, path_to_inputs};
    use stacklab_training::session::count_holes;
    let rs = Arc::new(Ruleset::tl_s2());
    let rules = MoveRules::from_ruleset(&rs);
    let h = [Handling::default(), Handling::default()];
    let seeds = [11, 12];
    let mut v = Versus::new(rs.clone(), seeds, h);
    let mut log = VersusReplay::start(&v, seeds, h, [None, None]);
    let mut pending: Vec<InputEvent> = Vec::new();
    let mut planned = u32::MAX;
    for _ in 0..60 * 40 {
        let g = &v.players[0];
        if g.stats().pieces >= 20 || v.winner().is_some() {
            break;
        }
        if pending.is_empty() && planned != g.stats().pieces {
            if let Some(a) = g.active_piece() {
                planned = g.stats().pieces;
                let b = g.board();
                let before = count_holes(b);
                let best = optimal_costs(b, a.piece, &rules, true)
                    .into_values()
                    .min_by_key(|o| {
                        let mut nb = b.clone();
                        nb.place(&o.landed);
                        nb.clear_lines();
                        (
                            count_holes(&nb).saturating_sub(before),
                            o.landed.y,
                            o.cost,
                            o.landed.x,
                        )
                    });
                if let Some(o) = best {
                    pending = path_to_inputs(&o.path, &h[0], g.now_sub() + 1).0;
                }
            }
        }
        let end = (v.players[0].tick() + 1) * 10;
        let (now, later): (Vec<_>, Vec<_>) = pending.drain(..).partition(|e| e.time < end);
        pending = later;
        log.step(&mut v, [&now, &[]]);
    }
    let r = review(&log, 0).expect("review");
    assert!(r.pieces >= 10, "{}", r.pieces);
    assert_eq!(r.finesse_ok, r.finesse_judged, "{:?}", r.moments.first());
    // no wasted key presses; placement notes (if any) only where hold would have avoided holes
    assert!(r
        .moments
        .iter()
        .all(|m| matches!(m.kind, stacklab_bot::review::MomentKind::Placement { .. })));
}
