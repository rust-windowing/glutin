//! Everything related to `EGLContext` management.

use std::fmt;
use std::marker::PhantomData;
use std::ops::Deref;

use glutin_egl_sys::egl::types::{EGLenum, EGLint};
use glutin_egl_sys::{EGLContext, egl};

use crate::config::{Api, GetGlConfig};
use crate::context::{
    self, AsRawContext, ContextApi, ContextAttributes, GlProfile, Priority, RawContext, Robustness,
    Version,
};
use crate::display::{DisplayFeatures, GetGlDisplay};
use crate::error::{ErrorKind, Result};
use crate::prelude::*;
use crate::private::Sealed;
use crate::surface::SurfaceTypeTrait;

use super::config::Config;
use super::display::Display;
use super::surface::Surface;

impl Display {
    pub(crate) unsafe fn create_context(
        &self,
        config: &Config,
        context_attributes: &ContextAttributes,
    ) -> Result<NotCurrentContext> {
        let mut attrs = Vec::<EGLint>::new();

        let supports_opengl = self.inner.version > Version::new(1, 3);
        let config_api = config.api();

        let (api, mut version) = match context_attributes.api {
            api @ Some(ContextApi::OpenGl(_)) | api @ None
                if supports_opengl && config_api.contains(Api::OPENGL) =>
            {
                (egl::OPENGL_API, api.and_then(|api| api.version()))
            },
            api @ Some(ContextApi::Gles(_)) | api @ None => {
                let version = match api.and_then(|api| api.version()) {
                    Some(version) => version,
                    None if config_api.contains(Api::GLES3) => Version::new(3, 0),
                    None if config_api.contains(Api::GLES2) => Version::new(2, 0),
                    _ => Version::new(1, 0),
                };
                (egl::OPENGL_ES_API, Some(version))
            },
            _ => {
                return Err(
                    ErrorKind::NotSupported("the requested context Api isn't supported.").into()
                );
            },
        };

        let is_one_five = self.inner.version >= Version::new(1, 5);
        if is_one_five || self.inner.display_extensions.contains("EGL_KHR_create_context") {
            let mut flags = 0;

            // Add profile for the OpenGL Api.
            if api == egl::OPENGL_API {
                let (profile, new_version) =
                    context::pick_profile(context_attributes.profile, version);
                version = Some(new_version);
                let profile = match profile {
                    GlProfile::Core => egl::CONTEXT_OPENGL_CORE_PROFILE_BIT,
                    GlProfile::Compatibility => egl::CONTEXT_OPENGL_COMPATIBILITY_PROFILE_BIT,
                };

                attrs.push(egl::CONTEXT_OPENGL_PROFILE_MASK as EGLint);
                attrs.push(profile as EGLint);
            }

            if let Some(version) = version {
                attrs.push(egl::CONTEXT_MAJOR_VERSION as EGLint);
                attrs.push(version.major as EGLint);
                attrs.push(egl::CONTEXT_MINOR_VERSION as EGLint);
                attrs.push(version.minor as EGLint);
            }

            let has_robustsess = self.inner.features.contains(DisplayFeatures::CONTEXT_ROBUSTNESS);

            let mut requested_no_error = false;
            match context_attributes.robustness {
                Robustness::NotRobust => (),
                Robustness::NoError
                    if self.inner.features.contains(DisplayFeatures::CONTEXT_NO_ERROR) =>
                {
                    attrs.push(egl::CONTEXT_OPENGL_NO_ERROR_KHR as EGLint);
                    attrs.push(egl::TRUE as EGLint);
                    requested_no_error = true;
                },
                Robustness::RobustLoseContextOnReset if has_robustsess => {
                    attrs.push(egl::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY as EGLint);
                    attrs.push(egl::LOSE_CONTEXT_ON_RESET as EGLint);
                    flags |= egl::CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR;
                },
                Robustness::RobustNoResetNotification if has_robustsess => {
                    attrs.push(egl::CONTEXT_OPENGL_RESET_NOTIFICATION_STRATEGY as EGLint);
                    attrs.push(egl::NO_RESET_NOTIFICATION as EGLint);
                    flags |= egl::CONTEXT_OPENGL_ROBUST_ACCESS_BIT_KHR;
                },
                _ => {
                    return Err(
                        ErrorKind::NotSupported("context robustness is not supported").into()
                    );
                },
            }

            if context_attributes.debug && is_one_five && !requested_no_error {
                attrs.push(egl::CONTEXT_OPENGL_DEBUG as EGLint);
                attrs.push(egl::TRUE as EGLint);
            }

            if flags != 0 {
                attrs.push(egl::CONTEXT_FLAGS_KHR as EGLint);
                attrs.push(flags as EGLint);
            }
        } else if self.inner.version >= Version::new(1, 3) {
            // EGL 1.3 uses that to indicate client version instead of
            // major/minor. The constant is the same as
            // `CONTEXT_MAJOR_VERSION`.
            if let Some(version) = version {
                attrs.push(egl::CONTEXT_CLIENT_VERSION as EGLint);
                attrs.push(version.major as EGLint);
            }
        }

        if let Some(priority) = context_attributes.priority.filter(|_| {
            let extensions = &self.inner.display_extensions;

            // Some android versions don't report support for this extension,
            // even though it's supported.
            //
            // https://github.com/googlevr/gvr-android-sdk/issues/330
            #[cfg(android_platform)]
            let android = extensions.contains("EGL_ANDROID_front_buffer_auto_refresh")
                && extensions.contains("EGL_ANDROID_create_native_client_buffer");
            #[cfg(not(android_platform))]
            let android = false;

            extensions.contains("EGL_IMG_context_priority") || android
        }) {
            let priority = match priority {
                Priority::Low => egl::CONTEXT_PRIORITY_LOW_IMG,
                Priority::Medium => egl::CONTEXT_PRIORITY_MEDIUM_IMG,
                Priority::High => egl::CONTEXT_PRIORITY_HIGH_IMG,
                Priority::Realtime => {
                    if self.inner.display_extensions.contains("EGL_NV_context_priority_realtime") {
                        egl::CONTEXT_PRIORITY_REALTIME_NV
                    } else {
                        egl::CONTEXT_PRIORITY_HIGH_IMG
                    }
                },
            };

            attrs.push(egl::CONTEXT_PRIORITY_LEVEL_IMG as EGLint);
            attrs.push(priority as EGLint);
        }

        attrs.push(egl::NONE as EGLint);

        let shared_context = if let Some(shared_context) =
            context_attributes.shared_context.as_ref()
        {
            match shared_context {
                RawContext::Egl(shared_context) => *shared_context,
                #[allow(unreachable_patterns)]
                _ => return Err(ErrorKind::NotSupported("passed incompatible raw context").into()),
            }
        } else {
            egl::NO_CONTEXT
        };

        // Bind the api.
        unsafe {
            if self.inner.egl.BindAPI(api) == egl::FALSE {
                return Err(super::check_error().err().unwrap());
            }

            let config = config.clone();
            let context = self.inner.egl.CreateContext(
                *self.inner.raw,
                *config.inner.raw,
                shared_context,
                attrs.as_ptr(),
            );

            if context == egl::NO_CONTEXT {
                return Err(super::check_error().err().unwrap());
            }

            let inner = ContextInner {
                display: self.clone(),
                config,
                raw: EglContext(context),
                api,
                owns_raw: true,
            };
            Ok(NotCurrentContext::new(inner))
        }
    }
}

