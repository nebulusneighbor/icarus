//! The window: builds itself every frame from the /ui document, exactly like the browser GUI.

use crate::clips;
use crate::layout;
use crate::link::Link;
use crate::mirror::Mirror;
use crate::panels;
use crate::theme::Palette;
use crate::tracks;
use eframe::egui::{self, Align, Align2, Color32, Event, Layout, RichText, Sense, Stroke, Ui, UiBuilder, vec2};
use icarus_model::{Command, Request};
use serde_json::Value;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

/// How often the playhead is refreshed while playing.
const POLL: Duration = Duration::from_millis(60);

/// A knob or fader currently being dragged by this app.
pub struct Drag {
    pub key: String,
    pub start: f64,
    pub travel: f32,
}

/// Live's two main views. Panels with `"view": "session"` or `"view": "arrangement"` in /ui
/// show only in that view; panels without one show in both. Each window has its own view, the
/// way each Live window does, and starts in /ui/view.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Session,
    Arrangement,
}

impl View {
    pub fn name(self) -> &'static str {
        match self {
            View::Session => "session",
            View::Arrangement => "arrangement",
        }
    }
}

#[derive(Default, Clone)]
pub struct Selection {
    pub track: Option<usize>,
    pub node: Option<String>,
    /// A clip picked in the Session grid or Arrangement; the Clip panel edits it.
    pub clip: Option<String>,
}

/// An open editor for any path, as JSON (or raw text for multi-line strings such as code).
pub struct JsonEditor {
    pub path: String,
    pub text: String,
    pub raw: bool,
    pub open: bool,
}

pub enum PromptAction {
    Save,
    Load,
    RenameTrack(usize),
}

pub struct Prompt {
    pub title: String,
    pub text: String,
    pub action: PromptAction,
}

#[derive(Default)]
pub struct InspectorState {
    pub open: BTreeSet<String>,
    pub children: HashMap<String, Option<Vec<String>>>,
    pub values: HashMap<String, Option<Value>>,
    pub edits: HashMap<String, String>,
}

/// Everything panels can reach.
pub struct Studio {
    pub link: Link,
    pub m: Mirror,
    pub pal: Palette,
    pub sel: Selection,
    pub drag: Option<Drag>,
    pub editing: bool,
    pub tabs: HashMap<String, String>,
    pub editors: Vec<JsonEditor>,
    pub prompt: Option<Prompt>,
    pub inspector: InspectorState,
    pub log_filter: String,
    pub log_open: BTreeSet<u64>,
    pub graph_drag: Option<panels::graph::GraphDrag>,
    pub lane: Option<String>,
    /// The envelope point being dragged, as (`"node.param"`, index).
    pub lane_drag: Option<(String, usize)>,
    pub view: View,
    /// Areas folded away with Ctrl+Alt+B (browser) or Ctrl+Alt+L (detail view).
    pub hidden: BTreeSet<String>,
    /// Mixer section in Session view and volume/pan in Arrangement headers (Ctrl+Alt+M).
    pub show_mixer: bool,
    pub arr: panels::arrangement::ArrangementState,
    pub roll: panels::clip::RollState,
    /// Where Ctrl+S saves, once the project has been saved or opened.
    pub project_path: Option<String>,
    /// Where the browser GUI for this session lives, if it is being served.
    pub web_url: Option<String>,
    last_poll: Instant,
    applied_theme: Option<Palette>,
}

impl Studio {
    pub fn new(mut link: Link, web_url: Option<String>) -> Result<Self, String> {
        let m = Mirror::load(&mut link)?;
        let view = match m.project.ui["view"].as_str() {
            Some("arrangement") => View::Arrangement,
            _ => View::Session,
        };
        let mut studio = Self {
            pal: Palette::from_ui(&m.project.ui),
            link,
            m,
            sel: Selection::default(),
            drag: None,
            editing: false,
            tabs: HashMap::new(),
            editors: Vec::new(),
            prompt: None,
            inspector: InspectorState::default(),
            log_filter: String::new(),
            log_open: BTreeSet::new(),
            graph_drag: None,
            lane: None,
            lane_drag: None,
            view,
            hidden: BTreeSet::new(),
            show_mixer: true,
            arr: Default::default(),
            roll: Default::default(),
            project_path: None,
            web_url,
            last_poll: Instant::now(),
            applied_theme: None,
        };
        studio.set_view(view);
        Ok(studio)
    }

    fn panel_visible(&self, panel: &Value) -> bool {
        panel["view"].as_str().is_none_or(|v| v == self.view.name())
    }

