//! Each dock surface's native material (upstream `createSurface`,
//! `setPeekMode`, `shapeGlass` and the mask branch of `positionSurface` in
//! `edgeDock/controller.js`): the classic HUD vibrancy clipped to the
//! silhouette, or shaped Liquid Glass (macOS 26+) that takes the outline
//! itself. The narrow handle always keeps the masked vibrancy; the refresh
//! button takes Liquid Glass when the peek window becomes one.

use super::controller::Surface;
use super::shapes::Cmd;
use crate::native::glass::{GlassShape, GlassStyle, GlassUpdate, ShapedMaterial};

/// `liquidGlass()` in `main.js`: the dock's shaped-glass options, or `None`
/// for the classic masked vibrancy.
#[derive(Debug, Clone, PartialEq)]
pub struct DockGlass {
    pub dark: bool,
    pub style: GlassStyle,
    pub tint_opacity: f64,
    pub tint_background: String,
}

impl DockGlass {
    fn update(&self, visible: bool, shape: Option<GlassShape>) -> GlassUpdate {
        GlassUpdate {
            dark: self.dark,
            radius: 14.0,
            shape,
            hardware_shade: None,
            visible,
            style: self.style,
            tint_opacity: Some(self.tint_opacity),
            tint_background: Some(self.tint_background.clone()),
        }
    }
}

/// `materialKey` in `buildWindows`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Key {
    None,
    Mac,
    MacGlass,
}

#[derive(Default)]
pub struct SurfaceMaterial {
    built: Option<Key>,
    material: Option<ShapedMaterial>,
    /// `nativeMaterial[surface]`
    native: bool,
    refresh_mode: bool,
    shape_key: String,
    /// Raised by a deferred mask that could not be applied.
    mask_failed: std::rc::Rc<std::cell::Cell<bool>>,
}

impl SurfaceMaterial {
    /// Build (or rebuild on a material change) the window's material, and
    /// follow the peek's handle / refresh role.
    pub fn sync(
        &mut self,
        window: &gpui_kit::Window,
        surface: Surface,
        glass: bool,
        liquid: Option<&DockGlass>,
        refresh_mode: bool,
    ) {
        self.take_mask_failure(surface);
        let key = if !glass || !cfg!(target_os = "macos") {
            Key::None
        } else if liquid.is_some() {
            Key::MacGlass
        } else {
            Key::Mac
        };
        if self.built != Some(key) || self.material.is_none() {
            // `destroyWindows()` + `createSurface(surface, materialKey)`.
            self.material = None;
            self.material = ShapedMaterial::of(window);
            self.built = Some(key);
            self.shape_key.clear();
            self.refresh_mode = false;
            let mac_material = key != Key::None && self.material.is_some();
            self.native = mac_material;
            if let Some(m) = self.material.as_mut() {
                // `hasShadow: macMaterial`: the shadow follows the masked material.
                m.set_has_shadow(mac_material);
                if mac_material {
                    if key == Key::MacGlass && surface != Surface::Peek {
                        if let Err(error) = m.create_glass() {
                            eprintln!("[edge-dock] {surface:?} Liquid Glass unavailable: {error}");
                            m.set_vibrancy(true);
                        }
                    } else {
                        m.set_vibrancy(true);
                    }
                }
            }
        }
        if surface == Surface::Peek && key == Key::MacGlass && refresh_mode != self.refresh_mode {
            self.set_peek_mode(refresh_mode, liquid);
        }
        self.refresh_mode = refresh_mode;
        // `syncSurfaceGlass`: appearance changes reach the retained glass.
        let visible = surface != Surface::Peek || refresh_mode;
        if let (Some(m), Some(l)) = (self.material.as_mut(), liquid)
            && let Some(g) = m.glass()
            && let Err(error) = g.update(&l.update(visible, None))
        {
            eprintln!("[edge-dock] {surface:?} Liquid Glass appearance failed: {error}");
        }
    }

