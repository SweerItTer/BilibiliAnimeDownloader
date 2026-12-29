use gpui::{px, svg, AssetSource, Rgba, SharedString, Styled, Svg};
use std::borrow::Cow;

pub(crate) struct Icons;

macro_rules! icons {
    ($($name:literal => $path:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $name, ".svg"), concat!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><path fill="none" stroke="black" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" d=""#,
                $path,
                r#""/></svg>"#,
            ).as_bytes())),*
        ];
    };
}

icons! {
    "plus" => "M12 5v14 M5 12h14",
    "search" => "M16 10a6 6 0 1 1-12 0 6 6 0 0 1 12 0z M14.5 14.5 20 20",
    "play" => "M7 4l13 8-13 8z",
    "pause" => "M8 5v14 M16 5v14",
    "square" => "M5 5h14v14H5z",
    "trash" => "M3.5 6.5h17 M9 6.5V4h6v2.5 M6 6.5l1 13h10l1-13 M10 10v6 M14 10v6",
    "settings" => "M4 6h7m4 0h5 M11 4v4 M4 12h3m4 0h9 M11 10v4 M4 18h11m4 0h1 M15 16v4",
    "user" => "M15.5 8a3.5 3.5 0 1 1-7 0 3.5 3.5 0 0 1 7 0z M5 20v-1a5 5 0 0 1 5-5h4a5 5 0 0 1 5 5v1",
    "log-out" => "M11 4H5v16h6 M10 12h10m-4-4 4 4-4 4",
    "chevron-down" => "M6 9l6 6 6-6",
    "chevron-up" => "M6 15l6-6 6 6",
    "chevron-right" => "M9 6l6 6-6 6",
    "chevrons-up-down" => "M8 9l4-4 4 4 M8 15l4 4 4-4",
    "arrow-left" => "M19 12H5m6-6-6 6 6 6",
    "arrow-down" => "M12 5v14m-6-6 6 6 6-6",
    "arrow-up" => "M12 19V5m-6 6 6-6 6 6",
    "check" => "M5 12l4 4 10-10",
    "close" => "M6 6l12 12 M18 6 6 18",
    "circle-x" => "M20 12a8 8 0 1 1-16 0 8 8 0 0 1 16 0z M9 9l6 6 M15 9l-6 6",
    "folder-open" => "M4 19V6h6l2 2h7v3 M4 19l3-8h14l-3 8z",
    "film" => "M4 4h16v16H4z M8 4v16 M16 4v16 M4 9h4m8 0h4 M4 15h4m8 0h4",
    "inbox" => "M3.5 13 7 5h10l3.5 8v6h-17z M3.5 13H8l2 3h4l2-3h4.5",
    "download" => "M12 3v12m-4-4 4 4 4-4 M5 16v4h14v-4",
    "window-minimize" => "M4 12h16",
    "window-maximize" => "M4 4h16v16H4z",
    "window-restore" => "M4 9h11v11H4z M9 9V4h11v11h-5",
    "window-close" => "M5 5l14 14 M19 5 5 19",
    "loader" => "M12 3v3 M18.4 5.6l-2.1 2.1 M21 12h-3 M18.4 18.4l-2.1-2.1 M12 21v-3 M5.6 18.4l2.1-2.1 M3 12h3",
    "loader-circle" => "M12 4a8 8 0 1 1-8 8",
}

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(ICONS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(ICONS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| (*name).into())
            .collect())
    }
}

pub(crate) fn glyph(path: &'static str, color: Rgba) -> Svg {
    svg()
        .path(path)
        .size(px(16.))
        .flex_shrink_0()
        .text_color(color)
}
