//! Optional libmpv 2 client and software render API. Each decoder and its
//! render context stay on the worker thread that created them.
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use libloading::Library;

use crate::graphics::Raster;

type Handle = *mut c_void;
type Str = *const c_char;

#[repr(C)]
struct Param(c_int, Handle);

#[repr(C)]
struct Event {
    id: c_int,
    error: c_int,
    userdata: u64,
    data: Handle,
}

#[repr(C)]
struct Property {
    name: Str,
    format: c_int,
    data: Handle,
}

struct Api {
    create: unsafe extern "C" fn() -> Handle,
    initialize: unsafe extern "C" fn(Handle) -> c_int,
    set_option: unsafe extern "C" fn(Handle, Str, Str) -> c_int,
    observe: unsafe extern "C" fn(Handle, u64, Str, c_int) -> c_int,
    command: unsafe extern "C" fn(Handle, u64, *const Str) -> c_int,
    wait: unsafe extern "C" fn(Handle, f64) -> *const Event,
    destroy: unsafe extern "C" fn(Handle),
    context: unsafe extern "C" fn(*mut Handle, Handle, *mut Param) -> c_int,
    render: unsafe extern "C" fn(Handle, *mut Param) -> c_int,
    update: unsafe extern "C" fn(Handle) -> u64,
    free: unsafe extern "C" fn(Handle),
    _library: Library,
}

impl Api {
    fn load() -> Result<Self> {
        #[cfg(target_os = "macos")]
        let name = "libmpv.2.dylib";
        #[cfg(not(target_os = "macos"))]
        let name = "libmpv.so.2";
        // Signatures follow mpv/client.h and mpv/render.h. The library
        // outlives all function pointers and is never unloaded mid-call.
        unsafe {
            let lib = Library::new(name)?;
            Ok(Self {
                create: *lib.get(b"mpv_create")?,
                initialize: *lib.get(b"mpv_initialize")?,
                set_option: *lib.get(b"mpv_set_option_string")?,
                observe: *lib.get(b"mpv_observe_property")?,
                command: *lib.get(b"mpv_command_async")?,
                wait: *lib.get(b"mpv_wait_event")?,
                destroy: *lib.get(b"mpv_terminate_destroy")?,
                context: *lib.get(b"mpv_render_context_create")?,
                render: *lib.get(b"mpv_render_context_render")?,
                update: *lib.get(b"mpv_render_context_update")?,
                free: *lib.get(b"mpv_render_context_free")?,
                _library: lib,
            })
        }
    }
}

pub(super) struct Player {
    api: &'static Api,
    client: Handle,
    context: Handle,
    pub width: f64,
    pub height: f64,
    pub duration: f64,
    pub position: f64,
    pub ended: bool,
}

impl Drop for Player {
    fn drop(&mut self) {
        // mpv requires releasing the render context before the client.
        unsafe {
            if !self.context.is_null() {
                (self.api.free)(self.context);
            }
            (self.api.destroy)(self.client);
        }
    }
}

fn check(status: c_int) -> Result<()> {
    ensure!(status >= 0, "libmpv error {status}");
    Ok(())
}

