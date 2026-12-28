//! Offline rendering through the same engine as live playback.

use crate::clips::AudioPool;
use crate::engine::{Engine, Graph, Msg};
use crate::playback::Playback;
use cc_score::Composition;

/// Render a composition to interleaved stereo. After the last note the tail is kept
/// until it has decayed below -90 dBFS, for at most `max_tail_secs`. Recorded sound
/// comes from `pool`; segments whose file it lacks are silent. What the graph's
/// processors hold the sound back by is cut from the start, so the piece begins
/// where it should.
pub fn render(comp: &Composition, graph: Graph, pool: &mut AudioPool, sample_rate: u32, max_tail_secs: f64) -> Vec<f32> {
    let (playback, _) = Playback::compile_with_audio(comp, sample_rate, pool);
    let latency = graph.latency as usize;
    let length = playback.length as usize + latency;
    let mut engine = Engine::new(sample_rate);
    engine.handle(Msg::SetGraph(Box::new(graph)));
    engine.handle(Msg::SetMaster(comp.master()));
    engine.handle(Msg::SetPlayback(Box::new(playback)));
    engine.handle(Msg::SetStopAtEnd(false));
    engine.handle(Msg::Play);

    let mut out = vec![0.0f32; length * 2];
    engine.process(&mut out, 2);

    out.drain(..latency * 2);

    // Release everything, then follow the decay.
    engine.handle(Msg::Pause);
    let window = (sample_rate as usize / 10).max(1);
    let max_tail = (max_tail_secs.max(0.0) * sample_rate as f64) as usize;
    let mut tail = 0;
    while tail < max_tail {
        let n = window.min(max_tail - tail);
        let at = out.len();
        out.resize(at + n * 2, 0.0);
        engine.process(&mut out[at..], 2);
        tail += n;
        if out[at..].iter().all(|s| s.abs() < 3.2e-5) {
            break;
        }
    }
    out
}
