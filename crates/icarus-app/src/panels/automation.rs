//! Automation: draw a parameter's lane over the loop. Click to add a point, drag to move it,
//! right-click to delete. Each edit writes the whole lane at /nodes/<id>/automation/<param>.
//! The same lane editor draws the envelopes inside the Arrangement view.

use crate::app::Studio;
use eframe::egui::{
    self, Align2, Color32, FontId, Pos2, Rect, Response, RichText, Sense, Shape, Stroke, Ui, pos2, vec2,
};
use icarus_model::AutoPoint;
use serde_json::{Value, json};

/// Every automatable parameter as `"node.param"`, and whether it is automated now.
pub fn options(s: &Studio, nodes: Option<&[String]>) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    for (id, node) in &s.m.project.nodes {
        if nodes.is_some_and(|only| !only.contains(id)) {
            continue;
        }
        for spec in
            s.m.devices
                .get(&node.kind)
                .map(|d| d.params.as_slice())
                .unwrap_or_default()
        {
            out.push((format!("{id}.{}", spec.id), s.m.automated(id, &spec.id)));
        }
    }
    out
}

/// One envelope over `rect`, spanning `t0..t1` seconds. When `editable`, clicks on `resp` add
/// points, drags move them and right-clicks delete them; the lane is written on release.
#[allow(clippy::too_many_arguments)]
pub fn lane(
    ui: &Ui,
    s: &mut Studio,
    resp: &Response,
    rect: Rect,
    key: &str,
    (t0, t1): (f64, f64),
    color: Color32,
    editable: bool,
) {
    let (node, param) = key.split_once('.').unwrap_or_default();
    let (node, param) = (node.to_string(), param.to_string());
    let Some(spec) = s.m.spec(&node, &param).cloned() else {
        return;
    };
    let Some(n) = s.m.project.nodes.get(&node) else { return };
    let mut points: Vec<AutoPoint> = n.automation.get(&param).cloned().unwrap_or_default();
    let length = s.m.project.length_s.max(0.001);
    let span = (t1 - t0).max(1e-6);
    let to_screen = |t: f64, v: f64| {
        pos2(
            rect.left() + ((t - t0) / span) as f32 * rect.width(),
            rect.bottom() - spec.normalize(v) as f32 * rect.height(),
        )
    };
    let from_screen = |q: Pos2| AutoPoint {
        time_s: (t0 + ((q.x - rect.left()) / rect.width()) as f64 * span).clamp(0.0, length),
        value: spec.denormalize((1.0 - (q.y - rect.top()) / rect.height()) as f64),
    };
    let hit = |q: Pos2, pts: &[AutoPoint]| {
        pts.iter()
            .position(|pt| to_screen(pt.time_s, pt.value).distance(q) < 8.0)
    };

    let mut write = None;
    if editable {
        if resp.drag_started()
            && let Some(q) = resp.interact_pointer_pos()
        {
            let i = hit(q, &points).unwrap_or_else(|| {
                points.push(from_screen(q));
                points.len() - 1
            });
            s.lane_drag = Some((key.to_string(), i));
        }
        let dragging = s.lane_drag.as_ref().filter(|(k, _)| k == key).map(|(_, i)| *i);
        if let (Some(i), Some(q)) = (dragging, resp.interact_pointer_pos())
            && resp.dragged()
            && i < points.len()
        {
            points[i] = from_screen(q);
            // Shown immediately; written to the session on release.
            if let Some(n) = s.m.project.nodes.get_mut(&node) {
                n.automation.insert(param.clone(), points.clone());
            }
        }
        if resp.drag_stopped() && dragging.is_some() {
            s.lane_drag = None;
            write = Some(points.clone());
        } else if resp.clicked()
            && let Some(q) = resp.interact_pointer_pos()
            && hit(q, &points).is_none()
        {
            points.push(from_screen(q));
            write = Some(points.clone());
        } else if resp.secondary_clicked()
            && let Some(i) = resp.interact_pointer_pos().and_then(|q| hit(q, &points))
        {
            points.remove(i);
            write = Some(points.clone());
        }
    }

    let painter = ui.painter_at(rect.expand(5.0));
    let line = if points.is_empty() {
        let v = s.m.value(&node, &param);
        vec![to_screen(0.0, v), to_screen(length, v)]
    } else {
        let mut sorted = points.clone();
        sorted.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
        let mut l = vec![to_screen(0.0, sorted[0].value)];
        l.extend(sorted.iter().map(|pt| to_screen(pt.time_s, pt.value)));
        l.push(to_screen(length, sorted.last().expect("non-empty").value));
        l
    };
    if points.is_empty() {
        painter.add(Shape::dashed_line(&line, Stroke::new(1.5, color), 6.0, 4.0));
    } else {
        painter.add(Shape::line(line, Stroke::new(if editable { 2.0 } else { 1.5 }, color)));
        for pt in &points {
            painter.circle_filled(to_screen(pt.time_s, pt.value), if editable { 4.0 } else { 2.5 }, color);
        }
    }

    if let Some(mut pts) = write {
        pts.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
        s.link.set(&format!("/nodes/{node}/automation/{param}"), json!(pts));
    }
}

