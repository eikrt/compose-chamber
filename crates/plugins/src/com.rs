//! The host's own COM objects: what a plugin is handed to talk back to us.
//!
//! Each one belongs to a single thread at a time (see [`crate::instance`]), which is
//! why plain cells are enough inside them.

#![allow(non_snake_case)] // the interfaces keep the names they have in VST3

use std::cell::{Cell, RefCell, UnsafeCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, c_void};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComWrapper, Interface};

/// The name of a value in a message.
type AttrID = *const std::ffi::c_char;

pub const HOST_NAME: &str = "Compose Chamber";

/// A raw interface pointer on one of our objects, for handing to a plugin. It is
/// borrowed: the wrapper must outlive its use.
pub fn raw<C: Class, I: Interface>(object: &ComWrapper<C>) -> *mut I {
    object.as_com_ref::<I>().map_or(std::ptr::null_mut(), |r| r.as_ptr())
}

/// Write a string into one of VST3's fixed UTF-16 fields.
pub fn to_string128(text: &str, out: &mut String128) {
    let mut i = 0;
    for unit in text.encode_utf16().take(out.len() - 1) {
        out[i] = unit;
        i += 1;
    }
    out[i] = 0;
}

pub fn from_string128(text: &[TChar]) -> String {
    let len = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..len])
}

