use icarus_engine::devices;
use icarus_model::{Clip, Command, Connection, Node, OUTPUT_NODE, Project};

/// Applies one command to `project`. Routing cycles are caught later, when the whole
/// transaction is compiled.
pub fn apply_command(project: &mut Project, cmd: &Command) -> Result<(), String> {
    match cmd {
        Command::AddNode { id, kind, params } => {
            if id.is_empty() || id.contains('/') {
                return Err(format!("invalid node id `{id}`"));
            }
            if project.nodes.contains_key(id) {
                return Err(format!("node `{id}` already exists"));
            }
            let info = devices::info(kind).ok_or_else(|| format!("unknown device kind `{kind}`"))?;
            let mut node = Node::new(kind);
            for (param, value) in params {
                let spec = info
                    .params
                    .iter()
                    .find(|p| p.id == param)
                    .ok_or_else(|| format!("{kind} has no parameter `{param}`"))?;
                node.params.insert(param.clone(), spec.clamp(*value));
            }
            project.nodes.insert(id.clone(), node);
        }
        Command::RemoveNode { id } => {
            if id == OUTPUT_NODE {
                return Err(format!("`{OUTPUT_NODE}` cannot be removed"));
            }
            project.nodes.remove(id).ok_or_else(|| format!("no node `{id}`"))?;
            project.connections.retain(|c| &c.from != id && &c.to != id);
            // Clips belong to the instrument they play.
            project.clips.retain(|_, c| &c.node != id);
        }
        Command::Connect { from, to } => {
            for id in [from, to] {
                if !project.nodes.contains_key(id) {
                    return Err(format!("no node `{id}`"));
                }
            }
            if from == to {
                return Err("a node cannot feed itself".into());
            }
            let conn = Connection {
                from: from.clone(),
                to: to.clone(),
            };
            if project.connections.contains(&conn) {
                return Err(format!("{from} -> {to} already connected"));
            }
            project.connections.push(conn);
        }
        Command::Disconnect { from, to } => {
            let before = project.connections.len();
            project.connections.retain(|c| !(&c.from == from && &c.to == to));
            if project.connections.len() == before {
                return Err(format!("{from} -> {to} is not connected"));
            }
        }
        Command::SetParam { node, param, value } => {
            let spec = spec_for(project, node, param)?;
            let value = spec.clamp(*value);
            project
                .nodes
                .get_mut(node)
                .expect("checked")
                .params
                .insert(param.clone(), value);
        }
        Command::SetAutomation { node, param, points } => {
            let spec = spec_for(project, node, param)?;
            let mut points: Vec<_> = points
                .iter()
                .map(|p| icarus_model::AutoPoint {
                    time_s: p.time_s.max(0.0),
                    value: spec.clamp(p.value),
                })
                .collect();
            points.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
            project
                .nodes
                .get_mut(node)
                .expect("checked")
                .automation
                .insert(param.clone(), points);
        }
        Command::ClearAutomation { node, param } => {
            spec_for(project, node, param)?;
            project.nodes.get_mut(node).expect("checked").automation.remove(param);
        }
        Command::SetLength { length_s } => {
            if !(*length_s > 0.0 && *length_s <= 3_600.0) {
                return Err("length must be between 0 and 3600 seconds".into());
            }
            project.length_s = *length_s;
        }
        Command::SetTempo { bpm } => {
            if !(20.0..=999.0).contains(bpm) {
                return Err("tempo must be between 20 and 999 bpm".into());
            }
            project.tempo_bpm = *bpm;
        }
        Command::SetSeed { seed } => project.seed = *seed,
        Command::SetClip { id, clip: None } => {
            project.clips.remove(id).ok_or_else(|| format!("no clip `{id}`"))?;
        }
        Command::SetClip { id, clip: Some(clip) } => {
            let clip = check_clip(project, id, clip)?;
            project.clips.insert(id.clone(), clip);
        }
        Command::SetUi { path, value } => set_pointer(&mut project.ui, path, value.clone())?,
    }
    Ok(())
}

