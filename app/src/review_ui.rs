//! 복기 화면: round summary, the moments worth redoing, and "이 장면 다시 하기" which restarts
//! the game at that exact moment (same field, NEXT and hold) as an unrated drill.

use crate::draw::{field, mini_piece, FieldView};
use crate::{Playing, Screen, StackApp};
use eframe::egui::{self, Color32, RichText, Vec2};
use stacklab_bot::review::{drill, Moment, MomentKind, Review};
use stacklab_engine::board::Board;
use stacklab_engine::game::Key;
use stacklab_engine::replay::VersusReplay;
use stacklab_training::finesse::FMove;
use stacklab_training::session::AttemptSession;
use stacklab_training::settings::Action;

pub struct ReviewState {
    pub replay: VersusReplay,
    pub review: Review,
    pub selected: usize,
    /// Moments redone successfully in this review.
    pub cleared: Vec<usize>,
    pub title: String,
}

impl ReviewState {
    pub fn new(replay: VersusReplay, title: String) -> Option<ReviewState> {
        let review = stacklab_bot::review::review(&replay, 0)?;
        Some(ReviewState {
            replay,
            review,
            selected: 0,
            cleared: Vec::new(),
            title,
        })
    }
}

fn mmss(frame: u64) -> String {
    let s = frame / 60;
    format!("{}:{:02}", s / 60, s % 60)
}

impl StackApp {
    /// The user's key name for an engine key (first binding).
    fn key_label(&self, k: Key) -> String {
        let key = self
            .settings
            .keys_for(Action::Game(k))
            .first()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{k:?}"));
        format!(
            "{key}({})",
            self.s.get(&format!("action_{}", Action::Game(k).id()))
        )
    }

    fn keys_text(&self, keys: &[Key]) -> String {
        if keys.is_empty() {
            return self.s.get("review_no_keys");
        }
        keys.iter()
            .map(|k| self.key_label(*k))
            .collect::<Vec<_>>()
            .join(" → ")
    }

    fn path_text(&self, path: &[FMove], hold: bool) -> String {
        let mut v = Vec::new();
        if hold {
            v.push(self.key_label(Key::Hold));
        }
        for m in path {
            v.push(match m {
                FMove::TapLeft => self.key_label(Key::Left),
                FMove::TapRight => self.key_label(Key::Right),
                FMove::DasLeft => self
                    .s
                    .fmt("review_hold_key", &[("k", self.key_label(Key::Left))]),
                FMove::DasRight => self
                    .s
                    .fmt("review_hold_key", &[("k", self.key_label(Key::Right))]),
                FMove::Cw => self.key_label(Key::Cw),
                FMove::Ccw => self.key_label(Key::Ccw),
                FMove::Flip => self.key_label(Key::Flip),
            });
        }
        v.push(self.key_label(Key::HardDrop));
        v.join(" → ")
    }

    fn moment_title(&self, m: &Moment) -> String {
        let p = m.placed.piece.to_char().to_string();
        match &m.kind {
            MomentKind::Finesse { used, optimal, .. } => self.s.fmt(
                "review_m_finesse",
                &[
                    ("n", m.piece_no.to_string()),
                    ("p", p),
                    ("u", used.to_string()),
                    ("o", optimal.to_string()),
                ],
            ),
            MomentKind::Placement { new_holes, .. } => self.s.fmt(
                "review_m_place",
                &[
                    ("n", m.piece_no.to_string()),
                    ("p", p),
                    ("h", new_holes.to_string()),
                ],
            ),
        }
    }

    pub(crate) fn open_review(&mut self, replay: VersusReplay, title: String) {
        if let Some(r) = ReviewState::new(replay, title) {
            self.screen = Screen::Review(Box::new(r));
        }
    }

