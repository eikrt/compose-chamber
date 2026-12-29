//! Plugins' own windows.
//!
//! On Linux a VST3 plugin draws its editor into an X11 window the host gives it, and
//! asks the host to call it back when its files have something to read and when its
//! timers are due (the "run loop"). So each editor gets a top-level X11 window of its
//! own, beside the program's main window, and the [`Desk`] keeps them all and has to
//! be pumped regularly from the thread the plugins were made on.
//!
//! Under Wayland the windows go through XWayland; without an X server there are no
//! editors, and the plugins' settings are still to be had as plain parameters.

#![allow(non_snake_case)] // the interfaces keep the names they have in VST3

use crate::com::raw;
use crate::instance::Instance;
use anyhow::{Context, Result, bail};
use cc_score::Id;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::{Duration, Instant};
use vst3::Steinberg::Linux::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper};
use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

/// The largest an editor is allowed to make its window.
const MAX_SIDE: i32 = 8192;

struct Timer {
    handler: ComPtr<ITimerHandler>,
    every: Duration,
    due: Instant,
}

/// What the plugins have asked to be called back for.
#[derive(Default)]
struct Loop {
    files: Vec<(ComPtr<IEventHandler>, FileDescriptor)>,
    timers: Vec<Timer>,
}

/// One editor's side of the host: where the plugin asks for its window to be
/// resized, and where it finds the run loop.
struct Frame {
    x: Rc<RustConnection>,
    window: Window,
    /// The size the window was last given, by either side.
    size: Rc<Cell<(i32, i32)>>,
    run: Rc<RefCell<Loop>>,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}

fn side(length: i32) -> u32 {
    length.clamp(1, MAX_SIDE) as u32
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, view: *mut IPlugView, newSize: *mut ViewRect) -> tresult {
        let (Some(view), false) = (unsafe { ComRef::from_raw(view) }, newSize.is_null()) else { return kInvalidArgument };
        let rect = unsafe { *newSize };
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        self.size.set((w, h));
        let _ = self.x.configure_window(self.window, &ConfigureWindowAux::new().width(side(w)).height(side(h)));
        let _ = self.x.flush();
        unsafe { view.onSize(newSize) };
        kResultOk
    }
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, handler: *mut IEventHandler, fd: FileDescriptor) -> tresult {
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        self.run.borrow_mut().files.push((handler.to_com_ptr(), fd));
        kResultOk
    }

    unsafe fn unregisterEventHandler(&self, handler: *mut IEventHandler) -> tresult {
        let mut run = self.run.borrow_mut();
        let before = run.files.len();
        run.files.retain(|(h, _)| h.as_ptr() != handler);
        if run.files.len() < before { kResultOk } else { kResultFalse }
    }

    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, milliseconds: TimerInterval) -> tresult {
        let Some(handler) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        let every = Duration::from_millis(milliseconds.max(1));
        self.run.borrow_mut().timers.push(Timer { handler: handler.to_com_ptr(), every, due: Instant::now() + every });
        kResultOk
    }

    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        let mut run = self.run.borrow_mut();
        let before = run.timers.len();
        run.timers.retain(|t| t.handler.as_ptr() != handler);
        if run.timers.len() < before { kResultOk } else { kResultFalse }
    }
}

/// An open editor: the plugin's view in a window of ours.
struct Editor {
    view: ComPtr<IPlugView>,
    _frame: ComWrapper<Frame>,
    x: Rc<RustConnection>,
    window: Window,
    size: Rc<Cell<(i32, i32)>>,
    resizable: bool,
}

impl Drop for Editor {
    fn drop(&mut self) {
        unsafe {
            self.view.setFrame(std::ptr::null_mut());
            self.view.removed();
        }
        let _ = self.x.destroy_window(self.window);
        let _ = self.x.flush();
    }
}