    /// Switches view and brings each area's panel for that view to the front.
    pub fn set_view(&mut self, view: View) {
        self.view = view;
        let mut fronts = Vec::new();
        if let Some(panels) = self.m.project.ui["panels"].as_object() {
            for (id, panel) in panels {
                if panel["view"].as_str() == Some(view.name()) {
                    fronts.push((panel["area"].as_str().unwrap_or("").to_string(), id.clone()));
                }
            }
        }
        for (area, id) in fronts {
            self.tabs.insert(area, id);
        }
    }

    /// The area holding the first panel of `kind`, e.g. the browser's.
    pub fn area_of_type(&self, kind: &str) -> Option<String> {
        self.m.project.ui["panels"]
            .as_object()?
            .values()
            .find(|p| p["type"] == kind)
            .and_then(|p| p["area"].as_str())
            .map(str::to_string)
    }

    fn toggle_area(&mut self, kind: &str) {
        if let Some(area) = self.area_of_type(kind)
            && !self.hidden.remove(&area)
        {
            self.hidden.insert(area);
        }
    }

    /// Live's Shift+Tab flips the detail view between Clip and Device; here it cycles the
    /// panels in the detail area (Devices, Automation, ...).
    fn cycle_area(&mut self, kind: &str) {
        let Some(area) = self.area_of_type(kind) else { return };
        self.hidden.remove(&area);
        let mut ids: Vec<(f64, String)> = self.m.project.ui["panels"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(_, p)| p["area"] == area.as_str() && self.panel_visible(p))
            .map(|(id, p)| (p["order"].as_f64().unwrap_or(0.0), id.clone()))
            .collect();
        ids.sort_by(|a, b| a.0.total_cmp(&b.0));
        if ids.is_empty() {
            return;
        }
        let at = self
            .tabs
            .get(&area)
            .and_then(|t| ids.iter().position(|(_, id)| id == t))
            .unwrap_or(0);
        let next = ids[(at + 1) % ids.len()].1.clone();
        self.tabs.insert(area, next);
    }

    pub fn frame(&mut self, ui: &mut Ui) {
        self.sync(ui.ctx());
        self.keys(ui);

        let full = ui.max_rect();
        ui.painter().rect_filled(full, 0.0, self.pal.border);
        let hidden: Vec<String> = self.hidden.iter().cloned().collect();
        let areas = layout::areas(&layout::collapse(&self.m.project.ui["layout"], &hidden), full);
        let mut by_area: HashMap<String, Vec<(String, Value)>> = HashMap::new();
        if let Some(panels) = self.m.project.ui["panels"].as_object() {
            for (id, panel) in panels.iter().filter(|(_, p)| self.panel_visible(p)) {
                let area = panel["area"].as_str().unwrap_or("").to_string();
                by_area.entry(area).or_default().push((id.clone(), panel.clone()));
            }
        }
        for list in by_area.values_mut() {
            list.sort_by(|a, b| {
                a.1["order"]
                    .as_f64()
                    .unwrap_or(0.0)
                    .total_cmp(&b.1["order"].as_f64().unwrap_or(0.0))
            });
        }
        for (name, rect) in areas {
            if self.hidden.contains(&name) {
                continue;
            }
            let panels = by_area.remove(&name).unwrap_or_default();
            self.area(ui, &name, rect, panels);
        }

        let ctx = ui.ctx().clone();
        self.editors_ui(&ctx);
        self.prompt_ui(&ctx);
        self.toasts_ui(&ctx);
    }

    /// Applies queued events, reloads when needed, polls the playhead, follows the theme.
    fn sync(&mut self, ctx: &egui::Context) {
        let mut structural = false;
        for event in self.link.drain() {
            let applied = self.m.apply(&event);
            structural |= applied.structural;
            for path in applied.paths {
                self.inspector.values.remove(&path);
                self.inspector.values.remove(&format!("{path}/normalized"));
                for prefix in ["/touches", "/transport"] {
                    if path.starts_with(prefix) {
                        self.inspector.values.remove(prefix);
                    }
                }
            }
        }
        if structural {
            self.m.reload_project(&mut self.link);
            self.inspector.children.clear();
            self.inspector.values.clear();
        }
        if self.m.transport.playing {
            if self.last_poll.elapsed() >= POLL {
                self.m.refresh_transport(&mut self.link);
                self.last_poll = Instant::now();
            }
            ctx.request_repaint_after(POLL);
        }

        // Selections are not cleared when they point at nothing: right after an edit, the
        // event describing it may not have arrived yet. Panels show a hint until it does.

        self.pal = Palette::from_ui(&self.m.project.ui);
        if self.applied_theme != Some(self.pal) {
            self.pal.apply(ctx);
            self.applied_theme = Some(self.pal);
        }
    }