    pub(crate) fn review_screen(&mut self, ui: &mut egui::Ui, mut rv: Box<ReviewState>) -> Screen {
        let mut back = false;
        let mut redo = false;
        let r = rv.review.clone();
        egui::Panel::left("review_list")
            .exact_size(360.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.button(self.s.get("back_to_dashboard")).clicked() {
                        back = true;
                    }
                    ui.heading(self.s.get("review"));
                });
                ui.label(RichText::new(&rv.title).weak());
                ui.label(self.s.fmt(
                    "review_summary",
                    &[
                        ("n", r.pieces.to_string()),
                        ("s", format!("{:.2}", r.pps())),
                        ("a", r.attack.to_string()),
                    ],
                ));
                ui.label(self.s.fmt(
                    "review_finesse",
                    &[
                        ("ok", r.finesse_ok.to_string()),
                        ("n", r.finesse_judged.to_string()),
                        ("p", format!("{:.0}", 100.0 * r.finesse_rate())),
                        ("h", r.holes_created.to_string()),
                    ],
                ));
                ui.separator();
                if r.moments.is_empty() {
                    ui.label(self.s.get("review_none"));
                }
                egui::ScrollArea::vertical().show(ui, |ui| {
                    for (i, m) in r.moments.iter().enumerate() {
                        let done = if rv.cleared.contains(&i) { " ✓" } else { "" };
                        let t = format!("{} · {}{done}", mmss(m.frame), self.moment_title(m));
                        if ui.selectable_label(rv.selected == i, t).clicked() {
                            rv.selected = i;
                        }
                    }
                });
            });
        if let Some(m) = r.moments.get(rv.selected) {
            egui::Panel::right("review_detail")
                .exact_size(320.0)
                .show(ui, |ui| {
                    ui.label(RichText::new(self.moment_title(m)).strong());
                    ui.add_space(6.0);
                    match &m.kind {
                        MomentKind::Finesse { optimal_path, .. } => {
                            ui.label(
                                self.s
                                    .fmt("review_pressed", &[("k", self.keys_text(&m.keys))]),
                            );
                            ui.label(
                                RichText::new(self.s.fmt(
                                    "review_best_keys",
                                    &[("k", self.path_text(optimal_path, m.used_hold))],
                                ))
                                .color(Color32::from_rgb(120, 220, 140)),
                            );
                            ui.label(RichText::new(self.s.get("review_finesse_note")).weak());
                        }
                        MomentKind::Placement { better_hold, .. } => {
                            ui.label(self.s.get("review_place_note"));
                            if *better_hold {
                                ui.label(self.s.get("review_place_hold"));
                            }
                        }
                    }
                    ui.add_space(10.0);
                    if ui
                        .add(egui::Button::new(
                            RichText::new(self.s.get("review_redo")).size(18.0),
                        ))
                        .clicked()
                    {
                        redo = true;
                    }
                    ui.label(RichText::new(self.s.get("review_redo_note")).weak());
                    ui.add_space(10.0);
                    ui.label(self.s.get("next"));
                    for p in m.state.queue.iter().skip(1).take(5) {
                        let (resp, painter) =
                            ui.allocate_painter(Vec2::new(100.0, 40.0), egui::Sense::hover());
                        mini_piece(&painter, resp.rect.center(), 10.0, *p, false);
                    }
                });
            egui::CentralPanel::default().show(ui, |ui| {
                let mut b = Board::default();
                for (y, row) in m.state.rows.iter().enumerate().take(b.rows.len()) {
                    b.rows[y] = *row;
                }
                let mut targets = vec![(m.placed.state(), Color32::from_rgb(240, 90, 90))];
                if let MomentKind::Placement { better, .. } = &m.kind {
                    targets.push((better.state(), Color32::from_rgb(120, 220, 140)));
                }
                ui.label(RichText::new(self.s.get("review_legend")).weak());
                let rect = ui.available_rect_before_wrap();
                field(
                    ui.painter(),
                    rect.shrink(8.0),
                    &FieldView {
                        board: &b,
                        active: None,
                        ghost: None,
                        targets,
                        colored: vec![],
                        colors: None,
                    },
                );
            });
        } else {
            egui::CentralPanel::default().show(ui, |_| {});
        }
        if back {
            return Screen::Dashboard;
        }
        if redo {
            let sel = rv.selected;
            if let Some(p) = r
                .moments
                .get(sel)
                .and_then(|m| drill(m, &rv.replay.ruleset_version))
            {
                if let Ok(session) = AttemptSession::new(&p, self.settings.handling) {
                    self.drill_back = Some((rv, sel));
                    return Screen::Play(Box::new(Playing {
                        session,
                        first: None,
                        hint: None,
                        answer: Vec::new(),
                        sim_time: 0.0,
                        pending: Vec::new(),
                        finished: false,
                    }));
                }
            }
        }
        Screen::Review(rv)
    }
}
