//! Horizon UI, HUD, name tag/Tab icons, key mappings, and `/voice` commands.

pub mod actions;
pub mod commands;
pub mod hud;
pub mod icons;
pub mod pages;

static LANG_FILES: &horizon_hooks::lang::Files = &[
    ("en_us", include_str!("../../lang/en_us.json")),
    ("vi_vn", include_str!("../../lang/vi_vn.json")),
];

/// Registers UI pages, HUD layer, player icons, key mappings, and translations.
pub fn register() {
    if let Err(err) = horizon_hooks::lang::register(LANG_FILES) {
        log::warn!("Failed to register voice chat lang files: {err}");
    }
    if let Err(err) = horizon_hooks::actions::register(actions::MAPPINGS) {
        log::warn!("Failed to register voice chat key mappings: {err}");
    }
    if let Err(err) = horizon_hooks::register(&icons::VOICE_HOOKS) {
        log::warn!("Failed to register voice chat hooks: {err}");
    }
    if let Err(err) = horizon_hooks::hud::register(&hud::VOICE_HUD) {
        log::warn!("Failed to register voice chat HUD layer: {err}");
    }
    pages::register();
}
