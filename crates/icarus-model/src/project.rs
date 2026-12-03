use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type NodeId = String;

/// The node every signal ends up in. It always exists and cannot be removed.
pub const OUTPUT_NODE: &str = "master";

/// The whole project as plain data. Rendering a given `Project` always produces the same audio.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub sample_rate: u32,
    /// Project-wide seed. Every random source derives from it, so renders are reproducible.
    pub seed: u64,
    pub tempo_bpm: f64,
    /// Length of the loop the live engine plays, in seconds.
    pub length_s: f64,
    pub nodes: BTreeMap<NodeId, Node>,
    pub connections: Vec<Connection>,
    /// Note clips, by id. Each plays one instrument node, from a Session slot or from a place
    /// on the Arrangement timeline.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub clips: BTreeMap<String, Clip>,
    /// The GUI's own document: layout, panels, tracks, theme, key bindings and custom panel
    /// code. The engine ignores it, and any client may rewrite any part of it.
    #[serde(default = "default_ui")]
    pub ui: serde_json::Value,
}

/// The stock interface. Custom panel sources live next to it and are spliced in by name.
pub fn default_ui() -> serde_json::Value {
    let mut ui: serde_json::Value =
        serde_json::from_str(include_str!("../ui/default.json")).expect("default.json is valid JSON");
    ui["components"]["xy-pad"]["source"] = include_str!("../ui/xy-pad.js").into();
    ui
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Node {
    /// Device kind, e.g. `"osc"` or `"filter"`.
    pub kind: String,
    /// Base parameter values in plain units (Hz, dB, ...). Missing params use the device default.
    #[serde(default)]
    pub params: BTreeMap<String, f64>,
    /// Automation lanes; a lane overrides the base value of its parameter.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub automation: BTreeMap<String, Vec<AutoPoint>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct AutoPoint {
    pub time_s: f64,
    pub value: f64,
}

/// A clip of notes for one instrument node, like a MIDI clip in Live.
///
/// A clip lives in exactly one place: a Session slot (`scene`, the slot row) or the Arrangement
/// timeline (`start_beats`). Session clips loop while launched; Arrangement clips play once, at
/// their place, every time the loop passes them, and are part of every offline render.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Clip {
    /// The instrument node the notes play (a device that takes notes, e.g. `osc`).
    pub node: NodeId,
    #[serde(default)]
    pub name: String,
    /// Session slot row (0-based) for a Session clip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene: Option<u32>,
    /// Where an Arrangement clip starts, in beats from the start of the project.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_beats: Option<f64>,
    /// Length in beats. A Session clip loops over it; notes past it are not played.
    pub length_beats: f64,
    #[serde(default)]
    pub notes: Vec<Note>,
}

/// One note in a clip. Times are in beats from the start of the clip.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub start: f64,
    pub length: f64,
    /// MIDI note number: 60 is middle C, 69 is A 440 Hz.
    pub pitch: u8,
    /// 0..1.
    #[serde(default = "full_velocity")]
    pub velocity: f64,
}

fn full_velocity() -> f64 {
    1.0
}

/// Frequency in Hz of a MIDI note number, in equal temperament with A4 = 440 Hz.
pub fn note_hz(pitch: f64) -> f64 {
    440.0 * 2f64.powf((pitch - 69.0) / 12.0)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub from: NodeId,
    pub to: NodeId,
}

impl Default for Project {
    fn default() -> Self {
        let mut nodes = BTreeMap::new();
        nodes.insert(OUTPUT_NODE.to_string(), Node::new("output"));
        Self {
            sample_rate: 48_000,
            seed: 0,
            tempo_bpm: 120.0,
            length_s: 8.0,
            nodes,
            connections: Vec::new(),
            clips: BTreeMap::new(),
            ui: default_ui(),
        }
    }
}

impl Node {
    pub fn new(kind: &str) -> Self {
        Self {
            kind: kind.to_string(),
            params: BTreeMap::new(),
            automation: BTreeMap::new(),
        }
    }
}
