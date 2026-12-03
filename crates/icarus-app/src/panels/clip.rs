//! Clip View: the selected clip's notes on a piano roll, as in Live's MIDI note editor.
//!
//! Click an empty spot to draw a note one grid step long (drag to stretch it as you draw),
//! drag a note to move it, drag its right edge to change its length, and right-click it to
//! delete it. Edits show immediately and are written to
//! /clips/<id>/notes when the mouse is released, as one undo step.

use crate::app::Studio;
use crate::clips;
use crate::theme::track_color;
use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, RichText, Sense, Stroke, Ui, pos2, vec2};
use icarus_model::Note;
use serde_json::json;

const KEYS: f32 = 38.0;
const GRIDS: [(f64, &str); 5] = [
    (1.0, "1/4"),
    (0.5, "1/8"),
    (0.25, "1/16"),
    (0.125, "1/32"),
    (4.0, "1 bar"),
];
const NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

#[derive(Clone, Copy)]
enum Mode {
    Move,
    Resize,
}

/// A note being dragged on the roll.
#[derive(Clone, Copy)]
pub struct RollDrag {
    index: usize,
    mode: Mode,
    origin: Note,
    from: Pos2,
}

pub struct RollState {
    /// Grid step in beats.
    pub grid: f64,
    pub drag: Option<RollDrag>,
    pub name_edit: Option<(String, String)>,
}

impl Default for RollState {
    fn default() -> Self {
        Self {
            grid: 0.25,
            drag: None,
            name_edit: None,
        }
    }
}

/// Live names middle C (MIDI 60) C3.
pub fn note_name(pitch: u8) -> String {
    format!("{}{}", NAMES[pitch as usize % 12], i32::from(pitch) / 12 - 2)
}

fn black(pitch: u8) -> bool {
    matches!(pitch % 12, 1 | 3 | 6 | 8 | 10)
}

pub fn show(ui: &mut Ui, s: &mut Studio) {
    let p = s.pal;
    let Some(id) = s.sel.clip.clone().filter(|c| s.m.project.clips.contains_key(c)) else {
        ui.label(
            RichText::new(
                "No clip selected. Click a clip in Session or Arrangement to edit it here. \
                 Double-click an empty slot (or press Ctrl+Shift+M) to make one.",
            )
            .color(p.muted),
        );
        return;
    };
    let clip = s.m.project.clips[&id].clone();
    let color = s
        .sel
        .track
        .and_then(|i| s.m.tracks().get(i).map(|t| track_color(&t.color, p.accent)))
        .unwrap_or(p.accent);

    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(10.0, 18.0), Sense::hover());
        ui.painter().rect_filled(r, 2.0, color);
        // Name: edited locally, written when the field loses focus.
        let mut name = match &s.roll.name_edit {
            Some((cid, text)) if *cid == id => text.clone(),
            _ => clip.name.clone(),
        };
        let field = ui.add(egui::TextEdit::singleline(&mut name).desired_width(140.0));
        let field = field.on_hover_text("Clip name");
        if field.changed() {
            s.roll.name_edit = Some((id.clone(), name.clone()));
        }
        if field.lost_focus() && name != clip.name {
            clips::set(s, &id, "name", json!(name));
            s.roll.name_edit = None;
        }
        ui.label(RichText::new(format!("plays {}", clip.node)).color(p.muted));
        let place = match (clip.scene, clip.start_beats) {
            (Some(scene), _) => format!("Session slot {}", scene + 1),
            (_, Some(b)) => format!("Arrangement bar {:.0}", b / 4.0 + 1.0),
            _ => String::new(),
        };
        ui.label(RichText::new(place).color(p.muted));
        ui.separator();

        let mut length = clip.length_beats;
        let name_label = ui.label(RichText::new("Length").color(p.muted));
        let r = ui
            .add(
                egui::DragValue::new(&mut length)
                    .range(0.25..=4096.0)
                    .speed(0.25)
                    .suffix(" beats")
                    .max_decimals(2),
            )
            .labelled_by(name_label.id);
        if (r.drag_stopped() || r.lost_focus()) && length != clip.length_beats {
            clips::set(s, &id, "length_beats", json!(length));
        } else if r.changed()
            && let Some(c) = s.m.project.clips.get_mut(&id)
        {
            c.length_beats = length;
        }

        egui::ComboBox::from_id_salt("roll-grid")
            .selected_text(GRIDS.iter().find(|g| g.0 == s.roll.grid).map_or("1/16", |g| g.1))
            .width(70.0)
            .show_ui(ui, |ui| {
                for (step, label) in GRIDS {
                    ui.selectable_value(&mut s.roll.grid, step, label);
                }
            });

        if let Some(scene) = clip.scene {
            let playing = s.m.launched.get(&clip.node).and_then(|l| l.playing) == Some(scene);
            let text = if playing { "■ Stop" } else { "▶ Launch" };
            if ui
                .button(text)
                .on_hover_text("Launch on the next bar (Enter)")
                .clicked()
            {
                clips::launch(s, &clip.node, if playing { None } else { Some(scene) });
            }
        }
        if ui.button("Clear").on_hover_text("Remove every note").clicked() {
            clips::set(s, &id, "notes", json!([]));
        }
        if ui.button("Delete clip").on_hover_text("Delete").clicked() {
            clips::delete(s, &id);
        }
    });

    roll(ui, s, &id, color);
}

