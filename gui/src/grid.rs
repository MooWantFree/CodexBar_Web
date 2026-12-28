//! Shared virtualized table. DataTable keeps scroll state across parent renders.
//! The delegate owns a projection of the result, not a database connection.
use crate::{Board, model::*, view::*};
use gpui_kit::{
    component::{Sizable, table::*, tooltip::Tooltip},
    prelude::FluentBuilder,
    *,
};
use serde_json::Value;
use std::{
    cell::RefCell,
    cmp::Ordering,
    collections::{HashMap, HashSet, hash_map::Entry},
};

mod appearance;
mod controls;
pub use appearance::Tone;
use appearance::*;

#[derive(Clone, PartialEq)]
pub enum Pick {
    Project(String),
    Session(String, bool),
    Cycle(i64),
    Price(String),
    Reset(chrono::DateTime<chrono::Utc>),
}
#[derive(Clone)]
pub struct Cell {
    pub text: String,
    pub hint: String,
    pub value: Option<f64>,
    decoration: Decoration,
}
impl From<String> for Cell {
    fn from(s: String) -> Self {
        Self {
            text: s,
            hint: String::new(),
            value: None,
            decoration: Decoration::Plain,
        }
    }
}
impl Cell {
    pub fn badge(mut self, tone: Tone) -> Self {
        self.decoration = Decoration::Badge(tone);
        self
    }
    pub fn swatch(mut self, color: Hsla) -> Self {
        self.decoration = Decoration::Swatch(color);
        self
    }
    pub fn secondary(mut self, caption: String) -> Self {
        if !caption.is_empty() && caption != self.text {
            self.decoration = Decoration::Secondary(caption);
        }
        self
    }
    pub fn cost_detail(mut self, fee: Option<String>, warning: Option<String>) -> Self {
        self.decoration = Decoration::Cost { fee, warning };
        self
    }
    fn partial_price(&self) -> bool {
        matches!(
            self.decoration,
            Decoration::Cost {
                warning: Some(_),
                ..
            }
        )
    }
    fn accessible_text(&self) -> String {
        match &self.decoration {
            Decoration::Secondary(s) => format!("{}   {s}", self.text),
            Decoration::Cost { fee, warning } => {
                let mut text = self.text.clone();
                for detail in fee.iter().chain(warning) {
                    text.push_str(" (");
                    text.push_str(detail);
                    text.push(')');
                }
                text
            }
            _ => self.text.clone(),
        }
    }
    pub fn number(mut self, v: Option<f64>) -> Self {
        self.value = v;
        self
    }
    pub fn note(mut self, s: String) -> Self {
        self.hint = s;
        self
    }
}
#[derive(Default)]
pub struct Row {
    pub cells: Vec<Cell>,
    pub pick: Option<Pick>,
    pub expand: Option<(String, bool)>,
    pub depth: usize,
}
impl Row {
    pub fn new(cells: Vec<Cell>) -> Self {
        Self {
            cells,
            ..Default::default()
        }
    }
    pub fn action(mut self, p: Pick) -> Self {
        self.pick = Some(p);
        self
    }
}
pub type Spec = (&'static str, &'static str, f32);
struct Grid {
    name: &'static str,
    columns: Vec<Column>,
    indices: Vec<usize>,
    keys: Vec<&'static str>,
    rows: Vec<Row>,
    owner: WeakEntity<Board>,
    empty: String,
    short_amount: SharedString,
    short_speed: SharedString,
    expand_label: [String; 2],
    count: usize,
    active: Option<Pick>,
    sorting: Option<(usize, bool)>,
    preferred: Option<Vec<f32>>,
    viewport: Pixels,
    partial_prices: bool,
}
impl Grid {
    fn replace_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.count = if self.name == "sessions" {
            self.rows.iter().filter(|r| r.depth == 0).count()
        } else {
            self.rows.len()
        };
        // Warn even when the user has hidden the price column.
        self.partial_prices = self
            .rows
            .iter()
            .any(|row| row.cells.iter().any(Cell::partial_price));
        // Requests are sorted and paginated by the backend.
        if self.name != "requests"
            && let Some((col, desc)) = self.sorting
        {
            self.sort(col, desc);
        }
    }

    fn overflows(&self) -> bool {
        self.viewport > px(0.)
            && self.columns.iter().map(|c| f32::from(c.width)).sum::<f32>()
                > f32::from(self.viewport) + 1.
    }
    fn fit_viewport(&mut self, width: Pixels) -> bool {
        self.viewport = width;
        let Some(preferred) = &self.preferred else {
            return false;
        };
        let Some(first) = self.columns.first() else {
            return false;
        };
        let widths = fit_widths(preferred, f32::from(width), f32::from(first.max_width));
        let mut changed = false;
        for (column, width) in self.columns.iter_mut().zip(widths) {
            changed |= column.width != px(width);
            column.width = px(width);
        }
        changed
    }
    fn toggle_order(
        table: &mut TableState<Self>,
        col: usize,
        w: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let grid = table.delegate_mut();
        let desc = grid.sorting != Some((col, true));
        grid.perform_sort(
            col,
            if desc {
                ColumnSort::Descending
            } else {
                ColumnSort::Ascending
            },
            w,
            cx,
        );
        table.refresh(cx);
    }
    fn sort(&mut self, col: usize, desc: bool) {
        let i = self.indices[col];
        // Sort the parent groups as a unit, keeping all descendants in tree order.
        let mut groups: Vec<Vec<Row>> = vec![];
        for row in self.rows.drain(..) {
            if row.depth == 0 || groups.is_empty() {
                groups.push(vec![]);
            }
            groups.last_mut().unwrap().push(row);
        }
        groups.sort_by(|a, b| {
            let a = &a[0].cells[i];
            let b = &b[0].cells[i];
            let ord = match (a.value, b.value) {
                (Some(x), Some(y)) => x.total_cmp(&y),
                (Some(_), None) => return Ordering::Less,
                (None, Some(_)) => return Ordering::Greater,
                _ => a.text.cmp(&b.text),
            };
            if desc { ord.reverse() } else { ord }
        });
        self.rows = groups.into_iter().flatten().collect();
    }
    fn copy(&self) -> String {
        let mut text = self
            .columns
            .iter()
            .map(|v| v.name.as_ref())
            .collect::<Vec<&str>>()
            .join("\t");
        for row in &self.rows {
            text.push('\n');
            text.push_str(
                &self
                    .indices
                    .iter()
                    .map(|i| {
                        row.cells[*i]
                            .accessible_text()
                            .replace(['\r', '\n', '\t'], " ")
                    })
                    .collect::<Vec<_>>()
                    .join("\t"),
            );
        }
        text
    }
}
impl TableDelegate for Grid {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }
    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }
    fn column(&self, i: usize, _: &App) -> Column {
        self.columns[i].clone()
    }
    fn cell_text(&self, r: usize, c: usize, _: &App) -> String {
        self.rows[r].cells[self.indices[c]].accessible_text()
    }
    fn row_key(&self, r: usize, _: &App) -> Option<component::SelectionKey> {
        let id = match self.rows[r].pick.as_ref()? {
            Pick::Project(id) | Pick::Price(id) => id.clone(),
            Pick::Session(id, own) => format!("{own}-{id}"),
            Pick::Reset(t) => t.to_rfc3339(),
            Pick::Cycle(id) => id.to_string(),
        };
        Some(SharedString::from(id).into())
    }
    fn cell_label(&self, r: usize, c: usize, _: &App) -> Option<SharedString> {
        Some(self.rows[r].cells[self.indices[c]].accessible_text().into())
    }
    fn render_last_empty_col(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div().w_0()
    }
    fn render_tr(
        &mut self,
        r: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let selected = self.active_row(r);
        div()
            .id(("report-row", r))
            .bg(if selected {
                subtle(cx)
            } else {
                crate::view::surface(cx)
            })
            .border_color(if r + 1 == self.rows.len() && !self.overflows() {
                transparent_black()
            } else {
                rule(cx)
            })
            .when(self.rows[r].pick.is_some(), |d| d.cursor_pointer())
            .when(selected, |d| {
                d.relative().child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(7.))
                        .bottom(px(7.))
                        .w(px(3.))
                        .rounded_full()
                        .bg(accent(cx)),
                )
            })
    }
    fn render_th(
        &mut self,
        i: usize,
        w: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let name = self.columns[i].name.clone();
        let clipped = f32::from(self.columns[i].width)
            < text_width(w, name.clone(), 12., FontWeight::SEMIBOLD) + 42.;
        let caption = match self.keys[i] {
            "api_usd_known" => self.short_amount.clone(),
            "output_tokens_per_second" if clipped => self.short_speed.clone(),
            _ => name.clone(),
        };
        let show_full = clipped || name != caption;
        let sortable = self.columns[i].sort.is_some();
        let selected = self.sorting.filter(|(c, _)| *c == i).map(|(_, d)| d);
        let right = numeric(self.keys[i]);
        let color = if selected.is_some() || self.keys[i] == "full" {
            accent(cx)
        } else {
            muted(cx)
        };
        let arrow = match selected {
            Some(true) => "arrow_down",
            Some(false) => "arrow_up",
            None => "arrow_sort",
        };
        let sort_icon = || {
            div()
                .flex_shrink_0()
                .when(selected.is_none(), |d| {
                    d.opacity(0.).group_hover("heading", |s| s.opacity(1.))
                })
                .child(glyph(arrow, 14., color))
        };
        let border = accent(cx);
        let label = row()
            .id(("sort", i))
            .group("heading")
            .size_full()
            .min_w_0()
            .gap_1()
            .text_color(color)
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .when(right, |d| d.justify_end())
            .when(sortable && right, |d| d.child(sort_icon()))
            .child(div().min_w_0().truncate().child(caption))
            .when(sortable && !right, |d| d.child(sort_icon()));
        label
            .when(sortable, |d| {
                d.cursor_pointer()
                    .role(Role::Button)
                    .aria_label(name.clone())
                    .focusable()
                    .tab_index(0)
                    .focus_visible(move |s| s.border_b_2().border_color(border))
                    .hover(move |s| s.text_color(border))
                    .on_click(cx.listener(move |table, _, w, cx| {
                        cx.stop_propagation();
                        Grid::toggle_order(table, i, w, cx);
                    }))
            })
            .when(show_full, |d| {
                d.tooltip(move |w, cx| Tooltip::new(name.clone()).build(w, cx))
            })
    }
    fn render_empty(
        &mut self,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        row()
            .size_full()
            .justify_center()
            .gap_2()
            .text_color(muted(cx))
            .child(glyph("table", 16., muted(cx)))
            .child(self.empty.clone())
    }
    fn perform_sort(
        &mut self,
        c: usize,
        sort: ColumnSort,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) {
        let desc = !matches!(sort, ColumnSort::Ascending);
        self.sorting = Some((c, desc));
        let name = self.name;
        let field = self.keys[c];
        let owner = self.owner.clone();
        if name != "requests" {
            self.sort(c, desc);
        }
        cx.defer(move |cx| {
            let _ = owner.update_in(cx, |v, w, cx| {
                if name == "requests" {
                    v.request_sort = (field.into(), desc);
                    v.request_page = 0;
                    v.load_detail(w, cx);
                } else {
                    v.tables.orders.borrow_mut().insert(name, (field, desc));
                }
            });
        });
        cx.notify();
    }
    fn render_td(
        &mut self,
        r: usize,
        c: usize,
        w: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let item = &self.rows[r];
        let cell = &item.cells[self.indices[c]];
        let mut line = div()
            .id(("value", c))
            .flex()
            .size_full()
            .items_center()
            .min_w_0();
        if c == 0 && self.name == "sessions" {
            if let Some((key, expanded)) = &item.expand {
                let key = key.clone();
                let owner = self.owner.clone();
                let icon = if *expanded {
                    "chevron_down"
                } else {
                    "chevron_right"
                };
                let bg = accent(cx).opacity(0.10);
                let label = format!(
                    "{} · {}",
                    self.expand_label[usize::from(*expanded)],
                    cell.text
                );
                let focus = accent(cx);
                // GPUI turns Enter/Space into a single click on key-up.
                // The expander stops mouse-down from selecting the row, so
                // focus it explicitly before handling the click.
                let handle = w
                    .use_keyed_state(
                        SharedString::from(format!("session-toggle-{key}")),
                        cx,
                        |_, cx| cx.focus_handle().tab_stop(true).tab_index(0),
                    )
                    .read(cx)
                    .clone();
                line = line.child(
                    row()
                        .id(("expand", r))
                        .role(Role::Button)
                        .aria_label(label)
                        .aria_expanded(*expanded)
                        .track_focus(&handle)
                        .focus_visible(move |s| s.border_2().border_color(focus))
                        .size(px(24.))
                        .ml(px(-5.))
                        .mr(px(3.))
                        .flex_shrink_0()
                        .justify_center()
                        .rounded_md()
                        .cursor_pointer()
                        .hover(move |d| d.bg(bg))
                        .child(glyph(icon, 16., muted(cx)))
                        .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                            w.focus(&handle, cx);
                            cx.stop_propagation();
                        })
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = owner.update(cx, |v, cx| v.toggle_session(&key, cx));
                        }),
                );
            } else if item.depth > 0 {
                line = line.child(
                    row()
                        .ml(px(item.depth.min(5) as f32 * 12.))
                        .mr_2()
                        .child(glyph("arrow_turn_right", 14., muted(cx))),
                );
            } else {
                line = line.child(div().w(px(22.)).flex_shrink_0());
            }
        }
        let full = cell.accessible_text();
        let emphasized = matches!(self.keys[c], "api_usd_known" | "full" | "total_tokens");
        let weight = if emphasized || matches!(cell.decoration, Decoration::Secondary(_)) {
            FontWeight::SEMIBOLD
        } else if c == 0 {
            FontWeight::MEDIUM
        } else {
            FontWeight::NORMAL
        };
        let reserve = if shows_meter(self.keys[c]) {
            76.
        } else if c == 0 || cell.partial_price() {
            52.
        } else {
            24.
        };
        let clipped = text_width(w, cell.text.clone(), 13., weight) + reserve
            > f32::from(self.columns[c].width);
        let tooltip = if matches!(cell.decoration, Decoration::Cost { .. }) && !cell.hint.is_empty()
        {
            format!("{full}\n{}", cell.hint)
        } else if !cell.hint.is_empty() && (cell.hint != full || clipped) {
            cell.hint.clone()
        } else if clipped || matches!(cell.decoration, Decoration::Secondary(_)) {
            full
        } else {
            String::new()
        };
        line.child(
            self.cell_body(r, c, cx)
                .id("cell-text")
                .when(!tooltip.is_empty(), |d| {
                    d.tooltip(move |w, cx| Tooltip::new(tooltip.clone()).build(w, cx))
                }),
        )
    }
}
pub struct Tables {
    inner: RefCell<HashMap<&'static str, Entity<TableState<Grid>>>>,
    dirty_rows: RefCell<HashSet<&'static str>>,
    orders: RefCell<HashMap<&'static str, (&'static str, bool)>>,
}
impl Default for Tables {
    fn default() -> Self {
        let orders = ["models", "ledger", "projectDays", "projects", "sessions"]
            .into_iter()
            .map(|name| (name, ("api_usd_known", true)))
            .collect();
        Self {
            inner: RefCell::default(),
            dirty_rows: RefCell::default(),
            orders: RefCell::new(orders),
        }
    }
}
impl Tables {
    // Scans may update only metadata or an unrelated project. Compare each
    // table's own input and coalesce updates until it is next rendered.
    pub fn report_changed(&self, slot: Slot, old: &Value, new: &Value, grain: &str) {
        let mut dirty = self.dirty_rows.borrow_mut();
        let mut check = |name: &'static str, key: &str| {
            if old[key] != new[key] {
                dirty.insert(name);
            }
        };
        match slot {
            Slot::Summary => {
                check("models", "models_by_tier");
                check("ledger", grain);
            }
            Slot::Projects => check("projects", "projects"),
            Slot::Project => check("projectDays", grain),
            Slot::Sessions => check("sessions", "sessions"),
            Slot::Session => check("requests", "requests"),
            Slot::Prices => {
                check("prices", "models");
                // A scheduled multiplier can take effect without a catalog edit.
                dirty.insert("rates");
            }
            Slot::Account => check("resetList", "reset_records"),
            Slot::History => check("history", "cycles"),
            Slot::Readings => check("readings", "observations"),
            _ => {}
        }
    }

    pub fn clear(&self, name: &str) {
        self.inner.borrow_mut().remove(name);
        self.dirty_rows.borrow_mut().remove(name);
    }
    pub fn reset(&self) {
        self.inner.borrow_mut().clear();
        self.dirty_rows.borrow_mut().clear();
    }
}
impl Board {
    fn active_pick(&self, name: &str) -> Option<Pick> {
        match name {
            "sessions" => self
                .session
                .as_ref()
                .map(|(id, own)| Pick::Session(id.clone(), *own)),
            "projects" => self.project.clone().map(Pick::Project),
            "prices" => self.editing.clone().map(Pick::Price),
            "resetList" => self.selected_reset.map(Pick::Reset),
            "history" => self.cycle.map(Pick::Cycle),
            _ => None,
        }
    }
    fn toggle_session(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.into());
        }
        if let Some(table) = self.tables.inner.borrow().get("sessions").cloned() {
            table.update(cx, |state, cx| {
                state.delegate_mut().replace_rows(self.sessions());
                state.refresh(cx);
            });
        }
        cx.notify();
    }

    pub fn pick(&mut self, pick: Pick, w: &mut Window, cx: &mut Context<Self>) {
        match pick {
            Pick::Session(k, own) => {
                self.session = Some((k, own));
                self.request_page = 0;
                self.results.invalidate(Slot::Session);
                self.tables.clear("requests");
                self.load_detail(w, cx)
            }
            Pick::Project(k) => {
                self.project = Some(k);
                self.results.invalidate(Slot::Project);
                self.tables.clear("projectDays");
                self.load_detail(w, cx)
            }
            Pick::Cycle(id) => {
                self.hover = None;
                self.cycle = Some(id);
                self.results.invalidate(Slot::Readings);
                self.tables.clear("readings");
                self.load_quota(w, cx)
            }
            Pick::Price(model) => self.edit_price(model, w, cx),
            Pick::Reset(at) => self.select_reset(at, w, cx),
        }
        cx.notify();
    }
    fn grid_model(
        &self,
        name: &'static str,
        spec: &[Spec],
        rows: Vec<Row>,
        cx: &Context<Self>,
    ) -> Grid {
        let mut grid = Grid {
            name,
            columns: vec![],
            indices: vec![],
            keys: vec![],
            rows: Vec::new(),
            owner: cx.weak_entity(),
            empty: self.t("noData"),
            short_amount: self.t("tableAmount").into(),
            short_speed: self.t("outputShort").into(),
            expand_label: [self.t("expandSession"), self.t("collapseSession")],
            count: 0,
            active: self.active_pick(name),
            sorting: None,
            preferred: None,
            viewport: px(0.),
            partial_prices: false,
        };
        for i in display_order(name, spec) {
            let (key, label, default) = spec[i];
            if i > 0
                && self
                    .prefs
                    .hidden
                    .get(name)
                    .is_some_and(|set| set.contains(key))
            {
                continue;
            }
            let width = self
                .prefs
                .widths
                .get(name)
                .and_then(|list| list.get(i))
                .copied()
                .unwrap_or(default)
                .max(60.);
            let mut column = Column::new(key, self.t(label))
                .width(px(width))
                .paddings(Edges {
                    top: px(0.),
                    bottom: px(0.),
                    left: if i == 0 { PANEL_INSET } else { px(10.) },
                    right: px(12.),
                })
                .min_width(px(60.))
                .resizable(true)
                .movable(false);
            if i == 0 {
                column = column.fixed_left().max_width(px(
                    if name == "sessions" || name == "projects" {
                        260.
                    } else {
                        360.
                    },
                ));
            } else if numeric(key) {
                column = column.text_right();
            }
            if name != "requests" || key != "model" {
                column = column.sortable();
                let selected = if name == "requests" {
                    (key == self.request_sort.0).then_some(self.request_sort.1)
                } else {
                    self.tables
                        .orders
                        .borrow()
                        .get(name)
                        .filter(|(k, _)| *k == key)
                        .map(|(_, d)| *d)
                };
                if let Some(desc) = selected {
                    grid.sorting = Some((grid.columns.len(), desc));
                    column = if desc {
                        column.descending()
                    } else {
                        column.ascending()
                    };
                }
            }
            grid.columns.push(column);
            grid.indices.push(i);
            grid.keys.push(key);
        }
        if !self.prefs.widths.contains_key(name) {
            grid.preferred = Some(
                grid.columns
                    .iter()
                    .map(|col| f32::from(col.width))
                    .collect(),
            );
        }
        grid.replace_rows(rows);
        grid
    }

    fn create_table(
        &self,
        grid: Grid,
        spec: &[Spec],
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TableState<Grid>> {
        let name = grid.name;
        let table = cx.new(|cx| {
            TableState::new(grid, w, cx)
                .row_selectable(true)
                .col_selectable(false)
                .sortable(false)
        });
        let defaults: Vec<f32> = spec.iter().map(|x| x.2).collect();
        cx.subscribe_in(&table, w, move |view, table, event: &TableEvent, w, cx| {
            let grid = table.read(cx).delegate();
            match event {
                TableEvent::SelectRow(i) => {
                    if let Some(p) = grid.rows.get(*i).and_then(|r| r.pick.clone()) {
                        view.pick(p, w, cx);
                    }
                }
                TableEvent::ColumnWidthsChanged(widths) => {
                    let list = view
                        .prefs
                        .widths
                        .entry(name.into())
                        .or_insert_with(|| defaults.clone());
                    for (i, width) in grid.indices.iter().zip(widths) {
                        if let Some(x) = list.get_mut(*i) {
                            *x = f32::from(*width);
                        }
                    }
                    table.update(cx, |state, _| {
                        state.delegate_mut().preferred = None;
                        for (col, width) in state.delegate_mut().columns.iter_mut().zip(widths) {
                            col.width = *width;
                        }
                    });
                    view.save();
                    cx.notify();
                }
                _ => {}
            }
        })
        .detach();

        table
    }

    pub fn grid(
        &self,
        name: &'static str,
        title: String,
        spec: &[Spec],
        make: impl FnOnce() -> Vec<Row>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let dirty = self.tables.dirty_rows.borrow_mut().remove(name);
        let entity = match self.tables.inner.borrow_mut().entry(name) {
            Entry::Vacant(entry) => {
                let grid = self.grid_model(name, spec, make(), cx);
                entry.insert(self.create_table(grid, spec, w, cx)).clone()
            }
            Entry::Occupied(entry) => {
                let entity = entry.get().clone();
                if dirty {
                    // Keep the fitted columns, scroll handles and selection.
                    // A new TableState would first paint with default widths.
                    let rows = make();
                    entity.update(cx, |state, cx| {
                        state.delegate_mut().replace_rows(rows);
                        state.refresh(cx);
                        cx.notify();
                    });
                }
                entity
            }
        };
        let active = self.active_pick(name);
        if entity.read(cx).delegate().active != active {
            entity.update(cx, |state, cx| {
                let grid = state.delegate_mut();
                grid.active = active;
                if state
                    .selected_row()
                    .is_some_and(|r| !state.delegate().active_row(r))
                {
                    state.clear_selection(cx);
                }
                cx.notify();
            });
        }
        let n = entity.read(cx).delegate().rows.len();
        let selected = self.columns.as_deref() == Some(name);
        let embedded = matches!(name, "history" | "readings" | "resetList");

        let top = self.grid_toolbar(&entity, &title, embedded, w, cx);
        let mut out = col()
            .w_full()
            .min_w_0()
            .when(!embedded, |d| panel_frame(d, cx).overflow_hidden())
            .child(top);
        if selected {
            out = out.child(self.column_picker(name, spec, embedded, cx));
        }
        let (row_height, height) = grid_heights(name);
        let natural = HEADER_HEIGHT
            + if n == 0 {
                88.
            } else {
                (n as f32) * row_height
                    + if entity.read(cx).delegate().overflows() {
                        5.
                    } else {
                        0.
                    }
            };
        // A full-height table leaves all vertical scrolling to the parent page.
        let fill = matches!(height, GridHeight::Fill);
        let all_rows = matches!(height, GridHeight::AllRows);
        let body_height = match height {
            GridHeight::Limit(limit) => natural.min(limit),
            GridHeight::Fill | GridHeight::AllRows => natural,
        };
        let body = div()
            .w_full()
            .min_h_0()
            .h(px(body_height))
            .overflow_hidden()
            .when(embedded, |d| d.rounded(CARD_RADIUS))
            .when(!fill, |d| d.flex_shrink_0())
            .when(fill, |d| d.flex_initial());
        let table = DataTable::new(&entity)
            .accessibility_label(title)
            .accessibility_id(name)
            .with_size(component::Size::Size(px(row_height)))
            .header_row_height(px(HEADER_HEIGHT))
            .when(all_rows, |table| {
                table.scrollbar_visible(false, true).scroll_bounce(false)
            })
            .scrollbar_mode(component::scroll::ScrollbarMode::Hover)
            .stripe(false)
            .bordered(false)
            .fixed_cols_border(false);
        let body = body.on_children_prepainted(move |bounds, _, cx| {
            let Some(width) = bounds.first().map(|b| b.size.width) else {
                return;
            };
            let grid = entity.read(cx).delegate();
            if width < px(200.) || grid.viewport == width {
                return;
            }
            let table = entity.downgrade();
            let owner = grid.owner.clone();
            cx.defer(move |cx| {
                let _ = table.update(cx, |state, cx| {
                    if state.delegate_mut().fit_viewport(width) {
                        state.refresh(cx);
                        cx.notify();
                    }
                });
                // Re-evaluate toolbar labels and the scroll cue after layout.
                let _ = owner.update(cx, |_, cx| cx.notify());
            });
        });
        out.when(fill, |d| d.flex_initial().min_h_0())
            .when(!fill, |d| d.flex_shrink_0())
            .child(body.child(table))
    }
}

