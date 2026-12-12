//! Everything related to `NSOpenGLPixelFormat`.

use std::ptr::NonNull;
use std::sync::Arc;
use std::{fmt, iter};

use objc2::AllocAnyThread;
use objc2::rc::Retained;
#[allow(deprecated)]
use objc2_app_kit::{
    NSOpenGLPFAAccelerated, NSOpenGLPFAAllowOfflineRenderers, NSOpenGLPFAAlphaSize,
    NSOpenGLPFAColorFloat, NSOpenGLPFAColorSize, NSOpenGLPFADepthSize, NSOpenGLPFADoubleBuffer,
    NSOpenGLPFAMinimumPolicy, NSOpenGLPFAMultisample, NSOpenGLPFAOpenGLProfile,
    NSOpenGLPFASampleBuffers, NSOpenGLPFASamples, NSOpenGLPFAStencilSize, NSOpenGLPFAStereo,
    NSOpenGLPFATripleBuffer, NSOpenGLPixelFormat, NSOpenGLPixelFormatAttribute,
    NSOpenGLProfileVersion3_2Core, NSOpenGLProfileVersion4_1Core, NSOpenGLProfileVersionLegacy,
};

use crate::config::{
    Api, AsRawConfig, ColorBufferType, ConfigSurfaceTypes, ConfigTemplate, GlConfig, RawConfig,
};
use crate::display::GetGlDisplay;
use crate::error::{ErrorKind, Result};
use crate::private::Sealed;

use super::display::Display;

impl Display {
    #[allow(deprecated)]
    pub(crate) unsafe fn find_configs(
        &self,
        template: ConfigTemplate,
    ) -> Result<Box<dyn Iterator<Item = Config> + '_>> {
        let mut attrs = Vec::<NSOpenGLPixelFormatAttribute>::with_capacity(32);

        // We use minimum to follow behavior of other platforms here.
        attrs.push(NSOpenGLPFAMinimumPolicy);

        // Allow offline renderers.
        attrs.push(NSOpenGLPFAAllowOfflineRenderers);

        // Color.
        match template.color_buffer_type {
            ColorBufferType::Rgb { r_size, g_size, b_size } => {
                attrs.push(NSOpenGLPFAColorSize);
                // We can't specify particular color, so we provide the sum, and
                // also requires an alpha.
                attrs.push((r_size + g_size + b_size + template.alpha_size) as u32);
            },
            _ => {
                return Err(ErrorKind::NotSupported(
                    "luminance buffers are not supported with CGL",
                )
                .into());
            },
        }

        // Alpha.
        attrs.push(NSOpenGLPFAAlphaSize);
        attrs.push(template.alpha_size as u32);

        // Depth.
        attrs.push(NSOpenGLPFADepthSize);
        attrs.push(template.depth_size as u32);

        // Stencil.
        attrs.push(NSOpenGLPFAStencilSize);
        attrs.push(template.stencil_size as u32);

        // Float colors.
        if template.float_pixels {
            attrs.push(NSOpenGLPFAColorFloat);
        }

        // Sample buffers.
        if let Some(num_samples) = template.num_samples {
            attrs.push(NSOpenGLPFAMultisample);
            attrs.push(NSOpenGLPFASampleBuffers);
            attrs.push(1);
            attrs.push(NSOpenGLPFASamples);
            attrs.push(num_samples as u32);
        }

        // Double buffering.
        if !template.single_buffering {
            attrs.push(NSOpenGLPFADoubleBuffer);
        }

        if template.hardware_accelerated == Some(true) {
            attrs.push(NSOpenGLPFAAccelerated);
        }

        // Stereo.
        if template.stereoscopy == Some(true) {
            attrs.push(NSOpenGLPFAStereo);
        }

        let base_len = attrs.len();

        // When `Api::OPENGL` isn't requested, skip profile selection entirely
        // (None only). Otherwise try each profile in order, falling
        // back to no profile on failure.
        let profiles: &[Option<NSOpenGLPixelFormatAttribute>] =
            if template.api.is_some_and(|api| api.contains(Api::OPENGL)) {
                &[
                    Some(NSOpenGLProfileVersion4_1Core),
                    Some(NSOpenGLProfileVersion3_2Core),
                    Some(NSOpenGLProfileVersionLegacy),
                    None,
                ]
            } else {
                &[None]
            };

        let raw = profiles
            .iter()
            .find_map(|profile| {
                attrs.truncate(base_len);
                if let Some(profile) = profile {
                    attrs.push(NSOpenGLPFAOpenGLProfile);
                    attrs.push(*profile);
                }
                attrs.push(0); // null terminator
                // initWithAttributes returns None if the attributes were
                // invalid
                unsafe {
                    NSOpenGLPixelFormat::initWithAttributes(
                        <NSOpenGLPixelFormat as AllocAnyThread>::alloc(),
                        NonNull::new(attrs.as_ptr().cast_mut()).unwrap(),
                    )
                }
            })
            .ok_or(ErrorKind::BadConfig)?;

        let inner = Arc::new(ConfigInner {
            display: self.clone(),
            raw,
            transparency: template.transparency,
        });
        let config = Config { inner };

        Ok(Box::new(iter::once(config)))
    }
}

/// A wrapper around NSOpenGLPixelFormat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub(crate) inner: Arc<ConfigInner>,
}

