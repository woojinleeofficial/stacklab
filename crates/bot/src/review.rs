//! Match review (복기, user design 2026-11-29): walk a recorded round, find the moments worth
//! redoing — wasted key presses (finesse) and placements that dug holes where a clean spot
//! existed — and turn any moment into a drill that starts from that exact game state.

use crate::{Bot, BotConfig, BotView};
use serde::{Deserialize, Serialize};
use stacklab_engine::board::Board;
use stacklab_engine::events::EventKind;
use stacklab_engine::game::{InitialState, InputEvent, Key};
use stacklab_engine::replay::{frame_slices, ruleset_by_version, VersusReplay};
use stacklab_engine::versus::Versus;
use stacklab_engine::{MoveRules, PieceState};
use stacklab_training::finesse::{optimal_costs, path_to_inputs, witness_handling, FMove};
use stacklab_training::gen_common::{assemble, GameSim};
use stacklab_training::problem::{Goal, Module, Problem, TargetPlacement, Witness, WitnessStep};
use stacklab_training::session::count_holes;

pub const REVIEW_VERSION: &str = "R1";
/// Seconds allowed for a drill (one piece, no pressure).
pub const DRILL_SECONDS: u32 = 30;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MomentKind {
    /// More key presses than needed for the same landing spot.
    Finesse {
        used: u32,
        optimal: u32,
        optimal_path: Vec<FMove>,
    },
    /// The placement made new holes although a hole-free spot existed (suggested by the
    /// strongest bot preset).
    Placement {
        better: TargetPlacement,
        better_hold: bool,
        new_holes: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Moment {
    /// 1-based piece number in the round.
    pub piece_no: u32,
    /// Frame (1/60 s) when the piece appeared.
    pub frame: u64,
    pub kind: MomentKind,
    /// Game state when the piece appeared (current piece first in `queue`).
    pub state: InitialState,
    /// Where the player put it.
    pub placed: TargetPlacement,
    pub used_hold: bool,
    /// Keys the player pressed for this piece, in order.
    pub keys: Vec<Key>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Review {
    pub pieces: u32,
    pub frames: u64,
    pub attack: u32,
    /// Pieces whose finesse could be judged (no soft-drop-only spots) and how many were optimal.
    pub finesse_judged: u32,
    pub finesse_ok: u32,
    pub holes_created: u32,
    pub moments: Vec<Moment>,
}

impl Review {
    pub fn pps(&self) -> f64 {
        self.pieces as f64 / (self.frames.max(1) as f64 / 60.0)
    }
    pub fn finesse_rate(&self) -> f64 {
        self.finesse_ok as f64 / self.finesse_judged.max(1) as f64
    }
}

fn placed_board(board: &Board, s: &PieceState) -> Board {
    let mut b = board.clone();
    b.place(s);
    b.clear_lines();
    b
}

struct Open {
    state: InitialState,
    board: Board,
    view: Option<BotView>,
    frame: u64,
    t_start: u64,
    inputs_before: u32,
}

/// Reviews `player`'s side of a recorded round.
pub fn review(rep: &VersusReplay, player: usize) -> Option<Review> {
    let rs = ruleset_by_version(&rep.ruleset_version)?;
    let rules = MoveRules::from_ruleset(&rs);
    let spf = rs.timing.subframes_per_frame as u64;
    let mut v = Versus::with_initial(
        rs.clone(),
        rep.seeds,
        rep.handling,
        [rep.initial[0].as_ref(), rep.initial[1].as_ref()],
    );
    let mut ins: [Vec<InputEvent>; 2] = rep.inputs.clone();
    ins[0].sort_by_key(|e| e.time);
    ins[1].sort_by_key(|e| e.time);
    let sl = [
        frame_slices(&ins[0], spf, rep.frames),
        frame_slices(&ins[1], spf, rep.frames),
    ];
    let mut judge = Bot::new(BotConfig::preset("L7"), &rs, 1);
    let mut out = Review::default();
    let snapshot = |v: &Versus, frame: u64| -> Option<Open> {
        let g = &v.players[player];
        let a = g.active_piece()?;
        let mut queue = vec![a.piece];
        queue.extend(g.next_pieces());
        let c = g.chain();
        Some(Open {
            state: InitialState {
                rows: g.board().rows.to_vec(),
                queue,
                hold: g.hold_piece(),
                b2b: c.b2b,
                combo: c.combo,
                continue_with_bag: false,
                incoming: Vec::new(),
            },
            board: g.board().clone(),
            view: BotView::from_game(g),
            frame,
            t_start: g.now_sub(),
            inputs_before: g.stats().inputs,
        })
    };
    let mut open = snapshot(&v, 0);
    for f in 0..rep.frames as usize {
        let a = &ins[0][sl[0][f].0..sl[0][f].1];
        let b = &ins[1][sl[1][f].0..sl[1][f].1];
        v.step([a, b]);
        let _ = v.players[1 - player].events();
        let evs = v.players[player].events();
        let lock = evs.iter().find_map(|e| match e.kind {
            EventKind::PieceLock { piece, rot, x, y } => Some(PieceState { piece, rot, x, y }),
            _ => None,
        });
        let used_hold = evs
            .iter()
            .any(|e| matches!(e.kind, EventKind::HoldUsed { .. }));
        if let (Some(locked), Some(o)) = (lock, open.as_ref()) {
            let g = &v.players[player];
            let t_end = g.now_sub();
            let keys: Vec<Key> = ins[player]
                .iter()
                .filter(|e| e.down && e.time >= o.t_start && e.time < t_end)
                .map(|e| e.key)
                .collect();
            let used = g.stats().inputs - o.inputs_before;
            let piece_no = g.stats().pieces;
            let placed = TargetPlacement {
                piece: locked.piece,
                rot: locked.rot,
                x: locked.x,
                y: locked.y,
            };
            let hold_now = keys.contains(&Key::Hold);
            // finesse: compare with the cheapest way to the same landing cells
            let costs = optimal_costs(&o.board, locked.piece, &rules, true);
            if let Some(opt) = costs.get(&locked.cell_key()) {
                let optimal = opt.cost + hold_now as u32;
                out.finesse_judged += 1;
                if used <= optimal {
                    out.finesse_ok += 1;
                } else {
                    out.moments.push(Moment {
                        piece_no,
                        frame: o.frame,
                        kind: MomentKind::Finesse {
                            used,
                            optimal,
                            optimal_path: opt.path.clone(),
                        },
                        state: o.state.clone(),
                        placed,
                        used_hold: hold_now,
                        keys: keys.clone(),
                    });
                }
            }
            // placement: new holes although a clean spot existed
            let before = count_holes(&o.board);
            let after = count_holes(&placed_board(&o.board, &locked));
            if after > before {
                out.holes_created += after - before;
                if let Some(view) = &o.view {
                    let best = judge
                        .rank(view)
                        .into_iter()
                        .find(|d| d.placement.state.cell_key() != locked.cell_key());
                    if let Some(d) = best {
                        let alt = count_holes(&placed_board(&o.board, &d.placement.state));
                        if alt <= before {
                            let s = d.placement.state;
                            out.moments.push(Moment {
                                piece_no,
                                frame: o.frame,
                                kind: MomentKind::Placement {
                                    better: TargetPlacement {
                                        piece: s.piece,
                                        rot: s.rot,
                                        x: s.x,
                                        y: s.y,
                                    },
                                    better_hold: d.used_hold,
                                    new_holes: after - before,
                                },
                                state: o.state.clone(),
                                placed,
                                used_hold: hold_now,
                                keys,
                            });
                        }
                    }
                }
            }
            let _ = used_hold;
            open = snapshot(&v, f as u64 + 1);
        } else if open.is_none() {
            open = snapshot(&v, f as u64 + 1);
        }
        if v.winner().is_some() {
            break;
        }
    }
    let g = &v.players[player];
    out.pieces = g.stats().pieces;
    out.attack = g.stats().attack;
    out.frames = g.tick();
    Some(out)
}

/// A drill that restarts the game at `m`: redo that one piece correctly (not rated).
/// Finesse moments: the same spot with the fewest key presses. Placement moments: the
/// hole-free spot.
pub fn drill(m: &Moment, ruleset_version: &str) -> Option<Problem> {
    let rs = ruleset_by_version(ruleset_version)?;
    let rules = MoveRules::from_ruleset(&rs);
    let handling = witness_handling();
    let seed = m.frame * 1_000 + m.piece_no as u64;
    match &m.kind {
        MomentKind::Finesse {
            optimal,
            optimal_path,
            ..
        } => {
            let mut inputs = Vec::new();
            let mut t = 0;
            if m.used_hold {
                inputs.push(InputEvent {
                    time: 0,
                    key: Key::Hold,
                    down: true,
                });
                inputs.push(InputEvent {
                    time: 1,
                    key: Key::Hold,
                    down: false,
                });
                t = 3;
            }
            let (mut rest, end) = path_to_inputs(optimal_path, &handling, t);
            inputs.append(&mut rest);
            let witness = Witness {
                handling,
                inputs,
                frames: end / 10 + 2,
                placements: vec![WitnessStep {
                    target: m.placed,
                    use_hold: m.used_hold,
                }],
            };
            let goal = Goal::Finesse {
                target: m.placed,
                optimal_inputs: *optimal,
                allow_180: true,
            };
            Some(assemble(
                Module::A,
                vec!["review".into()],
                seed,
                &rs,
                REVIEW_VERSION,
                m.state.clone(),
                5,
                goal,
                witness,
                1500.0,
                "review:finesse".into(),
                DRILL_SECONDS,
            ))
        }
        MomentKind::Placement {
            better,
            better_hold,
            ..
        } => {
            let sim = GameSim::new(rs.clone(), seed, &m.state);
            let pl = stacklab_engine::movegen::placements(sim.game.board(), better.piece, &rules)
                .into_iter()
                .find(|p| p.state.cell_key() == better.state().cell_key())?;
            let next = sim.play(&pl, *better_hold, &rules)?;
            let goal = Goal::Placement {
                accepted: vec![*better],
                rated: false,
            };
            Some(assemble(
                Module::H,
                vec!["review".into()],
                seed,
                &rs,
                REVIEW_VERSION,
                m.state.clone(),
                5,
                goal,
                next.witness(),
                1500.0,
                "review:placement".into(),
                DRILL_SECONDS,
            ))
        }
    }
}