// Fit a whole number of columns at the leading edge. The remaining ones
// keep their natural widths and are reachable by horizontal scrolling.
fn fit_widths(base: &[f32], viewport: f32, first_max: f32) -> Vec<f32> {
    let mut widths = base.to_vec();
    let available = viewport.floor();
    let mut used = 0.;
    let mut visible = 0;
    for &width in base {
        if visible >= 2 && used + width > available {
            break;
        }
        used += width;
        visible += 1;
    }
    if visible == 0 {
        return widths;
    }
    let mut remaining = available;
    for (i, width) in widths[..visible].iter_mut().enumerate() {
        let desired = (remaining * *width / used).round();
        used -= *width;
        *width = desired.clamp(60., if i == 0 { first_max } else { 1200. });
        remaining -= *width;
    }
    widths
}

// Keep the persisted column widths indexed by the original schema, even
// when the table prioritizes different fields in the visible pane.
fn display_order(name: &str, spec: &[Spec]) -> Vec<usize> {
    let priority: &[&str] = match name {
        "ledger" | "projectDays" => &[
            "key",
            "total_tokens",
            "api_usd_known",
            "calls",
            "input_tokens",
            "cached_input_tokens",
            "output_tokens",
            "price_coverage_percent",
        ],
        "models" => &[
            "model",
            "api_usd_known",
            "calls",
            "input_tokens",
            "cached_input_tokens",
            "output_tokens",
            "output_tokens_per_second",
        ],
        "requests" => &["timestamp", "model", "api_usd_known", "service_tier"],
        "history" => &["plan", "cycle_start_at", "used_percent", "full"],
        _ => &[],
    };
    let mut indices: Vec<_> = (0..spec.len()).collect();
    indices.sort_by_key(|i| {
        priority
            .iter()
            .position(|k| *k == spec[*i].0)
            .unwrap_or(usize::MAX)
    });
    indices
}

