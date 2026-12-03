//! The sequencer: turns clips into a pitch and a gate for each instrument node, per frame.
//!
//! Arrangement clips are a pure function of the absolute sample position, like automation, so
//! they render identically offline and live. Session clips are launched live: each node has a
//! [`Launch`] state on the transport clock (samples since play started), and a launched clip
//! loops from the bar it started on. While a node's Session clip plays, its Arrangement clips
//! are ignored, as in Live. Each node is one monophonic voice; the latest note wins.

use icarus_model::{Clip, Project, note_hz};

/// Silence forced between back-to-back notes so each one is heard as a new attack.
const RETRIGGER_S: f64 = 0.005;
/// Gate smoothing time: short enough to feel immediate, long enough not to click.
const GATE_S: f32 = 0.003;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct NoteRt {
    pub start: u64,
    pub end: u64,
    pub hz: f32,
    pub velocity: f32,
}

/// The note sounding at `t` in `notes` (sorted by start): the latest one started, if not over.
fn at(notes: &[NoteRt], t: u64) -> Option<&NoteRt> {
    let i = notes.partition_point(|n| n.start <= t);
    let n = notes.get(i.checked_sub(1)?)?;
    (t < n.end).then_some(n)
}

/// Sorts notes and shortens any that run into the next, so repeated notes retrigger.
fn finish(mut notes: Vec<NoteRt>, sr: f64) -> Vec<NoteRt> {
    notes.retain(|n| n.end > n.start);
    notes.sort_by_key(|n| n.start);
    let gap = (RETRIGGER_S * sr) as u64;
    for i in 1..notes.len() {
        let next = notes[i].start;
        let prev = &mut notes[i - 1];
        if prev.end + gap > next {
            prev.end = next.saturating_sub(gap).max(prev.start + 1).min(prev.end);
        }
    }
    notes
}

/// A clip's notes in samples from the clip's start, cut at its length.
fn clip_notes(clip: &Clip, offset: u64, samples_per_beat: f64) -> Vec<NoteRt> {
    let len = (clip.length_beats * samples_per_beat).round() as u64;
    clip.notes
        .iter()
        .filter(|n| n.start >= 0.0 && n.start < clip.length_beats && n.length > 0.0)
        .map(|n| {
            let start = (n.start * samples_per_beat).round() as u64;
            let end = (((n.start + n.length) * samples_per_beat).round() as u64).min(len);
            NoteRt {
                start: offset + start,
                end: offset + end,
                hz: note_hz(f64::from(n.pitch)) as f32,
                velocity: n.velocity.clamp(0.0, 1.0) as f32,
            }
        })
        .collect()
}

pub(crate) struct SlotClip {
    pub len: u64,
    pub notes: Vec<NoteRt>,
}

/// What a node's Session slots are doing, on the transport clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Launch {
    /// The scene playing and the clock sample it started on.
    pub playing: Option<(u32, u64)>,
    /// A change waiting for its bar: a scene to start (or `None` to stop) and when.
    pub next: Option<(Option<u32>, u64)>,
}

impl Launch {
    /// Applies `next` once the clock reaches it.
    pub fn resolve(&mut self, clock: u64) {
        if let Some((scene, when)) = self.next
            && clock >= when
        {
            self.playing = scene.map(|s| (s, when));
            self.next = None;
        }
    }

    pub fn is_idle(&self) -> bool {
        self.playing.is_none() && self.next.is_none()
    }
}

pub(crate) struct SeqRt {
    arrangement: Vec<NoteRt>,
    /// Session clips by scene.
    slots: Vec<Option<SlotClip>>,
    pub launch: Launch,
    gate: f32,
    hz: f32,
    pub gate_buf: Vec<f32>,
    pub pitch_buf: Vec<f32>,
}

impl SeqRt {
    /// The sequencer for `node`, or `None` when no clip plays it.
    pub fn compile(project: &Project, node: &str, max_block: usize) -> Option<Self> {
        let clips: Vec<&Clip> = project.clips.values().filter(|c| c.node == node).collect();
        if clips.is_empty() {
            return None;
        }
        let sr = f64::from(project.sample_rate);
        let spb = sr * 60.0 / project.tempo_bpm.max(1.0);
        let mut arrangement = Vec::new();
        let mut slots: Vec<Option<SlotClip>> = Vec::new();
        for clip in clips {
            if let Some(start) = clip.start_beats {
                arrangement.extend(clip_notes(clip, (start.max(0.0) * spb).round() as u64, spb));
            } else if let Some(scene) = clip.scene {
                let scene = scene as usize;
                if slots.len() <= scene {
                    slots.resize_with(scene + 1, || None);
                }
                slots[scene] = Some(SlotClip {
                    len: ((clip.length_beats * spb).round() as u64).max(1),
                    notes: finish(clip_notes(clip, 0, spb), sr),
                });
            }
        }
        let first = arrangement.first().map_or(220.0, |n: &NoteRt| n.hz);
        Some(Self {
            arrangement: finish(arrangement, sr),
            slots,
            launch: Launch::default(),
            gate: 0.0,
            hz: first,
            gate_buf: vec![0.0; max_block],
            pitch_buf: vec![first; max_block],
        })
    }

    /// Fills the gate and pitch buffers for `frames` frames.
    pub fn process(&mut self, pos: u64, clock: u64, frames: usize, sample_rate: f32) {
        let k = 1.0 - (-1.0 / (GATE_S * sample_rate)).exp();
        for i in 0..frames {
            let (pos, clock) = (pos + i as u64, clock + i as u64);
            self.launch.resolve(clock);
            let note = match self.launch.playing {
                Some((scene, start)) => self
                    .slots
                    .get(scene as usize)
                    .and_then(Option::as_ref)
                    .and_then(|c| at(&c.notes, clock.saturating_sub(start) % c.len)),
                None => at(&self.arrangement, pos),
            };
            let target = match note {
                Some(n) => {
                    // A new note jumps straight to its pitch; the gate hides the step.
                    self.hz = n.hz;
                    n.velocity
                }
                None => 0.0,
            };
            self.gate += k * (target - self.gate);
            self.gate_buf[i] = self.gate;
            self.pitch_buf[i] = self.hz;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: u64, end: u64) -> NoteRt {
        NoteRt {
            start,
            end,
            hz: 440.0,
            velocity: 1.0,
        }
    }

    #[test]
    fn latest_note_wins_and_ends() {
        let notes = [n(0, 10), n(5, 20)];
        assert_eq!(at(&notes, 3).map(|x| x.start), Some(0));
        assert_eq!(at(&notes, 7).map(|x| x.start), Some(5));
        assert!(at(&notes, 20).is_none());
    }

    #[test]
    fn back_to_back_notes_retrigger() {
        let notes = finish(vec![n(0, 48_000), n(48_000, 96_000)], 48_000.0);
        assert!(notes[0].end < 48_000, "a gap opens before the second note");
    }

    #[test]
    fn launch_waits_for_its_bar() {
        let mut l = Launch {
            playing: Some((0, 0)),
            next: Some((Some(2), 100)),
        };
        l.resolve(99);
        assert_eq!(l.playing, Some((0, 0)));
        l.resolve(100);
        assert_eq!(l.playing, Some((2, 100)));
        l.next = Some((None, 200));
        l.resolve(250);
        assert!(l.is_idle());
    }
}
