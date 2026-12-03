//! Session view, laid out like Ableton Live's: one column per track with a coloured title bar,
//! a grid of clip slots (one row per scene), a stop row, and the mixer underneath. The master
//! column on the right holds the scene launchers.
//!
//! A slot holds a clip for the track's instrument. Click its triangle to launch it (it starts
//! on the next bar), click the clip to edit it in the Clip panel, double-click an empty slot
//! to make a one-bar clip. The square under a column stops that track; the master column's
//! triangles launch a whole row (a scene). `props.scenes` sets how many rows show (Ctrl+I
//! adds one).

use crate::app::{Prompt, PromptAction, Studio};
use crate::clips;
use crate::theme::track_color;
use crate::widgets::{fader, knob};
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use serde_json::Value;

const COLUMN: f32 = 112.0;
const TITLE: f32 = 22.0;
const SLOT: f32 = 22.0;
const MIXER: f32 = 250.0;

/// Live's "playing" green.
pub const PLAYING: Color32 = Color32::from_rgb(0x5f, 0xd0, 0x68);

pub fn scenes(panel: &Value) -> usize {
    panel["props"]["scenes"].as_u64().unwrap_or(8).clamp(1, 64) as usize
}

/// Dark or light text, whichever reads on `bg`.
fn on(bg: Color32) -> Color32 {
    let l = 0.299 * bg.r() as f32 + 0.587 * bg.g() as f32 + 0.114 * bg.b() as f32;
    if l > 140.0 {
        Color32::from_gray(20)
    } else {
        Color32::from_gray(235)
    }
}

fn title_bar(ui: &Ui, rect: Rect, text: &str, fill: Color32, selected: bool, p: &crate::theme::Palette) {
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, if selected { fill } else { fill.linear_multiply(0.75) });
    painter.text(
        rect.left_center() + vec2(6.0, 0.0),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(12.0),
        on(fill),
    );
    if selected {
        painter.rect_stroke(rect, 2.0, Stroke::new(1.0, p.text), egui::StrokeKind::Inside);
    }
}

fn triangle(painter: &egui::Painter, at: egui::Pos2, color: Color32) {
    painter.add(egui::Shape::convex_polygon(
        vec![at + vec2(-3.0, -5.0), at + vec2(5.0, 0.0), at + vec2(-3.0, 5.0)],
        color,
        Stroke::NONE,
    ));
}

/// Blinks for queued launches, like Live's flashing clip buttons.
fn blink(ui: &Ui) -> bool {
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(120));
    (ui.input(|i| i.time) * 4.0) as i64 % 2 == 0
}

/// One clip slot. Empty: a dark cell with Live's small square. Full: the clip's name on the
/// track colour, with its launch triangle on the left.
fn slot(ui: &mut Ui, s: &mut Studio, rect: Rect, track: usize, node: Option<&str>, scene: u32, color: Color32) {
    let p = s.pal;
    let cell = rect.shrink2(vec2(1.0, 1.0));
    let id = ui.scope_id().with(("slot", track, scene));
    let resp = ui.interact(cell, id, Sense::click());
    let painter = ui.painter_at(rect);
    let clip = node
        .and_then(|n| s.m.slot(n, scene))
        .map(|(id, c)| (id.clone(), c.name.clone()));
    let Some((clip_id, name)) = clip else {
        painter.rect_filled(cell, 1.0, if resp.hovered() { p.panel3 } else { p.bg });
        painter.rect_filled(Rect::from_center_size(cell.center(), vec2(7.0, 7.0)), 1.0, p.panel3);
        let tip = if node.is_some() {
            "Empty slot. Double-click to make a one-bar clip (Ctrl+Shift+M)."
        } else {
            "This track has no instrument for clips to play. Add an osc or noise device."
        };
        let resp = resp.on_hover_text(tip);
        if resp.double_clicked() {
            match node {
                Some(n) => {
                    clips::add_session(s, n, scene);
                }
                None => s.link.toast("Add an instrument (osc or noise) to this track first."),
            }
        } else if resp.clicked() {
            s.select(Some(track), None);
        }
        return;
    };
    let node = node.expect("a clip has a node").to_string();
    let state = s.m.launched.get(&node).cloned().unwrap_or_default();
    let playing = state.playing == Some(scene) && !state.stopping;
    let queued = state.next == Some(scene);
    let selected = s.sel.clip.as_deref() == Some(clip_id.as_str());
    painter.rect_filled(
        cell,
        1.0,
        color.linear_multiply(if resp.hovered() { 0.95 } else { 0.75 }),
    );
    let button = Rect::from_min_size(cell.min, vec2(18.0, cell.height()));
    let tri_color = if playing || (queued && blink(ui)) {
        PLAYING
    } else {
        Color32::from_gray(30)
    };
    triangle(&painter, button.center(), tri_color);
    painter.text(
        cell.left_center() + vec2(20.0, 0.0),
        Align2::LEFT_CENTER,
        &name,
        FontId::proportional(11.0),
        on(color),
    );
    if selected {
        painter.rect_stroke(cell, 1.0, Stroke::new(1.5, p.text), egui::StrokeKind::Inside);
    }
    let resp =
        resp.on_hover_text("Triangle: launch on the next bar · click: edit in Clip View · Enter: launch selected");
    if resp.clicked() {
        let on_button = resp.interact_pointer_pos().is_some_and(|q| button.contains(q));
        if on_button {
            clips::launch(s, &node, if playing { None } else { Some(scene) });
        } else {
            s.select_clip(&clip_id);
        }
    }
}

