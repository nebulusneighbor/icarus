//! Arrangement view, laid out like Ableton Live's: a bar ruler with the loop brace on top, one
//! horizontal lane per track with its header on the right, a master lane at the bottom and the
//! playhead running across all of them.
//!
//! A lane shows the Arrangement clips of the track's instrument: double-click empty space to
//! make a one-bar clip there, drag a clip to move it (it snaps to beats), click it to edit it in
//! the Clip panel. A track whose instrument has no clips at all plays freely, and its lane
//! shows a faint band over the loop to say so. Press A for automation mode: lanes grow and show an editable envelope, picked
//! per track from the header. `+`/`-` or Ctrl+wheel zoom, Shift+wheel scrolls, Ctrl+F follows.

use super::automation;
use crate::app::{Prompt, PromptAction, Studio};
use crate::theme::track_color;
use crate::widgets::slim;
use eframe::egui::{
    self, Align, Align2, Color32, FontId, Layout, Rect, RichText, Sense, Stroke, Ui, UiBuilder, pos2, vec2,
};
use std::collections::HashMap;

const HEADER: f32 = 230.0;
const RULER: f32 = 24.0;
const ROW: f32 = 40.0;
const ROW_AUTOMATION: f32 = 78.0;

pub struct ArrangementState {
    /// 1.0 fits the loop (plus a little room after it) to the width.
    pub zoom: f64,
    /// Seconds at the left edge.
    pub scroll_s: f64,
    /// Live's automation mode (A): taller lanes with editable envelopes.
    pub automation: bool,
    /// Keep the playhead in view while playing (Ctrl+F).
    pub follow: bool,
    /// The envelope each track shows, by track id, as `"node.param"`.
    pub lanes: HashMap<String, String>,
    /// A clip being dragged: its id, where it started (beats) and where the drag began (x).
    pub clip_drag: Option<(String, f64, f32)>,
}

impl Default for ArrangementState {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            scroll_s: 0.0,
            automation: false,
            follow: true,
            lanes: HashMap::new(),
            clip_drag: None,
        }
    }
}

impl ArrangementState {
    pub fn zoom_by(&mut self, factor: f64) {
        self.zoom = (self.zoom * factor).clamp(0.25, 64.0);
        if self.zoom <= 1.0 {
            self.scroll_s = 0.0;
        }
    }
}

fn track_key(t: &crate::mirror::Track, i: usize) -> String {
    if t.id.is_empty() { format!("#{i}") } else { t.id.clone() }
}

/// The lane a track shows: the one picked in its header, else its first automated
/// parameter, else its volume.
fn lane_for(s: &Studio, key: &str, t: &crate::mirror::Track) -> Option<String> {
    let nodes: Vec<String> = t.devices.iter().cloned().chain([t.mix.clone()]).collect();
    let options = automation::options(s, Some(&nodes));
    if let Some(l) = s.arr.lanes.get(key).filter(|l| options.iter().any(|(k, _)| k == *l)) {
        return Some(l.clone());
    }
    options
        .iter()
        .find(|(_, a)| *a)
        .map(|(k, _)| k.clone())
        .or_else(|| {
            let gain = format!("{}.gain", t.mix);
            options.iter().any(|(k, _)| *k == gain).then_some(gain)
        })
        .or_else(|| options.first().map(|(k, _)| k.clone()))
}

