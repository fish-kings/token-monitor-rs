//! Asset source: Token Monitor's own icons first, then GPUI Kit's bundled
//! Lucide set for component internals.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "assets"]
#[include = "icons/**/*.svg"]
struct AppAssets;

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(file) = AppAssets::get(path) {
            return Ok(Some(file.data));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out: Vec<SharedString> =
            AppAssets::iter().filter(|p| p.starts_with(path)).map(|p| p.to_string().into()).collect();
        out.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(out)
    }
}

pub fn brand_icon(icon: &str) -> SharedString {
    format!("icons/brands/{icon}.svg").into()
}

pub fn ui_icon(group: &str, name: &str) -> SharedString {
    format!("icons/ui/{group}/{name}.svg").into()
}