impl Config {
    /// Create a config from a raw `NSOpenGLPixelFormat` pointer.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `NSOpenGLPixelFormat` pointer for
    /// the given `display`. The handle must not be null.
    ///
    /// The returned config takes ownership of a `+1` retain count on
    /// `raw` (as transferred by `Retained::into_raw`).
    #[allow(deprecated)]
    pub unsafe fn from_raw(
        display: &Display,
        raw: *const std::ffi::c_void,
        transparency: bool,
    ) -> Self {
        assert!(!raw.is_null(), "raw NSOpenGLPixelFormat must not be null");
        let raw = unsafe { Retained::from_raw(raw.cast_mut().cast::<NSOpenGLPixelFormat>()) }
            .expect("raw NSOpenGLPixelFormat must not be null");
        Self { inner: Arc::new(ConfigInner { display: display.clone(), raw, transparency }) }
    }

    /// Create a config from a raw `NSOpenGLPixelFormat` pointer without
    /// taking ownership of it.
    ///
    /// # Safety
    ///
    /// The `raw` handle must be a valid `NSOpenGLPixelFormat` pointer for
    /// the given `display`. The handle must not be null, and it must stay
    /// valid for the entire lifetime of the returned config.
    ///
    /// Unlike [`Self::from_raw`], the returned config retains `raw` for
    /// itself and releases only that retain count when dropped.
    #[allow(deprecated)]
    pub unsafe fn from_raw_nonowning(
        display: &Display,
        raw: *const std::ffi::c_void,
        transparency: bool,
    ) -> Self {
        assert!(!raw.is_null(), "raw NSOpenGLPixelFormat must not be null");
        let raw = unsafe { Retained::retain(raw.cast_mut().cast::<NSOpenGLPixelFormat>()) }
            .expect("raw NSOpenGLPixelFormat must not be null");
        Self { inner: Arc::new(ConfigInner { display: display.clone(), transparency, raw }) }
    }

    #[allow(deprecated)]
    fn raw_attribute(&self, attrib: NSOpenGLPixelFormatAttribute) -> i32 {
        unsafe {
            let mut value = 0;
            self.inner.raw.getValues_forAttribute_forVirtualScreen(
                NonNull::from(&mut value),
                attrib,
                // They do differ per monitor and require context. Which is kind
                // of insane, but whatever. Zero is a primary monitor.
                0,
            );
            value
        }
    }

    #[allow(deprecated)]
    pub(crate) fn is_single_buffered(&self) -> bool {
        self.raw_attribute(NSOpenGLPFATripleBuffer) == 0
            && self.raw_attribute(NSOpenGLPFADoubleBuffer) == 0
    }
}

#[allow(deprecated)]
impl GlConfig for Config {
    fn color_buffer_type(&self) -> Option<ColorBufferType> {
        // On macos all color formats divide by 3 without reminder, except for
        // the RGB 565. So we can convert it in a hopefully reliable
        // way. Also we should remove alpha.
        let color = self.raw_attribute(NSOpenGLPFAColorSize) - self.alpha_size() as i32;
        let r_size = (color / 3) as u8;
        let b_size = (color / 3) as u8;
        let g_size = (color - r_size as i32 - b_size as i32) as u8;
        Some(ColorBufferType::Rgb { r_size, g_size, b_size })
    }

    fn float_pixels(&self) -> bool {
        self.raw_attribute(NSOpenGLPFAColorFloat) != 0
    }

    fn alpha_size(&self) -> u8 {
        self.raw_attribute(NSOpenGLPFAAlphaSize) as u8
    }

    fn srgb_capable(&self) -> bool {
        true
    }

    fn hardware_accelerated(&self) -> bool {
        self.raw_attribute(NSOpenGLPFAAccelerated) != 0
    }

    fn depth_size(&self) -> u8 {
        self.raw_attribute(NSOpenGLPFADepthSize) as u8
    }

    fn stencil_size(&self) -> u8 {
        self.raw_attribute(NSOpenGLPFAStencilSize) as u8
    }

    fn num_samples(&self) -> u8 {
        self.raw_attribute(NSOpenGLPFASamples) as u8
    }

    fn config_surface_types(&self) -> ConfigSurfaceTypes {
        ConfigSurfaceTypes::WINDOW
    }

    fn supports_transparency(&self) -> Option<bool> {
        Some(self.inner.transparency)
    }

    fn api(&self) -> Api {
        Api::OPENGL
    }
}

impl GetGlDisplay for Config {
    type Target = Display;

    fn display(&self) -> Self::Target {
        self.inner.display.clone()
    }
}

impl AsRawConfig for Config {
    fn raw_config(&self) -> RawConfig {
        RawConfig::Cgl(Retained::as_ptr(&self.inner.raw).cast())
    }
}

impl Sealed for Config {}

pub(crate) struct ConfigInner {
    display: Display,
    pub(crate) transparency: bool,
    #[allow(deprecated)]
    pub(crate) raw: Retained<NSOpenGLPixelFormat>,
}

unsafe impl Send for ConfigInner {}
unsafe impl Sync for ConfigInner {}

impl PartialEq for ConfigInner {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Eq for ConfigInner {}

impl fmt::Debug for ConfigInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config").field("id", &self.raw).finish()
    }
}