/// The open editors and the run loop that keeps them alive.
pub struct Desk {
    x: Rc<RustConnection>,
    root: Window,
    wm_protocols: Atom,
    wm_delete: Atom,
    net_wm_name: Atom,
    utf8_string: Atom,
    run: Rc<RefCell<Loop>>,
    editors: HashMap<Id, Editor>,
}

impl Desk {
    /// Connect to the X server. Fails where there is none.
    pub fn new() -> Result<Desk> {
        let (x, screen) = x11rb::connect(None).context("plugin windows need an X server (XWayland under Wayland)")?;
        let root = x.setup().roots[screen].root;
        let atom = |name: &[u8]| -> Result<Atom> { Ok(x.intern_atom(false, name)?.reply()?.atom) };
        Ok(Desk {
            root,
            wm_protocols: atom(b"WM_PROTOCOLS")?,
            wm_delete: atom(b"WM_DELETE_WINDOW")?,
            net_wm_name: atom(b"_NET_WM_NAME")?,
            utf8_string: atom(b"UTF8_STRING")?,
            x: Rc::new(x),
            run: Rc::default(),
            editors: HashMap::new(),
        })
    }

    pub fn is_open(&self, slot: Id) -> bool {
        self.editors.contains_key(&slot)
    }

    pub fn any_open(&self) -> bool {
        !self.editors.is_empty()
    }

    /// Open the editor of a plugin in a window with this title, or bring it to the
    /// front if it is open.
    pub fn open(&mut self, slot: Id, plugin: &Instance, title: &str) -> Result<()> {
        if let Some(editor) = self.editors.get(&slot) {
            self.x.configure_window(editor.window, &ConfigureWindowAux::new().stack_mode(StackMode::ABOVE))?;
            self.x.flush()?;
            return Ok(());
        }
        let view = plugin.create_view().context("the plugin has no window of its own")?;
        unsafe {
            if view.isPlatformTypeSupported(kPlatformTypeX11EmbedWindowID) != kResultOk {
                bail!("the plugin's window cannot be shown on X11");
            }
        }
        let window = self.x.generate_id()?;
        let size = Rc::new(Cell::new((0, 0)));
        let frame = ComWrapper::new(Frame { x: self.x.clone(), window, size: size.clone(), run: self.run.clone() });

        // The frame first: a plugin may ask for its size to be changed as soon as it
        // is asked what it is.
        let mut rect = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe {
            view.setFrame(raw(&frame));
            if view.getSize(&mut rect) != kResultOk {
                rect = ViewRect { left: 0, top: 0, right: 640, bottom: 400 };
            }
        }
        let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
        size.set((w, h));
        let resizable = unsafe { view.canResize() } == kResultOk;

        let made = (|| -> Result<()> {
            let values = CreateWindowAux::new().event_mask(EventMask::STRUCTURE_NOTIFY).background_pixel(0);
            self.x.create_window(x11rb::COPY_DEPTH_FROM_PARENT, window, self.root, 0, 0, side(w) as u16, side(h) as u16, 0, WindowClass::INPUT_OUTPUT, 0, &values)?;
            self.x.change_property32(PropMode::REPLACE, window, self.wm_protocols, AtomEnum::ATOM, &[self.wm_delete])?;
            self.x.change_property8(PropMode::REPLACE, window, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes())?;
            self.x.change_property8(PropMode::REPLACE, window, self.net_wm_name, self.utf8_string, title.as_bytes())?;
            self.x.change_property8(PropMode::REPLACE, window, AtomEnum::WM_CLASS, AtomEnum::STRING, b"compose-chamber\0Compose Chamber\0")?;
            if !resizable {
                let mut hints = WmSizeHints::new();
                hints.min_size = Some((w, h));
                hints.max_size = Some((w, h));
                hints.set_normal_hints(&*self.x, window)?;
            }
            self.x.map_window(window)?;
            // The plugin talks to the server on a line of its own: the window must
            // be there before it is told about it.
            self.x.sync()?;
            Ok(())
        })();
        if let Err(e) = made {
            unsafe { view.setFrame(std::ptr::null_mut()) };
            return Err(e).context("making a window for the plugin");
        }

        let editor = Editor { view, _frame: frame, x: self.x.clone(), window, size, resizable };
        unsafe {
            if editor.view.attached(window as usize as *mut c_void, kPlatformTypeX11EmbedWindowID) != kResultOk {
                bail!("the plugin could not open its window");
            }
        }
        self.editors.insert(slot, editor);
        Ok(())
    }

