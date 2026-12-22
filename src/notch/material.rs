//! The notch shell's native material (upstream `notch/controller.js`:
//! `materialKey`, `glassOptions`, `shape` and `materialFailed`): the
//! classic HUD vibrancy masked to the animated outline, or shaped Liquid
//! Glass (macOS 26+) that takes the outline and, on a camera-attached
//! shell, paints the hardware scrim in the same transaction.

use super::controller::{Frame, Layout};
use crate::native::glass::{self, GlassShape, GlassUpdate, HardwareShade, ShapedMaterial};
use crate::settings::appearance::AppearanceSettings;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    None,
    Vibrancy,
    Liquid,
}

/// What the shell paints over its material (`payload.glass`,
/// `payload.liquidGlass`, `payload.nativeHardwareShade`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MaterialPaint {
    pub native: bool,
    pub liquid: bool,
    pub native_hardware_shade: bool,
}

#[derive(Default)]
pub struct NotchMaterial {
    key: Option<Key>,
    material: Option<ShapedMaterial>,
    /// `nativeMaterial.notch`
    native: bool,
    shape_key: String,
}

/// `liquidGlass()` for the notch (`main.js`): `{ dark, tintBackground }`
/// where Liquid Glass can be drawn.
fn liquid(appearance: &AppearanceSettings) -> Option<(bool, String)> {
    (cfg!(target_os = "macos") && !glass::reduce_transparency() && glass::liquid_glass_supported()).then(|| {
        let bg = appearance.palette_bg(crate::settings::appearance::applied_scheme());
        (!tm_core::theme_presets::is_light(bg), tm_core::theme_presets::hex(bg))
    })
}

/// `backdropMode()`: the notch follows the widget, independently of the
/// Edge Dock override.
fn backdrop_mode(appearance: &AppearanceSettings, style: &str) -> &'static str {
    glass::edge_dock_backdrop_mode(&appearance.mac_backdrop, super::settings::normalize_style(Some(style)))
}

impl NotchMaterial {
    /// `materialKey` for the current style; a change rebuilds the material.
    pub fn sync(&mut self, window: &gpui_kit::Window, appearance: &AppearanceSettings, style: &str) {
        // An explicit style overrides System Glass either way; inherit follows it.
        let material = if style == "inherit" { appearance.system_glass } else { style != "black" };
        let backdrop = backdrop_mode(appearance, style);
        let key = if !material || !cfg!(target_os = "macos") {
            Key::None
        } else if glass::is_liquid_glass_backdrop(backdrop) && liquid(appearance).is_some() {
            Key::Liquid
        } else {
            Key::Vibrancy
        };
        if self.key == Some(key) && self.material.is_some() {
            return;
        }
        self.key = Some(key);
        self.material = None;
        self.material = ShapedMaterial::of(window);
        self.shape_key.clear();
        self.native = key == Key::Vibrancy && self.material.is_some();
        let Some(m) = self.material.as_mut() else { return };
        if key == Key::Vibrancy {
            m.set_vibrancy(true);
        }
        if key == Key::Liquid {
            match m.create_glass() {
                Ok(()) => self.native = true,
                Err(error) => eprintln!("[top-notch] glass unavailable: {error}"),
            }
        }
    }

    /// `glassOptions(surface)`: an attached panel joins the black camera
    /// housing, so it stays dark and leaves the tint to the scrim.
    fn options(appearance: &AppearanceSettings, style: &str, attached: bool, visible: bool) -> GlassUpdate {
        let mode = backdrop_mode(appearance, style);
        let liquid = liquid(appearance);
        GlassUpdate {
            dark: attached || liquid.as_ref().is_some_and(|l| l.0),
            radius: 14.0,
            shape: None,
            hardware_shade: None,
            visible,
            style: glass::liquid_glass_style(mode),
            tint_opacity: Some(if attached { 0.0 } else { appearance.liquid_glass_tint(mode) }),
            tint_background: liquid.map(|l| l.1),
        }
    }

    /// `materialFailed(surface, error)`
    fn failed(&mut self, error: String) {
        if let Some(m) = self.material.as_mut() {
            m.dispose_glass();
            m.set_vibrancy(false);
        }
        self.native = false;
        eprintln!("[top-notch] material unavailable: {error}");
    }

    /// `shape(surface, points, bounds, display, hardwareShade)` for the
    /// current frame; also carries appearance changes to the glass.
    #[allow(clippy::too_many_arguments)]
    pub fn shape(
        &mut self,
        appearance: &AppearanceSettings,
        style: &str,
        layout: &Layout,
        frame: &Frame,
        width: f64,
        height: f64,
        scale: f64,
        shell_hidden: bool,
    ) -> MaterialPaint {
        let attached = layout.geometry.notched;
        let hardware = self.material.as_mut().and_then(|m| m.glass().map(|g| g.hardware_shade)).unwrap_or(false);
        let shade = (attached && hardware).then(|| {
            let (cap_end, fade_end, _, _) = glass::notch_glass_geometry(layout.geometry.height, frame.body_height);
            HardwareShade { cap_end, fade_end, progress: frame.progress.clamp(0.0, 1.0) }
        });
        let options = Self::options(appearance, style, attached, !shell_hidden);
        let key = format!("{}:{scale}:{:?}:{width}x{height}:{shade:?}:{options:?}", layout.display.id, frame.commands);
        if self.shape_key != key {
            self.shape_key = key;
            let has_glass = self.material.as_ref().is_some_and(ShapedMaterial::has_glass);
            if has_glass {
                let update = GlassUpdate {
                    shape: Some(GlassShape { commands: frame.commands.clone(), width, height }),
                    hardware_shade: shade,
                    ..options
                };
                let result = self.material.as_mut().and_then(|m| m.glass()).map(|g| g.update(&update));
                if let Some(Err(error)) = result {
                    self.failed(error);
                }
            } else if self.native
                && let Some(m) = self.material.as_mut()
                && !m.mask(&frame.commands, width, height, scale)
            {
                self.native = false;
                m.set_vibrancy(false);
            }
        }
        let liquid = self.native && self.material.as_ref().is_some_and(ShapedMaterial::has_glass);
        MaterialPaint { native: self.native, liquid, native_hardware_shade: liquid && hardware }
    }
}