    /// Key bindings from /ui/keys, e.g. {"ctrl+z": "undo"}, shared with the browser GUI.
    fn keys(&mut self, ui: &Ui) {
        // Tab switches views here, as in Live, so it must not also walk keyboard focus into
        // a widget (egui moves focus on Tab before this runs, so undo that first).
        let tab = ui.input(|i| i.key_pressed(egui::Key::Tab));
        if tab && self.m.project.ui["keys"]["tab"].is_string() {
            ui.ctx().memory_mut(|m| {
                m.move_focus(egui::FocusDirection::None);
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
        }
        // Only typing blocks shortcuts. A button that took focus doesn't.
        if ui.ctx().text_edit_focused() {
            return;
        }
        let events = ui.input(|i| i.events.clone());
        for event in events {
            let Event::Key {
                key,
                pressed: true,
                repeat: false,
                modifiers,
                ..
            } = event
            else {
                continue;
            };
            // Names follow the browser's KeyboardEvent.key, so one /ui/keys serves both GUIs.
            let name = match key.name() {
                "Space" => " ".to_string(),
                "Up" | "Down" | "Left" | "Right" => format!("arrow{}", key.name().to_lowercase()),
                "Plus" => "+".into(),
                "Minus" => "-".into(),
                "Equals" => "=".into(),
                "Comma" => ",".into(),
                "Period" => ".".into(),
                other => other.to_lowercase(),
            };
            let combo: Vec<&str> = [
                (modifiers.command || modifiers.ctrl).then_some("ctrl"),
                modifiers.shift.then_some("shift"),
                modifiers.alt.then_some("alt"),
                Some(name.as_str()),
            ]
            .into_iter()
            .flatten()
            .collect();
            if let Some(action) = self.m.project.ui["keys"][combo.join("+")].as_str().map(str::to_string) {
                self.action(&action);
            }
        }
    }

    pub fn action(&mut self, action: &str) {
        match action {
            "transport.toggle" => {
                let playing = !self.m.transport.playing;
                if self.link.set("/transport/playing", Value::Bool(playing)).is_some() {
                    self.m.transport.playing = playing;
                }
            }
            "undo" => {
                self.link.run(Request::Undo);
            }
            "redo" => {
                self.link.run(Request::Redo);
            }
            "ui.edit" => self.editing = !self.editing,
            "selection.delete" => {
                if let Some(id) = self.sel.clip.clone().filter(|c| self.m.project.clips.contains_key(c)) {
                    clips::delete(self, &id);
                } else if let Some(id) = self.sel.node.clone().filter(|id| id != "master") {
                    self.link.tx(format!("remove {id}"), vec![Command::RemoveNode { id }]);
                } else if let Some(i) = self.sel.track
                    && let Some(cmds) = tracks::delete_track(&self.m, i)
                {
                    let name = self.m.tracks()[i].name.clone();
                    if self.link.tx(format!("delete {name}"), cmds).is_some() {
                        let left = self.m.tracks().len().saturating_sub(1);
                        self.sel.track = i.checked_sub(1).or((left > 0).then_some(0));
                    }
                }
            }
            "view.toggle" => self.set_view(match self.view {
                View::Session => View::Arrangement,
                View::Arrangement => View::Session,
            }),
            "view.session" => self.set_view(View::Session),
            "view.arrangement" => self.set_view(View::Arrangement),
            "view.browser" => self.toggle_area("browser"),
            "view.detail" => self.toggle_area("devices"),
            "view.inspector" => self.toggle_area("inspector"),
            "view.detail.switch" => self.cycle_area("devices"),
            "view.mixer" => self.show_mixer = !self.show_mixer,
            "track.add" | "track.add.synth" => {
                let instrument = (action == "track.add.synth").then_some("osc");
                let (label, cmds) = tracks::add_track(&self.m, instrument);
                let index = self.m.tracks().len();
                if self.link.tx(label, cmds).is_some() {
                    self.select(Some(index), None);
                }
            }
            "track.duplicate"
                if self
                    .sel
                    .clip
                    .as_ref()
                    .is_some_and(|c| self.m.project.clips.contains_key(c)) =>
            {
                let id = self.sel.clip.clone().expect("checked");
                clips::duplicate(self, &id);
            }
            "clip.insert" => match self.selected_instrument() {
                Some(node) => {
                    if self.view == View::Arrangement {
                        let end = self
                            .m
                            .project
                            .clips
                            .values()
                            .filter(|c| c.node == node)
                            .filter_map(|c| c.start_beats.map(|b| b + c.length_beats))
                            .fold(0.0, f64::max);
                        clips::add_arrangement(self, &node, (end / 4.0).ceil() * 4.0);
                    } else {
                        let free = (0..1024).find(|r| self.m.slot(&node, *r).is_none()).unwrap_or(0);
                        clips::add_session(self, &node, free);
                    }
                }
                None => self
                    .link
                    .toast("Select a track with an instrument (e.g. a synth track) first."),
            },
            "clip.launch" => {
                if let Some(c) = self.sel.clip.as_ref().and_then(|c| self.m.project.clips.get(c))
                    && let Some(scene) = c.scene
                {
                    let node = c.node.clone();
                    clips::launch(self, &node, Some(scene));
                }
            }
            "clip.stop_all" => clips::stop_all(self),
            "track.duplicate" => match self.sel.track.and_then(|i| tracks::duplicate_track(&self.m, i)) {
                Some((label, cmds)) => {
                    if self.link.tx(label, cmds).is_some() {
                        self.sel.track = self.sel.track.map(|i| i + 1);
                    }
                }
                None => self.link.toast("Select a track to duplicate."),
            },
            "track.rename" => panels::session::rename_selected(self),
            "track.prev" | "track.next" => {
                let n = self.m.tracks().len();
                if n > 0 {
                    let i = match (self.sel.track, action == "track.next") {
                        (None, _) => 0,
                        (Some(i), true) => (i + 1).min(n - 1),
                        (Some(i), false) => i.saturating_sub(1),
                    };
                    self.select(Some(i), None);
                }
            }
            "scene.insert" => {
                let session = self.m.project.ui["panels"].as_object().and_then(|p| {
                    p.iter()
                        .find(|(_, v)| v["type"] == "session")
                        .map(|(id, v)| (id.clone(), v.clone()))
                });
                if let Some((id, panel)) = session {
                    let n = panels::session::scenes(&panel) + 1;
                    self.link
                        .set(&format!("/ui/panels/{id}/props/scenes"), serde_json::json!(n));
                }
            }
            "arrangement.automation" => {
                self.arr.automation = !self.arr.automation;
                if self.arr.automation {
                    self.set_view(View::Arrangement);
                }
            }
            "arrangement.follow" => self.arr.follow = !self.arr.follow,
            "zoom.in" => self.arr.zoom_by(1.5),
            "zoom.out" => self.arr.zoom_by(1.0 / 1.5),
            "project.save" => match self.project_path.clone() {
                Some(path) => {
                    if self.link.run(Request::Save { path: path.clone() }).is_some() {
                        self.link.toast(format!("Saved {path}"));
                    }
                }
                None => self.action("project.save_as"),
            },
            "project.save_as" => {
                self.prompt = Some(Prompt {
                    title: "Save project to".into(),
                    text: self.project_path.clone().unwrap_or_else(|| "song.icarus.json".into()),
                    action: PromptAction::Save,
                })
            }
            "project.open" => {
                self.prompt = Some(Prompt {
                    title: "Load project from".into(),
                    text: self.project_path.clone().unwrap_or_else(|| "song.icarus.json".into()),
                    action: PromptAction::Load,
                })
            }
            other => self.link.toast(format!("unknown action `{other}`")),
        }
    }

    pub fn select(&mut self, track: Option<usize>, node: Option<String>) {
        self.sel = Selection {
            track,
            node,
            clip: None,
        };
    }

    /// Selects a clip and its track, and brings the Clip panel to the front, as clicking a
    /// clip in Live opens Clip View.
    pub fn select_clip(&mut self, id: &str) {
        let node = self.m.project.clips.get(id).map(|c| c.node.clone());
        // A clip made a moment ago may not have reached the mirror yet: keep the track then.
        let track = node.and_then(|n| tracks::track_of(&self.m, &n)).or(self.sel.track);
        self.sel = Selection {
            track,
            node: None,
            clip: Some(id.to_string()),
        };
        let front = self.m.project.ui["panels"].as_object().and_then(|p| {
            p.iter()
                .find(|(_, v)| v["type"] == "clip")
                .map(|(id, v)| (v["area"].as_str().unwrap_or("").to_string(), id.clone()))
        });
        if let Some((area, id)) = front {
            self.hidden.remove(&area);
            self.tabs.insert(area, id);
        }
    }

    /// The selected track's instrument node, if it has one.
    pub fn selected_instrument(&self) -> Option<String> {
        let t = self.m.tracks().get(self.sel.track?)?.clone();
        self.m.instrument(&t)
    }

    fn area(&mut self, ui: &mut Ui, name: &str, rect: egui::Rect, panels: Vec<(String, Value)>) {
        ui.painter().rect_filled(rect, 0.0, self.pal.panel);
        if self.editing {
            ui.painter().rect_stroke(
                rect.shrink(0.5),
                0.0,
                Stroke::new(1.0, self.pal.accent.linear_multiply(0.6)),
                egui::StrokeKind::Inside,
            );
        }
        let mut child = ui.new_child(
            UiBuilder::new()
                .max_rect(rect)
                .id_salt(("area", name))
                .layout(Layout::top_down(Align::Min)),
        );
        child.set_clip_rect(rect);

        let mut active = self
            .tabs
            .get(name)
            .cloned()
            .filter(|id| panels.iter().any(|(p, _)| p == id));
        if active.is_none() {
            active = panels.first().map(|(id, _)| id.clone());
        }
        let bare = !self.editing && (panels.is_empty() || (panels.len() == 1 && panels[0].1["type"] == "transport"));
        if !bare {
            let bar = egui::Frame::new().fill(self.pal.bg).inner_margin(egui::Margin {
                left: 4,
                right: 4,
                top: 3,
                bottom: 0,
            });
            bar.show(&mut child, |ui| {
                ui.set_width(rect.width() - 8.0);
                ui.horizontal(|ui| {
                    for (id, panel) in &panels {
                        let title = panel["title"].as_str().unwrap_or(id);
                        if ui.selectable_label(active.as_deref() == Some(id), title).clicked() {
                            self.tabs.insert(name.to_string(), id.clone());
                            active = Some(id.clone());
                        }
                    }
                    if self.editing {
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if let Some(id) = active.clone() {
                                if ui.small_button("✕").on_hover_text("Remove this panel").clicked() {
                                    self.link.set(&format!("/ui/panels/{id}"), Value::Null);
                                }
                                if ui.small_button("⚙").on_hover_text("Edit this panel's JSON").clicked() {
                                    self.edit_json(&format!("/ui/panels/{id}"));
                                }
                            }
                            ui.label(RichText::new(name).monospace().color(self.pal.accent));
                        });
                    }
                });
            });
        }

        let Some((id, panel)) = active.and_then(|a| panels.into_iter().find(|(id, _)| *id == a)) else {
            if self.editing {
                child.label(RichText::new(format!("Empty area \"{name}\". Add a panel to it.")).color(self.pal.muted));
            }
            return;
        };
        let kind = panel["type"].as_str().unwrap_or("").to_string();
        if kind == "transport" {
            panels::transport::show(&mut child, self);
            return;
        }
        egui::ScrollArea::both()
            .id_salt(("scroll", &id))
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                egui::Frame::new()
                    .inner_margin(8)
                    .show(ui, |ui| self.panel(ui, &id, &kind, &panel));
            });
    }

    fn panel(&mut self, ui: &mut Ui, id: &str, kind: &str, panel: &Value) {
        let has_source = self.m.project.ui["components"][kind]["source"].is_string();
        match kind {
            _ if has_source => panels::web::show(ui, self, kind, "is a custom panel written as web code"),
            "browser" => panels::browser::show(ui, self),
            "session" => panels::session::show(ui, self, panel),
            "clip" => panels::clip::show(ui, self),
            "arrangement" => panels::arrangement::show(ui, self),
            "mixer" => panels::mixer::show(ui, self),
            "devices" => panels::devices::show(ui, self),
            "graph" => panels::graph::show(ui, self),
            "automation" => panels::automation::show(ui, self),
            "inspector" => panels::inspector::show(ui, self),
            "log" => panels::log::show(ui, self),
            "controls" => panels::controls::show(ui, self, id, panel),
            other => {
                ui.label(format!(
                    "Unknown panel type \"{other}\". Define it at /ui/components/{other}."
                ));
            }
        }
    }

    pub fn edit_json(&mut self, path: &str) {
        if self.editors.iter().any(|e| e.path == path) {
            return;
        }
        match self.link.get(path) {
            Ok(value) => {
                let raw = value.as_str().is_some_and(|s| s.contains('\n'));
                let text = match &value {
                    Value::String(s) if raw => s.clone(),
                    v => serde_json::to_string_pretty(v).unwrap_or_default(),
                };
                self.editors.push(JsonEditor {
                    path: path.into(),
                    text,
                    raw,
                    open: true,
                });
            }
            Err(e) => self.link.toast(e),
        }
    }

    fn editors_ui(&mut self, ctx: &egui::Context) {
        let mut saves = Vec::new();
        for (i, editor) in self.editors.iter_mut().enumerate() {
            let mut open = editor.open;
            egui::Window::new(&editor.path)
                .id(egui::Id::unique(("editor", &editor.path)))
                .open(&mut open)
                .default_size([640.0, 480.0])
                .collapsible(false)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Save").clicked()
                            || ui.input(|inp| inp.modifiers.command && inp.key_pressed(egui::Key::Enter))
                        {
                            saves.push(i);
                        }
                        ui.weak("Ctrl+Enter saves. Writes go through the protocol, so they're undoable.");
                    });
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut editor.text)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(24),
                        );
                    });
                });
            editor.open = open;
        }
        for i in saves {
            let editor = &self.editors[i];
            let value = if editor.raw {
                Ok(Value::String(editor.text.clone()))
            } else {
                serde_json::from_str(&editor.text).map_err(|e| format!("invalid JSON: {e}"))
            };
            match value {
                Ok(v) => {
                    let path = editor.path.clone();
                    if self.link.set(&path, v).is_some() {
                        self.editors[i].open = false;
                    }
                }
                Err(e) => self.link.toast(e),
            }
        }
        self.editors.retain(|e| e.open);
    }

    fn prompt_ui(&mut self, ctx: &egui::Context) {
        let Some(prompt) = &mut self.prompt else { return };
        let mut done = None;
        egui::Window::new(&prompt.title)
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                let r = ui.add(egui::TextEdit::singleline(&mut prompt.text).desired_width(360.0));
                r.request_focus();
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        done = Some(true);
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        done = Some(false);
                    }
                });
            });
        let Some(ok) = done else { return };
        let prompt = self.prompt.take().expect("prompt is open");
        if !ok || prompt.text.trim().is_empty() {
            return;
        }
        let text = prompt.text.trim().to_string();
        match prompt.action {
            PromptAction::Save => {
                if self.link.run(Request::Save { path: text.clone() }).is_some() {
                    self.link.toast(format!("Saved {text}"));
                    self.project_path = Some(text);
                }
            }
            PromptAction::Load => {
                if self.link.run(Request::Load { path: text.clone() }).is_some() {
                    self.project_path = Some(text);
                }
            }
            PromptAction::RenameTrack(i) => {
                self.link.set(&format!("/ui/tracks/{i}/name"), Value::String(text));
            }
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        let pal = self.pal;
        let toasts: Vec<String> = self.link.live_toasts().iter().map(|(t, _)| t.clone()).collect();
        if toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::unique("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, [-12.0, -12.0])
            .show(ctx, |ui| {
                for t in toasts {
                    egui::Frame::new()
                        .fill(pal.panel3)
                        .stroke(Stroke::new(1.0, pal.danger))
                        .corner_radius(4)
                        .inner_margin(8)
                        .show(ui, |ui| {
                            ui.set_max_width(420.0);
                            ui.label(t);
                        });
                }
            });
    }

    /// Opens the browser GUI for this session, for panels the native app doesn't draw yet.
    pub fn open_web(&mut self) {
        match &self.web_url {
            Some(url) => {
                let _ = std::process::Command::new("xdg-open").arg(url).spawn();
            }
            None => self
                .link
                .toast("This app isn't serving the browser GUI (started with --connect or --no-web)."),
        }
    }
}

/// A small coloured pill with a client's name.
pub fn chip(ui: &mut Ui, text: &str, color: Color32) -> egui::Response {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), egui::FontId::proportional(11.0), color);
    let (rect, resp) = ui.allocate_exact_size(galley.size() + vec2(14.0, 4.0), Sense::hover());
    ui.painter()
        .rect_stroke(rect, 9.0, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    ui.painter().galley(rect.min + vec2(7.0, 2.0), galley, color);
    resp
}

pub struct IcarusApp {
    pub studio: Studio,
}

impl eframe::App for IcarusApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.studio.frame(ui);
    }
}
