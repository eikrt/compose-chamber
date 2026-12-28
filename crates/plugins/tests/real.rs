//! Tests against real plugins. They need bundles on the machine, so each one passes
//! without doing anything unless its variable names one:
//!
//!   CC_TEST_INSTRUMENT=/path/to/Synth.vst3 CC_TEST_EFFECT=/path/to/Fx.vst3 cargo test -p cc-plugins
//!
//! For a bundle with several plugins, `CC_TEST_EFFECT_NAME` picks one by name.

use cc_engine::{MAX_BLOCK, PluginSource, Processor, TimedEvent};
use cc_plugins::{Instance, Module, PluginInfo, Rack};
use cc_score::{Id, PluginRef};
use std::path::PathBuf;

const RATE: u32 = 48000;

/// Plugins are set up from one thread at a time, as the program does it; the test
/// harness would otherwise run these side by side.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn alone() -> std::sync::MutexGuard<'static, ()> {
    ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// Every setting of a plugin, as it stands. (The saved bytes themselves are not
/// compared: plugins are known to write things that differ from one save to the next.)
fn settings(plugin: &Instance) -> Vec<f64> {
    plugin.params().iter().map(|p| plugin.param(p.id)).collect()
}

fn assert_same_settings(a: &Instance, b: &Instance) {
    let (a, b) = (settings(a), settings(b));
    assert_eq!(a.len(), b.len());
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        assert!((x - y).abs() < 1e-3, "setting {i}: {x} and {y}");
    }
}

fn bundle(var: &str) -> Option<PathBuf> {
    let path = std::env::var_os(var).map(PathBuf::from)?;
    assert!(path.exists(), "{var}: {} does not exist", path.display());
    Some(path)
}

fn pick(module: &Module, instrument: bool, name_var: &str) -> PluginInfo {
    let wanted = std::env::var(name_var).ok();
    let plugins = module.plugins();
    plugins
        .iter()
        .find(|p| p.instrument == instrument && wanted.as_ref().is_none_or(|w| &p.name == w))
        .unwrap_or_else(|| panic!("no such plugin among {:?}", plugins.iter().map(|p| &p.name).collect::<Vec<_>>()))
        .clone()
}

fn peak(buf: &[f32]) -> f32 {
    buf.iter().fold(0.0, |m, s| m.max(s.abs()))
}

/// Run blocks of varying size, with `events` in the first, and return the loudest
/// sample of each block.
fn run(p: &mut dyn Processor, events: &[TimedEvent], blocks: usize, input: f32) -> Vec<f32> {
    (0..blocks)
        .map(|i| {
            let n = [MAX_BLOCK, 64, 1, 300][i % 4];
            let (mut l, mut r) = (vec![input; n], vec![input; n]);
            p.process(if i == 0 { events } else { &[] }, &mut l, &mut r);
            assert!(l.iter().chain(&r).all(|s| s.is_finite()));
            peak(&l).max(peak(&r))
        })
        .collect()
}

#[test]
fn an_instrument_plays_notes_and_stops() {
    let _alone = alone();
    let Some(path) = bundle("CC_TEST_INSTRUMENT") else { return };
    let module = Module::load(&path).unwrap();
    let info = pick(&module, true, "CC_TEST_INSTRUMENT_NAME");
    let plugin = Instance::new(&module, &info.uid, RATE, None).unwrap();
    let mut p = plugin.processor();

    assert!(run(&mut *p, &[], 20, 0.0).iter().all(|l| *l < 1e-4), "silent before any note");
    let on = [TimedEvent { frame: 10, msg: [0x90, 60, 100] }, TimedEvent { frame: 10, msg: [0x90, 64, 100] }];
    let sounding = run(&mut *p, &on, 60, 0.0);
    assert!(sounding.iter().any(|l| *l > 0.01), "notes sound: {sounding:?}");

    // Letting go of everything, as on stop: the sound dies away.
    p.reset();
    let after = run(&mut *p, &[], 1500, 0.0);
    assert!(after[after.len() - 20..].iter().all(|l| *l < 1e-3), "notes end after reset: {:?}", &after[after.len() - 20..]);
}

#[test]
fn state_comes_back_in_a_new_instance() {
    let _alone = alone();
    let Some(path) = bundle("CC_TEST_INSTRUMENT") else { return };
    let module = Module::load(&path).unwrap();
    let info = pick(&module, true, "CC_TEST_INSTRUMENT_NAME");
    let first = Instance::new(&module, &info.uid, RATE, None).unwrap();
    let state = first.state();
    assert!(state.len() > 32, "the plugin has something to save");
    let second = Instance::new(&module, &info.uid, RATE, Some(&state)).unwrap();
    assert_same_settings(&first, &second);
    assert!(second.set_state(b"junk").is_err());
    let mut other = state.clone();
    other[4] ^= 1; // another plugin's id
    assert!(second.set_state(&other).is_err());
}

