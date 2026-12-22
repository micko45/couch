#![allow(non_camel_case_types)]
//! Direct C FFI bindings to `libmpv` (API 2.2) and `mpv/render_gl.h`,
//! plus a safe, ergonomic Rust wrapper for playback and OpenGL GLArea embedding.

use anyhow::{anyhow, Result};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_double, c_int, c_void};
use std::ptr;

#[repr(C)]
pub struct mpv_handle {
    _private: [u8; 0],
}

#[repr(C)]
pub struct mpv_render_context {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum mpv_format {
    MPV_FORMAT_NONE = 0,
    MPV_FORMAT_STRING = 1,
    MPV_FORMAT_OSD_STRING = 2,
    MPV_FORMAT_FLAG = 3,
    MPV_FORMAT_INT64 = 4,
    MPV_FORMAT_DOUBLE = 5,
}

#[repr(C)]
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum mpv_render_param_type {
    MPV_RENDER_PARAM_INVALID = 0,
    MPV_RENDER_PARAM_API_TYPE = 1,
    MPV_RENDER_PARAM_OPENGL_INIT_PARAMS = 2,
    MPV_RENDER_PARAM_OPENGL_FBO = 3,
    MPV_RENDER_PARAM_FLIP_Y = 4,
}

#[repr(C)]
pub struct mpv_render_param {
    pub param_type: mpv_render_param_type,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_opengl_init_params {
    pub get_proc_address:
        Option<unsafe extern "C" fn(ctx: *mut c_void, name: *const c_char) -> *mut c_void>,
    pub get_proc_address_ctx: *mut c_void,
}

#[repr(C)]
pub struct mpv_opengl_fbo {
    pub fbo: c_int,
    pub w: c_int,
    pub h: c_int,
    pub internal_format: c_int,
}

#[repr(C)]
pub struct mpv_event {
    pub event_id: c_int,
    pub error: c_int,
    pub reply_userdata: u64,
    pub data: *mut c_void,
}

#[repr(C)]
pub struct mpv_event_end_file {
    pub reason: c_int,
    pub error: c_int,
}

#[repr(C)]
pub struct mpv_event_log_message {
    pub prefix: *const c_char,
    pub level: *const c_char,
    pub text: *const c_char,
    pub log_level: c_int,
}

pub const MPV_EVENT_NONE: c_int = 0;
pub const MPV_EVENT_SHUTDOWN: c_int = 1;
pub const MPV_EVENT_LOG_MESSAGE: c_int = 2;
pub const MPV_EVENT_END_FILE: c_int = 7;
pub const MPV_EVENT_FILE_LOADED: c_int = 8;
pub const MPV_EVENT_PLAYBACK_RESTART: c_int = 21;

pub const MPV_END_FILE_REASON_EOF: c_int = 0;
pub const MPV_END_FILE_REASON_STOP: c_int = 2;
pub const MPV_END_FILE_REASON_QUIT: c_int = 3;
pub const MPV_END_FILE_REASON_ERROR: c_int = 4;

pub const MPV_RENDER_UPDATE_FRAME: u64 = 1 << 0;

extern "C" {
    pub fn mpv_client_api_version() -> u64;
    pub fn mpv_error_string(error: c_int) -> *const c_char;
    pub fn mpv_free(data: *mut c_void);
    pub fn mpv_create() -> *mut mpv_handle;
    pub fn mpv_initialize(ctx: *mut mpv_handle) -> c_int;
    pub fn mpv_terminate_destroy(ctx: *mut mpv_handle);
    pub fn mpv_set_option_string(
        ctx: *mut mpv_handle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_set_property(
        ctx: *mut mpv_handle,
        name: *const c_char,
        format: mpv_format,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_set_property_string(
        ctx: *mut mpv_handle,
        name: *const c_char,
        data: *const c_char,
    ) -> c_int;
    pub fn mpv_get_property(
        ctx: *mut mpv_handle,
        name: *const c_char,
        format: mpv_format,
        data: *mut c_void,
    ) -> c_int;
    pub fn mpv_get_property_string(ctx: *mut mpv_handle, name: *const c_char) -> *mut c_char;
    pub fn mpv_command(ctx: *mut mpv_handle, args: *const *const c_char) -> c_int;
    pub fn mpv_request_log_messages(ctx: *mut mpv_handle, min_level: *const c_char) -> c_int;
    pub fn mpv_wait_event(ctx: *mut mpv_handle, timeout: c_double) -> *mut mpv_event;

    pub fn mpv_render_context_create(
        res: *mut *mut mpv_render_context,
        mpv: *mut mpv_handle,
        params: *mut mpv_render_param,
    ) -> c_int;
    pub fn mpv_render_context_set_update_callback(
        ctx: *mut mpv_render_context,
        callback: Option<unsafe extern "C" fn(cb_ctx: *mut c_void)>,
        callback_ctx: *mut c_void,
    );
    pub fn mpv_render_context_update(ctx: *mut mpv_render_context) -> u64;
    pub fn mpv_render_context_render(
        ctx: *mut mpv_render_context,
        params: *mut mpv_render_param,
    ) -> c_int;
    pub fn mpv_render_context_free(ctx: *mut mpv_render_context);
}

fn mpv_err(code: c_int) -> anyhow::Error {
    let msg = unsafe {
        let p = mpv_error_string(code);
        if p.is_null() {
            format!("mpv error {}", code)
        } else {
            CStr::from_ptr(p).to_string_lossy().into_owned()
        }
    };
    anyhow!("libmpv error ({}): {}", code, msg)
}

/// Safe wrapper around `mpv_handle`.
pub struct MpvHandle {
    ptr: *mut mpv_handle,
}

unsafe impl Send for MpvHandle {}

impl MpvHandle {
    /// Creates an uninitialized `mpv_handle`. Ensures `LC_NUMERIC=C` as required by libmpv.
    pub fn create() -> Result<Self> {
        unsafe {
            libc::setlocale(libc::LC_NUMERIC, c"C".as_ptr());
            let ptr = mpv_create();
            if ptr.is_null() {
                return Err(anyhow!("mpv_create() returned null"));
            }
            Ok(Self { ptr })
        }
    }

    pub fn raw(&self) -> *mut mpv_handle {
        self.ptr
    }

    pub fn set_option_string(&self, name: &str, value: &str) -> Result<()> {
        let c_name = CString::new(name)?;
        let c_val = CString::new(value)?;
        let rc = unsafe { mpv_set_option_string(self.ptr, c_name.as_ptr(), c_val.as_ptr()) };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    pub fn initialize(&self) -> Result<()> {
        let rc = unsafe { mpv_initialize(self.ptr) };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    pub fn set_property_string(&self, name: &str, value: &str) -> Result<()> {
        let c_name = CString::new(name)?;
        let c_val = CString::new(value)?;
        let rc = unsafe { mpv_set_property_string(self.ptr, c_name.as_ptr(), c_val.as_ptr()) };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    pub fn set_property_f64(&self, name: &str, mut value: f64) -> Result<()> {
        let c_name = CString::new(name)?;
        let rc = unsafe {
            mpv_set_property(
                self.ptr,
                c_name.as_ptr(),
                mpv_format::MPV_FORMAT_DOUBLE,
                (&mut value as *mut f64).cast(),
            )
        };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    pub fn set_property_bool(&self, name: &str, value: bool) -> Result<()> {
        let c_name = CString::new(name)?;
        let mut flag: c_int = if value { 1 } else { 0 };
        let rc = unsafe {
            mpv_set_property(
                self.ptr,
                c_name.as_ptr(),
                mpv_format::MPV_FORMAT_FLAG,
                (&mut flag as *mut c_int).cast(),
            )
        };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    pub fn get_property_string(&self, name: &str) -> Option<String> {
        let c_name = CString::new(name).ok()?;
        unsafe {
            let p = mpv_get_property_string(self.ptr, c_name.as_ptr());
            if p.is_null() {
                return None;
            }
            let s = CStr::from_ptr(p).to_string_lossy().into_owned();
            mpv_free(p.cast());
            Some(s)
        }
    }

    pub fn get_property_f64(&self, name: &str) -> Option<f64> {
        let c_name = CString::new(name).ok()?;
        let mut val: f64 = 0.0;
        let rc = unsafe {
            mpv_get_property(
                self.ptr,
                c_name.as_ptr(),
                mpv_format::MPV_FORMAT_DOUBLE,
                (&mut val as *mut f64).cast(),
            )
        };
        if rc < 0 {
            None
        } else {
            Some(val)
        }
    }

    pub fn get_property_bool(&self, name: &str) -> Option<bool> {
        let c_name = CString::new(name).ok()?;
        let mut flag: c_int = 0;
        let rc = unsafe {
            mpv_get_property(
                self.ptr,
                c_name.as_ptr(),
                mpv_format::MPV_FORMAT_FLAG,
                (&mut flag as *mut c_int).cast(),
            )
        };
        if rc < 0 {
            None
        } else {
            Some(flag != 0)
        }
    }

    pub fn command(&self, args: &[&str]) -> Result<()> {
        let c_args: Vec<CString> = args
            .iter()
            .map(|s| CString::new(*s))
            .collect::<std::result::Result<_, _>>()?;
        let mut ptrs: Vec<*const c_char> = c_args.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(ptr::null());
        let rc = unsafe { mpv_command(self.ptr, ptrs.as_ptr()) };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    pub fn poll_event(&self, timeout_secs: f64) -> Option<c_int> {
        let ev = unsafe { mpv_wait_event(self.ptr, timeout_secs) };
        if ev.is_null() {
            return None;
        }
        let id = unsafe { (*ev).event_id };
        if id == MPV_EVENT_NONE {
            None
        } else {
            Some(id)
        }
    }

    /// Drain all queued mpv events without blocking (used before loading a new channel).
    pub fn drain_events(&self) {
        while self.poll_event(0.0).is_some() {}
    }

    pub fn request_log_messages(&self, min_level: &str) -> Result<()> {
        let c_lvl = CString::new(min_level)?;
        let rc = unsafe { mpv_request_log_messages(self.ptr, c_lvl.as_ptr()) };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }

    /// Poll mpv events, forwarding any `MPV_EVENT_LOG_MESSAGE` lines to `on_log` and returning
    /// `Some(error_description)` ONLY on an unexpected stream end (`EOF` or `ERROR`).
    pub fn poll_unexpected_end_with_logs<F: FnMut(&str)>(&self, mut on_log: F) -> Option<String> {
        let mut unexpected_end: Option<String> = None;
        loop {
            let ev = unsafe { mpv_wait_event(self.ptr, 0.0) };
            if ev.is_null() {
                break;
            }
            let id = unsafe { (*ev).event_id };
            if id == MPV_EVENT_NONE {
                break;
            }
            if id == MPV_EVENT_LOG_MESSAGE {
                let data = unsafe { (*ev).data };
                if !data.is_null() {
                    let lm = unsafe { &*(data as *const mpv_event_log_message) };
                    let prefix = if lm.prefix.is_null() {
                        "mpv".to_string()
                    } else {
                        unsafe { CStr::from_ptr(lm.prefix).to_string_lossy().into_owned() }
                    };
                    let text = if lm.text.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(lm.text).to_string_lossy().trim_end().to_string() }
                    };
                    if !text.is_empty() {
                        on_log(&format!("[mpv/{}] {}", prefix, text));
                    }
                }
            } else if id == MPV_EVENT_END_FILE {
                let data = unsafe { (*ev).data };
                if !data.is_null() {
                    let ef = unsafe { &*(data as *const mpv_event_end_file) };
                    if ef.reason == MPV_END_FILE_REASON_ERROR {
                        let msg = unsafe {
                            let p = mpv_error_string(ef.error);
                            if p.is_null() {
                                format!("mpv error {}", ef.error)
                            } else {
                                CStr::from_ptr(p).to_string_lossy().into_owned()
                            }
                        };
                        unexpected_end = Some(msg);
                    } else if ef.reason == MPV_END_FILE_REASON_EOF {
                        unexpected_end = Some("Stream ended unexpectedly (EOF)".to_string());
                    }
                }
            }
        }
        unexpected_end
    }

    pub fn poll_unexpected_end(&self) -> Option<String> {
        self.poll_unexpected_end_with_logs(|_| {})
    }
}

impl Drop for MpvHandle {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                mpv_terminate_destroy(self.ptr);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

/// Safe wrapper around `mpv_render_context` for OpenGL embedding in `gtk4::GLArea`.
pub struct MpvGlContext {
    ptr: *mut mpv_render_context,
}

impl MpvGlContext {
    /// Must be called with a current OpenGL context (e.g. inside `GLArea::realize` after `make_current`).
    pub fn new(
        mpv: &MpvHandle,
        get_proc_address: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ) -> Result<Self> {
        let mut init_params = mpv_opengl_init_params {
            get_proc_address: Some(get_proc_address),
            get_proc_address_ctx: ptr::null_mut(),
        };
        let api_type = c"opengl";
        let mut params = [
            mpv_render_param {
                param_type: mpv_render_param_type::MPV_RENDER_PARAM_API_TYPE,
                data: api_type.as_ptr() as *mut c_void,
            },
            mpv_render_param {
                param_type: mpv_render_param_type::MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,
                data: (&mut init_params as *mut mpv_opengl_init_params).cast(),
            },
            mpv_render_param {
                param_type: mpv_render_param_type::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];

        let mut ctx: *mut mpv_render_context = ptr::null_mut();
        let rc = unsafe { mpv_render_context_create(&mut ctx, mpv.raw(), params.as_mut_ptr()) };
        if rc < 0 || ctx.is_null() {
            return Err(mpv_err(rc));
        }
        Ok(Self { ptr: ctx })
    }

    pub fn set_update_callback(
        &self,
        callback: unsafe extern "C" fn(*mut c_void),
        ctx: *mut c_void,
    ) {
        unsafe {
            mpv_render_context_set_update_callback(self.ptr, Some(callback), ctx);
        }
    }

    pub fn clear_update_callback(&self) {
        unsafe {
            mpv_render_context_set_update_callback(self.ptr, None, ptr::null_mut());
        }
    }

    pub fn update(&self) -> u64 {
        unsafe { mpv_render_context_update(self.ptr) }
    }

    pub fn render_fbo(&self, fbo: i32, width: i32, height: i32) -> Result<()> {
        let mut gl_fbo = mpv_opengl_fbo {
            fbo,
            w: width,
            h: height,
            internal_format: 0,
        };
        let mut flip_y: c_int = 1;
        let mut params = [
            mpv_render_param {
                param_type: mpv_render_param_type::MPV_RENDER_PARAM_OPENGL_FBO,
                data: (&mut gl_fbo as *mut mpv_opengl_fbo).cast(),
            },
            mpv_render_param {
                param_type: mpv_render_param_type::MPV_RENDER_PARAM_FLIP_Y,
                data: (&mut flip_y as *mut c_int).cast(),
            },
            mpv_render_param {
                param_type: mpv_render_param_type::MPV_RENDER_PARAM_INVALID,
                data: ptr::null_mut(),
            },
        ];
        let rc = unsafe { mpv_render_context_render(self.ptr, params.as_mut_ptr()) };
        if rc < 0 {
            return Err(mpv_err(rc));
        }
        Ok(())
    }
}

impl Drop for MpvGlContext {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe {
                mpv_render_context_set_update_callback(self.ptr, None, ptr::null_mut());
                mpv_render_context_free(self.ptr);
            }
            self.ptr = ptr::null_mut();
        }
    }
}

/// Resolve an OpenGL procedure address across Wayland (EGL) and X11 (GLX/EGL).
pub unsafe extern "C" fn gl_get_proc_address(_ctx: *mut c_void, name: *const c_char) -> *mut c_void {
    type ProcFn = unsafe extern "C" fn(*const c_char) -> *mut c_void;

    let egl_sym = libc::dlsym(libc::RTLD_DEFAULT, c"eglGetProcAddress".as_ptr());
    if !egl_sym.is_null() {
        let egl_get: ProcFn = std::mem::transmute(egl_sym);
        let p = egl_get(name);
        if !p.is_null() {
            return p;
        }
    }

    let glx_sym = libc::dlsym(libc::RTLD_DEFAULT, c"glXGetProcAddressARB".as_ptr());
    if !glx_sym.is_null() {
        let glx_get: ProcFn = std::mem::transmute(glx_sym);
        let p = glx_get(name);
        if !p.is_null() {
            return p;
        }
    }

    libc::dlsym(libc::RTLD_DEFAULT, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libmpv_initializes_and_reports_api_version() {
        let ver = unsafe { mpv_client_api_version() };
        assert!(ver >= (2 << 16), "expected libmpv API >= 2.0, got {:#x}", ver);

        let mpv = MpvHandle::create().expect("mpv_create");
        mpv.set_option_string("vo", "null").expect("set vo=null");
        mpv.set_option_string("ao", "null").expect("set ao=null");
        mpv.initialize().expect("mpv_initialize");
        let version_str = mpv.get_property_string("mpv-version").unwrap_or_default();
        assert!(!version_str.is_empty(), "mpv-version should not be empty");
    }
}