/// A wrapper around `EGLContext` that is known to be not current.
#[derive(Debug)]
pub struct NotCurrentContext {
    inner: ContextInner,
}

impl NotCurrentContext {
    fn new(inner: ContextInner) -> Self {
        Self { inner }
    }

    /// Create a context that is known to be not current from a raw
    /// `EGLContext`.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `EGLContext` that was created for
    /// the given `display` and `config`, and must not be current on any
    /// thread. The handle must not be `EGL_NO_CONTEXT`.
    ///
    /// The returned context takes ownership of `raw`: it will be destroyed
    /// with `eglDestroyContext` when dropped, so `raw` must not be used
    /// (in particular, not destroyed) by the caller afterwards.
    pub unsafe fn from_raw(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
    ) -> Self {
        unsafe { Self::new(from_raw_inner(display, config, raw, true)) }
    }

    /// Create a context that is known to be not current from a raw
    /// `EGLContext` without taking ownership of it.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `EGLContext` that was created for
    /// the given `display` and `config`, and must not be current on any
    /// thread. The handle must not be `EGL_NO_CONTEXT`, and it must stay
    /// valid for the entire lifetime of the returned context.
    ///
    /// Unlike [`Self::from_raw`], the returned context does not own `raw`:
    /// dropping it will not call `eglDestroyContext`. The caller keeps
    /// ownership and remains responsible for destroying `raw`.
    pub unsafe fn from_raw_nonowning(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
    ) -> Self {
        unsafe { Self::new(from_raw_inner(display, config, raw, false)) }
    }

