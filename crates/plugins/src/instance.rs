//! One running plugin.
//!
//! A plugin has two sides and each keeps to its thread. The [`Instance`] is the side
//! that sets it up, saves and restores it and talks to its controls: it stays on the
//! thread that made it. A [`PluginProcessor`] is the side that makes sound, and goes
//! to the audio thread inside the mixer graph. Both hold the same [`Core`], which
//! shuts the plugin down when the last of them is gone, so a plugin taken out of the
//! composition keeps running for as long as the audio thread still has a graph with
//! it in.

use crate::com::{self, EventList, Handler, HostApp, ParamChanges, ParamMove, Stream, raw};
use crate::module::{Module, uid_from_hex};
use anyhow::{Context, Result, bail};
use cc_engine::{MAX_BLOCK, Processor, TimedEvent, Transport};
use rtrb::{Consumer, RingBuffer};
use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{ComPtr, ComWrapper};

const AUDIO: MediaType = MediaTypes_::kAudio as MediaType;
const EVENT: MediaType = MediaTypes_::kEvent as MediaType;
const INPUT: BusDirection = BusDirections_::kInput as BusDirection;
const OUTPUT: BusDirection = BusDirections_::kOutput as BusDirection;
/// Left and right speakers.
const STEREO: SpeakerArrangement = 0b11;
/// Notes a plugin can be given in one block.
const EVENT_CAP: usize = 2048;
/// Parameter moves that can wait for the audio thread.
const MOVE_CAP: usize = 1024;
/// Controller numbers a plugin can map to parameters: the 128 of MIDI, then channel
/// pressure and pitch bend.
const CONTROLLERS: usize = 130;
const NO_PARAM: ParamID = ParamID::MAX;
/// Marks our own wrapping of a plugin's saved state.
const STATE_MAGIC: &[u8; 4] = b"CCV3";

/// The memory of one audio bus: a buffer per channel and the pointers to them the
/// plugin is given.
struct Bus {
    channels: Vec<Vec<f32>>,
    pointers: Vec<*mut f32>,
}

impl Bus {
    fn new(channels: usize) -> Bus {
        let mut channels: Vec<Vec<f32>> = (0..channels).map(|_| vec![0.0; MAX_BLOCK]).collect();
        let pointers = channels.iter_mut().map(|c| c.as_mut_ptr()).collect();
        Bus { channels, pointers }
    }

    fn buffers(&mut self) -> AudioBusBuffers {
        AudioBusBuffers {
            numChannels: self.channels.len() as int32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 { channelBuffers32: self.pointers.as_mut_ptr() },
        }
    }
}

/// Everything the audio thread works with.
struct AudioState {
    processor: ComPtr<IAudioProcessor>,
    events: ComWrapper<EventList>,
    changes: ComWrapper<ParamChanges>,
    moves: Consumer<ParamMove>,
    /// A move that did not fit in the last block.
    waiting: Option<ParamMove>,
    inputs: Vec<Bus>,
    outputs: Vec<Bus>,
    input_buffers: Vec<AudioBusBuffers>,
    output_buffers: Vec<AudioBusBuffers>,
    context: ProcessContext,
    /// The parameter each controller moves, or `NO_PARAM`.
    controllers: [ParamID; CONTROLLERS],
    takes_notes: bool,
    /// Keys that were pressed and not yet let go, a bit each.
    held: u128,
}

impl AudioState {
    fn note(&self, offset: int32, on: bool, pitch: u8, velocity: u8) {
        let mut event: Event = unsafe { std::mem::zeroed() };
        event.sampleOffset = offset;
        if on {
            event.r#type = Event_::EventTypes_::kNoteOnEvent as uint16;
            event.__field0.noteOn =
                NoteOnEvent { channel: 0, pitch: pitch as int16, tuning: 0.0, velocity: velocity as f32 / 127.0, length: 0, noteId: -1 };
        } else {
            event.r#type = Event_::EventTypes_::kNoteOffEvent as uint16;
            event.__field0.noteOff = NoteOffEvent { channel: 0, pitch: pitch as int16, velocity: velocity as f32 / 127.0, noteId: -1, tuning: 0.0 };
        }
        self.events.push(event);
    }

