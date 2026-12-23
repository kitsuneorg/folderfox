//! Shared headless GPUI test harness (`#[cfg(test)]`).

/// Initializes FolderFox globals and `gpui_kit` inside a headless `TestAppContext`.
pub fn init_app(cx: &mut gpui_kit::TestAppContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_global(crate::settings::General::default());
        crate::motion::init(cx);
        crate::place_names::init(cx);
        crate::tags::init(cx);
        crate::prop_chooser::init(cx);
        crate::icons::IconCache::init(cx);
        crate::preview::ThumbCache::init(cx);
        crate::keymap::init(cx);
    });
}