    pub(crate) unsafe fn from_raw_with_ownership(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
        owns_raw: bool,
    ) -> Self {
        unsafe { Self::new(from_raw_inner(display, config, raw, owns_raw)) }
    }
}

/// Build a [`ContextInner`] from a raw `EGLContext` handle.
///
/// The bound Api is queried from the context itself, falling back to
/// OpenGL ES when the query fails.
///
/// # Safety
///
/// Same requirements as [`NotCurrentContext::from_raw`].
unsafe fn from_raw_inner(
    display: &Display,
    config: &Config,
    raw: *const std::ffi::c_void,
    owns_raw: bool,
) -> ContextInner {
    let mut inner = ContextInner {
        display: display.clone(),
        config: config.clone(),
        raw: EglContext(raw),
        api: egl::OPENGL_ES_API,
        owns_raw,
    };
    inner.api = match inner.query_attribute(egl::CONTEXT_CLIENT_TYPE as EGLint) {
        Some(api) if api as EGLenum == egl::OPENGL_API => egl::OPENGL_API,
        _ => egl::OPENGL_ES_API,
    };
    inner
}

impl NotCurrentGlContext for NotCurrentContext {
    type PossiblyCurrentContext = PossiblyCurrentContext;
    type Surface<T: SurfaceTypeTrait> = Surface<T>;

    fn treat_as_possibly_current(self) -> Self::PossiblyCurrentContext {
        PossiblyCurrentContext { inner: self.inner, _nosendsync: PhantomData }
    }

    fn make_current<T: SurfaceTypeTrait>(
        self,
        surface: &Surface<T>,
    ) -> Result<PossiblyCurrentContext> {
        self.inner.make_current_draw_read(surface, surface)?;
        Ok(PossiblyCurrentContext { inner: self.inner, _nosendsync: PhantomData })
    }

    fn make_current_draw_read<T: SurfaceTypeTrait>(
        self,
        surface_draw: &Surface<T>,
        surface_read: &Surface<T>,
    ) -> Result<PossiblyCurrentContext> {
        self.inner.make_current_draw_read(surface_draw, surface_read)?;
        Ok(PossiblyCurrentContext { inner: self.inner, _nosendsync: PhantomData })
    }

    fn make_current_surfaceless(self) -> Result<PossiblyCurrentContext> {
        self.inner.make_current_surfaceless()?;
        Ok(PossiblyCurrentContext { inner: self.inner, _nosendsync: PhantomData })
    }
}

impl GlContext for NotCurrentContext {
    fn context_api(&self) -> ContextApi {
        self.inner.context_api()
    }

    fn priority(&self) -> Priority {
        self.inner.priority()
    }
}

impl GetGlConfig for NotCurrentContext {
    type Target = Config;

    fn config(&self) -> Self::Target {
        self.inner.config.clone()
    }
}

impl GetGlDisplay for NotCurrentContext {
    type Target = Display;

    fn display(&self) -> Self::Target {
        self.inner.display.clone()
    }
}

impl AsRawContext for NotCurrentContext {
    fn raw_context(&self) -> RawContext {
        RawContext::Egl(*self.inner.raw)
    }
}