    fn control(&self, offset: int32, controller: usize, value: f64) {
        let id = self.controllers[controller];
        if id != NO_PARAM {
            self.changes.add(id, offset, value.clamp(0.0, 1.0));
        }
    }

    /// Tell the plugin where the music is.
    fn locate(&mut self, transport: &Transport) {
        use ProcessContext_::StatesAndFlags_::*;
        let c = &mut self.context;
        let playing = if transport.playing { kPlaying } else { 0 };
        c.state = (playing | kTempoValid | kTimeSigValid | kProjectTimeMusicValid | kBarPositionValid | kContTimeValid) as uint32;
        c.projectTimeSamples = transport.frame as TSamples;
        c.projectTimeMusic = transport.beats;
        c.barPositionMusic = transport.bar_beats;
        c.tempo = transport.tempo;
        c.timeSigNumerator = transport.time_sig.0 as int32;
        c.timeSigDenominator = transport.time_sig.1 as int32;
    }

    /// Process up to `MAX_BLOCK` frames in place. `events` are those of this stretch,
    /// with frames counted from `from`.
    unsafe fn run(&mut self, events: &[TimedEvent], from: usize, release: bool, left: &mut [f32], right: &mut [f32]) {
        let n = left.len();
        let last = n as int32 - 1;

        self.events.clear();
        self.changes.clear();
        if release {
            for pitch in 0..128u8 {
                if self.held & (1 << pitch) != 0 {
                    self.note(0, false, pitch, 0);
                }
            }
            self.held = 0;
        }
        while self.changes.has_room() {
            let Some((id, value)) = self.waiting.take().or_else(|| self.moves.pop().ok()) else { break };
            if !self.changes.add(id, 0, value) {
                self.waiting = Some((id, value));
                break;
            }
        }
        for e in events {
            let offset = ((e.frame as usize).saturating_sub(from) as int32).min(last);
            let [status, d1, d2] = e.msg;
            let (d1, d2) = (d1 & 127, d2 & 127);
            match status & 0xF0 {
                0x90 if d2 > 0 => {
                    if self.takes_notes {
                        self.note(offset, true, d1, d2);
                        self.held |= 1 << d1;
                    }
                }
                0x80 | 0x90 => {
                    if self.takes_notes {
                        self.note(offset, false, d1, d2);
                        self.held &= !(1 << d1);
                    }
                }
                0xB0 => self.control(offset, d1 as usize, d2 as f64 / 127.0),
                0xD0 => self.control(offset, ControllerNumbers_::kAfterTouch as usize, d1 as f64 / 127.0),
                0xE0 => self.control(offset, ControllerNumbers_::kPitchBend as usize, ((d2 as u32) << 7 | d1 as u32) as f64 / 16383.0),
                _ => {}
            }
        }

        if let Some(bus) = self.inputs.first_mut() {
            match &mut bus.channels[..] {
                [] => {}
                [mono] => {
                    for j in 0..n {
                        mono[j] = (left[j] + right[j]) * 0.5;
                    }
                }
                [l, r, ..] => {
                    l[..n].copy_from_slice(left);
                    r[..n].copy_from_slice(right);
                }
            }
        }
        for bus in &mut self.outputs {
            for channel in &mut bus.channels {
                channel[..n].fill(0.0);
            }
        }
        for buffers in self.input_buffers.iter_mut().chain(&mut self.output_buffers) {
            buffers.silenceFlags = 0;
        }

        let mut data = ProcessData {
            processMode: ProcessModes_::kRealtime as int32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as int32,
            numSamples: n as int32,
            numInputs: self.input_buffers.len() as int32,
            numOutputs: self.output_buffers.len() as int32,
            inputs: self.input_buffers.as_mut_ptr(),
            outputs: self.output_buffers.as_mut_ptr(),
            inputParameterChanges: raw(&self.changes),
            outputParameterChanges: std::ptr::null_mut(),
            inputEvents: raw(&self.events),
            outputEvents: std::ptr::null_mut(),
            processContext: &mut self.context,
        };
        let result = unsafe { self.processor.process(&mut data) };
        self.context.continousTimeSamples += n as TSamples;

        let out = self.outputs.first().map_or(&[][..], |bus| &bus.channels[..]);
        match out {
            _ if result != kResultOk => {
                left.fill(0.0);
                right.fill(0.0);
            }
            [] => {
                left.fill(0.0);
                right.fill(0.0);
            }
            [mono] => {
                left.copy_from_slice(&mono[..n]);
                right.copy_from_slice(&mono[..n]);
            }
            [l, r, ..] => {
                left.copy_from_slice(&l[..n]);
                right.copy_from_slice(&r[..n]);
            }
        }
        // A plugin gone wrong must not take the rest of the mix with it.
        for sample in left.iter_mut().chain(right.iter_mut()) {
            if !sample.is_finite() {
                *sample = 0.0;
            }
        }
    }
}