fn roll(ui: &mut Ui, s: &mut Studio, id: &str, color: Color32) {
    let p = s.pal;
    let Some(clip) = s.m.project.clips.get(id).cloned() else {
        return;
    };
    // Pitch range: the notes plus some room, and always at least two octaves (C2..C4 when
    // empty). Rows never get thinner than ROW_MIN; the panel scrolls instead.
    const ROW_MIN: f32 = 9.0;
    let min_p = clip.notes.iter().map(|n| n.pitch).min().unwrap_or(48);
    let max_p = clip.notes.iter().map(|n| n.pitch).max().unwrap_or(72);
    let mut lo = min_p.saturating_sub(5);
    let mut hi = max_p.saturating_add(5).min(127);
    while hi - lo < 24 {
        lo = lo.saturating_sub(1);
        hi = (hi + 1).min(127);
    }
    let rows = f32::from(hi - lo + 1);
    let size = vec2(
        ui.available_width(),
        ui.available_height().max(rows * ROW_MIN).max(140.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let keys = Rect::from_min_size(rect.min, vec2(KEYS, rect.height()));
    let grid = Rect::from_min_max(pos2(keys.right() + 1.0, rect.top()), rect.max);
    let row_h = grid.height() / rows;
    let beats = clip.length_beats.max(0.25);
    let x_of = |b: f64| grid.left() + (b / beats) as f32 * grid.width();
    let y_of = |pitch: u8| grid.top() + f32::from(hi - pitch) * row_h;
    let beat_at = |x: f32| ((x - grid.left()) / grid.width()) as f64 * beats;
    let pitch_at = |y: f32| (f32::from(hi) - ((y - grid.top()) / row_h).floor()).clamp(0.0, 127.0) as u8;
    let snap = |b: f64, g: f64| (b / g).floor() * g;

    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, 2.0, p.bg);
    for pitch in lo..=hi {
        let y = y_of(pitch);
        let row = Rect::from_min_max(pos2(grid.left(), y), pos2(grid.right(), y + row_h));
        if black(pitch) {
            painter.rect_filled(row, 0.0, p.panel);
        }
        let key = Rect::from_min_max(pos2(keys.left(), y), pos2(keys.right(), y + row_h));
        painter.rect_filled(
            key.shrink2(vec2(0.0, 0.5)),
            0.0,
            if black(pitch) {
                p.panel3
            } else {
                p.text.linear_multiply(0.8)
            },
        );
        if pitch % 12 == 0 {
            painter.line_segment(
                [pos2(grid.left(), y + row_h), pos2(grid.right(), y + row_h)],
                Stroke::new(1.0, p.panel3),
            );
            if row_h >= 7.0 {
                painter.text(
                    pos2(keys.right() - 3.0, y + row_h / 2.0),
                    Align2::RIGHT_CENTER,
                    note_name(pitch),
                    FontId::proportional((row_h - 1.0).min(10.0)),
                    p.bg,
                );
            }
        }
    }
    let step = s.roll.grid.min(beats);
    let mut i = 0usize;
    loop {
        let b = i as f64 * step;
        if b > beats + 1e-9 {
            break;
        }
        let x = x_of(b);
        let strong = (b % 4.0).abs() < 1e-9;
        let beat = (b % 1.0).abs() < 1e-9;
        if grid.width() / (beats / step) as f32 >= 4.0 || beat {
            painter.line_segment(
                [pos2(x, grid.top()), pos2(x, grid.bottom())],
                Stroke::new(
                    1.0,
                    if strong {
                        p.muted
                    } else if beat {
                        p.panel3
                    } else {
                        p.panel2
                    },
                ),
            );
        }
        i += 1;
    }

    // Editing.
    let mut notes = clip.notes.clone();
    let note_rect = |n: &Note| {
        Rect::from_min_max(
            pos2(x_of(n.start), y_of(n.pitch) + 0.5),
            pos2(
                x_of(n.start + n.length).max(x_of(n.start) + 3.0),
                y_of(n.pitch) + row_h - 0.5,
            ),
        )
    };
    let hit = |q: Pos2, notes: &[Note]| notes.iter().rposition(|n| note_rect(n).expand(1.0).contains(q));
    let mut write = false;

    if resp.drag_started()
        && let Some(from) = ui.input(|i| i.pointer.press_origin())
        && grid.contains(from)
    {
        let (index, mode) = match hit(from, &notes) {
            Some(i) => {
                let edge = note_rect(&notes[i]).right() - from.x < 6.0;
                (i, if edge { Mode::Resize } else { Mode::Move })
            }
            None => {
                notes.push(Note {
                    start: snap(beat_at(from.x), s.roll.grid),
                    length: s.roll.grid,
                    pitch: pitch_at(from.y),
                    velocity: 1.0,
                });
                (notes.len() - 1, Mode::Resize)
            }
        };
        s.roll.drag = Some(RollDrag {
            index,
            mode,
            origin: notes[index],
            from,
        });
    }
    if let Some(d) = s.roll.drag
        && let Some(q) = resp.interact_pointer_pos()
        && d.index < notes.len()
    {
        let g = s.roll.grid;
        let n = &mut notes[d.index];
        match d.mode {
            Mode::Move => {
                let db = snap(beat_at(q.x) - beat_at(d.from.x) + g / 2.0, g);
                n.start = (d.origin.start + db).clamp(0.0, (beats - g).max(0.0));
                let dp = i32::from(pitch_at(q.y)) - i32::from(pitch_at(d.from.y));
                n.pitch = (i32::from(d.origin.pitch) + dp).clamp(0, 127) as u8;
            }
            Mode::Resize => {
                let end = snap(beat_at(q.x) + g / 2.0, g).max(n.start + g);
                n.length = end - n.start;
            }
        }
        if resp.drag_stopped() {
            s.roll.drag = None;
            write = true;
        }
    }
    if resp.clicked()
        && let Some(q) = resp.interact_pointer_pos()
        && grid.contains(q)
        && hit(q, &notes).is_none()
    {
        notes.push(Note {
            start: snap(beat_at(q.x), s.roll.grid),
            length: s.roll.grid,
            pitch: pitch_at(q.y),
            velocity: 1.0,
        });
        write = true;
    } else if resp.secondary_clicked()
        && let Some(i) = resp.interact_pointer_pos().and_then(|q| hit(q, &notes))
    {
        notes.remove(i);
        write = true;
    }
    if notes != clip.notes
        && let Some(c) = s.m.project.clips.get_mut(id)
    {
        // Shown now; written on release.
        c.notes = notes.clone();
    }

    for n in &notes {
        let r = note_rect(n);
        painter.rect_filled(r, 2.0, color.linear_multiply(0.4 + 0.6 * n.velocity as f32));
        painter.rect_stroke(
            r,
            2.0,
            Stroke::new(1.0, Color32::from_black_alpha(140)),
            egui::StrokeKind::Inside,
        );
    }
    if let Some(q) = resp.hover_pos().filter(|q| grid.contains(*q)) {
        painter.text(
            grid.right_top() + vec2(-6.0, 4.0),
            Align2::RIGHT_TOP,
            format!("{} · beat {:.2}", note_name(pitch_at(q.y)), beat_at(q.x) + 1.0),
            FontId::monospace(10.0),
            p.muted,
        );
    }
    // Playhead for an Arrangement clip under the transport.
    if let Some(start) = clip.start_beats
        && (s.m.transport.playing || s.m.transport.position_s > 0.0)
    {
        let b = s.m.transport.position_s * s.m.project.tempo_bpm / 60.0 - start;
        if (0.0..=beats).contains(&b) {
            let x = x_of(b);
            painter.line_segment([pos2(x, grid.top()), pos2(x, grid.bottom())], Stroke::new(1.0, p.text));
        }
    }

    if write {
        let mut sorted = notes;
        sorted.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
        clips::set(s, id, "notes", json!(sorted));
    }
}
