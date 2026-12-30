// SPDX-License-Identifier: AGPL-3.0-or-later
//! The LFOs' rate lights: `oscairn.widget-data/draft-1` with a feed for each `led` of `Layouts/matriarch.json`.
//!
//! The plugin SDK has no hook for the extension, so an instance is the SDK's `clap_plugin` copied into a [`Lit`] that
//! answers for this one too. The SDK finds its own instance by `plugin_data`, which the copy keeps.

use crate::FACTORY;
use oscairn_plugin::clap_sys::factory::plugin_factory::{clap_plugin_factory, CLAP_PLUGIN_FACTORY_ID};
use oscairn_plugin::clap_sys::host::clap_host;
use oscairn_plugin::clap_sys::plugin::{clap_plugin, clap_plugin_descriptor};
use oscairn_plugin::Host;
use std::cell::RefCell;
use std::ffi::{c_char, c_void, CStr};
use std::ptr::null;
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Arc;

pub const EXTENSION: &CStr = c"oscairn.widget-data/draft-1";
/// The feeds, their ids their places here: one number each, how bright the light is from 0 to 1.
pub const FEEDS: [&str; 2] = ["mod-lfo", "util-lfo"];

/// `oscairn_feed_info_t` (widget-data.h).
#[repr(C)]
pub struct FeedInfo {
    pub id: u32,
    pub name: [c_char; 64],
    pub max_length: u32,
    pub follows: u32,
}

/// OSCAIRN_FEED_FOLLOWS_PARAMETERS: the host reads the feed by itself for as long as it shows it.
const FOLLOWS_PARAMETERS: u32 = 0;

/// `oscairn_plugin_widget_data_t` (widget-data.h).
#[repr(C)]
pub struct WidgetData {
    pub feed_count: Option<unsafe extern "C" fn(*const clap_plugin) -> u32>,
    pub feed: Option<unsafe extern "C" fn(*const clap_plugin, u32, *mut FeedInfo) -> bool>,
    pub feed_read: Option<unsafe extern "C" fn(*const clap_plugin, u32, *mut f32, u32) -> u32>,
}

static WIDGET_DATA: WidgetData = WidgetData { feed_count: Some(feed_count), feed: Some(feed), feed_read: Some(feed_read) };

/// How long a read keeps the plugin awake, in samples: a quarter of a second at 192 kHz, several reads.
const WATCHED: u32 = 48_000;

/// What the audio thread hands the feeds. While they are read a silent plugin does not sleep: its LFOs run on.
/// shortcut: a light shows the LFO at the moment it is read, at most 30 times a second, so one faster than about 15 Hz
/// flickers at another rate; the mean over the time between reads if that is not enough.
pub struct Lights {
    host: Host,
    levels: [AtomicU32; FEEDS.len()],
    watched: AtomicU32,
}

thread_local! {
    /// The lights of the plugin the SDK is making in [`init`], on this thread.
    static MADE: RefCell<Option<Arc<Lights>>> = const { RefCell::new(None) };
}

impl Lights {
    pub(crate) fn new(host: Host) -> Arc<Self> {
        let lights = Arc::new(Self { host, levels: Default::default(), watched: AtomicU32::new(0) });
        MADE.set(Some(lights.clone()));
        lights
    }

    /// [audio-thread] After a block of `frames`.
    pub(crate) fn publish(&self, levels: [f32; FEEDS.len()], frames: usize) {
        for (to, level) in self.levels.iter().zip(levels) {
            to.store(level.to_bits(), Relaxed);
        }
        let _ = self.watched.fetch_update(Relaxed, Relaxed, |left| Some(left.saturating_sub(frames as u32)));
    }

    pub(crate) fn watched(&self) -> bool {
        self.watched.load(Relaxed) > 0
    }

    fn read(&self, feed: usize) -> Option<f32> {
        let level = f32::from_bits(self.levels.get(feed)?.load(Relaxed));
        if self.watched.swap(WATCHED, Relaxed) == 0 {
            self.host.request_process();
        }
        Some(level)
    }
}

/// An instance as the host has it.
#[repr(C)]
struct Lit {
    raw: clap_plugin, // first: the host's pointer to it is a pointer to the Lit
    sdk: *const clap_plugin,
    /// From `init` on.
    lights: Option<Arc<Lights>>,
}

static LIT_FACTORY: clap_plugin_factory =
    clap_plugin_factory { get_plugin_count: Some(count), get_plugin_descriptor: Some(descriptor), create_plugin: Some(create) };

