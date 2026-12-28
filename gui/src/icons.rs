//! Application icons use Fluent Regular. GPUI still supplies its own control icons.
use gpui_kit::{AssetSource, SharedString, assets::Assets};
use std::borrow::Cow;

pub struct ReportAssets;

macro_rules! icons {
    ($($name:literal),+ $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[$((
            concat!("report/", $name, ".svg"),
            include_bytes!(concat!("../assets/fluent/", $name, ".svg")),
        )),+];
    };
}

icons! {
    "arrow_clockwise",
    "arrow_down",
    "arrow_down_left",
    "arrow_download",
    "arrow_sort",
    "arrow_swap",
    "arrow_sync",
    "arrow_turn_right",
    "arrow_up",
    "arrow_up_right",
    "board",
    "calculator",
    "calendar_ltr",
    "chat_multiple",
    "checkmark",
    "chevron_down",
    "chevron_right",
    "clock",
    "column",
    "copy",
    "data_bar_vertical",
    "dismiss",
    "edit",
    "error_circle",
    "folder",
    "folder_open",
    "history",
    "power",
    "scan",
    "settings",
    "table",
    "window",
}

impl AssetSource for ReportAssets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        if let Some((_, bytes)) = ICONS.iter().find(|(name, _)| *name == path) {
            return Ok(Some(Cow::Borrowed(*bytes)));
        }
        Assets.load(path)
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut names = Assets.list(path)?;
        names.extend(
            ICONS
                .iter()
                .filter(|(name, _)| name.starts_with(path))
                .map(|(name, _)| SharedString::from(*name)),
        );
        Ok(names)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_icons_and_standard_controls_are_embedded() {
        assert_eq!(ReportAssets.list("report/").unwrap().len(), ICONS.len());
        for (name, bytes) in ICONS {
            assert_eq!(ReportAssets.load(name).unwrap().unwrap().as_ref(), *bytes);
            assert!(bytes.starts_with(b"<svg"));
        }
        assert!(ReportAssets.load("icons/check.svg").unwrap().is_some());
    }
}