pub fn show(ui: &mut Ui, s: &mut Studio, panel: &Value) {
    let p = s.pal;
    let all = s.m.tracks();
    // Show every row that holds a clip, even past props.scenes.
    let used =
        s.m.project
            .clips
            .values()
            .filter_map(|c| c.scene)
            .max()
            .map_or(0, |m| m as usize + 1);
    let rows = scenes(panel).max(used);
    let mixer = if s.show_mixer {
        (ui.available_height() - TITLE - SLOT * (rows as f32 + 1.0) - 12.0).max(MIXER)
    } else {
        0.0
    };
    let height = TITLE + SLOT * (rows as f32 + 1.0) + 6.0 + mixer;

    ui.spacing_mut().item_spacing.x = 3.0;
    ui.horizontal_top(|ui| {
        for (i, track) in all.iter().enumerate() {
            let color = track_color(&track.color, p.accent);
            let selected = s.sel.track == Some(i);
            let (col, _) = ui.allocate_exact_size(vec2(COLUMN, height), Sense::hover());
            if selected {
                ui.painter().rect_filled(col, 2.0, p.panel2);
            }

            let title = Rect::from_min_size(col.min, vec2(COLUMN, TITLE));
            let r = ui.interact(title, ui.scope_id().with(("title", i)), Sense::click());
            title_bar(ui, title, &track.name, color, selected, &p);
            let r = r.on_hover_text("Click to select · double-click or Ctrl+R to rename");
            if r.double_clicked() {
                rename(s, i, &track.name);
            } else if r.clicked() {
                s.select(Some(i), None);
            }

            let instrument = s.m.instrument(track);
            for row in 0..rows {
                let cell = Rect::from_min_size(col.min + vec2(0.0, TITLE + SLOT * row as f32), vec2(COLUMN, SLOT));
                slot(ui, s, cell, i, instrument.as_deref(), row as u32, color);
            }

            // Clip stop button row.
            let stop = Rect::from_min_size(col.min + vec2(0.0, TITLE + SLOT * rows as f32), vec2(COLUMN, SLOT));
            let state = instrument.as_ref().and_then(|n| s.m.launched.get(n)).cloned();
            let active = state.as_ref().is_some_and(|l| l.playing.is_some() || l.next.is_some());
            let r = ui
                .interact(stop.shrink(1.0), ui.scope_id().with(("stop", i)), Sense::click())
                .on_hover_text("Stop this track's clip on the next bar");
            ui.painter_at(stop)
                .rect_filled(stop.shrink(1.0), 1.0, if r.hovered() { p.panel3 } else { p.panel });
            let square = if state.as_ref().is_some_and(|l| l.stopping) && blink(ui) {
                p.danger
            } else if active {
                p.text
            } else {
                p.muted
            };
            ui.painter_at(stop)
                .rect_filled(Rect::from_center_size(stop.center(), vec2(8.0, 8.0)), 1.0, square);
            if r.clicked()
                && let Some(n) = &instrument
            {
                clips::launch(s, n, None);
            }

            if s.show_mixer {
                let strip = Rect::from_min_max(pos2(col.left(), stop.bottom() + 6.0), col.max);
                ui.painter()
                    .rect_filled(strip, 2.0, if selected { p.panel3 } else { p.panel2 });
                let resp = ui.interact(strip, ui.scope_id().with(("strip", i)), Sense::click());
                if resp.clicked() {
                    s.select(Some(i), None);
                }
                let mut child = ui.new_child(
                    UiBuilder::new()
                        .max_rect(strip.shrink(5.0))
                        .id_salt(("session-strip", i))
                        .layout(Layout::top_down(Align::Center)),
                );
                let chain: Vec<String> = track
                    .devices
                    .iter()
                    .map(|d| s.m.project.nodes.get(d).map(|n| n.kind.clone()).unwrap_or("?".into()))
                    .collect();
                child.add(
                    egui::Label::new(
                        egui::RichText::new(if chain.is_empty() {
                            "no devices".into()
                        } else {
                            chain.join(" → ")
                        })
                        .size(10.0)
                        .color(p.muted),
                    )
                    .truncate(),
                );
                if s.m.project.nodes.contains_key(&track.mix) {
                    knob(&mut child, s, &track.mix, "pan", Some("Pan"));
                    let remaining = child.available_height() - 4.0;
                    fader(&mut child, s, &track.mix, "gain", remaining, color);
                } else {
                    child.colored_label(p.danger, format!("missing {}", track.mix));
                }
            }
        }

        // Live's drop area: an empty column to add a track.
        let (col, resp) = ui.allocate_exact_size(vec2(COLUMN, height), Sense::click());
        ui.painter().rect_stroke(
            col.shrink(1.0),
            2.0,
            Stroke::new(1.0, if resp.hovered() { p.muted } else { p.border }),
            egui::StrokeKind::Inside,
        );
        ui.painter().text(
            col.center_top() + vec2(0.0, 40.0),
            Align2::CENTER_CENTER,
            "+ Track",
            FontId::proportional(12.0),
            p.muted,
        );
        if resp.on_hover_text("Add a synth track (Ctrl+Shift+T)").clicked() {
            s.action("track.add.synth");
        }

        master(ui, s, rows, height);
    });
}

