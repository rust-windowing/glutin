//! Everything related to `NSOpenGLContext`.

use std::fmt;
use std::marker::PhantomData;
use std::ptr::NonNull;

use dispatch2::{MainThreadBound, run_on_main};
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
#[allow(deprecated)]
use objc2_app_kit::{NSOpenGLCPSwapInterval, NSOpenGLContext, NSView};
#[allow(deprecated)]
use objc2_open_gl::{CGLContextParameter, CGLSetParameter};

use crate::config::GetGlConfig;
use crate::context::{
    AsRawContext, ContextApi, ContextAttributes, Priority, RawContext, Robustness,
};
use crate::display::GetGlDisplay;
use crate::error::{ErrorKind, Result};
use crate::prelude::*;
use crate::private::Sealed;
use crate::surface::{SurfaceTypeTrait, SwapInterval};

use super::config::Config;
use super::display::Display;
use super::surface::Surface;

impl Display {
    pub(crate) unsafe fn create_context(
        &self,
        config: &Config,
        context_attributes: &ContextAttributes,
    ) -> Result<NotCurrentContext> {
        #[allow(deprecated)]
        let share_context = match context_attributes.shared_context.as_ref() {
            Some(RawContext::Cgl(share_context)) => unsafe {
                share_context.cast::<NSOpenGLContext>().as_ref()
            },
            _ => None,
        };

        if matches!(context_attributes.api, Some(ContextApi::Gles(_))) {
            return Err(ErrorKind::NotSupported("gles is not supported with CGL").into());
        }

        if context_attributes.robustness != Robustness::NotRobust {
            return Err(ErrorKind::NotSupported("robustness is not supported with CGL").into());
        }

        let config = config.clone();
        #[allow(deprecated)]
        let raw = NSOpenGLContext::initWithFormat_shareContext(
            NSOpenGLContext::alloc(),
            &config.inner.raw,
            share_context,
        )
        .ok_or(ErrorKind::BadConfig)?;

        #[allow(deprecated)]
        if config.inner.transparency {
            let opacity = 0;
            super::check_error(unsafe {
                CGLSetParameter(
                    raw.CGLContextObj().cast(),
                    CGLContextParameter::CGLCPSurfaceOpacity,
                    NonNull::from(&opacity),
                )
            })?;
        }

        let inner = ContextInner { display: self.clone(), config, raw };
        let context = NotCurrentContext::new(inner);

        Ok(context)
    }
}

/// A wrapper arounh `NSOpenGLContext` that is known to be not current on the
/// current thread.
#[derive(Debug)]
pub struct NotCurrentContext {
    pub(crate) inner: ContextInner,
    _nosync: PhantomData<std::cell::UnsafeCell<()>>,
}

impl NotCurrentContext {
    fn new(inner: ContextInner) -> Self {
        Self { inner, _nosync: PhantomData }
    }

    /// Create a context that is known to be not current on the current
    /// thread from a raw `NSOpenGLContext` pointer.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `NSOpenGLContext` pointer that
    /// was created for the given `display` and `config`, and must not be
    /// current on any thread. The handle must not be null.
    ///
    /// The returned context takes ownership of a `+1` retain count on
    /// `raw` (as transferred by `Retained::into_raw`): releasing its
    /// retain count when dropped may destroy the context, so that
    /// retain count must not be released by the caller afterwards.
    #[allow(deprecated)]
    pub unsafe fn from_raw(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
    ) -> Self {
        assert!(!raw.is_null(), "raw NSOpenGLContext must not be null");
        let raw = unsafe { Retained::from_raw(raw.cast_mut().cast::<NSOpenGLContext>()) }
            .expect("raw NSOpenGLContext must not be null");
        Self::new(ContextInner { display: display.clone(), config: config.clone(), raw })
    }

    /// Create a context that is known to be not current on the current
    /// thread from a raw `NSOpenGLContext` pointer without taking
    /// ownership of it.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `NSOpenGLContext` pointer that
    /// was created for the given `display` and `config`, and must not be
    /// current on any thread. The handle must not be null, and it must
    /// stay valid for the entire lifetime of the returned context.
    ///
    /// Unlike [`Self::from_raw`], the returned context retains `raw` for
    /// itself and releases only that retain count when dropped, so
    /// dropping it does not destroy the context while the caller keeps
    /// its own retain count alive.
    #[allow(deprecated)]
    pub unsafe fn from_raw_nonowning(
        display: &Display,
        config: &Config,
        raw_p: *const std::ffi::c_void,
    ) -> Self {
        assert!(!raw_p.is_null(), "raw NSOpenGLContext must not be null");
        #[allow(deprecated)]
        let raw = unsafe { Retained::retain(raw_p.cast_mut().cast::<NSOpenGLContext>()) }
            .expect("raw NSOpenGLContext must not be null");
        Self::new(ContextInner { display: display.clone(), config: config.clone(), raw })
    }

    #[allow(deprecated)]
    pub(crate) unsafe fn from_raw_with_ownership(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
        owns_raw: bool,
    ) -> Self {
        if owns_raw {
            unsafe { Self::from_raw(display, config, raw) }
        } else {
            unsafe { Self::from_raw_nonowning(display, config, raw) }
        }
    }
}

impl NotCurrentGlContext for NotCurrentContext {
    type PossiblyCurrentContext = PossiblyCurrentContext;
    type Surface<T: SurfaceTypeTrait> = Surface<T>;

    fn treat_as_possibly_current(self) -> PossiblyCurrentContext {
        PossiblyCurrentContext { inner: self.inner, _nosendsync: PhantomData }
    }

    fn make_current<T: SurfaceTypeTrait>(
        self,
        surface: &Self::Surface<T>,
    ) -> Result<Self::PossiblyCurrentContext> {
        self.inner.make_current(surface)?;
        Ok(PossiblyCurrentContext { inner: self.inner, _nosendsync: PhantomData })
    }

