//! Shared virtualized table. DataTable keeps scroll state across parent renders.
//! The delegate owns a projection of the result, not a database connection.
use crate::{Board, model::*, view::*};
use gpui_kit::{
    component::{ActiveTheme, table::*, tooltip::Tooltip},
    prelude::FluentBuilder,
    *,
};
use std::{cell::RefCell, cmp::Ordering, collections::HashMap};

#[derive(Clone)]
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
}
impl From<String> for Cell {
    fn from(s: String) -> Self {
        Self {
            text: s,
            hint: String::new(),
            value: None,
        }
    }
}
impl Cell {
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
    pub member: bool,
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
}
impl Grid {
    fn sort(&mut self, col: usize, desc: bool) {
        let i = self.indices[col];
        // Sort the parent groups as a unit, keeping all descendants in tree order.
        let mut groups: Vec<Vec<Row>> = vec![];
        for row in self.rows.drain(..) {
            if !row.member || groups.is_empty() {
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
                    .map(|i| row.cells[*i].text.replace(['\r', '\n', '\t'], " "))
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
        self.rows[r].cells[self.indices[c]].text.clone()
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
    fn render_th(
        &mut self,
        i: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let name = self.columns[i].name.clone();
        let label = div()
            .w_full()
            .truncate()
            .text_color(cx.theme().muted_foreground)
            .child(name.clone());
        hint(("header", i), label, name.to_string())
    }
    fn render_empty(
        &mut self,
        _: &mut Window,
        _: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .justify_center()
            .items_center()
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
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = &self.rows[r];
        let cell = &row.cells[self.indices[c]];
        let hint = if cell.hint.is_empty() {
            cell.text.clone()
        } else {
            cell.hint.clone()
        };
        let mut line = div()
            .id(("value", c))
            .flex()
            .w_full()
            .items_center()
            .gap_1()
            .text_size(px(13.));
        if c == 0 {
            if let Some((key, expanded)) = &row.expand {
                let key = key.clone();
                let owner = self.owner.clone();
                line = line.child(
                    div()
                        .id(("expand", r))
                        .w(px(22.))
                        .cursor_pointer()
                        .text_color(cx.theme().primary)
                        .child(if *expanded { "▾" } else { "▸" })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            let _ = owner.update(cx, |v, cx| {
                                if !v.expanded.remove(&key) {
                                    v.expanded.insert(key.clone());
                                }
                                let table = v.tables.inner.borrow().get("sessions").cloned();
                                if let Some(table) = table {
                                    table.update(cx, |state, cx| {
                                        let grid = state.delegate_mut();
                                        grid.rows = v.sessions();
                                        if let Some((field, desc)) =
                                            v.tables.orders.borrow().get("sessions")
                                            && let Some(col) =
                                                grid.keys.iter().position(|k| k == field)
                                        {
                                            grid.sort(col, *desc);
                                        }
                                        state.refresh(cx);
                                    });
                                }
                                cx.notify();
                            });
                        }),
                );
            }
            if row.pick.is_some() {
                line = line
                    .cursor_pointer()
                    .text_color(cx.theme().primary)
                    .font_weight(FontWeight::MEDIUM);
            }
        } else if cell.value.is_some() {
            line = line.justify_end();
        }
        line.child(div().min_w_0().truncate().child(cell.text.clone()))
            .tooltip(move |w, cx| Tooltip::new(hint.clone()).build(w, cx))
    }
}
pub struct Tables {
    inner: RefCell<HashMap<&'static str, Entity<TableState<Grid>>>>,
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
            orders: RefCell::new(orders),
        }
    }
}
impl Tables {
    pub fn clear(&self, name: &str) {
        self.inner.borrow_mut().remove(name);
    }
    pub fn reset(&self) {
        self.inner.borrow_mut().clear();
    }
}
impl Board {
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
    pub fn grid(
        &self,
        name: &'static str,
        title: String,
        spec: &[Spec],
        make: impl FnOnce() -> Vec<Row>,
        height: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let entity = self
            .tables
            .inner
            .borrow_mut()
            .entry(name)
            .or_insert_with(|| {
                let mut grid = Grid {
                    name,
                    columns: vec![],
                    indices: vec![],
                    keys: vec![],
                    rows: make(),
                    owner: cx.weak_entity(),
                    empty: self.t("noData"),
                };
                let mut sort = None;
                for (i, &(key, label, default)) in spec.iter().enumerate() {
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
                        .max(70.);
                    let mut column = Column::new(key, self.t(label))
                        .width(px(width))
                        .resizable(true)
                        .movable(false);
                    if i == 0 {
                        column = column.fixed_left();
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
                            column = if desc {
                                column.descending()
                            } else {
                                column.ascending()
                            };
                            if name != "requests" {
                                sort = Some((grid.columns.len(), desc));
                            }
                        }
                    }
                    grid.columns.push(column);
                    grid.indices.push(i);
                    grid.keys.push(key);
                }
                if let Some((c, d)) = sort {
                    grid.sort(c, d);
                }
                let table = cx.new(|cx| {
                    TableState::new(grid, w, cx)
                        .row_selectable(true)
                        .sortable(true)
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
                            view.save();
                        }
                        _ => {}
                    }
                })
                .detach();
                table
            })
            .clone();
        let n = entity.read(cx).delegate().rows.len();
        let mut top = row().justify_between().gap_1().child(
            div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(format!("{title}  ·  {n}")),
        );
        let selected = self.columns.as_deref() == Some(name);
        top = top.child(
            row()
                .gap_1()
                .child(btn(
                    format!("cols-{name}"),
                    self.t("columns"),
                    selected,
                    cx,
                    move |v, _, _| {
                        v.columns = if selected { None } else { Some(name.into()) };
                    },
                ))
                .child(btn(
                    format!("copy-{name}"),
                    self.t("copy"),
                    false,
                    cx,
                    move |v, _, cx| {
                        let text = v.tables.inner.borrow()[name].read(cx).delegate().copy();
                        cx.write_to_clipboard(ClipboardItem::new_string(text));
                        v.notice = v.t("copied");
                    },
                )),
        );
        let mut out = col().w_full().min_w_0().gap_2().child(top);
        if selected {
            let mut strip = row().gap_1().flex_wrap();
            for &(key, label, _) in spec.iter().skip(1) {
                let on = !self
                    .prefs
                    .hidden
                    .get(name)
                    .is_some_and(|set| set.contains(key));
                strip = strip.child(btn(
                    format!("show-{name}-{key}"),
                    self.t(label),
                    on,
                    cx,
                    move |v, _, _| {
                        let hidden = v.prefs.hidden.entry(name.into()).or_default();
                        if !hidden.remove(key) {
                            hidden.insert(key.into());
                        }
                        v.tables.clear(name);
                        v.save();
                    },
                ));
            }
            out = out.child(strip)
        }
        let container = div()
            .w_full()
            .min_h_0()
            .when(height > 0., |d| d.h(px(height)).flex_shrink_0())
            .when(height <= 0., |d| d.flex_1());
        out.when(height <= 0., |d| d.flex_1().min_h_0())
            .child(container.child(DataTable::new(&entity).stripe(true).bordered(true)))
    }
}
