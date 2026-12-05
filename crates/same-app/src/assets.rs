//! Asset source: gpui-kit's default icon set plus the few extra Lucide icons
//! the app uses (embedding the whole Lucide catalog would bloat the binary).

use gpui::{AssetSource, Result, SharedString};
use std::borrow::Cow;

gpui_kit_assets::icon_assets!(
    ExtraIcons,
    [
        CircleQuestionMark,
        Clock,
        Loader,
        Lock,
        Paperclip,
        RotateCw,
        Target,
        Zap
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit_assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit_assets::IconName as LucideIcon;

    /// Every non-default Lucide icon used by the Quest UI must actually be
    /// served, or it renders blank while everything still compiles.
    #[test]
    fn extra_lucide_icons_are_served() {
        for icon in [
            LucideIcon::CircleQuestionMark,
            LucideIcon::Clock,
            LucideIcon::Loader,
            LucideIcon::Lock,
            LucideIcon::Paperclip,
            LucideIcon::RotateCw,
            LucideIcon::Target,
            LucideIcon::Zap,
        ] {
            let path = icon.path();
            let bytes = AppAssets.load(&path).ok().flatten();
            assert!(bytes.is_some_and(|b| !b.is_empty()), "missing icon {path}");
        }
        // Default component icons still resolve.
        assert!(AppAssets.load("icons/check.svg").ok().flatten().is_some());
    }
}