/// Writes `value` at a `/`-separated path inside a JSON document, creating objects on the way.
/// Arrays are indexed by number, and an index equal to the length appends. `null` removes.
pub fn set_pointer(root: &mut serde_json::Value, path: &str, value: serde_json::Value) -> Result<(), String> {
    use serde_json::Value;
    let segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let Some((last, parents)) = segs.split_last() else {
        if !value.is_object() {
            return Err("/ui must stay an object".into());
        }
        *root = value;
        return Ok(());
    };
    let mut cur = root;
    for seg in parents {
        cur = match cur {
            Value::Object(map) => map
                .entry(seg.to_string())
                .or_insert_with(|| Value::Object(Default::default())),
            Value::Array(items) => {
                let i: usize = seg.parse().map_err(|_| format!("`{seg}` is not an array index"))?;
                items.get_mut(i).ok_or_else(|| format!("index {i} is out of range"))?
            }
            _ => return Err(format!("cannot descend into `{seg}`: not an object or array")),
        };
    }
    match cur {
        Value::Object(map) if value.is_null() => {
            map.remove(*last);
        }
        Value::Object(map) => {
            map.insert(last.to_string(), value);
        }
        Value::Array(items) => {
            let i: usize = last.parse().map_err(|_| format!("`{last}` is not an array index"))?;
            match (i.cmp(&items.len()), value.is_null()) {
                (std::cmp::Ordering::Less, true) => {
                    items.remove(i);
                }
                (std::cmp::Ordering::Less, false) => items[i] = value,
                (std::cmp::Ordering::Equal, false) => items.push(value),
                _ => return Err(format!("index {i} is out of range")),
            }
        }
        _ => return Err(format!("cannot set `{last}`: parent is not an object or array")),
    }
    Ok(())
}

/// Validates a clip and returns it tidied: notes sorted, velocities clamped.
fn check_clip(project: &Project, id: &str, clip: &Clip) -> Result<Clip, String> {
    if id.is_empty() || id.contains('/') {
        return Err(format!("invalid clip id `{id}`"));
    }
    let node = project
        .nodes
        .get(&clip.node)
        .ok_or_else(|| format!("no node `{}`", clip.node))?;
    if !devices::info(&node.kind).is_some_and(|d| d.notes) {
        return Err(format!(
            "`{}` ({}) doesn't take notes; clips play instruments such as osc",
            clip.node, node.kind
        ));
    }
    match (clip.scene, clip.start_beats) {
        (Some(scene), None) => {
            if scene >= 1024 {
                return Err("scene must be below 1024".into());
            }
            if let Some((other, _)) = project
                .clips
                .iter()
                .find(|(other, c)| *other != id && c.node == clip.node && c.scene == Some(scene))
            {
                return Err(format!("slot {scene} of `{}` already holds clip `{other}`", clip.node));
            }
        }
        (None, Some(start)) if (0.0..=100_000.0).contains(&start) => {}
        (None, Some(_)) => return Err("start_beats must be between 0 and 100000".into()),
        _ => return Err("a clip needs exactly one of `scene` (Session) or `start_beats` (Arrangement)".into()),
    }
    if !(clip.length_beats > 0.0 && clip.length_beats <= 4096.0) {
        return Err("length_beats must be between 0 and 4096".into());
    }
    let mut out = clip.clone();
    for n in &mut out.notes {
        if !(n.start >= 0.0 && n.length > 0.0 && n.start.is_finite() && n.length.is_finite()) {
            return Err("every note needs start >= 0 and length > 0".into());
        }
        if n.pitch > 127 {
            return Err("pitch must be a MIDI note number, 0..127".into());
        }
        n.velocity = n.velocity.clamp(0.0, 1.0);
    }
    out.notes
        .sort_by(|a, b| a.start.total_cmp(&b.start).then(a.pitch.cmp(&b.pitch)));
    Ok(out)
}

fn spec_for(project: &Project, node: &str, param: &str) -> Result<&'static icarus_engine::ParamSpec, String> {
    let n = project.nodes.get(node).ok_or_else(|| format!("no node `{node}`"))?;
    devices::info(&n.kind)
        .and_then(|d| d.params.iter().find(|p| p.id == param))
        .ok_or_else(|| format!("{} has no parameter `{param}`", n.kind))
}