impl Sealed for NotCurrentContext {}

/// A wrapper around `EGLContext` that could be current for the current thread.
#[derive(Debug)]
pub struct PossiblyCurrentContext {
    pub(crate) inner: ContextInner,
    _nosendsync: PhantomData<EGLContext>,
}

impl PossiblyCurrentContext {
    /// Create a context that could be current on the calling thread from a
    /// raw `EGLContext`.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `EGLContext` that was created for
    /// the given `display` and `config`. The handle must not be
    /// `EGL_NO_CONTEXT`.
    ///
    /// The returned context takes ownership of `raw`: it will be destroyed
    /// with `eglDestroyContext` when dropped, so `raw` must not be used
    /// (in particular, not destroyed) by the caller afterwards.
    pub unsafe fn from_raw(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
    ) -> Self {
        unsafe { Self::from_raw_with_ownership(display, config, raw, true) }
    }

    /// Create a context that could be current on the calling thread from a
    /// raw `EGLContext` without taking ownership of it.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `EGLContext` that was created for
    /// the given `display` and `config`. The handle must not be
    /// `EGL_NO_CONTEXT`, and it must stay valid for the entire lifetime of
    /// the returned context.
    ///
    /// Unlike [`Self::from_raw`], the returned context does not own `raw`:
    /// dropping it will not call `eglDestroyContext`. The caller keeps
    /// ownership and remains responsible for destroying `raw`.
    pub unsafe fn from_raw_nonowning(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
    ) -> Self {
        unsafe { Self::from_raw_with_ownership(display, config, raw, false) }
    }

    pub(crate) unsafe fn from_raw_with_ownership(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
        owns_raw: bool,
    ) -> Self {
        Self {
            inner: unsafe { from_raw_inner(display, config, raw, owns_raw) },
            _nosendsync: PhantomData,
        }
    }
}

impl PossiblyCurrentGlContext for PossiblyCurrentContext {
    type NotCurrentContext = NotCurrentContext;
    type Surface<T: SurfaceTypeTrait> = Surface<T>;

    fn make_not_current(self) -> Result<Self::NotCurrentContext> {
        self.make_not_current_in_place()?;
        Ok(NotCurrentContext::new(self.inner))
    }

    fn make_not_current_in_place(&self) -> Result<()> {
        self.inner.make_not_current()
    }

    fn is_current(&self) -> bool {
        unsafe {
            self.inner.bind_api();
            self.inner.display.inner.egl.GetCurrentContext() == *self.inner.raw
        }
    }

    fn make_current<T: SurfaceTypeTrait>(&self, surface: &Self::Surface<T>) -> Result<()> {
        self.inner.make_current_draw_read(surface, surface)
    }

    fn make_current_draw_read<T: SurfaceTypeTrait>(
        &self,
        surface_draw: &Self::Surface<T>,
        surface_read: &Self::Surface<T>,
    ) -> Result<()> {
        self.inner.make_current_draw_read(surface_draw, surface_read)
    }

    fn make_current_surfaceless(&self) -> Result<()> {
        self.inner.make_current_surfaceless()
    }
}

impl GlContext for PossiblyCurrentContext {
    fn context_api(&self) -> ContextApi {
        self.inner.context_api()
    }

    fn priority(&self) -> Priority {
        self.inner.priority()
    }
}

impl GetGlConfig for PossiblyCurrentContext {
    type Target = Config;

    fn config(&self) -> Self::Target {
        self.inner.config.clone()
    }
}

impl GetGlDisplay for PossiblyCurrentContext {
    type Target = Display;

    fn display(&self) -> Self::Target {
        self.inner.display.clone()
    }
}

impl AsRawContext for PossiblyCurrentContext {
    fn raw_context(&self) -> RawContext {
        RawContext::Egl(*self.inner.raw)
    }
}

impl Sealed for PossiblyCurrentContext {}