#[cfg(test)]
mod tests {
    use super::{
        Cell, GridHeight, Slot, Tables, display_order, fit_widths, grid_heights, shows_meter,
    };
    use serde_json::json;

    #[test]
    fn a_tier_correction_refreshes_only_the_model_breakdown() {
        let tables = Tables::default();
        let old = json!({"models_by_tier":[{"key":"same","calls":3,"fast_calls":0}]});
        let new = json!({"models_by_tier":[{"key":"same","calls":2,"fast_calls":0},{"key":"same","calls":1,"fast_calls":1}]});
        tables.report_changed(Slot::Summary, &old, &new, "daily");
        assert!(tables.dirty_rows.borrow().contains("models"));
        assert!(!tables.dirty_rows.borrow().contains("ledger"));
    }

    #[test]
    fn unrelated_scans_leave_the_selected_project_table_alone() {
        let tables = Tables::default();
        let detail = json!({"daily":[{"key":"2026-12-17","calls":3}]});
        let old = json!({"projects":[{"key":"focus","calls":3},{"key":"other","calls":1}]});
        let new = json!({"projects":[{"key":"focus","calls":3},{"key":"other","calls":2}]});
        tables.report_changed(Slot::Projects, &old, &new, "daily");
        tables.report_changed(Slot::Project, &detail, &detail, "daily");
        assert!(tables.dirty_rows.borrow().contains("projects"));
        assert!(!tables.dirty_rows.borrow().contains("projectDays"));

        let updated = json!({"daily":[{"key":"2026-12-17","calls":4}]});
        tables.report_changed(Slot::Project, &detail, &updated, "daily");
        tables.report_changed(Slot::Project, &updated, &updated, "daily");
        assert!(tables.dirty_rows.borrow().contains("projectDays"));
        tables.clear("projectDays");
        assert!(!tables.dirty_rows.borrow().contains("projectDays"));
        tables.reset();
        assert!(tables.dirty_rows.borrow().is_empty());
    }

