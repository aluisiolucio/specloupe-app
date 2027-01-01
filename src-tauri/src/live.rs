use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

use crate::collectors::sensors;
use crate::commands::AppState;

#[derive(Debug, PartialEq, Eq)]
enum Tick {
    Skip,
    Prime,
    Emit,
}

/// CPU load and power are deltas between samples. The first sample after a pause would
/// average the whole pause, so it only sets the new baseline.
#[derive(Default)]
struct PauseGate {
    was_paused: bool,
}

impl PauseGate {
    fn next(&mut self, paused: bool) -> Tick {
        let resumed = self.was_paused && !paused;
        self.was_paused = paused;
        if paused {
            Tick::Skip
        } else if resumed {
            Tick::Prime
        } else {
            Tick::Emit
        }
    }
}

pub fn spawn(app: AppHandle) {
    thread::spawn(move || {
        let mut sampler = sensors::new_sampler();
        // Prime the delta-based readings so the first emitted tick has real values.
        let _ = sampler.sample();
        let mut gate = PauseGate::default();

        loop {
            thread::sleep(Duration::from_millis(1000));

            let paused = app
                .state::<AppState>()
                .paused
                .load(Ordering::Relaxed);
            let tick = gate.next(paused);
            if tick == Tick::Skip {
                continue;
            }

            let snapshot = sampler.sample();
            if tick == Tick::Prime {
                continue;
            }
            if let Err(error) = app.emit("live:tick", &snapshot) {
                eprintln!("failed to emit live snapshot: {error}");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::{PauseGate, Tick};

    #[test]
    fn first_sample_after_a_pause_is_only_a_baseline() {
        let mut gate = PauseGate::default();
        let ticks = [false, false, true, true, false, false, true, false]
            .map(|paused| gate.next(paused));
        assert_eq!(
            ticks,
            [
                Tick::Emit,
                Tick::Emit,
                Tick::Skip,
                Tick::Skip,
                Tick::Prime,
                Tick::Emit,
                Tick::Skip,
                Tick::Prime,
            ]
        );
    }
}