    /// `setPeekMode` under `mac-glass`.
    fn set_peek_mode(&mut self, refresh: bool, liquid: Option<&DockGlass>) {
        let Some(m) = self.material.as_mut() else { return };
        self.shape_key.clear();
        self.native = true;
        if refresh {
            m.set_vibrancy(false);
            let result = m.create_glass().and_then(|_| match (m.glass(), liquid) {
                (Some(g), Some(l)) => g.update(&l.update(true, None)),
                _ => Ok(()),
            });
            if let Err(error) = result {
                eprintln!("[edge-dock] refresh Liquid Glass unavailable: {error}");
                m.dispose_glass();
                m.set_vibrancy(true);
            }
        } else {
            let hidden = match (m.glass(), liquid) {
                (Some(g), Some(l)) => g.update(&l.update(false, None)),
                _ => Ok(()),
            };
            if hidden.is_err() {
                m.dispose_glass();
            }
            m.set_vibrancy(true);
        }
    }

    /// The silhouette changed (`positionSurface`): shaped glass takes it,
    /// else the vibrancy is masked; a failed mask drops the material.
    pub fn shape(
        &mut self,
        surface: Surface,
        commands: &[Cmd],
        width: f64,
        height: f64,
        scale: f64,
        liquid: Option<&DockGlass>,
    ) {
        self.take_mask_failure(surface);
        let key = format!("{commands:?}|{width}|{height}|{scale}");
        if self.shape_key == key {
            return;
        }
        self.shape_key = key;
        let glass_surface = surface != Surface::Peek || self.refresh_mode;
        let Some(m) = self.material.as_mut() else { return };
        if glass_surface && m.has_glass() {
            let shape = GlassShape { commands: commands.to_vec(), width, height };
            let result = match (m.glass(), liquid) {
                (Some(g), Some(l)) => g.update(&l.update(true, Some(shape))),
                (Some(g), None) => g.update(&GlassUpdate { shape: Some(shape), ..GlassUpdate::default() }),
                _ => Ok(()),
            };
            match result {
                // Shaped Liquid Glass needs no mask.
                Ok(()) => return,
                Err(error) => {
                    eprintln!("[edge-dock] {surface:?} Liquid Glass shape failed: {error}");
                    m.dispose_glass();
                    m.set_vibrancy(true);
                }
            }
        }
        if self.built != Some(Key::None) && self.native {
            // `hasShadow: macMaterial` (the window's own setup clears it first).
            m.set_has_shadow(true);
        }
        if self.built != Some(Key::None) && self.native {
            if surface == Surface::Bubble {
                // The card paints the frame its window holds, inside the
                // transaction that moved it: mask it in the same commit.
                if !m.mask(commands, width, height, scale) {
                    self.mask_failed.set(true);
                    self.take_mask_failure(surface);
                }
            } else {
                // After the window takes this frame's bounds (queued first
                // by `DockState::apply`), never inside the previous ones.
                m.mask_after_frame(commands, width, height, scale, self.mask_failed.clone());
            }
        }
    }

    /// A failed mask drops the material (`positionSurface`'s fallback).
    fn take_mask_failure(&mut self, surface: Surface) {
        if !self.mask_failed.replace(false) || !self.native {
            return;
        }
        self.native = false;
        self.shape_key.clear();
        if let Some(m) = self.material.as_mut() {
            m.set_vibrancy(false);
            m.set_has_shadow(false);
        }
        eprintln!("[edge-dock] {surface:?} native material mask unavailable; showing the tinted silhouette only");
    }

    /// `payload.glass`: the surface has native material behind it.
    pub fn native(&self) -> bool {
        self.native
    }

    /// `payload.liquidGlass` (`shapedGlass`): Liquid Glass draws the tint and rim.
    pub fn liquid(&self, surface: Surface) -> bool {
        self.native
            && self.material.as_ref().is_some_and(ShapedMaterial::has_glass)
            && (surface != Surface::Peek || self.refresh_mode)
    }
}