    fn make_current_draw_read<T: SurfaceTypeTrait>(
        self,
        surface_draw: &Self::Surface<T>,
        surface_read: &Self::Surface<T>,
    ) -> Result<Self::PossiblyCurrentContext> {
        Err(self.inner.make_current_draw_read(surface_draw, surface_read).into())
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
        Priority::Medium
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
        RawContext::Cgl(Retained::as_ptr(&self.inner.raw).cast())
    }
}

impl Sealed for NotCurrentContext {}

/// A wrapper around `NSOpenGLContext` that could be curront on the current
/// thread.
#[derive(Debug)]
pub struct PossiblyCurrentContext {
    pub(crate) inner: ContextInner,
    // The context could be current only on the one thread.
    _nosendsync: PhantomData<*mut ()>,
}

impl PossiblyCurrentContext {
    /// Create a context that could be current on the current thread from
    /// a raw `NSOpenGLContext` pointer.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `NSOpenGLContext` pointer that
    /// was created for the given `display` and `config`. The handle must
    /// not be null.
    ///
    /// The returned context takes ownership of a `+1` retain count on
    /// `raw` (as transferred by `Retained::into_raw`): releasing its
    /// retain count when dropped may destroy the context, so that
    /// retain count must not be released by the caller afterwards.
    pub unsafe fn from_raw(
        display: &Display,
        config: &Config,
        raw: *const std::ffi::c_void,
    ) -> Self {
        unsafe { Self::from_raw_with_ownership(display, config, raw, true) }
    }

    /// Create a context that could be current on the current thread from
    /// a raw `NSOpenGLContext` pointer without taking ownership of it.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `NSOpenGLContext` pointer that
    /// was created for the given `display` and `config`. The handle must
    /// not be null, and it must stay valid for the entire lifetime of the
    /// returned context.
    ///
    /// Unlike [`Self::from_raw`], the returned context retains `raw` for
    /// itself and releases only that retain count when dropped, so
    /// dropping it does not destroy the context while the caller keeps
    /// its own retain count alive.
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
            inner: unsafe {
                NotCurrentContext::from_raw_with_ownership(display, config, raw, owns_raw)
            }
            .inner,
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

    #[allow(deprecated)]
    fn is_current(&self) -> bool {
        if let Some(current) = NSOpenGLContext::currentContext() {
            current == self.inner.raw
        } else {
            false
        }
    }

    fn make_current<T: SurfaceTypeTrait>(&self, surface: &Self::Surface<T>) -> Result<()> {
        self.inner.make_current(surface)
    }

    fn make_current_draw_read<T: SurfaceTypeTrait>(
        &self,
        surface_draw: &Self::Surface<T>,
        surface_read: &Self::Surface<T>,
    ) -> Result<()> {
        Err(self.inner.make_current_draw_read(surface_draw, surface_read).into())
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
        Priority::Medium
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
        RawContext::Cgl(Retained::as_ptr(&self.inner.raw).cast())
    }
}

impl Sealed for PossiblyCurrentContext {}

pub(crate) struct ContextInner {
    display: Display,
    config: Config,
    #[allow(deprecated)]
    pub(crate) raw: Retained<NSOpenGLContext>,
}

unsafe impl Send for ContextInner {}
unsafe impl Sync for ContextInner {}

impl ContextInner {
    fn make_current_draw_read<T: SurfaceTypeTrait>(
        &self,
        _surface_draw: &Surface<T>,
        _surface_read: &Surface<T>,
    ) -> ErrorKind {
        ErrorKind::NotSupported("make current draw read isn't supported with CGL")
    }

    fn make_current<T: SurfaceTypeTrait>(&self, surface: &Surface<T>) -> Result<()> {
        autoreleasepool(|_| {
            self.update();
            self.raw.makeCurrentContext();

            let view = &surface.ns_view;
            #[allow(deprecated)]
            run_on_main(|mtm| self.raw.setView(Some(view.get(mtm)), mtm));

            Ok(())
        })
    }

    fn make_current_surfaceless(&self) -> Result<()> {
        autoreleasepool(|_| {
            self.update();
            self.raw.makeCurrentContext();

            #[allow(deprecated)]
            run_on_main(|mtm| self.raw.setView(None, mtm));

            Ok(())
        })
    }

    fn context_api(&self) -> ContextApi {
        ContextApi::OpenGl(None)
    }

    pub(crate) fn set_swap_interval(&self, interval: SwapInterval) {
        let interval = match interval {
            SwapInterval::DontWait => 0,
            SwapInterval::Wait(_) => 1,
        };

        #[allow(deprecated)]
        autoreleasepool(|_| unsafe {
            self.raw.setValues_forParameter(NonNull::from(&interval), NSOpenGLCPSwapInterval);
        })
    }

    pub(crate) fn update(&self) {
        run_on_main(|mtm| self.raw.update(mtm));
    }

    pub(crate) fn flush_buffer(&self) -> Result<()> {
        autoreleasepool(|_| {
            self.raw.flushBuffer();
            Ok(())
        })
    }

    #[allow(deprecated)]
    pub(crate) fn is_view_current(&self, view: &MainThreadBound<Retained<NSView>>) -> bool {
        run_on_main(|mtm| {
            self.raw.view(mtm).expect("context to have a current view") == *view.get(mtm)
        })
    }

    #[allow(deprecated)]
    fn make_not_current(&self) -> Result<()> {
        self.update();
        NSOpenGLContext::clearCurrentContext();
        Ok(())
    }
}

impl fmt::Debug for ContextInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Context")
            .field("config", &self.config.inner.raw)
            .field("raw", &self.raw)
            .finish()
    }
}