/// The plugin itself, shared by its two sides.
pub(crate) struct Core {
    // Used from the thread of the `Instance` only.
    component: ComPtr<IComponent>,
    controller: Option<ComPtr<IEditController>>,
    /// The controller is an object of its own and is started and stopped by us.
    separate: bool,
    connection: Option<(ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>)>,
    handler: ComWrapper<Handler>,
    _host: ComWrapper<HostApp>,

    // Used from whichever thread is processing.
    audio: UnsafeCell<AudioState>,
    /// Somebody is inside `audio`. A second graph with the same plugin gets silence
    /// from it rather than a share of its state.
    busy: AtomicBool,
    /// Sounding notes are to be let go at the next block.
    release: AtomicBool,
    latency: AtomicU32,
}

// The fields are divided between the two sides as marked above; the plugin's own
// objects follow VST3's rule that the component and controller are called from one
// thread and `process` from another.
unsafe impl Send for Core {}
unsafe impl Sync for Core {}

impl Core {
    fn process(&self, transport: &Transport, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        if self.busy.swap(true, Ordering::Acquire) {
            return;
        }
        let state = unsafe { &mut *self.audio.get() };
        state.locate(transport);
        let len = left.len().min(right.len());
        let mut at = 0;
        let mut next = 0;
        while at < len {
            let n = (len - at).min(MAX_BLOCK);
            let end = next + events[next..].iter().take_while(|e| (e.frame as usize) < at + n || at + n == len).count();
            let release = self.release.swap(false, Ordering::Relaxed);
            // Plugins are not held to the engine's rule of never allocating here.
            assert_no_alloc::permit_alloc(|| unsafe {
                state.run(&events[next..end], at, release, &mut left[at..at + n], &mut right[at..at + n]);
            });
            next = end;
            at += n;
        }
        self.busy.store(false, Ordering::Release);
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        unsafe {
            let audio = self.audio.get_mut();
            audio.processor.setProcessing(0);
            self.component.setActive(0);
            if let Some((a, b)) = self.connection.take() {
                a.disconnect(b.as_ptr());
                b.disconnect(a.as_ptr());
            }
            if let Some(controller) = &self.controller {
                controller.setComponentHandler(std::ptr::null_mut());
                if self.separate {
                    controller.terminate();
                }
            }
            self.component.terminate();
        }
    }
}

/// The audio side of a plugin, for the mixer graph.
pub struct PluginProcessor {
    core: Arc<Core>,
    transport: Transport,
}

impl Processor for PluginProcessor {
    fn process(&mut self, events: &[TimedEvent], left: &mut [f32], right: &mut [f32]) {
        self.core.process(&self.transport, events, left, right);
    }

    fn set_transport(&mut self, transport: &Transport) {
        self.transport = *transport;
    }

    fn reset(&mut self) {
        self.core.release.store(true, Ordering::Relaxed);
    }

    fn latency(&self) -> u32 {
        self.core.latency.load(Ordering::Relaxed)
    }
}

/// One setting of a plugin. Values go from 0 to 1 whatever they stand for; the
/// plugin puts them into words (see [`Instance::param_text`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub id: u32,
    pub name: String,
    pub units: String,
    /// How many steps the setting has between its ends, or 0 if it is continuous.
    pub steps: u32,
    pub default: f64,
}