    #[test]
    fn compare_the_displayed_grain_even_when_daily_totals_are_unchanged() {
        let tables = Tables::default();
        let old = json!({"last_scan":"a","daily":[{"calls":2}],"hourly":[{"calls":2}]});
        let new = json!({"last_scan":"b","daily":[{"calls":2}],"hourly":[{"calls":1},{"calls":1}]});
        for slot in [Slot::Summary, Slot::Project] {
            tables.report_changed(slot, &old, &new, "daily");
        }
        assert!(tables.dirty_rows.borrow().is_empty());
        for slot in [Slot::Summary, Slot::Project] {
            tables.report_changed(slot, &old, &new, "hourly");
        }
        let dirty = tables.dirty_rows.borrow();
        assert!(dirty.contains("ledger") && dirty.contains("projectDays"));
        assert!(!dirty.contains("models"));
    }

    #[test]
    fn split_pane_fits_title_and_amount_without_squeezing_other_columns() {
        let base = [235., 135., 125., 82.];
        for width in [292., 319., 393.5] {
            let fitted = fit_widths(&base, width, 260.);
            assert_eq!(fitted[0] + fitted[1], width.floor());
            assert!(fitted[0] <= 260.);
            assert!(fitted[1] >= 100.);
            assert_eq!(fitted[2..], base[2..]);
        }
        let wide = fit_widths(&base, 610., 260.);
        assert_eq!(wide.iter().sum::<f32>(), 610.);
    }