pub fn show(ui: &mut Ui, s: &mut Studio) {
    let p = s.pal;
    let length = s.m.project.length_s.max(0.001);
    toolbar(ui, s);

    let width = ui.available_width().max(HEADER + 120.0);
    let lane_w = width - HEADER - 4.0;
    let span = length * 1.25 / s.arr.zoom;
    if s.arr.follow && s.m.transport.playing {
        let at = s.m.transport.position_s % length;
        if at < s.arr.scroll_s || at > s.arr.scroll_s + span * 0.95 {
            s.arr.scroll_s = (at - span * 0.05).max(0.0);
        }
    }
    s.arr.scroll_s = s.arr.scroll_s.clamp(0.0, (length * 1.25 - span).max(0.0));
    let range = (s.arr.scroll_s, s.arr.scroll_s + span);
    let x_of = |t: f64, lane: Rect| lane.left() + ((t - range.0) / span) as f32 * lane.width();

    // Ruler with bar numbers and the loop brace.
    let (ruler, _) = ui.allocate_exact_size(vec2(width, RULER), Sense::hover());
    let ruler_lane = Rect::from_min_size(ruler.min, vec2(lane_w, RULER));
    ruler_ui(ui, s, ruler_lane, range);
    let header_rect = Rect::from_min_max(pos2(ruler_lane.right() + 4.0, ruler.top()), ruler.max);
    ui.painter().text(
        header_rect.left_center() + vec2(6.0, 0.0),
        Align2::LEFT_CENTER,
        format!("{:.0} BPM · loop {:.2} s", s.m.project.tempo_bpm, length),
        FontId::proportional(10.0),
        p.muted,
    );

    let top = ruler.bottom();
    let row_h = if s.arr.automation { ROW_AUTOMATION } else { ROW };
    let tracks = s.m.tracks();
    for (i, t) in tracks.iter().enumerate() {
        let key = track_key(t, i);
        let color = track_color(&t.color, p.accent);
        let selected = s.sel.track == Some(i);
        let (row, _) = ui.allocate_exact_size(vec2(width, row_h), Sense::hover());
        let lane_rect = Rect::from_min_size(row.min, vec2(lane_w, row_h - 1.0));
        let head = Rect::from_min_max(
            pos2(lane_rect.right() + 4.0, row.top()),
            pos2(row.right(), row.bottom() - 1.0),
        );

        // Lane.
        let resp = ui.interact(lane_rect, ui.scope_id().with(("lane", &key)), Sense::click_and_drag());
        if resp.hovered() {
            scroll_and_zoom(ui, s, lane_w);
        }
        let painter = ui.painter_at(lane_rect);
        painter.rect_filled(lane_rect, 0.0, if selected { p.panel2 } else { p.bg });
        automation::grid(ui, s, lane_rect, range);
        let clicked_clip = clips_in_lane(ui, s, &resp, lane_rect, t, color, range);
        let lane = lane_for(s, &key, t);
        if let Some(lane) = &lane {
            let env = Rect::from_min_max(
                pos2(lane_rect.left(), lane_rect.top() + 16.0),
                lane_rect.max - vec2(0.0, 3.0),
            );
            let editable = s.arr.automation;
            let shown = editable || lane.split_once('.').is_some_and(|(n, p)| s.m.automated(n, p));
            if shown && env.height() > 4.0 {
                let c = if editable {
                    p.danger
                } else {
                    p.text.linear_multiply(0.6)
                };
                automation::lane(ui, s, &resp, env, lane, range, c, editable);
            }
        }
        if !s.arr.automation && resp.clicked() && !clicked_clip {
            s.select(Some(i), None);
        }
        if s.arr.automation && resp.clicked_by(egui::PointerButton::Primary) {
            s.sel.track = Some(i);
        }

        // Header, on the right as in Live.
        header(ui, s, i, t, &key, head, color, selected, lane);
    }

    // Master lane.
    let (row, _) = ui.allocate_exact_size(vec2(width, ROW), Sense::hover());
    let lane_rect = Rect::from_min_size(row.min, vec2(lane_w, ROW - 1.0));
    ui.painter().rect_filled(lane_rect, 0.0, p.bg);
    automation::grid(ui, s, lane_rect, range);
    let head = Rect::from_min_max(
        pos2(lane_rect.right() + 4.0, row.top()),
        pos2(row.right(), row.bottom() - 1.0),
    );
    ui.painter().rect_filled(head, 2.0, p.panel3);
    ui.painter().text(
        head.left_center() + vec2(10.0, 0.0),
        Align2::LEFT_CENTER,
        "Master",
        FontId::proportional(12.0),
        p.text,
    );

    // Empty space below takes a click to add a track, like Live's drop area.
    let (rest, resp) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
    ui.painter().text(
        Rect::from_min_size(rest.min, vec2(lane_w, rest.height())).center(),
        Align2::CENTER_CENTER,
        if tracks.is_empty() {
            "No tracks yet. Click here or press Ctrl+Shift+T to add one."
        } else {
            ""
        },
        FontId::proportional(12.0),
        p.muted,
    );
    if resp.double_clicked() || (tracks.is_empty() && resp.clicked()) {
        s.action("track.add.synth");
    }

    // Loop end shading and the playhead, over every lane.
    let bottom = row.bottom();
    let full = Rect::from_min_max(pos2(ruler_lane.left(), top), pos2(ruler_lane.right(), bottom));
    let end = x_of(length, full);
    if end < full.right() {
        ui.painter_at(full).rect_filled(
            Rect::from_min_max(pos2(end.max(full.left()), full.top()), full.max),
            0.0,
            Color32::from_black_alpha(90),
        );
    }
    if s.m.transport.playing || s.m.transport.position_s > 0.0 {
        let x = x_of(s.m.transport.position_s % length, full);
        if x >= full.left() && x <= full.right() {
            ui.painter()
                .line_segment([pos2(x, ruler_lane.top()), pos2(x, bottom)], Stroke::new(1.0, p.text));
        }
    }
}

