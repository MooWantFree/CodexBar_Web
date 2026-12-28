//! Visual treatments shared by all the report grids. Keep the original text
//! and sort value independent of badges, secondary labels and meters.
use super::*;
use gpui_kit::component::Theme;

pub(super) const HEADER_HEIGHT: f32 = 36.;
pub(super) const TOOLBAR_HEIGHT: f32 = 50.;

pub(super) enum GridHeight {
    Fill,
    Limit(f32),
    AllRows,
}

pub(super) fn grid_heights(name: &str) -> (f32, GridHeight) {
    match name {
        "models" => (46., GridHeight::AllRows),
        "sessions" | "projects" => (54., GridHeight::Fill),
        "requests" => (46., GridHeight::Limit(410.)),
        "projectDays" => (44., GridHeight::Limit(340.)),
        "resetList" => (44., GridHeight::Limit(342.)),
        "history" => (44., GridHeight::Limit(390.)),
        "readings" => (40., GridHeight::Limit(390.)),
        _ => (44., GridHeight::Fill),
    }
}

#[derive(Clone, Copy)]
pub enum Tone {
    Blue,
    Green,
    Amber,
    Muted,
}

#[derive(Clone)]
pub(super) enum Decoration {
    Plain,
    Swatch(Hsla),
    Secondary(String),
    Badge(Tone),
    Cost {
        fee: Option<String>,
        warning: Option<String>,
    },
}

pub(super) fn color(cx: &App, light: u32, dark: u32) -> Hsla {
    rgb(if cx.theme().is_dark() { dark } else { light }).into()
}
pub(super) fn ink(cx: &App) -> Hsla {
    color(cx, 0x23334d, 0xe0e7f2)
}
pub(super) fn muted(cx: &App) -> Hsla {
    color(cx, 0x5e6e85, 0xa0aec2)
}
pub(super) fn rule(cx: &App) -> Hsla {
    color(cx, 0xe9eef5, 0x252b35)
}
pub(super) fn edge(cx: &App) -> Hsla {
    color(cx, 0xdfe6ef, 0x303844)
}
pub(super) fn surface(cx: &App) -> Hsla {
    color(cx, 0xffffff, 0x12161e)
}

impl Tone {
    fn colors(self, cx: &App) -> (Hsla, Hsla) {
        match self {
            Self::Blue => (accent(cx), subtle(cx)),
            Self::Green => (color(cx, 0x087457, 0x68dfbe), color(cx, 0xe6f7f1, 0x14342e)),
            Self::Amber => (color(cx, 0x995009, 0xffc579), color(cx, 0xfff3de, 0x3b2c1b)),
            Self::Muted => (muted(cx), color(cx, 0xeff3f8, 0x242d3a)),
        }
    }
}

pub fn apply_table_theme(cx: &mut App) {
    let head = color(cx, 0xf6f8fc, 0x1b212c);
    let canvas = surface(cx);
    let hover = color(cx, 0xf2f7ff, 0x1d293b);
    let active = subtle(cx);
    Theme::update(cx, |theme| {
        theme.colors.table = canvas;
        theme.colors.table_head = head;
        theme.colors.table_active = active;
        theme.colors.table_hover = hover;
        // GPUI also uses this color for the header resize handles. Keep
        // the full hit areas and draw the horizontal rules on actual rows.
        theme.colors.table_row_border = transparent_black();
    });
}

pub(super) fn glyph(name: &'static str, side: f32, color: Hsla) -> Svg {
    svg()
        .path(format!("icons/{name}.svg"))
        .size(px(side))
        .flex_shrink_0()
        .text_color(color)
}

pub(super) fn numeric(key: &str) -> bool {
    !matches!(
        key,
        "key"
            | "at"
            | "plan"
            | "model"
            | "models"
            | "project"
            | "title"
            | "last_activity"
            | "timestamp"
            | "price_snapshot"
            | "service_tier"
            | "window"
            | "notes"
            | "status"
            | "cycle_start_at"
            | "fetched_at"
    )
}

fn tag(label: String, tone: Tone, cx: &App) -> Div {
    let (fg, fill) = tone.colors(cx);
    row()
        .min_w_0()
        .h(px(22.))
        .px(px(8.))
        .gap(px(5.))
        .rounded_md()
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .bg(fill)
        .when(!matches!(tone, Tone::Muted), |d| {
            d.child(div().size(px(5.)).flex_shrink_0().rounded_full().bg(fg))
        })
        .child(div().truncate().child(label))
}