/// The master column: scene launchers in the slot rows, "Stop All Clips" below.
fn master(ui: &mut Ui, s: &mut Studio, rows: usize, height: f32) {
    let p = s.pal;
    let (col, _) = ui.allocate_exact_size(vec2(COLUMN, height), Sense::hover());
    let title = Rect::from_min_size(col.min, vec2(COLUMN, TITLE));
    title_bar(ui, title, "Master", p.panel3, false, &p);
    for row in 0..rows {
        let cell = Rect::from_min_size(col.min + vec2(0.0, TITLE + SLOT * row as f32), vec2(COLUMN, SLOT)).shrink(1.0);
        let resp = ui
            .interact(cell, ui.scope_id().with(("scene", row)), Sense::click())
            .on_hover_text("Launch this scene: every clip in the row starts on the next bar");
        if resp.clicked() {
            clips::launch_scene(s, row as u32);
        }
        let painter = ui.painter_at(cell);
        painter.rect_filled(cell, 1.0, if resp.hovered() { p.panel3 } else { p.panel2 });
        triangle(&painter, cell.left_center() + vec2(9.0, 0.0), p.muted);
        painter.text(
            cell.left_center() + vec2(20.0, 0.0),
            Align2::LEFT_CENTER,
            format!("{}", row + 1),
            FontId::proportional(11.0),
            p.text,
        );
    }
    let stop = Rect::from_min_size(col.min + vec2(0.0, TITLE + SLOT * rows as f32), vec2(COLUMN, SLOT)).shrink(1.0);
    let r = ui
        .interact(stop, ui.scope_id().with("stop-all"), Sense::click())
        .on_hover_text("Stop every clip on the next bar");
    if r.clicked() {
        clips::stop_all(s);
    }
    ui.painter_at(stop)
        .rect_filled(stop, 1.0, if r.hovered() { p.panel3 } else { p.panel });
    ui.painter_at(stop).text(
        stop.center(),
        Align2::CENTER_CENTER,
        "Stop All Clips",
        FontId::proportional(10.0),
        p.muted,
    );
    if s.show_mixer {
        let strip = Rect::from_min_max(pos2(col.left(), stop.bottom() + 7.0), col.max);
        ui.painter().rect_filled(strip, 2.0, p.panel2);
        ui.painter()
            .rect_filled(Rect::from_min_size(strip.min, vec2(strip.width(), 3.0)), 2.0, p.accent);
        ui.painter().text(
            strip.center_top() + vec2(0.0, 16.0),
            Align2::CENTER_CENTER,
            "output",
            FontId::proportional(10.0),
            p.muted,
        );
    }
}

fn rename(s: &mut Studio, i: usize, name: &str) {
    s.prompt = Some(Prompt {
        title: "Track name".into(),
        text: name.to_string(),
        action: PromptAction::RenameTrack(i),
    });
}

/// Used by Ctrl+R.
pub fn rename_selected(s: &mut Studio) {
    if let Some(i) = s.sel.track
        && let Some(t) = s.m.tracks().get(i)
    {
        let name = t.name.clone();
        rename(s, i, &name);
    }
}