#[test]
fn an_effect_passes_sound() {
    let _alone = alone();
    let Some(path) = bundle("CC_TEST_EFFECT") else { return };
    let module = Module::load(&path).unwrap();
    let info = pick(&module, false, "CC_TEST_EFFECT_NAME");
    let plugin = Instance::new(&module, &info.uid, RATE, None).unwrap();
    let mut p = plugin.processor();
    let out = run(&mut *p, &[], 200, 0.25);
    assert!(out[100..].iter().any(|l| *l > 0.001), "{}: sound comes through: {:?}", info.name, &out[190..]);
}

#[test]
fn the_rack_keeps_a_plugin_running_across_graphs() {
    let _alone = alone();
    let Some(path) = bundle("CC_TEST_INSTRUMENT") else { return };
    let info = pick(&Module::load(&path).unwrap(), true, "CC_TEST_INSTRUMENT_NAME");
    let plugin = PluginRef { uid: info.uid.clone(), name: info.name.clone(), path: Some(path) };
    let mut rack = Rack::default();
    let mut first = rack.plugin(Id(7), &plugin, RATE).unwrap();
    run(&mut *first, &[TimedEvent { frame: 0, msg: [0x90, 60, 100] }], 30, 0.0);

    // A second processor for the same place is the same plugin: the note held
    // through the first is still sounding in it.
    let mut second = rack.plugin(Id(7), &plugin, RATE).unwrap();
    drop(first);
    assert!(run(&mut *second, &[], 10, 0.0).iter().any(|l| *l > 0.001));

    // Taken out and put back (as by undo), it has the settings it left with.
    let running = rack.get(Id(7)).unwrap();
    let param = running.params().iter().find(|p| p.steps == 0).expect("a continuous setting").clone();
    let target = if running.param(param.id) < 0.5 { 0.9 } else { 0.1 };
    running.set_param(param.id, target);
    run(&mut *second, &[], 4, 0.0);
    rack.retain(|_| false);
    assert!(rack.get(Id(7)).is_none());
    let kept = rack.states(|_| true);
    assert!(kept.len() == 1 && kept[0].0 == Id(7) && !kept[0].1.is_empty());
    assert!(rack.states(|_| false).is_empty());
    drop(second);
    rack.plugin(Id(7), &plugin, RATE).unwrap();
    assert!((rack.get(Id(7)).unwrap().param(param.id) - target).abs() < 0.02);

    // A plugin that is nowhere is an error, not a crash.
    let missing = PluginRef { uid: "0".repeat(32), name: "Nothing".into(), path: None };
    assert!(rack.plugin(Id(8), &missing, RATE).is_err());
}

#[test]
fn settings_can_be_read_changed_and_are_kept_in_the_state() {
    let _alone = alone();
    let Some(path) = bundle("CC_TEST_INSTRUMENT") else { return };
    let module = Module::load(&path).unwrap();
    let info = pick(&module, true, "CC_TEST_INSTRUMENT_NAME");
    let plugin = Instance::new(&module, &info.uid, RATE, None).unwrap();
    assert!(!plugin.params().is_empty());
    assert!(plugin.params().iter().all(|p| !p.name.is_empty() && (0.0..=1.0).contains(&p.default)));
    assert!(!plugin.take_edited());
    // The controls know the plugin's real values, which are not all at one end (they
    // would be if the plugin's two halves were not talking to each other).
    let values: Vec<f64> = plugin.params().iter().map(|p| plugin.param(p.id)).collect();
    assert!(values.iter().any(|v| *v > 0.01) && values.iter().any(|v| *v < 0.99), "{values:?}");

    // Move a continuous setting well away from where it is.
    let param = plugin.params().iter().find(|p| p.steps == 0).expect("a continuous setting").clone();
    let before = plugin.param(param.id);
    let target = if before < 0.5 { 0.9 } else { 0.1 };
    assert!(!plugin.param_text(param.id, target).is_empty());
    plugin.set_param(param.id, target);
    assert!((plugin.param(param.id) - target).abs() < 0.02, "{}: {} after setting {target}", param.name, plugin.param(param.id));
    assert!(plugin.take_edited() && !plugin.take_edited());

    // The audio side takes the change in its next block, and from then on the state
    // carries it to a new instance.
    let mut p = plugin.processor();
    run(&mut *p, &[], 4, 0.0);
    let state = plugin.state();
    let again = Instance::new(&module, &info.uid, RATE, Some(&state)).unwrap();
    assert!((again.param(param.id) - target).abs() < 0.02, "{}: {} in the restored plugin", param.name, again.param(param.id));
}

#[test]
fn an_effect_takes_its_saved_state_back() {
    let _alone = alone();
    // A state saved after the effect has been running, as a project's is.
    let Some(path) = bundle("CC_TEST_EFFECT") else { return };
    let module = Module::load(&path).unwrap();
    let info = pick(&module, false, "CC_TEST_EFFECT_NAME");
    let first = Instance::new(&module, &info.uid, RATE, None).unwrap();
    if let Some(param) = first.params().iter().find(|p| p.steps == 0) {
        first.set_param(param.id, 0.3);
    }
    run(&mut *first.processor(), &[], 20, 0.25);
    let state = first.state();
    let second = Instance::new(&module, &info.uid, RATE, Some(&state)).unwrap();
    assert_same_settings(&first, &second);
    assert!(run(&mut *second.processor(), &[], 200, 0.25)[100..].iter().any(|l| *l > 0.001));
}