fn meter(value: f64, cx: &App) -> Div {
    let fraction = (value / 100.).clamp(0., 1.) as f32;
    row()
        .h(px(5.))
        .w(px(42.))
        .min_w_0()
        .mr(px(5.))
        .rounded_full()
        .bg(color(cx, 0xe3eaf4, 0x344054))
        .child(
            div()
                .rounded_full()
                .h_full()
                .w(relative(fraction))
                .bg(color(cx, 0x4f88e6, 0x78a9fa)),
        )
}

impl Grid {
    pub(super) fn active_row(&self, index: usize) -> bool {
        self.active.is_some()
            && self
                .rows
                .get(index)
                .is_some_and(|row| row.pick == self.active)
    }

    pub(super) fn cell_body(&self, r: usize, c: usize, cx: &App) -> Div {
        let cell = &self.rows[r].cells[self.indices[c]];
        let key = self.keys[c];
        let first = c == 0;
        let align_right = numeric(key);
        let title_color = if first && self.active_row(r) {
            accent(cx)
        } else {
            ink(cx)
        };
        let mut line = row()
            .min_w_0()
            .flex_1()
            .h_full()
            .gap(px(6.))
            .when(align_right, |line| line.justify_end())
            .text_color(title_color)
            .text_size(px(13.))
            .when(first, |line| line.font_weight(FontWeight::MEDIUM));
        if let Decoration::Badge(tone) = &cell.decoration {
            return line.child(tag(cell.text.clone(), *tone, cx));
        }
        if key == "api_usd_known" && cell.value.is_none() {
            return line.child(tag(cell.text.clone(), Tone::Amber, cx));
        }
        if let Decoration::Swatch(dot) = &cell.decoration {
            line = line
                .gap_2()
                .child(div().size(px(9.)).flex_shrink_0().rounded_full().bg(*dot));
            // Keep the tier visible when a long model name is truncated.
            if self.name == "models"
                && let Some(model) = cell.text.strip_suffix(" (fast)")
            {
                return line.child(
                    row()
                        .min_w_0()
                        .gap_1()
                        .child(div().min_w_0().truncate().child(model.to_owned()))
                        .child(div().flex_shrink_0().text_color(accent(cx)).child("(fast)")),
                );
            }
        } else if first {
            let icon = match key {
                "project" => Some("folder"),
                "key" if cell.text.contains(':') => Some("clock"),
                "key" | "at" => Some("calendar-days"),
                "timestamp" | "fetched_at" => Some("clock"),
                "model" if self.name == "prices" => Some("square-pen"),
                _ => None,
            };
            if let Some(icon) = icon {
                line = line.gap_2().child(glyph(
                    icon,
                    15.,
                    if key == "project" {
                        accent(cx)
                    } else {
                        muted(cx)
                    },
                ));
            }
        }
        if let Decoration::Secondary(detail) = &cell.decoration {
            return line.child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(1.))
                    .child(
                        div()
                            .truncate()
                            .line_height(px(19.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(cell.text.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .line_height(px(17.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(muted(cx))
                            .child(detail.clone()),
                    ),
            );
        }
        if shows_meter(key)
            && let Some(value) = cell.value
        {
            return line.child(meter(value, cx)).child(
                div()
                    .flex_shrink_0()
                    .min_w(px(48.))
                    .text_right()
                    .child(cell.text.clone()),
            );
        }
        let major = matches!(key, "api_usd_known" | "full") && cell.value.is_some();
        if major {
            line = line
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(accent(cx));
        } else if key == "total_tokens" {
            line = line.font_weight(FontWeight::SEMIBOLD);
        } else if key == "notes" || cell.text == "—" || cell.value == Some(0.) {
            line = line.text_color(muted(cx));
        }
        if cell.partial_price() {
            line = line.child(glyph("circle-alert", 14., Tone::Amber.colors(cx).0));
        }
        if let Decoration::Cost { fee: Some(fee), .. } = &cell.decoration {
            return line.child(
                col()
                    .min_w_0()
                    .text_right()
                    .child(
                        div()
                            .truncate()
                            .line_height(px(18.))
                            .child(cell.text.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .line_height(px(15.))
                            .text_size(px(11.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(muted(cx))
                            .child(fee.clone()),
                    ),
            );
        }
        line.child(div().min_w_0().truncate().child(cell.text.clone()))
    }
}

pub(super) fn shows_meter(key: &str) -> bool {
    matches!(
        key,
        "price_coverage_percent" | "tier_coverage_percent" | "used_percent"
    )
}