/// Draws a lane's clips and handles making, moving and picking them. Returns true when the
/// click landed on a clip.
fn clips_in_lane(
    ui: &Ui,
    s: &mut Studio,
    resp: &egui::Response,
    lane: Rect,
    t: &crate::mirror::Track,
    color: Color32,
    range: (f64, f64),
) -> bool {
    let p = s.pal;
    let painter = ui.painter_at(lane);
    let length = s.m.project.length_s.max(0.001);
    let spb = 60.0 / s.m.project.tempo_bpm.max(1.0);
    let span = range.1 - range.0;
    let x_of = |sec: f64| lane.left() + ((sec - range.0) / span) as f32 * lane.width();
    let beat_at = |x: f32| (range.0 + ((x - lane.left()) / lane.width()) as f64 * span) / spb;
    let dim = if s.arr.automation { 0.3 } else { 1.0 };

    let Some(node) = s.m.instrument(t) else {
        return false;
    };
    let sequenced = s.m.project.clips.values().any(|c| c.node == node);
    if !sequenced {
        let band = Rect::from_min_max(
            pos2(x_of(0.0).max(lane.left()), lane.top() + 2.0),
            pos2(x_of(length).min(lane.right()), lane.bottom() - 2.0),
        );
        if band.width() > 0.0 {
            painter.rect_filled(band, 2.0, color.linear_multiply(0.18 * dim));
            painter.text(
                band.left_center() + vec2(6.0, 0.0),
                Align2::LEFT_CENTER,
                format!("{} plays freely · double-click to add a clip", t.name),
                FontId::proportional(10.0),
                p.muted,
            );
        }
    }

    let mut list: Vec<(String, icarus_model::Clip)> =
        s.m.project
            .clips
            .iter()
            .filter(|(_, c)| c.node == node && c.start_beats.is_some())
            .map(|(id, c)| (id.clone(), c.clone()))
            .collect();
    list.sort_by(|a, b| {
        a.1.start_beats
            .unwrap_or(0.0)
            .total_cmp(&b.1.start_beats.unwrap_or(0.0))
    });
    let rect_of = |c: &icarus_model::Clip| {
        let b = c.start_beats.unwrap_or(0.0);
        Rect::from_min_max(
            pos2(x_of(b * spb), lane.top() + 2.0),
            pos2(
                x_of((b + c.length_beats) * spb).max(x_of(b * spb) + 4.0),
                lane.bottom() - 2.0,
            ),
        )
    };
    let hit = |q: egui::Pos2| {
        list.iter()
            .rev()
            .find(|(_, c)| rect_of(c).contains(q))
            .map(|(id, _)| id.clone())
    };

    let mut on_clip = false;
    if !s.arr.automation {
        if resp.drag_started()
            && let Some(from) = ui.input(|i| i.pointer.press_origin())
            && let Some(id) = hit(from)
        {
            let start = s.m.project.clips[&id].start_beats.unwrap_or(0.0);
            s.arr.clip_drag = Some((id.clone(), start, from.x));
            s.select_clip(&id);
        }
        if let Some((id, start, from)) = s.arr.clip_drag.clone()
            && list.iter().any(|(c, _)| *c == id)
            && let Some(q) = resp.interact_pointer_pos()
        {
            let moved = (start + (beat_at(q.x) - beat_at(from))).round().max(0.0);
            if let Some(c) = s.m.project.clips.get_mut(&id) {
                c.start_beats = Some(moved);
            }
            if resp.drag_stopped() {
                s.arr.clip_drag = None;
                if moved != start {
                    crate::clips::set(s, &id, "start_beats", serde_json::json!(moved));
                }
            }
        }
        if let Some(q) = resp
            .interact_pointer_pos()
            .filter(|_| resp.clicked() || resp.double_clicked())
        {
            match hit(q) {
                Some(id) => {
                    on_clip = true;
                    s.select_clip(&id);
                }
                None if resp.double_clicked() => {
                    let bar = (beat_at(q.x) / 4.0).floor().max(0.0) * 4.0;
                    crate::clips::add_arrangement(s, &node, bar);
                    on_clip = true;
                }
                None => {}
            }
        }
    }

    // Draw (re-reading positions so a drag shows immediately).
    for (id, _) in &list {
        let Some(c) = s.m.project.clips.get(id) else { continue };
        let r = rect_of(c);
        if r.right() < lane.left() || r.left() > lane.right() {
            continue;
        }
        painter.rect_filled(r, 2.0, color.linear_multiply(0.45 * dim));
        let title = Rect::from_min_size(r.min, vec2(r.width(), 12.0));
        painter.rect_filled(title, 2.0, color.linear_multiply(0.95 * dim));
        painter.text(
            title.left_center() + vec2(3.0, 0.0),
            Align2::LEFT_CENTER,
            &c.name,
            FontId::proportional(9.5),
            Color32::from_gray(20),
        );
        // Miniature of the notes.
        if let (Some(lo), Some(hi)) = (
            c.notes.iter().map(|n| n.pitch).min(),
            c.notes.iter().map(|n| n.pitch).max(),
        ) {
            let body = Rect::from_min_max(pos2(r.left(), title.bottom() + 2.0), r.max - vec2(0.0, 2.0));
            let rows = f32::from(hi - lo + 1).max(6.0);
            let start = c.start_beats.unwrap_or(0.0);
            for n in c.notes.iter().filter(|n| n.start < c.length_beats) {
                let y = body.bottom() - (f32::from(n.pitch - lo) + 1.0) / rows * body.height();
                let x0 = x_of((start + n.start) * spb);
                let x1 = x_of((start + (n.start + n.length).min(c.length_beats)) * spb).max(x0 + 1.0);
                painter.rect_filled(
                    Rect::from_min_max(pos2(x0, y), pos2(x1, y + (body.height() / rows).max(1.5))),
                    0.0,
                    Color32::from_gray(20).linear_multiply(dim),
                );
            }
        }
        if s.sel.clip.as_deref() == Some(id.as_str()) {
            painter.rect_stroke(r, 2.0, Stroke::new(1.5, p.text), egui::StrokeKind::Inside);
        }
    }
    on_clip
}