/// The setting-up side of a plugin. It stays on the thread that made it.
pub struct Instance {
    core: Arc<Core>,
    params: Vec<Param>,
    uid: String,
    sample_rate: u32,
    _one_thread: PhantomData<*const ()>,
}

impl Instance {
    /// Start a plugin of a loaded bundle, at a saved state if one is given (see
    /// [`Instance::state`]).
    pub fn new(module: &Module, uid: &str, sample_rate: u32, state: Option<&[u8]>) -> Result<Instance> {
        let class = uid_from_hex(uid).context("not a plugin id")?;
        let host = ComWrapper::new(HostApp);
        let host_ptr = raw::<_, IHostApplication>(&host) as *mut FUnknown;
        let (to_audio, moves) = RingBuffer::new(MOVE_CAP);
        let handler = Handler::new(to_audio);

        unsafe {
            let component: ComPtr<IComponent> = module.create(&class).context("the bundle does not have this plugin")?;
            if component.initialize(host_ptr) != kResultOk {
                bail!("the plugin failed to start");
            }
            // From here on a failure must shut down what was started, which `Core`
            // does when dropped; until it exists, do it by hand.
            let Some(processor) = component.cast::<IAudioProcessor>() else {
                component.terminate();
                bail!("the plugin does not process audio");
            };
            if processor.canProcessSampleSize(SymbolicSampleSizes_::kSample32 as int32) != kResultOk {
                component.terminate();
                bail!("the plugin does not work in 32-bit samples");
            }

            // The controller: the same object, or one of its own to start and connect.
            let mut separate = false;
            let mut controller = component.cast::<IEditController>();
            if controller.is_none() {
                let mut controller_class: TUID = [0; 16];
                if component.getControllerClassId(&mut controller_class) == kResultOk {
                    if let Some(made) = module.create::<IEditController>(&controller_class) {
                        if made.initialize(host_ptr) == kResultOk {
                            separate = true;
                            controller = Some(made);
                        }
                    }
                }
            }
            let mut connection = None;
            if let (true, Some(controller)) = (separate, &controller) {
                if let (Some(a), Some(b)) = (component.cast::<IConnectionPoint>(), controller.cast::<IConnectionPoint>()) {
                    a.connect(b.as_ptr());
                    b.connect(a.as_ptr());
                    connection = Some((a, b));
                }
            }
            if let Some(controller) = &controller {
                controller.setComponentHandler(raw(&handler));
            }

            // Buses: the first input and output in stereo if the plugin will have it,
            // the others as they are and switched off.
            let count = |dir| component.getBusCount(AUDIO, dir).max(0);
            let arrangements = |dir| -> Vec<SpeakerArrangement> {
                (0..count(dir))
                    .map(|i| {
                        let mut arrangement: SpeakerArrangement = 0;
                        processor.getBusArrangement(dir, i, &mut arrangement);
                        if i == 0 { STEREO } else { arrangement }
                    })
                    .collect()
            };
            let (mut ins, mut outs) = (arrangements(INPUT), arrangements(OUTPUT));
            processor.setBusArrangements(ins.as_mut_ptr(), ins.len() as int32, outs.as_mut_ptr(), outs.len() as int32);
            let buses = |dir| -> Vec<Bus> {
                (0..count(dir))
                    .map(|i| {
                        let mut info: BusInfo = std::mem::zeroed();
                        component.getBusInfo(AUDIO, dir, i, &mut info);
                        component.activateBus(AUDIO, dir, i, (i == 0) as TBool);
                        Bus::new(info.channelCount.clamp(0, 64) as usize)
                    })
                    .collect()
            };
            let (mut inputs, mut outputs) = (buses(INPUT), buses(OUTPUT));
            let takes_notes = component.getBusCount(EVENT, INPUT) > 0;
            if takes_notes {
                component.activateBus(EVENT, INPUT, 0, 1);
            }

            let mut controllers = [NO_PARAM; CONTROLLERS];
            if let Some(mapping) = controller.as_ref().and_then(|c| c.cast::<IMidiMapping>()) {
                for (number, slot) in controllers.iter_mut().enumerate() {
                    let mut id: ParamID = 0;
                    if mapping.getMidiControllerAssignment(0, 0, number as CtrlNumber, &mut id) == kResultOk {
                        *slot = id;
                    }
                }
            }

            let mut context: ProcessContext = std::mem::zeroed();
            context.sampleRate = sample_rate as f64;
            context.tempo = 120.0;
            context.timeSigNumerator = 4;
            context.timeSigDenominator = 4;
            let audio = AudioState {
                processor: processor.clone(),
                events: EventList::new(EVENT_CAP),
                changes: ParamChanges::new(),
                moves,
                waiting: None,
                input_buffers: inputs.iter_mut().map(Bus::buffers).collect(),
                output_buffers: outputs.iter_mut().map(Bus::buffers).collect(),
                inputs,
                outputs,
                context,
                controllers,
                takes_notes,
                held: 0,
            };
            let core = Core {
                component,
                controller,
                separate,
                connection,
                handler,
                _host: host,
                audio: UnsafeCell::new(audio),
                busy: AtomicBool::new(false),
                release: AtomicBool::new(false),
                latency: AtomicU32::new(0),
            };
            let mut instance = Instance { core: Arc::new(core), params: Vec::new(), uid: uid.to_string(), sample_rate, _one_thread: PhantomData };
            instance.params = instance.read_params();

            let mut setup = ProcessSetup {
                processMode: ProcessModes_::kRealtime as int32,
                symbolicSampleSize: SymbolicSampleSizes_::kSample32 as int32,
                maxSamplesPerBlock: MAX_BLOCK as int32,
                sampleRate: sample_rate as f64,
            };
            if processor.setupProcessing(&mut setup) != kResultOk {
                bail!("the plugin does not work at {sample_rate} Hz");
            }
            if instance.core.component.setActive(1) != kResultOk {
                bail!("the plugin failed to switch on");
            }
            // The state comes after the plugin knows its sample rate and is switched
            // on: some plugins work their settings out from the rate as they load.
            // A state that does not fit is no reason not to play: start fresh.
            if !state.is_some_and(|state| instance.set_state(state).is_ok()) {
                // Show the controller where the component stands: its picture of the
                // settings starts out blank.
                if let (true, Some(controller)) = (instance.core.separate, &instance.core.controller) {
                    let stream = Stream::new(Vec::new());
                    if instance.core.component.getState(raw(&stream)) == kResultOk {
                        stream.rewind();
                        controller.setComponentState(raw(&stream));
                    }
                }
            }
            processor.setProcessing(1);
            instance.core.latency.store(processor.getLatencySamples(), Ordering::Relaxed);
            // What the plugin said while it was being set up is not news.
            instance.core.handler.edited.store(false, Ordering::Relaxed);
            instance.core.handler.restart.store(0, Ordering::Relaxed);
            Ok(instance)
        }
    }