impl Player {
    pub fn open(path: &Path, format: &CStr) -> Result<Self> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        let api = API
            .get_or_init(|| Api::load().ok())
            .as_ref()
            .context("libmpv 2 unavailable")?;
        ensure!(path.is_absolute() && path.is_file(), "Expected local file");
        let path = CString::new(path.as_os_str().as_bytes())?;
        let client = unsafe { (api.create)() };
        ensure!(!client.is_null(), "Cannot create mpv client");
        let mut player = Self {
            api,
            client,
            context: null_mut(),
            width: 0.,
            height: 0.,
            duration: 0.,
            position: 0.,
            ended: false,
        };
        for (key, value) in [
            (c"config", c"no"),
            (c"load-scripts", c"no"),
            (c"autoload-files", c"no"),
            (c"access-references", c"no"),
            (c"demuxer", c"lavf"),
            (c"demuxer-lavf-format", format),
            (c"demuxer-lavf-o", c"protocol_whitelist=none"),
            (c"audio", c"no"),
            (c"sub", c"no"),
            (c"vo", c"libmpv"),
            (c"pause", c"yes"),
            (c"keep-open", c"yes"),
            (c"osd-level", c"0"),
            (c"vd-lavc-threads", c"2"),
        ] {
            check(unsafe {
                (api.set_option)(client, key.as_ptr(), value.as_ptr())
            })
            .with_context(|| format!("Setting {key:?}"))?;
        }
        check(unsafe { (api.initialize)(client) })?;
        let mut params = [
            Param(1, c"sw".as_ptr().cast_mut().cast()),
            Param(0, null_mut()),
        ];
        let mut context = null_mut();
        check(unsafe {
            (api.context)(&mut context, client, params.as_mut_ptr())
        })?;
        player.context = context;
        for (id, name, kind) in [
            (1, c"dwidth", 5),
            (2, c"dheight", 5),
            (3, c"duration", 5),
            (4, c"time-pos", 5),
            (5, c"eof-reached", 3),
        ] {
            check(unsafe { (api.observe)(client, id, name.as_ptr(), kind) })?;
        }
        player.command(&[c"loadfile", &path])?;
        Ok(player)
    }

    pub fn command(&self, args: &[&CStr]) -> Result<()> {
        let mut argv: Vec<_> = args.iter().map(|s| s.as_ptr()).collect();
        argv.push(null());
        check(unsafe { (self.api.command)(self.client, 0, argv.as_ptr()) })
    }

    // Copy property values before the next wait invalidates the event.
    fn event(&mut self) -> Result<c_int> {
        let ev = unsafe { &*(self.api.wait)(self.client, 0.) };
        match ev.id {
            1 | 7 => anyhow::bail!("Video closed"), // SHUTDOWN, END_FILE
            5 => check(ev.error)?,                  // COMMAND_REPLY
            22 => {
                let prop = unsafe { &*ev.data.cast::<Property>() };
                // MPV_FORMAT_DOUBLE and MPV_FORMAT_FLAG respectively.
                if prop.format == 5 {
                    let n = unsafe { *prop.data.cast::<f64>() };
                    match ev.userdata {
                        1 => self.width = n,
                        2 => self.height = n,
                        3 => self.duration = n,
                        4 => self.position = n,
                        _ => (),
                    }
                } else if prop.format == 3 && ev.userdata == 5 {
                    self.ended = unsafe { *prop.data.cast::<c_int>() != 0 };
                }
            }
            _ => (),
        }
        Ok(ev.id)
    }

    pub fn poll(&mut self) -> Result<()> {
        while self.event()? != 0 {}
        Ok(())
    }

    pub fn seek(&self, seconds: f64) -> Result<()> {
        let time = CString::new(seconds.to_string())?;
        self.command(&[c"seek", &time, c"absolute+exact"])
    }

    pub fn wait_ready(&mut self, current: &impl Fn() -> bool) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut ready = false;
        while current() && Instant::now() < deadline {
            match self.event()? {
                0 => std::thread::sleep(Duration::from_millis(5)),
                21 => ready = true, // PLAYBACK_RESTART
                _ => (),
            }
            if ready
                && self.width > 0.
                && self.height > 0.
                && self.duration > 0.
            {
                return self.poll();
            }
        }
        anyhow::bail!("Video load cancelled or timed out")
    }

    pub fn updated(&self) -> bool {
        unsafe { (self.api.update)(self.context) & 1 != 0 }
    }

    pub fn frame(&self, width: u32, height: u32) -> Result<Raster> {
        let mut size = [width as c_int, height as c_int];
        let mut stride = width as usize * 4;
        // rgb0 requires pixel-aligned storage. Convert its unused byte
        // to opaque alpha before publishing the frame.
        let mut pixels = vec![0u32; width as usize * height as usize];
        let mut params = [
            Param(17, size.as_mut_ptr().cast()),
            Param(18, c"rgb0".as_ptr().cast_mut().cast()),
            Param(19, (&raw mut stride).cast()),
            Param(20, pixels.as_mut_ptr().cast()),
            Param(0, null_mut()),
        ];
        check(unsafe { (self.api.render)(self.context, params.as_mut_ptr()) })?;
        for pixel in &mut pixels {
            *pixel |= u32::from_ne_bytes([0, 0, 0, 255]);
        }
        Ok(Raster {
            width,
            height,
            rgba: bytemuck::cast_slice(&pixels).to_vec(),
        })
    }
}
