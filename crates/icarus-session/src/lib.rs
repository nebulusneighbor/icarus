//! A live project and everything clients can do to it.
//!
//! Every client (GUI, agent, OSC surface, VR rig) calls [`Session::handle`] with its own name
//! and a [`Request`]. There is no private API: whatever one client can do, any client can.
//! Every change is broadcast as an [`Event`] to the feeds subscribed to the paths it touched.

mod apply;
mod events;
mod paths;

use icarus_analysis::analyze;
use icarus_engine::{Graph, Launch, devices};
use icarus_model::{Command, Gesture, OUTPUT_NODE, Project, Request};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub use apply::apply_command;
pub use events::{Change, Event, FeedId};

const HISTORY_LIMIT: usize = 200;

#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("{0}")]
    Invalid(String),
    #[error(transparent)]
    Compile(#[from] icarus_engine::CompileError),
    #[error(transparent)]
    Render(#[from] icarus_render::RenderError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Wav(#[from] hound::Error),
}

pub type Result<T> = std::result::Result<T, SessionError>;

pub(crate) fn invalid<T>(msg: impl Into<String>) -> Result<T> {
    Err(SessionError::Invalid(msg.into()))
}

/// Receives changes so a running engine can follow the project.
pub trait EngineSink: Send {
    /// Only a base parameter value changed; cheap and glitch-free.
    fn param_changed(&mut self, node: &str, param: &str, value: f64);
    /// Anything else changed; the sink should recompile.
    fn project_changed(&mut self, project: &Project);
    /// Start or stop playback. Stopping rewinds to the start.
    fn set_playing(&mut self, _playing: bool) {}
    /// Current playback position in samples.
    fn position(&self) -> Option<u64> {
        None
    }
    /// Set what a node's Session slots are doing.
    fn launch(&mut self, _node: &str, _launch: Launch) {}
    /// Samples since play started (the clock launched clips run on).
    fn clock(&self) -> Option<u64> {
        None
    }
}

/// One undoable step: the project as it was before the change, and who made the change.
#[derive(Clone)]
struct Step {
    client: String,
    label: String,
    before: Project,
}

struct Touch {
    client: String,
    record: bool,
}

#[derive(Default)]
pub struct Session {
    project: Project,
    undo: Vec<Step>,
    redo: Vec<Step>,
    touches: BTreeMap<(String, String), Touch>,
    sink: Option<Box<dyn EngineSink>>,
    feeds: events::Feeds,
    playing: bool,
    /// Session clips playing or queued, by instrument node. Live state, like the transport:
    /// not part of the project and not undoable.
    launches: BTreeMap<String, Launch>,
}

impl Session {
    pub fn new(project: Project) -> Result<Self> {
        Graph::compile(&project)?;
        Ok(Self {
            project,
            ..Self::default()
        })
    }

    pub fn project(&self) -> &Project {
        &self.project
    }

    pub fn set_sink(&mut self, sink: Box<dyn EngineSink>) {
        self.sink = Some(sink);
    }

    /// Opens an event feed. Subscribe it with [`Session::handle_with_feed`]; drop the receiver
    /// or call [`Session::close_feed`] when the client goes away.
    pub fn open_feed(&mut self) -> (FeedId, std::sync::mpsc::Receiver<Event>) {
        self.feeds.open()
    }

    pub fn close_feed(&mut self, feed: FeedId) {
        self.feeds.close(feed);
    }

    /// Handles one request from `client`, returning a JSON result.
    pub fn handle(&mut self, client: &str, request: Request) -> Result<Value> {
        self.handle_with_feed(client, None, request)
    }

    /// Like [`Session::handle`], for clients that own a feed and may subscribe it.
    pub fn handle_with_feed(&mut self, client: &str, feed: Option<FeedId>, request: Request) -> Result<Value> {
        match request {
            Request::Transaction { label, commands } => self.transaction(client, label, commands),
            Request::Gesture { gesture } => self.gesture(client, gesture),
            Request::Undo => self.undo(),
            Request::Redo => self.redo(),
            Request::History => Ok(json!({
                "undo": self.undo.iter().rev().map(|s| json!({"client": s.client, "label": s.label})).collect::<Vec<_>>(),
                "redo": self.redo.iter().rev().map(|s| json!({"client": s.client, "label": s.label})).collect::<Vec<_>>(),
            })),
            Request::Snapshot => Ok(serde_json::to_value(&self.project)?),
            Request::Get { path } if events::normalize(&path).starts_with("/launched") => {
                let all = self.launched_value();
                match events::normalize(&path).strip_prefix("/launched/") {
                    None => Ok(all),
                    Some(node) => Ok(all
                        .get(node)
                        .cloned()
                        .unwrap_or(json!({"playing": null, "next": null, "stopping": false}))),
                }
            }
            Request::Set { path, value } if events::normalize(&path).starts_with("/launched") => {
                let path = events::normalize(&path);
                let wanted: BTreeMap<String, Option<u32>> = match path.strip_prefix("/launched/") {
                    Some(node) => BTreeMap::from([(node.to_string(), scene_arg(&value)?)]),
                    // `/launched` takes {node: scene | null} to launch a whole scene on one bar,
                    // or null to stop everything.
                    None if value.is_null() => self.launches.keys().map(|n| (n.clone(), None)).collect(),
                    None => value
                        .as_object()
                        .ok_or_else(|| SessionError::Invalid("/launched takes {node: scene or null}".into()))?
                        .iter()
                        .map(|(n, v)| Ok((n.clone(), scene_arg(v)?)))
                        .collect::<Result<_>>()?,
                };
                self.launch(client, wanted)
            }
            Request::Get { path } if events::normalize(&path).starts_with("/touches") => Ok(self.touches_value()),
            Request::Get { path } if events::normalize(&path).starts_with("/transport") => {
                let transport = self.transport_value();
                match events::normalize(&path).strip_prefix("/transport/") {
                    None => Ok(transport),
                    Some(field) => transport
                        .get(field)
                        .cloned()
                        .ok_or_else(|| SessionError::Invalid(format!("no path `{path}`"))),
                }
            }
            Request::Set { path, value } if events::normalize(&path) == "/transport/playing" => {
                let Some(playing) = value.as_bool() else {
                    return invalid("/transport/playing must be true or false");
                };
                self.set_playing(client, playing)
            }
            Request::Get { path } => paths::get(&self.project, &path),
            Request::Set { path, value } => {
                let commands = paths::set_commands(&self.project, &path, value)?;
                self.transaction(client, Some(format!("set {path}")), commands)
            }
            Request::Subscribe { paths } => {
                let Some(feed) = feed else {
                    return invalid(
                        "this connection cannot receive events; use the socket, WebSocket, OSC or MCP adapter",
                    );
                };
                let paths = self
                    .feeds
                    .subscribe(feed, &paths)
                    .ok_or_else(|| SessionError::Invalid("feed is closed".into()))?;
                Ok(json!({ "feed": feed, "subscribed": paths }))
            }
            Request::Unsubscribe { paths } => {
                let Some(feed) = feed else {
                    return invalid("this connection has no event feed");
                };
                let paths = self
                    .feeds
                    .unsubscribe(feed, &paths)
                    .ok_or_else(|| SessionError::Invalid("feed is closed".into()))?;
                Ok(json!({ "feed": feed, "subscribed": paths }))
            }
            Request::List { path } if events::normalize(&path) == "/launched" => Ok(json!(
                self.launches
                    .keys()
                    .map(|n| format!("/launched/{n}"))
                    .collect::<Vec<_>>()
            )),
            Request::List { path } if events::normalize(&path) == "/transport" => Ok(json!([
                "/transport/playing",
                "/transport/live",
                "/transport/position_s"
            ])),
            Request::List { path } => paths::list(&self.project, &path),
            Request::ListDevices => Ok(serde_json::to_value(devices::DEVICES)?),
            Request::Describe { node } => paths::describe_node(&self.project, &node),
            Request::Render { spec, wav_path } => self.render(&spec, wav_path),
            Request::Probe { spec } => Ok(serde_json::to_value(icarus_render::probe(&self.project, &spec)?)?),
            Request::Save { path } => {
                std::fs::write(&path, serde_json::to_string_pretty(&self.project)?)?;
                Ok(json!({ "saved": path }))
            }
            Request::Load { path } => {
                let loaded: Project = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
                Graph::compile(&loaded)?;
                self.commit(client, format!("load {path}"), loaded, false);
                Ok(json!({ "loaded": path }))
            }
        }
    }

    /// Applies all commands or none, as one undo step.
    fn transaction(&mut self, client: &str, label: Option<String>, commands: Vec<Command>) -> Result<Value> {
        if commands.is_empty() {
            return invalid("transaction has no commands");
        }
        let mut next = self.project.clone();
        for (i, cmd) in commands.iter().enumerate() {
            apply_command(&mut next, cmd).map_err(|e| SessionError::Invalid(format!("command {i} ({cmd:?}): {e}")))?;
        }
        Graph::compile(&next)?;
        let label = label.unwrap_or_else(|| format!("{} command(s)", commands.len()));
        // A change to nothing is not a step: it would make undo appear to do nothing.
        if next == self.project {
            return Ok(json!({ "ok": true, "label": label, "commands": commands.len(), "unchanged": true }));
        }
        let params_only = commands.iter().all(|c| matches!(c, Command::SetParam { .. }));
        self.commit(client, label.clone(), next, params_only);
        Ok(json!({ "ok": true, "label": label, "commands": commands.len() }))
    }

    fn commit(&mut self, client: &str, label: String, next: Project, params_only: bool) {
        let before = std::mem::replace(&mut self.project, next);
        self.feeds.emit(client, &label, events::diff(&before, &self.project));
        self.push_undo(Step {
            client: client.to_string(),
            label,
            before,
        });
        self.redo.clear();
        self.notify(params_only);
    }

    fn push_undo(&mut self, step: Step) {
        self.undo.push(step);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
    }

    /// Tells the sink about the latest change: just the changed base values when `params_only`,
    /// a full recompile otherwise.
    fn notify(&mut self, params_only: bool) {
        let Some(sink) = &mut self.sink else { return };
        let Some(step) = self.undo.last() else { return };
        if params_only {
            for (id, node) in &self.project.nodes {
                for (param, value) in &node.params {
                    if step.before.nodes.get(id).and_then(|n| n.params.get(param)) != Some(value) {
                        sink.param_changed(id, param, *value);
                    }
                }
            }
        } else {
            sink.project_changed(&self.project);
        }
    }

    fn undo(&mut self) -> Result<Value> {
        let Some(step) = self.undo.pop() else {
            return invalid("nothing to undo");
        };
        let Step { client, label, before } = step;
        let after = std::mem::replace(&mut self.project, before);
        let mut changes = events::diff(&after, &self.project);
        changes.extend(
            std::mem::take(&mut self.touches)
                .into_keys()
                .map(|(n, p)| touch_change(&n, &p, None)),
        );
        self.feeds.emit(&client, &format!("undo {label}"), changes);
        self.redo.push(Step {
            client: client.clone(),
            label: label.clone(),
            before: after,
        });
        if let Some(sink) = &mut self.sink {
            sink.project_changed(&self.project);
        }
        Ok(json!({ "undone": label, "by": client }))
    }

    fn redo(&mut self) -> Result<Value> {
        let Some(step) = self.redo.pop() else {
            return invalid("nothing to redo");
        };
        let Step { client, label, before } = step;
        let before = std::mem::replace(&mut self.project, before);
        self.feeds
            .emit(&client, &format!("redo {label}"), events::diff(&before, &self.project));
        self.push_undo(Step {
            client: client.clone(),
            label: label.clone(),
            before,
        });
        if let Some(sink) = &mut self.sink {
            sink.project_changed(&self.project);
        }
        Ok(json!({ "redone": label, "by": client }))
    }

    fn gesture(&mut self, client: &str, gesture: Gesture) -> Result<Value> {
        match gesture {
            Gesture::Begin { node, param, record } => {
                paths::param_spec(&self.project, &node, &param)?;
                let key = (node.clone(), param.clone());
                if let Some(t) = self.touches.get(&key) {
                    return invalid(format!("{node}.{param} is already being touched by {}", t.client));
                }
                self.push_undo(Step {
                    client: client.to_string(),
                    label: format!("gesture {node}.{param}"),
                    before: self.project.clone(),
                });
                self.redo.clear();
                self.touches.insert(
                    key,
                    Touch {
                        client: client.to_string(),
                        record,
                    },
                );
                let label = format!("touch {node}.{param}");
                self.feeds
                    .emit(client, &label, vec![touch_change(&node, &param, Some(client))]);
                Ok(json!({ "touching": format!("{node}.{param}"), "record": record }))
            }
            Gesture::Move {
                node,
                param,
                value,
                normalized,
                at_s,
            } => {
                let record = match self.touches.get(&(node.clone(), param.clone())) {
                    Some(t) if t.client == client => t.record,
                    Some(t) => return invalid(format!("{node}.{param} is held by {}", t.client)),
                    None => return invalid(format!("begin a gesture on {node}.{param} before moving it")),
                };
                let spec = paths::param_spec(&self.project, &node, &param)?;
                let value = match (value, normalized) {
                    (Some(v), _) => spec.clamp(v),
                    (None, Some(n)) => spec.from_normalized(n),
                    (None, None) => return invalid("a move needs `value` or `normalized`"),
                };
                let n = self.project.nodes.get_mut(&node).expect("validated by param_spec");
                n.params.insert(param.clone(), value);
                if record {
                    let Some(at_s) = at_s else {
                        return invalid("a recording gesture needs `at_s` on every move");
                    };
                    let lane = n.automation.entry(param.clone()).or_default();
                    lane.retain(|p| (p.time_s - at_s).abs() > 1e-9);
                    lane.push(icarus_model::AutoPoint { time_s: at_s, value });
                    lane.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
                }
                if let Some(sink) = &mut self.sink {
                    sink.param_changed(&node, &param, value);
                }
                let mut changes = vec![events::param_change(&self.project, &node, &param).expect("validated")];
                if record {
                    changes.push(Change {
                        path: format!("/nodes/{node}/automation/{param}"),
                        value: json!(self.project.nodes[&node].automation[&param]),
                        normalized: None,
                    });
                }
                self.feeds.emit(client, &format!("move {node}.{param}"), changes);
                Ok(json!({ "value": value }))
            }
            Gesture::End { node, param } => {
                let key = (node.clone(), param.clone());
                match self.touches.get(&key) {
                    Some(t) if t.client == client => {}
                    Some(t) => return invalid(format!("{node}.{param} is held by {}", t.client)),
                    None => return invalid(format!("{node}.{param} is not being touched")),
                }
                let touch = self.touches.remove(&key).expect("checked above");
                self.feeds.emit(
                    client,
                    &format!("release {node}.{param}"),
                    vec![touch_change(&node, &param, None)],
                );
                if touch.record
                    && let Some(sink) = &mut self.sink
                {
                    sink.project_changed(&self.project);
                }
                Ok(json!({ "released": format!("{node}.{param}") }))
            }
        }
    }

    fn clock(&self) -> u64 {
        self.sink.as_ref().and_then(|s| s.clock()).unwrap_or(0)
    }

    /// Every node's launch state, resolved at the current clock.
    fn launched_value(&self) -> Value {
        let clock = self.clock();
        let mut out = serde_json::Map::new();
        for (node, launch) in &self.launches {
            let mut l = *launch;
            if self.playing {
                l.resolve(clock);
            }
            out.insert(node.clone(), launch_json(&l));
        }
        Value::Object(out)
    }

    /// Launches (or, for `None`, stops) Session clips. Changes wait for the next bar, as Live's
    /// default launch quantization does. Launching while stopped starts the transport.
    fn launch(&mut self, client: &str, wanted: BTreeMap<String, Option<u32>>) -> Result<Value> {
        for (node, scene) in &wanted {
            if let Some(scene) = scene
                && !self
                    .project
                    .clips
                    .values()
                    .any(|c| &c.node == node && c.scene == Some(*scene))
            {
                return invalid(format!("`{node}` has no clip in scene {scene}"));
            }
        }
        let clock = self.clock();
        let bar = ((4.0 * 60.0 / self.project.tempo_bpm.max(1.0)) * f64::from(self.project.sample_rate))
            .round()
            .max(1.0) as u64;
        let at = if self.playing { clock.div_ceil(bar) * bar } else { 0 };
        let mut changes = Vec::new();
        let mut any_start = false;
        for (node, scene) in wanted {
            let mut l = self.launches.get(&node).copied().unwrap_or_default();
            if self.playing {
                l.resolve(clock);
                l.next = match (scene, l.playing) {
                    // Stopping what isn't playing just drops a queued launch.
                    (None, None) => None,
                    (s, _) => Some((s, at)),
                };
            } else {
                l = Launch {
                    playing: None,
                    next: scene.map(|s| (Some(s), 0)),
                };
            }
            any_start |= scene.is_some();
            if let Some(sink) = &mut self.sink {
                sink.launch(&node, l);
            }
            changes.push(Change {
                path: format!("/launched/{node}"),
                value: launch_json(&l),
                normalized: None,
            });
            if l.is_idle() {
                self.launches.remove(&node);
            } else {
                self.launches.insert(node, l);
            }
        }
        self.feeds.emit(client, "launch", changes);
        if any_start && !self.playing {
            self.set_playing(client, true)?;
        }
        Ok(json!({ "at_clock": at, "launched": self.launched_value() }))
    }

    fn set_playing(&mut self, client: &str, playing: bool) -> Result<Value> {
        self.playing = playing;
        if let Some(sink) = &mut self.sink {
            sink.set_playing(playing);
        }
        if !playing && !self.launches.is_empty() {
            // Stopping the transport stops every Session clip, as in Live.
            let stopped: Vec<Change> = std::mem::take(&mut self.launches)
                .into_keys()
                .map(|node| {
                    if let Some(sink) = &mut self.sink {
                        sink.launch(&node, Launch::default());
                    }
                    Change {
                        path: format!("/launched/{node}"),
                        value: Value::Null,
                        normalized: None,
                    }
                })
                .collect();
            self.feeds.emit(client, "stop clips", stopped);
        }
        let label = if playing { "play" } else { "stop" };
        self.feeds.emit(
            client,
            label,
            vec![Change {
                path: "/transport/playing".into(),
                value: json!(playing),
                normalized: None,
            }],
        );
        Ok(json!({ "playing": playing }))
    }

    fn transport_value(&self) -> Value {
        let position = self.sink.as_ref().and_then(|s| s.position()).unwrap_or(0);
        json!({
            "playing": self.playing,
            "live": self.sink.is_some(),
            "position_s": position as f64 / f64::from(self.project.sample_rate),
        })
    }

    fn touches_value(&self) -> Value {
        Value::Object(
            self.touches
                .iter()
                .map(|((node, param), t)| (format!("{node}/{param}"), json!(t.client)))
                .collect(),
        )
    }

    fn render(&self, spec: &icarus_model::RenderSpec, wav_path: Option<String>) -> Result<Value> {
        let out = icarus_render::render(&self.project, spec)?;
        if let Some(path) = &wav_path {
            let mut wav = hound::WavWriter::create(
                path,
                hound::WavSpec {
                    channels: 2,
                    sample_rate: out.sample_rate,
                    bits_per_sample: 32,
                    sample_format: hound::SampleFormat::Float,
                },
            )?;
            for (l, r) in out.master.l.iter().zip(&out.master.r) {
                wav.write_sample(*l)?;
                wav.write_sample(*r)?;
            }
            wav.finalize()?;
        }
        let taps: BTreeMap<&String, _> = out
            .taps
            .iter()
            .map(|(id, s)| (id, analyze(&s.l, &s.r, out.sample_rate)))
            .collect();
        Ok(json!({
            OUTPUT_NODE: analyze(&out.master.l, &out.master.r, out.sample_rate),
            "taps": taps,
            "wav_path": wav_path,
        }))
    }
}

fn launch_json(l: &Launch) -> Value {
    json!({
        "playing": l.playing.map(|(s, _)| s),
        "next": l.next.and_then(|(s, _)| s),
        "stopping": matches!(l.next, Some((None, _))),
    })
}

fn scene_arg(v: &Value) -> Result<Option<u32>> {
    match v {
        Value::Null => Ok(None),
        v => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| SessionError::Invalid("a launch takes a scene number, or null to stop".into())),
    }
}

/// Presence: who is holding a control, or `None` when it is released.
fn touch_change(node: &str, param: &str, client: Option<&str>) -> Change {
    Change {
        path: format!("/touches/{node}/{param}"),
        value: json!(client),
        normalized: None,
    }
}

#[cfg(test)]
mod tests;