pub(crate) struct ContextInner {
    display: Display,
    config: Config,
    raw: EglContext,
    api: egl::types::EGLenum,
    /// Whether dropping this context destroys the raw `EGLContext`.
    ///
    /// Set to `false` for contexts created with
    /// [`NotCurrentContext::from_raw_nonowning`] and
    /// [`PossiblyCurrentContext::from_raw_nonowning`].
    owns_raw: bool,
}

impl ContextInner {
    fn make_current_surfaceless(&self) -> Result<()> {
        unsafe {
            if self.display.inner.egl.MakeCurrent(
                *self.display.inner.raw,
                egl::NO_SURFACE,
                egl::NO_SURFACE,
                *self.raw,
            ) == egl::FALSE
            {
                super::check_error()
            } else {
                Ok(())
            }
        }
    }

    fn make_current_draw_read<T: SurfaceTypeTrait>(
        &self,
        surface_draw: &Surface<T>,
        surface_read: &Surface<T>,
    ) -> Result<()> {
        unsafe {
            let draw = surface_draw.raw;
            let read = surface_read.raw;
            if self.display.inner.egl.MakeCurrent(*self.display.inner.raw, draw, read, *self.raw)
                == egl::FALSE
            {
                super::check_error()
            } else {
                Ok(())
            }
        }
    }

    fn make_not_current(&self) -> Result<()> {
        unsafe {
            self.bind_api();

            if self.display.inner.egl.MakeCurrent(
                *self.display.inner.raw,
                egl::NO_SURFACE,
                egl::NO_SURFACE,
                egl::NO_CONTEXT,
            ) == egl::FALSE
            {
                super::check_error()
            } else {
                Ok(())
            }
        }
    }

    fn context_api(&self) -> ContextApi {
        match self.query_attribute(egl::CONTEXT_CLIENT_TYPE as EGLint).map(|a| a as EGLenum) {
            Some(egl::OPENGL_API) => ContextApi::OpenGl(None),
            // Map the rest to the GLES.
            _ => ContextApi::Gles(None),
        }
    }

    fn priority(&self) -> Priority {
        match self.query_attribute(egl::CONTEXT_PRIORITY_LEVEL_IMG as EGLint).map(|a| a as EGLenum)
        {
            Some(egl::CONTEXT_PRIORITY_LOW_IMG) => Priority::Low,
            Some(egl::CONTEXT_PRIORITY_HIGH_IMG) => Priority::High,
            Some(egl::CONTEXT_PRIORITY_REALTIME_NV) => Priority::Realtime,
            _ => Priority::Medium,
        }
    }

    /// Query the context attribute.
    fn query_attribute(&self, attribute: EGLint) -> Option<EGLint> {
        unsafe {
            let mut attribute_value = 0;
            if self.display.inner.egl.QueryContext(
                self.display.inner.raw.cast(),
                self.raw.cast(),
                attribute,
                &mut attribute_value,
            ) == egl::FALSE
            {
                None
            } else {
                Some(attribute_value)
            }
        }
    }

    /// This function could panic, but it does that for sanity reasons.
    ///
    /// When we create context we bind api and then store it and rebind
    /// on functions requiring it, so if it fails it means that it worked
    /// before, but for some reason stopped working, which should not
    /// happen according to the specification.
    pub(crate) fn bind_api(&self) {
        unsafe {
            if self.display.inner.egl.QueryAPI() == self.api {
                return;
            }

            if self.display.inner.egl.BindAPI(self.api) == egl::FALSE {
                panic!("EGL Api couldn't be bound anymore.");
            }
        }
    }
}

impl Drop for ContextInner {
    fn drop(&mut self) {
        if self.owns_raw {
            unsafe {
                self.display.inner.egl.DestroyContext(*self.display.inner.raw, *self.raw);
            }
        }
    }
}

impl fmt::Debug for ContextInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("display", &self.display.inner.raw)
            .field("config", &self.config.inner.raw)
            .field("raw", &self.raw)
            .finish()
    }
}

#[derive(Debug)]
struct EglContext(EGLContext);

// Impl only `Send` for EglContext.
unsafe impl Send for EglContext {}

impl Deref for EglContext {
    type Target = EGLContext;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