    pub fn uid(&self) -> &str {
        &self.uid
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// A processor for the mixer graph. Only one graph at a time gets sound from it.
    pub fn processor(&self) -> Box<dyn Processor> {
        Box::new(PluginProcessor { core: self.core.clone(), transport: Transport::default() })
    }

    /// The plugin's own window, to be put in one of ours (see [`crate::Desk`]).
    pub(crate) fn create_view(&self) -> Option<ComPtr<IPlugView>> {
        let controller = self.core.controller.as_ref()?;
        unsafe { ComPtr::from_raw(controller.createView(ViewType::kEditor)) }
    }

    fn read_params(&self) -> Vec<Param> {
        use ParameterInfo_::ParameterFlags_::*;
        let Some(controller) = &self.core.controller else { return Vec::new() };
        let mut out = Vec::new();
        unsafe {
            for index in 0..controller.getParameterCount().max(0) {
                let mut info: ParameterInfo = std::mem::zeroed();
                if controller.getParameterInfo(index, &mut info) != kResultOk || info.flags & (kIsReadOnly | kIsHidden) != 0 {
                    continue;
                }
                out.push(Param {
                    id: info.id,
                    name: com::from_string128(&info.title),
                    units: com::from_string128(&info.units),
                    steps: info.stepCount.max(0) as u32,
                    default: info.defaultNormalizedValue.clamp(0.0, 1.0),
                });
            }
        }
        out
    }

    /// The settings that can be changed from outside, in the plugin's own order.
    pub fn params(&self) -> &[Param] {
        &self.params
    }

    /// A setting's value now, 0 to 1.
    pub fn param(&self, id: u32) -> f64 {
        self.core.controller.as_ref().map_or(0.0, |c| unsafe { c.getParamNormalized(id) })
    }

    /// A value of a setting in the plugin's words ("440", "Saw", "-6.0").
    pub fn param_text(&self, id: u32, value: f64) -> String {
        let Some(controller) = &self.core.controller else { return String::new() };
        let mut text: String128 = [0; 128];
        if unsafe { controller.getParamStringByValue(id, value, &mut text) } == kResultOk {
            com::from_string128(&text)
        } else {
            format!("{value:.3}")
        }
    }

    /// Change a setting, in the plugin's controls and in its sound.
    pub fn set_param(&self, id: u32, value: f64) {
        let value = if value.is_finite() { value.clamp(0.0, 1.0) } else { return };
        if let Some(controller) = &self.core.controller {
            unsafe { controller.setParamNormalized(id, value) };
        }
        self.core.handler.send(id, value);
    }

    /// Frames by which the plugin's sound comes out late.
    pub fn latency(&self) -> u32 {
        self.core.latency.load(Ordering::Relaxed)
    }

    /// Ask the plugin again how late it is, if it said that has changed. Returns
    /// whether it has.
    pub fn latency_changed(&self) -> bool {
        let flags = self.core.handler.restart.swap(0, Ordering::Relaxed);
        if flags & RestartFlags_::kLatencyChanged as int32 == 0 {
            return false;
        }
        // Only the pointer is used from here, as VST3 allows for this call.
        let now = unsafe { (*self.core.audio.get()).processor.getLatencySamples() };
        self.core.latency.swap(now, Ordering::Relaxed) != now
    }

    /// Whether the plugin's settings were changed from its own side since the last
    /// call.
    pub fn take_edited(&self) -> bool {
        self.core.handler.edited.swap(false, Ordering::Relaxed)
    }

    /// Everything the plugin wants kept, to give back to [`Instance::new`].
    pub fn state(&self) -> Vec<u8> {
        let stream = Stream::new(Vec::new());
        unsafe { self.core.component.getState(raw(&stream)) };
        let component = stream.take();
        let mut controller = Vec::new();
        if let (true, Some(c)) = (self.core.separate, &self.core.controller) {
            unsafe { c.getState(raw(&stream)) };
            controller = stream.take();
        }
        let mut out = Vec::with_capacity(STATE_MAGIC.len() + 16 + 8 + component.len() + controller.len());
        out.extend_from_slice(STATE_MAGIC);
        out.extend_from_slice(self.uid.as_bytes());
        for part in [&component, &controller] {
            out.extend_from_slice(&(part.len() as u32).to_le_bytes());
            out.extend_from_slice(part);
        }
        out
    }

    /// Put the plugin back as it was when [`Instance::state`] was taken.
    pub fn set_state(&self, state: &[u8]) -> Result<()> {
        let rest = state.strip_prefix(STATE_MAGIC).context("not a saved plugin state")?;
        let rest = rest.strip_prefix(self.uid.as_bytes()).context("the saved state is another plugin's")?;
        let mut parts = [&[][..]; 2];
        let mut rest = rest;
        for part in &mut parts {
            let (len, tail) = rest.split_first_chunk::<4>().context("the saved plugin state is cut short")?;
            let len = u32::from_le_bytes(*len) as usize;
            if tail.len() < len {
                bail!("the saved plugin state is cut short");
            }
            (*part, rest) = tail.split_at(len);
        }
        let [component, controller] = parts;
        let stream = Stream::new(component.to_vec());
        unsafe {
            if self.core.component.setState(raw(&stream)) != kResultOk {
                bail!("the plugin did not take its saved state");
            }
            if let Some(c) = &self.core.controller {
                stream.rewind();
                c.setComponentState(raw(&stream));
                if self.core.separate && !controller.is_empty() {
                    c.setState(raw(&Stream::new(controller.to_vec())));
                }
            }
        }
        Ok(())
    }
}