pub fn from_chars(text: &[char8]) -> String {
    let bytes: Vec<u8> = text.iter().take_while(|c| **c != 0).map(|c| *c as u8).collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

// ---- host application ----

pub struct HostApp;

impl Class for HostApp {
    type Interfaces = (IHostApplication,);
}

impl IHostApplicationTrait for HostApp {
    unsafe fn getName(&self, name: *mut String128) -> tresult {
        if name.is_null() {
            return kInvalidArgument;
        }
        to_string128(HOST_NAME, unsafe { &mut *name });
        kResultOk
    }

    unsafe fn createInstance(&self, cid: *mut TUID, _iid: *mut TUID, obj: *mut *mut c_void) -> tresult {
        if cid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        // The two things a plugin may ask the host to make: a message for its other
        // half, and a list of values to put in one.
        let class: [u8; 16] = unsafe { *cid }.map(|b| b as u8);
        let made = if class == <IMessage as Interface>::IID {
            Message::new().to_com_ptr::<IMessage>().map(|p| p.into_raw() as *mut c_void)
        } else if class == <IAttributeList as Interface>::IID {
            AttributeList::new().to_com_ptr::<IAttributeList>().map(|p| p.into_raw() as *mut c_void)
        } else {
            None
        };
        unsafe { *obj = made.unwrap_or(std::ptr::null_mut()) };
        if made.is_some() { kResultOk } else { kNotImplemented }
    }
}

// ---- messages between a plugin's two halves ----

enum Attribute {
    Int(int64),
    Float(f64),
    /// With its closing zero.
    String(Vec<TChar>),
    Binary(Vec<u8>),
}

/// Named values. The plugin fills it in one half and reads it in the other.
pub struct AttributeList {
    values: RefCell<HashMap<Vec<u8>, Attribute>>,
}

impl AttributeList {
    fn new() -> ComWrapper<AttributeList> {
        ComWrapper::new(AttributeList { values: RefCell::new(HashMap::new()) })
    }

    fn set(&self, id: AttrID, value: Attribute) -> tresult {
        if id.is_null() {
            return kInvalidArgument;
        }
        let key = unsafe { CStr::from_ptr(id) }.to_bytes().to_vec();
        self.values.borrow_mut().insert(key, value);
        kResultOk
    }

    fn get<R>(&self, id: AttrID, read: impl FnOnce(&Attribute) -> Option<R>) -> Option<R> {
        if id.is_null() {
            return None;
        }
        read(self.values.borrow().get(unsafe { CStr::from_ptr(id) }.to_bytes())?)
    }
}

impl Class for AttributeList {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for AttributeList {
    unsafe fn setInt(&self, id: AttrID, value: int64) -> tresult {
        self.set(id, Attribute::Int(value))
    }

    unsafe fn getInt(&self, id: AttrID, value: *mut int64) -> tresult {
        match self.get(id, |a| if let Attribute::Int(v) = a { Some(*v) } else { None }) {
            Some(v) if !value.is_null() => {
                unsafe { *value = v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setFloat(&self, id: AttrID, value: f64) -> tresult {
        self.set(id, Attribute::Float(value))
    }

    unsafe fn getFloat(&self, id: AttrID, value: *mut f64) -> tresult {
        match self.get(id, |a| if let Attribute::Float(v) = a { Some(*v) } else { None }) {
            Some(v) if !value.is_null() => {
                unsafe { *value = v };
                kResultOk
            }
            _ => kResultFalse,
        }
    }

    unsafe fn setString(&self, id: AttrID, string: *const TChar) -> tresult {
        if string.is_null() {
            return kInvalidArgument;
        }
        let mut text = Vec::new();
        unsafe {
            let mut at = string;
            while *at != 0 {
                text.push(*at);
                at = at.add(1);
            }
        }
        text.push(0);
        self.set(id, Attribute::String(text))
    }

    unsafe fn getString(&self, id: AttrID, string: *mut TChar, sizeInBytes: uint32) -> tresult {
        let room = sizeInBytes as usize / std::mem::size_of::<TChar>();
        if string.is_null() || room == 0 {
            return kInvalidArgument;
        }
        let copied = self.get(id, |a| {
            let Attribute::String(text) = a else { return None };
            let n = (text.len() - 1).min(room - 1);
            unsafe {
                std::ptr::copy_nonoverlapping(text.as_ptr(), string, n);
                *string.add(n) = 0;
            }
            Some(())
        });
        if copied.is_some() { kResultOk } else { kResultFalse }
    }

    unsafe fn setBinary(&self, id: AttrID, data: *const c_void, sizeInBytes: uint32) -> tresult {
        if data.is_null() && sizeInBytes > 0 {
            return kInvalidArgument;
        }
        let bytes = if sizeInBytes == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(data as *const u8, sizeInBytes as usize) }.to_vec() };
        self.set(id, Attribute::Binary(bytes))
    }

    unsafe fn getBinary(&self, id: AttrID, data: *mut *const c_void, sizeInBytes: *mut uint32) -> tresult {
        if data.is_null() || sizeInBytes.is_null() {
            return kInvalidArgument;
        }
        // The bytes stay where they are until the value is set again.
        match self.get(id, |a| if let Attribute::Binary(b) = a { Some((b.as_ptr(), b.len())) } else { None }) {
            Some((ptr, len)) => {
                unsafe {
                    *data = ptr as *const c_void;
                    *sizeInBytes = len as uint32;
                }
                kResultOk
            }
            None => kResultFalse,
        }
    }
}

pub struct Message {
    id: RefCell<CString>,
    attributes: ComWrapper<AttributeList>,
}

impl Message {
    fn new() -> ComWrapper<Message> {
        ComWrapper::new(Message { id: RefCell::new(CString::default()), attributes: AttributeList::new() })
    }
}

impl Class for Message {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for Message {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.borrow().as_ptr()
    }

    unsafe fn setMessageID(&self, id: FIDString) {
        let id = if id.is_null() { CString::default() } else { unsafe { CStr::from_ptr(id) }.to_owned() };
        *self.id.borrow_mut() = id;
    }

    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        raw(&self.attributes)
    }
}

// ---- a stream over bytes in memory, for plugin state ----

#[derive(Default)]
pub struct Stream {
    data: RefCell<Vec<u8>>,
    pos: Cell<usize>,
}

impl Stream {
    pub fn new(data: Vec<u8>) -> ComWrapper<Stream> {
        ComWrapper::new(Stream { data: RefCell::new(data), pos: Cell::new(0) })
    }

    pub fn take(&self) -> Vec<u8> {
        self.pos.set(0);
        std::mem::take(&mut *self.data.borrow_mut())
    }

    pub fn rewind(&self) {
        self.pos.set(0);
    }
}

impl Class for Stream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for Stream {
    unsafe fn read(&self, buffer: *mut c_void, numBytes: int32, numBytesRead: *mut int32) -> tresult {
        let data = self.data.borrow();
        let pos = self.pos.get().min(data.len());
        let n = (numBytes.max(0) as usize).min(data.len() - pos);
        if n > 0 && !buffer.is_null() {
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(pos), buffer as *mut u8, n) };
        }
        self.pos.set(pos + n);
        if !numBytesRead.is_null() {
            unsafe { *numBytesRead = n as int32 };
        }
        kResultOk
    }

    unsafe fn write(&self, buffer: *mut c_void, numBytes: int32, numBytesWritten: *mut int32) -> tresult {
        let n = numBytes.max(0) as usize;
        if n > 0 && buffer.is_null() {
            return kInvalidArgument;
        }
        let mut data = self.data.borrow_mut();
        let pos = self.pos.get();
        if data.len() < pos + n {
            data.resize(pos + n, 0);
        }
        if n > 0 {
            unsafe { std::ptr::copy_nonoverlapping(buffer as *const u8, data.as_mut_ptr().add(pos), n) };
        }
        self.pos.set(pos + n);
        if !numBytesWritten.is_null() {
            unsafe { *numBytesWritten = n as int32 };
        }
        kResultOk
    }

    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let len = self.data.borrow().len() as i64;
        let base = match mode {
            0 => 0,
            1 => self.pos.get() as i64,
            2 => len,
            _ => return kInvalidArgument,
        };
        let to = base.saturating_add(pos).max(0);
        self.pos.set(to as usize);
        if !result.is_null() {
            unsafe { *result = to };
        }
        kResultOk
    }

    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        unsafe { *pos = self.pos.get() as int64 };
        kResultOk
    }
}

