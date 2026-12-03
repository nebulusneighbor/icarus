use crate::{Graph, Launch, MAX_BLOCK, ParamAddr};
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Messages from the control thread to the audio thread.
pub enum EngineMsg {
    SetParam(ParamAddr, f32),
    /// Replace the running graph. The old one is sent back so it is freed off the audio thread.
    Swap(Box<Graph>),
    /// Start, or stop and rewind.
    SetPlaying(bool),
    /// Set a node's Session launch state (node index in the current graph).
    Launch(usize, Launch),
}

/// Lives on the audio thread. Never allocates, locks or frees.
pub struct RealtimeEngine {
    graph: Box<Graph>,
    rx: rtrb::Consumer<EngineMsg>,
    trash: rtrb::Producer<Box<Graph>>,
    pos: u64,
    /// Samples since play started; launched clips run on this, and it never loops.
    clock: u64,
    playing: bool,
    position: Arc<AtomicU64>,
    clock_out: Arc<AtomicU64>,
}

/// Lives on the control thread; talks to a [`RealtimeEngine`].
pub struct EngineHandle {
    tx: rtrb::Producer<EngineMsg>,
    trash: rtrb::Consumer<Box<Graph>>,
    addrs: BTreeMap<(String, String), ParamAddr>,
    nodes: HashMap<String, usize>,
    position: Arc<AtomicU64>,
    clock: Arc<AtomicU64>,
}

pub fn realtime_pair(graph: Graph) -> (RealtimeEngine, EngineHandle) {
    let (tx, rx) = rtrb::RingBuffer::new(1024);
    let (trash_tx, trash_rx) = rtrb::RingBuffer::new(16);
    let addrs = graph.param_addrs();
    let nodes = graph.node_indices();
    let position = Arc::new(AtomicU64::new(0));
    let clock = Arc::new(AtomicU64::new(0));
    (
        RealtimeEngine {
            graph: Box::new(graph),
            rx,
            trash: trash_tx,
            pos: 0,
            clock: 0,
            playing: false,
            position: position.clone(),
            clock_out: clock.clone(),
        },
        EngineHandle {
            tx,
            trash: trash_rx,
            addrs,
            nodes,
            position,
            clock,
        },
    )
}

impl RealtimeEngine {
    pub fn sample_rate(&self) -> u32 {
        self.graph.sample_rate()
    }

    /// Fills interleaved stereo `out`, looping over the project length.
    pub fn render_interleaved(&mut self, out: &mut [f32]) {
        while let Ok(msg) = self.rx.pop() {
            match msg {
                EngineMsg::SetParam(addr, value) => self.graph.set_param(addr, value),
                EngineMsg::Swap(graph) => {
                    let old = std::mem::replace(&mut self.graph, graph);
                    if let Err(rtrb::PushError::Full(old)) = self.trash.push(old) {
                        // Leaking beats freeing on the audio thread; the trash ring is drained
                        // on every control-side send, so this only happens if that thread stalls.
                        std::mem::forget(old);
                    }
                    self.pos %= self.graph.length();
                }
                EngineMsg::SetPlaying(playing) => {
                    self.playing = playing;
                    if !playing {
                        self.pos = 0;
                        self.clock = 0;
                    }
                }
                EngineMsg::Launch(node, launch) => self.graph.launch(node, launch),
            }
        }
        if !self.playing {
            out.fill(0.0);
            self.position.store(self.pos, Ordering::Relaxed);
            self.clock_out.store(self.clock, Ordering::Relaxed);
            return;
        }

        let mut frames_left = out.len() / 2;
        let mut offset = 0;
        while frames_left > 0 {
            let until_loop = (self.graph.length() - self.pos) as usize;
            let n = frames_left.min(MAX_BLOCK).min(until_loop);
            self.graph.process_at(self.pos, self.clock, n);
            let (l, r) = self.graph.output(n);
            for i in 0..n {
                out[2 * (offset + i)] = l[i];
                out[2 * (offset + i) + 1] = r[i];
            }
            self.pos = (self.pos + n as u64) % self.graph.length();
            self.clock += n as u64;
            offset += n;
            frames_left -= n;
        }
        self.position.store(self.pos, Ordering::Relaxed);
        self.clock_out.store(self.clock, Ordering::Relaxed);
    }
}