    #[test]
    fn ledger_fits_complete_columns_and_caps_the_frozen_column() {
        let base = [145., 125., 135., 82., 125., 118., 103., 120., 98.];
        let fitted = fit_widths(&base, 1033., 360.);
        assert_eq!(fitted[..8].iter().sum::<f32>(), 1033.);
        assert_eq!(fitted[8], base[8]);
        assert_eq!(fit_widths(&base[..1], 1033., 360.), [360.]);
        assert!(fit_widths(&[], 1033., 360.).is_empty());
    }

    #[test]
    fn display_order_refers_back_to_saved_schema_indices() {
        let spec = [
            "key",
            "input_tokens",
            "calls",
            "api_usd_known",
            "total_tokens",
            "custom",
        ]
        .map(|k| (k, k, 120.));
        assert_eq!(display_order("ledger", &spec), [0, 4, 3, 2, 1, 5]);
        assert_eq!(display_order("sessions", &spec), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn model_breakdown_leaves_vertical_scrolling_to_the_overview() {
        assert!(matches!(grid_heights("models").1, GridHeight::AllRows));
        assert!(matches!(
            grid_heights("projectDays").1,
            GridHeight::Limit(_)
        ));
        assert!(matches!(grid_heights("ledger").1, GridHeight::Fill));
    }

    #[test]
    fn quota_history_keeps_the_full_estimate_in_view() {
        let spec = [
            "plan",
            "cycle_start_at",
            "fetched_at",
            "used_percent",
            "full",
            "n",
            "notes",
        ]
        .map(|k| (k, k, 120.));
        assert_eq!(display_order("history", &spec), [0, 1, 3, 4, 2, 5, 6]);
    }

    #[test]
    fn copied_labels_keep_subtitles_and_partial_price_warnings() {
        let session = Cell::from("Session".to_owned()).secondary("Project".to_owned());
        assert_eq!(session.accessible_text(), "Session   Project");
        let price = Cell::from("$1.5000".to_owned())
            .number(Some(1.5))
            .cost_detail(
                Some("含 Fast 加价 $0.5000".into()),
                Some("部分调用计价不完整".into()),
            );
        assert_eq!(
            price.accessible_text(),
            "$1.5000 (含 Fast 加价 $0.5000) (部分调用计价不完整)"
        );
        assert!(price.partial_price());
        assert_eq!(price.value, Some(1.5));
    }

    #[test]
    fn full_estimate_is_an_amount() {
        assert!(!shows_meter("full"));
        assert!(shows_meter("used_percent"));
        assert!(shows_meter("price_coverage_percent"));
    }
}