// ---- events for one block ----

/// The notes of one block. Memory is taken once; a full list refuses more.
pub struct EventList {
    events: UnsafeCell<Vec<Event>>,
}

impl EventList {
    pub fn new(capacity: usize) -> ComWrapper<EventList> {
        ComWrapper::new(EventList { events: UnsafeCell::new(Vec::with_capacity(capacity)) })
    }

    #[allow(clippy::mut_from_ref)]
    fn list(&self) -> &mut Vec<Event> {
        // Only the thread that is processing touches the list.
        unsafe { &mut *self.events.get() }
    }

    pub fn clear(&self) {
        self.list().clear();
    }

    pub fn push(&self, event: Event) -> bool {
        let list = self.list();
        if list.len() == list.capacity() {
            return false;
        }
        list.push(event);
        true
    }
}

impl Class for EventList {
    type Interfaces = (IEventList,);
}

impl IEventListTrait for EventList {
    unsafe fn getEventCount(&self) -> int32 {
        self.list().len() as int32
    }

    unsafe fn getEvent(&self, index: int32, e: *mut Event) -> tresult {
        match self.list().get(index.max(0) as usize) {
            Some(event) if index >= 0 && !e.is_null() => {
                unsafe { *e = *event };
                kResultOk
            }
            _ => kInvalidArgument,
        }
    }

    unsafe fn addEvent(&self, e: *mut Event) -> tresult {
        if e.is_null() {
            return kInvalidArgument;
        }
        if self.push(unsafe { *e }) { kResultOk } else { kResultFalse }
    }
}

// ---- parameter changes for one block ----

/// Points one parameter can take in a block. Later ones replace the last.
const POINTS: usize = 16;
/// Parameters that can change in one block. The rest wait for the next.
pub const QUEUES: usize = 64;

pub struct ParamQueue {
    id: Cell<ParamID>,
    len: Cell<usize>,
    points: UnsafeCell<[(int32, ParamValue); POINTS]>,
}

impl ParamQueue {
    #[allow(clippy::mut_from_ref)]
    fn points(&self) -> &mut [(int32, ParamValue); POINTS] {
        unsafe { &mut *self.points.get() }
    }

    fn add(&self, offset: int32, value: ParamValue) {
        let len = self.len.get();
        let points = self.points();
        if len > 0 && (len == POINTS || points[len - 1].0 >= offset) {
            // Full, or the same moment again: the newest value wins.
            points[len - 1] = (offset.max(points[len - 1].0), value);
        } else {
            points[len] = (offset, value);
            self.len.set(len + 1);
        }
    }
}