impl EngineHandle {
    /// Returns false if the parameter does not exist or the queue is full.
    pub fn set_param(&mut self, node: &str, param: &str, value: f64) -> bool {
        self.drain_trash();
        match self.addrs.get(&(node.to_string(), param.to_string())) {
            Some(&addr) => self.tx.push(EngineMsg::SetParam(addr, value as f32)).is_ok(),
            None => false,
        }
    }

    pub fn swap(&mut self, graph: Graph) -> bool {
        self.drain_trash();
        let addrs = graph.param_addrs();
        let nodes = graph.node_indices();
        let ok = self.tx.push(EngineMsg::Swap(Box::new(graph))).is_ok();
        if ok {
            self.addrs = addrs;
            self.nodes = nodes;
        }
        ok
    }

    pub fn set_playing(&mut self, playing: bool) -> bool {
        self.drain_trash();
        self.tx.push(EngineMsg::SetPlaying(playing)).is_ok()
    }

    /// Sets a node's Session launch state. Returns false if the node isn't in the graph.
    pub fn launch(&mut self, node: &str, launch: Launch) -> bool {
        self.drain_trash();
        match self.nodes.get(node) {
            Some(&i) => self.tx.push(EngineMsg::Launch(i, launch)).is_ok(),
            None => false,
        }
    }

    /// Samples since play started, as of the last audio callback.
    pub fn clock(&self) -> u64 {
        self.clock.load(Ordering::Relaxed)
    }

    /// Playback position in samples, as of the last audio callback.
    pub fn position(&self) -> u64 {
        self.position.load(Ordering::Relaxed)
    }

    fn drain_trash(&mut self) {
        while self.trash.pop().is_ok() {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use icarus_model::{Clip, Connection, Node, Note, Project};

    #[test]
    fn launched_session_clip_plays_and_loops_on_the_clock() {
        let mut p = Project::default();
        p.nodes.insert("osc".into(), Node::new("osc"));
        p.connections.push(Connection {
            from: "osc".into(),
            to: "master".into(),
        });
        // One beat clip (0.5 s at 120 BPM) with a note in its first half.
        p.clips.insert(
            "c".into(),
            Clip {
                node: "osc".into(),
                name: String::new(),
                scene: Some(0),
                start_beats: None,
                length_beats: 1.0,
                notes: vec![Note {
                    start: 0.0,
                    length: 0.5,
                    pitch: 69,
                    velocity: 1.0,
                }],
            },
        );
        let (mut engine, mut handle) = realtime_pair(Graph::compile(&p).unwrap());
        let mut out = vec![0f32; 2 * 4800];
        let peak = |b: &[f32]| b.iter().fold(0f32, |m, x| m.max(x.abs()));

        handle.set_playing(true);
        engine.render_interleaved(&mut out);
        assert!(
            peak(&out) < 1e-4,
            "an instrument with clips is silent until one launches"
        );

        assert!(handle.launch(
            "osc",
            Launch {
                playing: None,
                next: Some((Some(0), 4800)),
            }
        ));
        // 0.1..0.2 s: clip started at 0.1 s, note on for its first 0.25 s.
        engine.render_interleaved(&mut out);
        assert!(peak(&out[960..]) > 0.3, "plays once its launch time arrives");
        // Skip ahead into the second half of the clip (note off), then into the next loop.
        let mut skip = vec![0f32; 2 * 9600];
        engine.render_interleaved(&mut skip); // 0.2..0.4 s
        engine.render_interleaved(&mut out); // 0.4..0.5 s: clip time 0.3..0.4, silent
        assert!(peak(&out[960..]) < 1e-3);
        engine.render_interleaved(&mut skip); // 0.5..0.7 s
        engine.render_interleaved(&mut out); // 0.7..0.8 s: clip looped, 0.1..0.2 into it
        assert!(peak(&out) > 0.3, "the clip loops");
        assert_eq!(handle.clock(), 38_400);
    }
}