/// Beat grid lines over `t0..t1`, bars brighter.
pub fn grid(ui: &Ui, s: &Studio, rect: Rect, (t0, t1): (f64, f64)) {
    let p = s.pal;
    let painter = ui.painter_at(rect);
    let beat = 60.0 / s.m.project.tempo_bpm.max(1.0);
    let px_per_beat = rect.width() as f64 * beat / (t1 - t0).max(1e-6);
    // Thin the grid out when zoomed far out, as Live's adaptive grid does.
    let step = [1usize, 2, 4, 8, 16, 32, 64]
        .into_iter()
        .find(|k| px_per_beat * *k as f64 >= 12.0)
        .unwrap_or(128);
    let first = (t0 / beat).floor().max(0.0) as usize;
    let mut i = first - first % step;
    loop {
        let t = i as f64 * beat;
        if t > t1 {
            break;
        }
        let x = rect.left() + ((t - t0) / (t1 - t0)) as f32 * rect.width();
        if x >= rect.left() {
            painter.line_segment(
                [pos2(x, rect.top()), pos2(x, rect.bottom())],
                Stroke::new(1.0, if i.is_multiple_of(4) { p.panel3 } else { p.panel2 }),
            );
        }
        i += step;
    }
}

pub fn show(ui: &mut Ui, s: &mut Studio) {
    let p = s.pal;
    let options = options(s, None);
    if !s.lane.as_ref().is_some_and(|l| options.iter().any(|(k, _)| k == l)) {
        let selected = s
            .sel
            .node
            .as_ref()
            .and_then(|n| options.iter().find(|(k, _)| k.starts_with(&format!("{n}."))));
        s.lane = options
            .iter()
            .find(|(_, a)| *a)
            .or(selected)
            .or(options.first())
            .map(|(k, _)| k.clone());
    }
    let Some(lane_key) = s.lane.clone() else {
        ui.label(RichText::new("No parameters yet. Add a track first.").color(p.muted));
        return;
    };
    let (node, param) = lane_key
        .split_once('.')
        .map(|(n, p)| (n.to_string(), p.to_string()))
        .unwrap_or_default();
    let Some(spec) = s.m.spec(&node, &param).cloned() else {
        return;
    };
    let count = s.m.project.nodes[&node].automation.get(&param).map_or(0, Vec::len);
    let path = format!("/nodes/{node}/automation/{param}");
    ui.horizontal(|ui| {
        egui::ComboBox::from_id_salt("lane")
            .selected_text(&lane_key)
            .width(220.0)
            .show_ui(ui, |ui| {
                for (key, automated) in &options {
                    let text = if *automated { format!("● {key}") } else { key.clone() };
                    if ui.selectable_label(*key == lane_key, text).clicked() {
                        s.lane = Some(key.clone());
                    }
                }
            });
        let status = if count == 0 {
            format!("not automated · {}", spec.format(s.m.value(&node, &param)))
        } else {
            format!("{count} points")
        };
        ui.label(RichText::new(status).color(p.muted));
        ui.label(RichText::new("click: add · drag: move · right-click: delete").color(p.muted));
        if ui.button("Clear lane").clicked() {
            s.link.set(&path, Value::Null);
        }
    });

    let length = s.m.project.length_s.max(0.001);
    let size = vec2(ui.available_width(), ui.available_height().max(120.0));
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let inner = rect.shrink(10.0);
    ui.painter().rect_filled(rect, 4.0, p.bg);
    grid(ui, s, inner, (0.0, length));
    lane(ui, s, &resp, inner, &lane_key, (0.0, length), p.accent, true);
    if s.m.transport.playing {
        let x = inner.left() + ((s.m.transport.position_s % length) / length) as f32 * inner.width();
        ui.painter().line_segment(
            [pos2(x, rect.top()), pos2(x, rect.bottom())],
            Stroke::new(1.0, p.accent2),
        );
    }
    ui.painter().text(
        rect.right_top() + vec2(-8.0, 6.0),
        Align2::RIGHT_TOP,
        spec.format(spec.max),
        FontId::monospace(10.0),
        p.muted,
    );
}