impl Class for ParamQueue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for ParamQueue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id.get()
    }

    unsafe fn getPointCount(&self) -> int32 {
        self.len.get() as int32
    }

    unsafe fn getPoint(&self, index: int32, sampleOffset: *mut int32, value: *mut ParamValue) -> tresult {
        if index < 0 || index as usize >= self.len.get() || sampleOffset.is_null() || value.is_null() {
            return kInvalidArgument;
        }
        let (offset, v) = self.points()[index as usize];
        unsafe {
            *sampleOffset = offset;
            *value = v;
        }
        kResultOk
    }

    unsafe fn addPoint(&self, sampleOffset: int32, value: ParamValue, index: *mut int32) -> tresult {
        self.add(sampleOffset, value);
        if !index.is_null() {
            unsafe { *index = self.len.get() as int32 - 1 };
        }
        kResultOk
    }
}

pub struct ParamChanges {
    queues: Vec<ComWrapper<ParamQueue>>,
    used: Cell<usize>,
}

impl ParamChanges {
    pub fn new() -> ComWrapper<ParamChanges> {
        let queues = (0..QUEUES)
            .map(|_| ComWrapper::new(ParamQueue { id: Cell::new(0), len: Cell::new(0), points: UnsafeCell::new([(0, 0.0); POINTS]) }))
            .collect();
        ComWrapper::new(ParamChanges { queues, used: Cell::new(0) })
    }

    pub fn clear(&self) {
        self.used.set(0);
    }

    /// Whether another parameter still fits in this block.
    pub fn has_room(&self) -> bool {
        self.used.get() < self.queues.len()
    }

    /// Set a parameter at a frame of the block. `false` if the block is full.
    pub fn add(&self, id: ParamID, offset: int32, value: ParamValue) -> bool {
        let used = self.used.get();
        let queue = match self.queues[..used].iter().find(|q| q.id.get() == id) {
            Some(q) => q,
            None if used < self.queues.len() => {
                let q = &self.queues[used];
                q.id.set(id);
                q.len.set(0);
                self.used.set(used + 1);
                q
            }
            None => return false,
        };
        queue.add(offset, value);
        true
    }
}

impl Class for ParamChanges {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for ParamChanges {
    unsafe fn getParameterCount(&self) -> int32 {
        self.used.get() as int32
    }

    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        if index < 0 || index as usize >= self.used.get() {
            return std::ptr::null_mut();
        }
        raw(&self.queues[index as usize])
    }

    unsafe fn addParameterData(&self, _id: *const ParamID, _index: *mut int32) -> *mut IParamValueQueue {
        // These are changes going in to the plugin; it has nothing to add to them.
        std::ptr::null_mut()
    }
}

// ---- what the plugin's own controls tell the host ----

/// A parameter set from outside the audio thread, on its way to it.
pub type ParamMove = (ParamID, ParamValue);

/// The plugin calls this from its own controls, and some plugins from threads of
/// their own, so unlike the other objects here it is safe to share.
pub struct Handler {
    /// To the audio thread.
    moves: Mutex<rtrb::Producer<ParamMove>>,
    /// `RestartFlags` the plugin has raised since they were last read.
    pub restart: AtomicI32,
    /// A setting was changed since this was last cleared.
    pub edited: AtomicBool,
}

impl Handler {
    pub fn new(moves: rtrb::Producer<ParamMove>) -> ComWrapper<Handler> {
        ComWrapper::new(Handler { moves: Mutex::new(moves), restart: AtomicI32::new(0), edited: AtomicBool::new(false) })
    }

    /// Pass a parameter on to the audio thread. Lost if its queue is full.
    pub fn send(&self, id: ParamID, value: ParamValue) {
        if let Ok(mut tx) = self.moves.lock() {
            let _ = tx.push((id, value));
        }
        self.edited.store(true, Ordering::Relaxed);
    }
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn performEdit(&self, id: ParamID, valueNormalized: ParamValue) -> tresult {
        self.send(id, valueNormalized);
        kResultOk
    }

    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }

    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        self.restart.fetch_or(flags, Ordering::Relaxed);
        self.edited.store(true, Ordering::Relaxed);
        kResultOk
    }
}
