//! The whole training flow (spec 1.2, 7.1) as one serialisable state machine, shared by the app
//! and the automatic play-through test: diagnosis → 12 problems ×3 with mini matches → BO3 →
//! result (→ one-time opener recommendation trigger) → next set.

use crate::adaptive::{
    anchor_bucket, diagnosis_plan, plan_cycle, Cycle, CycleReport, SkillProfile, SlotResult,
};
use crate::glicko::Rating;
use crate::policy::Policy;
use crate::problem::{Module, Problem};
use crate::session::AttemptResult;
use crate::set::{
    select_opponent, MatchProfile, Observations, Phase, RoundRecord, SetError, SetState,
};
use serde::{Deserialize, Serialize};
use stacklab_engine::rng::Rng;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrainingState {
    pub profile: SkillProfile,
    pub matchp: MatchProfile,
    pub cycle: Cycle,
    pub diagnosis: bool,
    pub cycles_done: u32,
    pub set: SetState,
    /// Deterministic seed stream (persisted so a resumed session continues it).
    pub seed_state: u64,
    /// Per-problem difficulty correction inside a rating period (beginner fix, D-068):
    /// a failure lowers the next problem of that module at once, a success raises it a bit.
    #[serde(default)]
    pub offsets: BTreeMap<Module, f64>,
    #[serde(default)]
    pub fail_streak: u32,
    /// Opponent selection correction from mini results and "too strong" (D-069). Never
    /// touches the match rating itself (spec 10.3: only completed evaluations rate).
    #[serde(default)]
    pub opp_offset: f64,
    #[serde(default)]
    pub start_level: Option<StartLevel>,
}

/// First-run self assessment (UI-02).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StartLevel {
    /// Almost never played.
    First,
    /// Played casually.
    Some,
    /// Plays regularly (average start, full diagnosis).
    Experienced,
}

impl StartLevel {
    /// (skill rating, skill RD, match rating) to start from.
    pub fn start(self, policy: &Policy) -> (f64, f64, f64) {
        match self {
            StartLevel::First => (900.0, 250.0, 150.0),
            StartLevel::Some => (1150.0, 250.0, 500.0),
            StartLevel::Experienced => (
                policy.rating.initial_rating,
                policy.rating.initial_rd,
                policy.rating.initial_rating,
            ),
        }
    }
}

pub const OFFSET_FAIL: f64 = -120.0;
pub const OFFSET_STREAK: f64 = -80.0;
pub const OFFSET_SUCCESS: f64 = 50.0;
pub const OFFSET_RANGE: (f64, f64) = (-700.0, 300.0);
pub const OPP_LOSS: f64 = -150.0;
pub const OPP_WIN: f64 = 75.0;
pub const OPP_TOO_STRONG: f64 = -200.0;
pub const OPP_RANGE: (f64, f64) = (-900.0, 200.0);