    pub fn close(&mut self, slot: Id) {
        self.editors.remove(&slot);
    }

    /// Close the editors of the places `keep` does not want.
    pub fn retain(&mut self, keep: impl Fn(Id) -> bool) {
        self.editors.retain(|slot, _| keep(*slot));
    }

    /// Do what is due: windows closed or resized by the user, and the callbacks the
    /// plugins have asked for. To be called often (some sixty times a second is
    /// smooth) while any editor is open.
    pub fn pump(&mut self) {
        // Our own windows.
        while let Ok(Some(event)) = self.x.poll_for_event() {
            match event {
                Event::ClientMessage(e) if e.format == 32 && e.data.as_data32()[0] == self.wm_delete => {
                    self.editors.retain(|_, editor| editor.window != e.window);
                }
                Event::ConfigureNotify(e) => {
                    let Some(editor) = self.editors.values().find(|editor| editor.window == e.window) else { continue };
                    let wanted = (e.width as i32, e.height as i32);
                    if wanted == editor.size.get() {
                        continue;
                    }
                    if !editor.resizable {
                        continue;
                    }
                    // The user dragged the window: let the plugin have its say on
                    // the size, then tell it.
                    let mut rect = ViewRect { left: 0, top: 0, right: wanted.0, bottom: wanted.1 };
                    unsafe {
                        editor.view.checkSizeConstraint(&mut rect);
                        editor.size.set((rect.right - rect.left, rect.bottom - rect.top));
                        editor.view.onSize(&mut rect);
                    }
                    if editor.size.get() != wanted {
                        let (w, h) = editor.size.get();
                        let _ = self.x.configure_window(editor.window, &ConfigureWindowAux::new().width(side(w)).height(side(h)));
                    }
                }
                _ => {}
            }
        }
        let _ = self.x.flush();

        // The plugins' files. The lists are copied first: a callback may well
        // register or unregister something.
        //
        // A file with nothing to read may still have something for its plugin: the
        // X libraries read events ahead while they wait for an answer from the
        // server, and keep them in a queue of their own that cannot be seen from
        // here. A plugin that was sent its first "draw yourself" while it was
        // setting its window up would wait for ever, with a black window. So the
        // files that cannot block (as the X connections are) are handed over every
        // time; the others only when they have something, as a plugin may well
        // sit down and read from them.
        let files: Vec<(ComPtr<IEventHandler>, FileDescriptor)> = self.run.borrow().files.clone();
        if !files.is_empty() {
            let mut polled: Vec<libc::pollfd> = files.iter().map(|(_, fd)| libc::pollfd { fd: *fd, events: libc::POLLIN, revents: 0 }).collect();
            unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as libc::nfds_t, 0) };
            for ((handler, fd), p) in files.iter().zip(&polled) {
                let flags = unsafe { libc::fcntl(*fd, libc::F_GETFL) };
                if p.revents != 0 || (flags != -1 && flags & libc::O_NONBLOCK != 0) {
                    unsafe { handler.onFDIsSet(*fd) };
                }
            }
        }
        // And their timers.
        let now = Instant::now();
        let due: Vec<ComPtr<ITimerHandler>> = self
            .run
            .borrow_mut()
            .timers
            .iter_mut()
            .filter(|t| t.due <= now)
            .map(|t| {
                t.due = now + t.every;
                t.handler.clone()
            })
            .collect();
        for handler in due {
            unsafe { handler.onTimer() };
        }
    }
}