fn toolbar(ui: &mut Ui, s: &mut Studio) {
    let p = s.pal;
    ui.horizontal(|ui| {
        let auto = s.arr.automation;
        let b = egui::Button::new(RichText::new("Automation").color(if auto { p.bg } else { p.text })).fill(if auto {
            p.danger
        } else {
            p.panel2
        });
        if ui.add(b).on_hover_text("Automation mode (A)").clicked() {
            s.action("arrangement.automation");
        }
        let follow = s.arr.follow;
        let b = egui::Button::new(RichText::new("Follow").color(if follow { p.bg } else { p.text })).fill(if follow {
            p.accent
        } else {
            p.panel2
        });
        if ui.add(b).on_hover_text("Keep the playhead in view (Ctrl+F)").clicked() {
            s.action("arrangement.follow");
        }
        ui.separator();
        if ui.small_button("−").on_hover_text("Zoom out (-)").clicked() {
            s.action("zoom.out");
        }
        if ui.small_button("+").on_hover_text("Zoom in (+)").clicked() {
            s.action("zoom.in");
        }
        if ui.small_button("Fit").on_hover_text("Show the whole loop").clicked() {
            s.arr.zoom = 1.0;
            s.arr.scroll_s = 0.0;
        }
        ui.label(
            RichText::new(if s.arr.automation {
                "click: add point · drag: move · right-click: delete"
            } else {
                "Tab: Session view · A: automation · Ctrl+wheel: zoom · Shift+wheel: scroll"
            })
            .size(11.0)
            .color(p.muted),
        );
    });
    ui.add_space(2.0);
}