/// # Safety
/// `id` is null or a NUL-terminated string.
pub(crate) unsafe fn factory(id: *const c_char) -> *const c_void {
    // SAFETY: `id` is non-null and NUL-terminated per caller's contract.
    if !id.is_null() && unsafe { CStr::from_ptr(id) } == CLAP_PLUGIN_FACTORY_ID {
        return std::ptr::from_ref(&LIT_FACTORY).cast();
    }
    // SAFETY: the caller's.
    unsafe { FACTORY.get(id) }
}

fn sdk_factory() -> &'static clap_plugin_factory {
    // SAFETY: the SDK's 'static factory, given for this id.
    unsafe { &*FACTORY.get(CLAP_PLUGIN_FACTORY_ID.as_ptr()).cast::<clap_plugin_factory>() }
}

unsafe extern "C" fn count(_: *const clap_plugin_factory) -> u32 {
    let f = sdk_factory();
    // SAFETY: the SDK's own factory.
    f.get_plugin_count.map_or(0, |count| unsafe { count(f) })
}

unsafe extern "C" fn descriptor(_: *const clap_plugin_factory, index: u32) -> *const clap_plugin_descriptor {
    let f = sdk_factory();
    // SAFETY: as count.
    f.get_plugin_descriptor.map_or(null(), |descriptor| unsafe { descriptor(f, index) })
}

unsafe extern "C" fn create(_: *const clap_plugin_factory, host: *const clap_host, id: *const c_char) -> *const clap_plugin {
    let f = sdk_factory();
    // SAFETY: as count, with the host's own arguments.
    let sdk = f.create_plugin.map_or(null(), |create| unsafe { create(f, host, id) });
    // SAFETY: null or the plugin just made.
    let Some(p) = (unsafe { sdk.as_ref() }) else {
        return null();
    };
    let raw = clap_plugin { init: Some(init), destroy: Some(destroy), get_extension: Some(get_extension), ..*p };
    Box::into_raw(Box::new(Lit { raw, sdk, lights: None })).cast()
}

unsafe extern "C" fn init(p: *const clap_plugin) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: the host passes back our Lit, and calls init before anything else reaches it (CLAP).
    let lit = unsafe { &mut *p.cast_mut().cast::<Lit>() };
    // SAFETY: the SDK's live plugin.
    let ok = unsafe { (*lit.sdk).init.is_some_and(|init| init(lit.sdk)) };
    lit.lights = MADE.take();
    ok
}

unsafe extern "C" fn destroy(p: *const clap_plugin) {
    if p.is_null() {
        return;
    }
    // SAFETY: our Lit, destroyed once (CLAP); nothing reaches it after this.
    let lit = unsafe { Box::from_raw(p.cast_mut().cast::<Lit>()) };
    // SAFETY: the SDK's live plugin, likewise.
    unsafe {
        if let Some(destroy) = (*lit.sdk).destroy {
            destroy(lit.sdk)
        }
    }
}

unsafe extern "C" fn get_extension(p: *const clap_plugin, id: *const c_char) -> *const c_void {
    if p.is_null() {
        return null();
    }
    // SAFETY: null or the host's NUL-terminated id.
    if !id.is_null() && unsafe { CStr::from_ptr(id) } == EXTENSION {
        return std::ptr::from_ref(&WIDGET_DATA).cast();
    }
    // SAFETY: our live Lit, and the SDK's live plugin.
    unsafe {
        let sdk = (*p.cast::<Lit>()).sdk;
        (*sdk).get_extension.map_or(null(), |get| get(sdk, id))
    }
}

unsafe extern "C" fn feed_count(_: *const clap_plugin) -> u32 {
    FEEDS.len() as u32
}

unsafe extern "C" fn feed(_: *const clap_plugin, index: u32, info: *mut FeedInfo) -> bool {
    if info.is_null() {
        return false;
    }
    let Some(text) = FEEDS.get(index as usize) else {
        return false;
    };
    let mut name = [0; 64];
    for (to, from) in name.iter_mut().zip(text.bytes()) {
        *to = from as c_char;
    }
    // SAFETY: the host's struct to fill.
    unsafe { info.write(FeedInfo { id: index, name, max_length: 1, follows: FOLLOWS_PARAMETERS }) };
    true
}

unsafe extern "C" fn feed_read(p: *const clap_plugin, id: u32, out: *mut f32, capacity: u32) -> u32 {
    if p.is_null() || out.is_null() || capacity == 0 {
        return 0;
    }
    // SAFETY: our live Lit, past its init.
    let lights = unsafe { &(*p.cast::<Lit>()).lights };
    match lights.as_ref().and_then(|l| l.read(id as usize)) {
        Some(level) => {
            // SAFETY: the host's room for `capacity` floats (`capacity > 0`).
            unsafe { out.write(level) };
            1
        }
        None => 0,
    }
}

const _: () = assert!(size_of::<FeedInfo>() == 76 && size_of::<WidgetData>() == 3 * size_of::<usize>());