/// What the problem worker should produce next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProblemRequest {
    /// Diagnosis uses the fixed anchor set (spec 6.4).
    Anchor {
        module: Module,
        k: u64,
    },
    Slot {
        module: Module,
        seed: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundKind {
    Mini,
    DeferredMini(usize),
    Evaluation,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EvaluationOutcome {
    pub wins: u32,
    pub losses: u32,
    pub before: Rating,
    pub after: Rating,
    pub weaknesses: Vec<&'static str>,
    /// Spec 9.1: this evaluation is the first one that qualifies for the automatic event.
    pub trigger_recommendation: bool,
}

impl TrainingState {
    pub fn new(policy: &Policy, seed: u64) -> TrainingState {
        TrainingState {
            profile: SkillProfile::new(policy),
            matchp: MatchProfile::new(policy),
            cycle: Cycle::new(diagnosis_plan(1)),
            diagnosis: true,
            cycles_done: 0,
            set: SetState::new_first(),
            seed_state: seed.max(1),
            offsets: BTreeMap::new(),
            fail_streak: 0,
            opp_offset: 0.0,
            start_level: None,
        }
    }

    /// UI-02 level choice, before the first problem. Beginners skip the D 1500 anchor
    /// diagnosis: the per-problem correction finds their level within the first cycle.
    pub fn set_start_level(&mut self, level: StartLevel, policy: &Policy) -> Result<(), SetError> {
        if !self.diagnosis || !self.cycle.results.is_empty() {
            return Err(SetError::WrongPhase(self.set.phase));
        }
        let (r, rd, mr) = level.start(policy);
        for v in self.profile.skills.values_mut() {
            v.rating = r;
            v.rd = rd;
        }
        if self.matchp.anchors.is_empty() {
            self.matchp.rating.rating = mr;
            self.matchp.rating.rd = rd;
        }
        self.start_level = Some(level);
        if level != StartLevel::Experienced {
            self.skip_diagnosis(policy)?;
        }
        Ok(())
    }

    /// Profile used to pick the next problem of `m`: the rating plus the in-period offset.
    pub fn profile_for(&self, m: Module) -> SkillProfile {
        let mut p = self.profile.clone();
        if let Some(r) = p.skills.get_mut(&m) {
            r.rating += self.offsets.get(&m).copied().unwrap_or(0.0);
        }
        p
    }

    /// "상대가 너무 강해요": the next opponent is chosen lower.
    pub fn too_strong(&mut self) {
        self.opp_offset = (self.opp_offset + OPP_TOO_STRONG).clamp(OPP_RANGE.0, OPP_RANGE.1);
    }

    fn next_seed(&mut self) -> u64 {
        let mut r = Rng::new(self.seed_state);
        self.seed_state = r.below(u64::MAX >> 1).max(1);
        self.seed_state
    }

    /// UI-02 "진단 건너뛰기": start training with the initial (provisional, RD 350) ratings.
    /// Only before any diagnosis problem was recorded.
    pub fn skip_diagnosis(&mut self, policy: &Policy) -> Result<(), SetError> {
        if !self.diagnosis || !self.cycle.results.is_empty() {
            return Err(SetError::WrongPhase(self.set.phase));
        }
        self.set.diagnosis_done()?;
        self.diagnosis = false;
        let mut rng = Rng::new(self.next_seed());
        self.cycle = Cycle::new(plan_cycle(&self.profile, policy, &mut rng));
        Ok(())
    }

    /// Problems are served only in DIAGNOSIS / TRAINING phases (matches come after 12).
    pub fn next_request(&mut self) -> Option<ProblemRequest> {
        if !matches!(self.set.phase, Phase::Diagnosis | Phase::Training(_)) {
            return None;
        }
        let module = self.cycle.next_module()?;
        let seed = self.next_seed();
        Some(if self.diagnosis {
            ProblemRequest::Anchor {
                module,
                k: seed % 10,
            }
        } else {
            ProblemRequest::Slot { module, seed }
        })
    }

    /// Records the first decided attempt of the current slot. Retries never add problems.
    /// Returns the rating report when the 12-problem rating period closes.
    pub fn record_problem(
        &mut self,
        p: &Problem,
        first: AttemptResult,
        policy: &Policy,
    ) -> Option<CycleReport> {
        if !matches!(self.set.phase, Phase::Diagnosis | Phase::Training(_)) {
            return None;
        }
        let share =
            (first.elapsed_frames as f64 / (p.time_limit_secs.max(1) as f64 * 60.0)).min(1.0);
        if !self.diagnosis {
            let o = self.offsets.entry(p.module).or_insert(0.0);
            if first.success {
                *o += OFFSET_SUCCESS;
                self.fail_streak = 0;
            } else {
                *o += OFFSET_FAIL;
                if self.fail_streak >= 1 {
                    *o += OFFSET_STREAK;
                }
                self.fail_streak += 1;
            }
            *o = o.clamp(OFFSET_RANGE.0, OFFSET_RANGE.1);
        }
        let bucket = if self.diagnosis {
            anchor_bucket(p.module)
        } else {
            p.param_bucket.clone()
        };
        self.cycle.record(SlotResult {
            module: p.module,
            bucket,
            estimate: p.difficulty,
            tags: p.subtype_tags.clone(),
            attempt: first,
            time_share: share,
        });
        if !self.cycle.is_complete() {
            return None;
        }
        let report = self.cycle.close(&mut self.profile, policy);
        // the rating period absorbed the evidence; keep half of the correction as a prior
        for o in self.offsets.values_mut() {
            *o *= 0.5;
        }
        if self.diagnosis {
            let _ = self.set.diagnosis_done();
        } else {
            let _ = self.set.cycle_done();
            self.cycles_done += 1;
        }
        self.diagnosis = false;
        let mut rng = Rng::new(self.next_seed());
        self.cycle = Cycle::new(plan_cycle(&self.profile, policy, &mut rng));
        Some(report)
    }

    /// Opponent for the next round (league ratings adjusted by in-use calibration).
    pub fn opponent(
        &self,
        league: &[(String, f64, f64)],
        policy: &Policy,
    ) -> Option<(String, f64, f64, f64, bool)> {
        let mut mp = self.matchp.clone();
        mp.rating.rating += self.opp_offset;
        let bots: Vec<(String, f64, f64)> = league
            .iter()
            .map(|(id, r, rd)| {
                let (r, rd) = self.matchp.bot_rating(id, *r, *rd);
                (id.clone(), r, rd)
            })
            .collect();
        let band = (
            policy.matches.win_prob_band[0],
            policy.matches.win_prob_band[1],
        );
        let (id, p, in_band) = select_opponent(&mp, &bots, band)?;
        let (_, r, rd) = bots.iter().find(|b| b.0 == id)?.clone();
        Some((id, r, rd, p, in_band))
    }

    /// A round finished. Applies observations, advances the set, rates a completed evaluation.
    #[allow(clippy::too_many_arguments)]
    pub fn record_round(
        &mut self,
        kind: RoundKind,
        won: bool,
        bot: &str,
        bot_rating: f64,
        bot_rd: f64,
        league_version: u32,
        obs: Observations,
        policy: &Policy,
        automatic_exists: bool,
    ) -> Result<Option<EvaluationOutcome>, SetError> {
        self.profile
            .apply_match_observations(std::slice::from_ref(&obs));
        match kind {
            RoundKind::Mini => {
                self.set.mini_result(won)?;
                self.opp_after(won);
                Ok(None)
            }
            RoundKind::DeferredMini(i) => {
                self.set.deferred_mini_result(i, won);
                self.opp_after(won);
                Ok(None)
            }
            RoundKind::Evaluation => {
                let rec = RoundRecord {
                    won,
                    void: false,
                    bot: bot.into(),
                    bot_rating,
                    bot_rd,
                    calibration_version: self.matchp.calibration_version(league_version),
                    observations: obs,
                };
                if !self.set.eval_round(rec)? {
                    return Ok(None);
                }
                let (wins, losses) = self.set.score();
                let (before, after) = self.matchp.rate_evaluation(&self.set.eval_rounds, policy);
                let weaknesses = self
                    .set
                    .eval_rounds
                    .iter()
                    .flat_map(|r| r.observations.weaknesses().into_iter().map(|x| x.1))
                    .collect::<std::collections::BTreeSet<_>>()
                    .into_iter()
                    .collect();
                let trigger = crate::recommend::automatic_trigger(
                    &self.profile,
                    &self.set,
                    policy,
                    automatic_exists,
                );
                self.opp_offset *= 0.5; // the match rating now carries the evidence
                Ok(Some(EvaluationOutcome {
                    wins,
                    losses,
                    before,
                    after,
                    weaknesses,
                    trigger_recommendation: trigger,
                }))
            }
        }
    }

    fn opp_after(&mut self, won: bool) {
        self.opp_offset = (self.opp_offset + if won { OPP_WIN } else { OPP_LOSS })
            .clamp(OPP_RANGE.0, OPP_RANGE.1);
    }

    /// A technical error voided the round: replay it, never count it (spec 11).
    pub fn void_round(
        &mut self,
        bot: &str,
        bot_rating: f64,
        bot_rd: f64,
        league_version: u32,
    ) -> Result<(), SetError> {
        let rec = RoundRecord {
            won: false,
            void: true,
            bot: bot.into(),
            bot_rating,
            bot_rd,
            calibration_version: self.matchp.calibration_version(league_version),
            observations: Observations::default(),
        };
        self.set.eval_round(rec).map(|_| ())
    }

    pub fn next_set(&mut self) -> Result<(), SetError> {
        self.set = self.set.next_set()?;
        Ok(())
    }

    /// Progress text inputs: (cycle index within the set, 1-based slot).
    pub fn progress(&self) -> (u32, usize) {
        let c = match self.set.phase {
            Phase::Training(k) => k as u32,
            _ => 3,
        };
        (c, self.cycle.results.len() + 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnosis_can_be_skipped_only_before_it_starts() {
        let policy = Policy::bundled();
        let mut st = TrainingState::new(&policy, 3);
        st.skip_diagnosis(&policy).unwrap();
        assert!(matches!(st.set.phase, Phase::Training(1)));
        assert!(!st.diagnosis);
        assert_eq!(st.cycle.plan.len(), 12);
        assert!(matches!(
            st.next_request(),
            Some(ProblemRequest::Slot { .. })
        ));
        assert!(st.skip_diagnosis(&policy).is_err());
    }

    #[test]
    fn beginner_start_and_per_problem_correction() {
        let policy = Policy::bundled();
        let mut st = TrainingState::new(&policy, 4);
        st.set_start_level(StartLevel::First, &policy).unwrap();
        assert!(!st.diagnosis, "beginners skip the D 1500 anchor diagnosis");
        assert_eq!(st.profile.skill(Module::A).rating, 900.0);
        assert!(st.matchp.rating.rating < 500.0);
        // two failures in a row lower the next request of that module by 320
        let svc = crate::service::ProblemService::new(
            std::sync::Arc::new(stacklab_engine::Ruleset::tl_s2()),
            policy.clone(),
        );
        let p = svc.generate(Module::A, 900.0, 5).unwrap();
        let mut r = crate::session::AttemptSession::new(&p, p.witness.handling)
            .unwrap()
            .result();
        r.success = false;
        st.record_problem(&p, r.clone(), &policy);
        st.record_problem(&p, r, &policy);
        assert_eq!(st.offsets[&Module::A], 2.0 * OFFSET_FAIL + OFFSET_STREAK);
        assert_eq!(
            st.profile_for(Module::A).skill(Module::A).rating,
            900.0 + 2.0 * OFFSET_FAIL + OFFSET_STREAK
        );
        assert_eq!(st.profile_for(Module::B).skill(Module::B).rating, 900.0);
    }

    #[test]
    fn mini_losses_and_too_strong_pick_weaker_opponents() {
        let policy = Policy::bundled();
        let mut st = TrainingState::new(&policy, 4);
        let league: Vec<(String, f64, f64)> =
            [("B1", 200.0), ("L0", 497.0), ("L2", 974.0), ("L4", 1500.0)]
                .iter()
                .map(|(i, r)| (i.to_string(), *r, 30.0))
                .collect();
        let first = st.opponent(&league, &policy).unwrap().0;
        assert_eq!(first, "L4");
        for _ in 0..4 {
            st.too_strong();
        }
        let next = st.opponent(&league, &policy).unwrap().0;
        assert_ne!(next, "L4");
        assert_eq!(
            st.matchp.rating.rating, 1500.0,
            "the match rating itself is untouched"
        );
    }
}