fn ruler_ui(ui: &mut Ui, s: &mut Studio, rect: Rect, range: (f64, f64)) {
    let p = s.pal;
    let resp = ui.interact(rect, ui.scope_id().with("ruler"), Sense::hover());
    if resp.hovered() {
        scroll_and_zoom(ui, s, rect.width());
    }
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 0.0, p.panel2);
    let length = s.m.project.length_s.max(0.001);
    let span = range.1 - range.0;
    let x_of = |t: f64| rect.left() + ((t - range.0) / span) as f32 * rect.width();

    // Loop brace across the top, as Live draws it.
    let brace = Rect::from_min_max(
        pos2(x_of(0.0).max(rect.left()), rect.top() + 1.0),
        pos2(x_of(length).min(rect.right()), rect.top() + 7.0),
    );
    if brace.width() > 0.0 {
        painter.rect_filled(brace, 1.0, p.muted);
    }

    let bar = 4.0 * 60.0 / s.m.project.tempo_bpm.max(1.0);
    let px_per_bar = rect.width() as f64 * bar / span;
    let every = [1usize, 2, 4, 8, 16, 32]
        .into_iter()
        .find(|k| px_per_bar * *k as f64 >= 36.0)
        .unwrap_or(64);
    let mut n = ((range.0 / bar).floor().max(0.0) as usize / every) * every;
    while (n as f64) * bar <= range.1 {
        let x = x_of(n as f64 * bar);
        if x >= rect.left() - 1.0 {
            painter.line_segment(
                [pos2(x, rect.top() + 9.0), pos2(x, rect.bottom())],
                Stroke::new(1.0, p.muted),
            );
            painter.text(
                pos2(x + 3.0, rect.top() + 9.0),
                Align2::LEFT_TOP,
                format!("{}", n + 1),
                FontId::proportional(10.0),
                p.text,
            );
        }
        n += every;
    }
}

/// Ctrl+wheel (or pinch) zooms, Shift+wheel or a sideways swipe scrolls in time.
fn scroll_and_zoom(ui: &Ui, s: &mut Studio, lane_w: f32) {
    let (zoom, dx) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta.x));
    if zoom != 1.0 {
        s.arr.zoom_by(f64::from(zoom));
    }
    if dx != 0.0 {
        let span = s.m.project.length_s.max(0.001) * 1.25 / s.arr.zoom;
        s.arr.scroll_s = (s.arr.scroll_s - f64::from(dx / lane_w) * span).max(0.0);
    }
}

#[allow(clippy::too_many_arguments)]
fn header(
    ui: &mut Ui,
    s: &mut Studio,
    i: usize,
    t: &crate::mirror::Track,
    key: &str,
    rect: Rect,
    color: Color32,
    selected: bool,
    lane: Option<String>,
) {
    let p = s.pal;
    let resp = ui.interact(rect, ui.scope_id().with(("head", key)), Sense::click());
    ui.painter()
        .rect_filled(rect, 2.0, if selected { p.panel3 } else { p.panel2 });
    ui.painter()
        .rect_filled(Rect::from_min_size(rect.min, vec2(5.0, rect.height())), 1.0, color);
    if resp.double_clicked() {
        s.prompt = Some(Prompt {
            title: "Track name".into(),
            text: t.name.clone(),
            action: PromptAction::RenameTrack(i),
        });
    } else if resp.clicked() {
        s.select(Some(i), None);
    }
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_max(
                rect.min + vec2(10.0, 0.0),
                rect.max - vec2(4.0, 0.0),
            ))
            .id_salt(("arr-head", key))
            .layout(Layout::top_down(Align::Min)),
    );
    child.spacing_mut().item_spacing = vec2(4.0, 3.0);
    child.add_space(6.0);
    child.horizontal(|ui| {
        let name = ui
            .allocate_ui_with_layout(vec2(84.0, 16.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_width(84.0);
                ui.add(
                    egui::Label::new(RichText::new(&t.name).strong())
                        .sense(Sense::click())
                        .truncate(),
                )
            })
            .inner
            .on_hover_text("Double-click or Ctrl+R to rename");
        if name.double_clicked() {
            s.prompt = Some(Prompt {
                title: "Track name".into(),
                text: t.name.clone(),
                action: PromptAction::RenameTrack(i),
            });
        } else if name.clicked() {
            s.select(Some(i), None);
        }
        if s.show_mixer && s.m.project.nodes.contains_key(&t.mix) {
            slim(ui, s, &t.mix, "gain", 70.0, color);
            slim(ui, s, &t.mix, "pan", 50.0, color);
        }
    });
    if s.arr.automation {
        let nodes: Vec<String> = t.devices.iter().cloned().chain([t.mix.clone()]).collect();
        let options = automation::options(s, Some(&nodes));
        let current = lane.unwrap_or_default();
        egui::ComboBox::from_id_salt(("arr-lane", key))
            .selected_text(RichText::new(&current).size(11.0))
            .width(rect.width() - 20.0)
            .show_ui(&mut child, |ui| {
                for (k, automated) in &options {
                    let text = if *automated { format!("● {k}") } else { k.clone() };
                    if ui.selectable_label(*k == current, text).clicked() {
                        s.arr.lanes.insert(key.to_string(), k.clone());
                    }
                }
            });
    }
}
