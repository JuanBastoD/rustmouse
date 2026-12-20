//! Keyboard macro recorder.
//!
//! While recording, the keyboard hook forwards every physical key event
//! (it still passes them through) to the UI, which feeds them into a
//! [`Recorder`]. The recorder turns them into `KeyDown` / `KeyUp` /
//! `DelayMs` steps. Pure logic, tested on any host.

use crate::config::{KeyString, MacroStep, MAX_DELAY_MS, MAX_MACRO_STEPS};
use crate::keys::Key;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordOptions {
    /// Drop all pauses (the macro plays as fast as possible).
    pub ignore_delays: bool,
    /// Pauses shorter than this are dropped as noise.
    pub min_delay_ms: u32,
}

impl Default for RecordOptions {
    fn default() -> Self {
        RecordOptions {
            ignore_delays: false,
            min_delay_ms: 10,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ev {
    vk: u8,
    down: bool,
    time_ms: u32,
}

#[derive(Clone, Debug)]
pub struct Recorder {
    events: Vec<Ev>,
    held: [bool; 256],
}

impl Default for Recorder {
    fn default() -> Self {
        Recorder {
            events: Vec::new(),
            held: [false; 256],
        }
    }
}

impl Recorder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.events.len()
    }

    pub fn is_empty(&self) -> bool {
        self.events.is_empty()
    }

    /// Leaves room for delays and the final key-ups.
    pub fn is_full(&self) -> bool {
        self.events.len() * 2 + 16 >= MAX_MACRO_STEPS
    }

    /// `time_ms` is the hook's event time (`GetTickCount`-style, may wrap).
    pub fn push(&mut self, vk: u8, down: bool, time_ms: u32) {
        if self.is_full() {
            return;
        }
        let was_held = self.held[vk as usize];
        if down && was_held {
            return; // auto-repeat
        }
        if !down && !was_held {
            return; // release of a key pressed before recording started
        }
        self.held[vk as usize] = down;
        self.events.push(Ev { vk, down, time_ms });
    }

    pub fn to_steps(&self, opts: RecordOptions) -> Vec<MacroStep> {
        let mut steps = Vec::with_capacity(self.events.len() * 2);
        let mut prev: Option<u32> = None;
        for e in &self.events {
            if let Some(p) = prev {
                let delta = e.time_ms.wrapping_sub(p);
                if !opts.ignore_delays && delta >= opts.min_delay_ms {
                    steps.push(MacroStep::DelayMs(delta.min(MAX_DELAY_MS)));
                }
            }
            prev = Some(e.time_ms);
            let k = KeyString(Key(e.vk));
            steps.push(if e.down {
                MacroStep::KeyDown(k)
            } else {
                MacroStep::KeyUp(k)
            });
        }
        // Never produce a macro that leaves a key down.
        for (vk, held) in self.held.iter().enumerate() {
            if *held {
                steps.push(MacroStep::KeyUp(KeyString(Key(vk as u8))));
            }
        }
        steps
    }
}

/// Removes every `DelayMs` step (the editor's "ignorar delays" button).
pub fn strip_delays(steps: &[MacroStep]) -> Vec<MacroStep> {
    steps
        .iter()
        .copied()
        .filter(|s| !matches!(s, MacroStep::DelayMs(_)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(c: char) -> MacroStep {
        MacroStep::KeyDown(KeyString(Key(c as u8)))
    }
    fn u(c: char) -> MacroStep {
        MacroStep::KeyUp(KeyString(Key(c as u8)))
    }

    #[test]
    fn records_with_delays() {
        let mut r = Recorder::new();
        r.push(b'A', true, 1000);
        r.push(b'A', true, 1030); // auto-repeat dropped
        r.push(b'A', false, 1005);
        r.push(b'B', true, 1250);
        r.push(b'B', false, 1300);
        let steps = r.to_steps(RecordOptions::default());
        assert_eq!(
            steps,
            vec![
                d('A'),
                u('A'),
                MacroStep::DelayMs(245),
                d('B'),
                MacroStep::DelayMs(50),
                u('B')
            ]
        );
        let fast = r.to_steps(RecordOptions {
            ignore_delays: true,
            ..Default::default()
        });
        assert_eq!(fast, vec![d('A'), u('A'), d('B'), u('B')]);
        assert_eq!(strip_delays(&steps), fast);
    }

    #[test]
    fn closes_held_keys_and_skips_orphan_ups() {
        let mut r = Recorder::new();
        r.push(b'X', false, 0); // pressed before recording
        r.push(b'S', true, 10);
        let steps = r.to_steps(RecordOptions::default());
        assert_eq!(steps, vec![d('S'), u('S')]);
    }

    #[test]
    fn handles_tick_wraparound_and_caps_delay() {
        let mut r = Recorder::new();
        r.push(b'A', true, u32::MAX - 5);
        r.push(b'A', false, 15);
        assert_eq!(
            r.to_steps(RecordOptions::default())[1],
            MacroStep::DelayMs(21)
        );
        let mut r = Recorder::new();
        r.push(b'A', true, 0);
        r.push(b'A', false, 500_000);
        assert_eq!(
            r.to_steps(RecordOptions::default())[1],
            MacroStep::DelayMs(MAX_DELAY_MS)
        );
    }

    #[test]
    fn stops_when_full() {
        let mut r = Recorder::new();
        for i in 0..10_000u32 {
            r.push(b'A', i % 2 == 0, i);
        }
        assert!(r.is_full());
        assert!(r.to_steps(RecordOptions::default()).len() <= MAX_MACRO_STEPS);
    }
}
