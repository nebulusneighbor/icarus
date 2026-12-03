//! Clip operations shared by the Session, Arrangement and Clip panels. Clips are project data
//! at /clips/<id>; launching is live state at /launched/<node>. Both go through the protocol
//! like everything else, so an agent can do all of this too.

use crate::app::Studio;
use icarus_model::{Clip, Command};
use serde_json::{Value, json};

pub const DEFAULT_BEATS: f64 = 4.0;

pub fn new_id(s: &Studio) -> String {
    (1..)
        .map(|i| format!("clip{i}"))
        .find(|id| !s.m.project.clips.contains_key(id))
        .expect("unbounded")
}

fn create(s: &mut Studio, clip: Clip) -> Option<String> {
    let id = new_id(s);
    let label = format!("add clip {}", clip.name);
    let cmd = Command::SetClip {
        id: id.clone(),
        clip: Some(clip),
    };
    s.link.tx(label, vec![cmd])?;
    s.select_clip(&id);
    Some(id)
}

/// An empty one-bar clip in a Session slot.
pub fn add_session(s: &mut Studio, node: &str, scene: u32) -> Option<String> {
    let name = format!("{} {}", node, scene + 1);
    create(
        s,
        Clip {
            node: node.into(),
            name,
            scene: Some(scene),
            start_beats: None,
            length_beats: DEFAULT_BEATS,
            notes: Vec::new(),
        },
    )
}

/// An empty one-bar clip on the Arrangement timeline.
pub fn add_arrangement(s: &mut Studio, node: &str, start_beats: f64) -> Option<String> {
    create(
        s,
        Clip {
            node: node.into(),
            name: format!("{node} @{}", (start_beats / 4.0).floor() as i64 + 1),
            scene: None,
            start_beats: Some(start_beats.max(0.0)),
            length_beats: DEFAULT_BEATS,
            notes: Vec::new(),
        },
    )
}

/// Live's Ctrl+D: a Session clip goes to the next empty slot down, an Arrangement clip right
/// after itself.
pub fn duplicate(s: &mut Studio, id: &str) -> Option<String> {
    let mut clip = s.m.project.clips.get(id)?.clone();
    if let Some(scene) = clip.scene {
        let free = (scene + 1..scene + 1024).find(|r| s.m.slot(&clip.node, *r).is_none())?;
        clip.scene = Some(free);
    } else if let Some(start) = clip.start_beats {
        clip.start_beats = Some(start + clip.length_beats);
    }
    create(s, clip)
}

pub fn delete(s: &mut Studio, id: &str) {
    let name = s.m.project.clips.get(id).map(|c| c.name.clone()).unwrap_or_default();
    let cmd = Command::SetClip {
        id: id.into(),
        clip: None,
    };
    if s.link.tx(format!("delete clip {name}"), vec![cmd]).is_some() && s.sel.clip.as_deref() == Some(id) {
        s.sel.clip = None;
    }
}

/// Writes one field of a clip, e.g. its notes after an edit.
pub fn set(s: &mut Studio, id: &str, field: &str, value: Value) {
    s.link.set(&format!("/clips/{id}/{field}"), value);
}

pub fn launch(s: &mut Studio, node: &str, scene: Option<u32>) {
    s.link.set(&format!("/launched/{node}"), json!(scene));
}

/// Launches every track's clip in row `scene`, and stops tracks with nothing in that row.
pub fn launch_scene(s: &mut Studio, scene: u32) {
    let mut wanted = serde_json::Map::new();
    for t in s.m.tracks() {
        let Some(node) = s.m.instrument(&t) else { continue };
        let has_clips = s.m.project.clips.values().any(|c| c.node == node && c.scene.is_some());
        if !has_clips {
            continue;
        }
        let here = s.m.slot(&node, scene).is_some();
        wanted.insert(node, if here { json!(scene) } else { Value::Null });
    }
    if !wanted.is_empty() {
        s.link.set("/launched", Value::Object(wanted));
    }
}

pub fn stop_all(s: &mut Studio) {
    s.link.set("/launched", Value::Null);
}
