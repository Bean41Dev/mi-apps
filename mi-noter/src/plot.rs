//! Plotting a tab's data: JSON, JSON Lines or CSV read into tables, a dialog that maps the
//! columns to axes, and plot tabs that draw the charts with `egui_plot`.

use std::collections::HashMap;

use eframe::egui;
use egui_plot::{GridInput, GridMark, HoverPosition, Legend, Line, Plot, Points};
use serde_json::Value;

/// A cell of a table.
#[derive(Clone, Debug, PartialEq)]
pub enum Cell {
    Num(f64),
    Text(String),
    Empty,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Number,
    /// Times: ISO 8601 text, or seconds or milliseconds since 1970 in a column named like a
    /// time.
    Time {
        millis: bool,
    },
    Text,
}

pub struct Column {
    pub name: String,
    pub kind: Kind,
    cells: Vec<Cell>,
}

impl Column {
    /// The cell as a position on an axis: numbers as they are, times in seconds since 1970.
    fn value(&self, row: usize) -> Option<f64> {
        match (&self.cells[row], self.kind) {
            (Cell::Num(n), Kind::Time { millis: true }) => Some(n / 1000.0),
            (Cell::Num(n), _) => Some(*n),
            (Cell::Text(t), Kind::Time { .. }) => parse_time(t),
            (Cell::Text(t), Kind::Number) => number(t),
            _ => None,
        }
    }

    /// The cell as a series name, for Split by.
    fn text(&self, row: usize) -> Option<String> {
        match &self.cells[row] {
            Cell::Num(n) => Some(format_num(*n)),
            Cell::Text(t) => Some(t.clone()),
            Cell::Empty => None,
        }
    }
}

/// Rows of the data, column by column.
pub struct Table {
    /// Where it was found, and how many rows it has.
    pub label: String,
    pub columns: Vec<Column>,
    pub rows: usize,
}

fn number(text: &str) -> Option<f64> {
    text.trim().parse().ok().filter(|n: &f64| n.is_finite())
}

/// Collects rows of named cells into columns; a row without a column gets `Empty` there.
#[derive(Default)]
struct Builder {
    names: Vec<String>,
    index: HashMap<String, usize>,
    cells: Vec<Vec<Cell>>,
    rows: usize,
}

impl Builder {
    fn add_row(&mut self, row: Vec<(String, Cell)>) {
        for (name, cell) in row {
            let i = match self.index.get(&name) {
                Some(&i) => i,
                None => {
                    self.index.insert(name.clone(), self.names.len());
                    self.names.push(name);
                    self.cells.push(Vec::new());
                    self.names.len() - 1
                }
            };
            self.cells[i].resize(self.rows, Cell::Empty);
            self.cells[i].push(cell);
        }
        self.rows += 1;
    }

    fn finish(self, place: &str) -> Table {
        let rows = self.rows;
        let columns = (self.names.into_iter().zip(self.cells))
            .map(|(name, mut cells)| {
                cells.resize(rows, Cell::Empty);
                let kind = kind(&name, &cells);
                Column { name, kind, cells }
            })
            .collect();
        Table {
            label: format!("{place}: {rows} rows"),
            columns,
            rows,
        }
    }
}

fn kind(name: &str, cells: &[Cell]) -> Kind {
    let filled = || cells.iter().filter(|c| **c != Cell::Empty);
    let nums: Option<Vec<f64>> = filled()
        .map(|c| match c {
            Cell::Num(n) => Some(*n),
            Cell::Text(t) => number(t),
            Cell::Empty => None,
        })
        .collect();
    match nums {
        Some(nums) if !nums.is_empty() => {
            let all_in = |r: std::ops::Range<f64>| nums.iter().all(|n| r.contains(n));
            // Seconds and milliseconds between 2001 and 2286.
            match time_name(name) {
                true if all_in(1e9..1e10) => Kind::Time { millis: false },
                true if all_in(1e12..1e13) => Kind::Time { millis: true },
                _ => Kind::Number,
            }
        }
        _ if filled().next().is_some()
            && filled().all(|c| matches!(c, Cell::Text(t) if parse_time(t).is_some())) =>
        {
            Kind::Time { millis: false }
        }
        _ => Kind::Text,
    }
}

/// A column name that says it holds times, like `timestamp`, `created_at` or `ts`.
fn time_name(name: &str) -> bool {
    let n = name.rsplit('.').next().unwrap_or(name).to_lowercase();
    ["time", "date", "stamp"].iter().any(|w| n.contains(w))
        || n == "ts"
        || n == "t"
        || n.ends_with("_ts")
        || n.ends_with("_at")
}

/// The tables in `text`: JSON (arrays of objects, objects of objects, arrays of numbers or of
/// arrays), JSON Lines, or CSV with a header row. The biggest comes first.
pub fn tables(text: &str) -> Vec<Table> {
    let mut out = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        json_tables(&v, "", &mut out);
    } else if let Some(t) = json_lines(text) {
        out.push(t);
    } else if let Some(t) = csv_table(text) {
        out.push(t);
    }
    out.sort_by_key(|t| std::cmp::Reverse(t.rows));
    out
}

fn join(prefix: &str, key: &str) -> String {
    match prefix {
        "" => key.to_owned(),
        _ => format!("{prefix}.{key}"),
    }
}

fn json_tables(v: &Value, path: &str, out: &mut Vec<Table>) {
    let place = if path.is_empty() { "Top level" } else { path };
    match v {
        Value::Array(items) if items.len() >= 2 => {
            let flat = items.iter().all(|i| i.is_number() || i.is_null());
            if flat || items.iter().all(|i| i.is_object() || i.is_array()) {
                let mut b = Builder::default();
                for item in items {
                    let mut row = Vec::new();
                    flatten(item, if flat { "value" } else { "" }, &mut row);
                    b.add_row(row);
                }
                out.push(b.finish(place));
            }
        }
        Value::Object(map) => {
            if map.len() >= 2 && map.values().all(Value::is_object) {
                // Records keyed by name: the key becomes a column.
                let mut b = Builder::default();
                for (key, item) in map {
                    let mut row = vec![("key".to_owned(), Cell::Text(key.clone()))];
                    flatten(item, "", &mut row);
                    b.add_row(row);
                }
                out.push(b.finish(place));
            } else {
                for (key, child) in map {
                    json_tables(child, &join(path, key), out);
                }
            }
        }
        _ => {}
    }
}

/// The scalars in `v`, named by their path: `dimensions.0.value`.
// shortcut: every nested value becomes a column, so records holding long arrays make very
// wide tables; cap or skip big arrays if that turns up.
fn flatten(v: &Value, prefix: &str, out: &mut Vec<(String, Cell)>) {
    let name = || match prefix {
        "" => "value".to_owned(),
        p => p.to_owned(),
    };
    match v {
        Value::Object(map) => map
            .iter()
            .for_each(|(k, c)| flatten(c, &join(prefix, k), out)),
        Value::Array(items) => (items.iter().enumerate())
            .for_each(|(i, c)| flatten(c, &join(prefix, &i.to_string()), out)),
        Value::Number(n) => out.push((name(), n.as_f64().map_or(Cell::Empty, Cell::Num))),
        Value::String(s) => out.push((name(), Cell::Text(s.clone()))),
        Value::Bool(b) => out.push((name(), Cell::Text(b.to_string()))),
        Value::Null => {}
    }
}

/// One JSON object per line, as many logs are written.
fn json_lines(text: &str) -> Option<Table> {
    let mut b = Builder::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let v: Value = serde_json::from_str(line).ok()?;
        if !v.is_object() {
            return None;
        }
        let mut row = Vec::new();
        flatten(&v, "", &mut row);
        b.add_row(row);
    }
    (b.rows >= 2).then(|| b.finish("JSON lines"))
}

/// Comma, semicolon or tab separated, whichever the header row has most of.
fn csv_table(text: &str) -> Option<Table> {
    let header = text.lines().next()?;
    let delimiter = b",;\t"
        .iter()
        .copied()
        .max_by_key(|d| header.bytes().filter(|b| b == d).count())?;
    if !header.as_bytes().contains(&delimiter) {
        return None;
    }
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(text.as_bytes());
    let names: Vec<String> = reader.headers().ok()?.iter().map(str::to_owned).collect();
    let mut b = Builder::default();
    for record in reader.records().flatten() {
        let row = (record.iter().enumerate())
            .map(|(i, field)| {
                let name = match names.get(i) {
                    Some(n) if !n.is_empty() => n.clone(),
                    _ => format!("column {}", i + 1),
                };
                let cell = match field {
                    "" => Cell::Empty,
                    f => Cell::Text(f.to_owned()),
                };
                (name, cell)
            })
            .collect();
        b.add_row(row);
    }
    (b.rows >= 1).then(|| b.finish("CSV"))
}

/// `YYYY-MM-DD`, optionally followed by `T` or a space, `HH:MM`, `:SS`, a fraction and a
/// zone (`Z`, `+02:00`, `+0200`, `+02`), in seconds since 1970. No zone counts as UTC.
pub fn parse_time(text: &str) -> Option<f64> {
    let s = text.trim();
    let digits = |s: &str, at: usize, n: usize| -> Option<i64> {
        let part = s.get(at..at + n)?;
        part.bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| part.parse().ok())?
    };
    if s.get(4..5) != Some("-") || s.get(7..8) != Some("-") {
        return None;
    }
    let (y, m, d) = (digits(s, 0, 4)?, digits(s, 5, 2)?, digits(s, 8, 2)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    let mut secs = (days_from_civil(y, m, d) * 86400) as f64;
    let mut rest = &s[10..];
    if rest.is_empty() {
        return Some(secs);
    }
    rest = rest.strip_prefix(['T', 't', ' '])?;
    if rest.get(2..3) != Some(":") {
        return None;
    }
    let (h, min) = (digits(rest, 0, 2)?, digits(rest, 3, 2)?);
    secs += (h * 3600 + min * 60) as f64;
    rest = &rest[5..];
    if let Some(r) = rest.strip_prefix(':') {
        secs += digits(r, 0, 2)? as f64;
        rest = &r[2..];
        if let Some(r) = rest.strip_prefix(['.', ',']) {
            let n = r.bytes().take_while(u8::is_ascii_digit).count();
            secs += format!("0.{}", &r[..n]).parse::<f64>().ok()?;
            rest = &r[n..];
        }
    }
    let sign = match rest.chars().next() {
        None | Some('Z' | 'z') if rest.len() <= 1 => return Some(secs),
        Some('+') => -1.0,
        Some('-') => 1.0,
        _ => return None,
    };
    let zone = rest[1..].replace(':', "");
    let (zh, zm) = match zone.len() {
        2 => (digits(&zone, 0, 2)?, 0),
        4 => (digits(&zone, 0, 2)?, digits(&zone, 2, 2)?),
        _ => return None,
    };
    Some(secs + sign * (zh * 3600 + zm * 60) as f64)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// A time (seconds since 1970, UTC) as precise as a visible range of `span` seconds needs.
// shortcut: times show in UTC; use the local zone if that's what people expect.
pub fn format_time(secs: f64, span: f64) -> String {
    let t = secs.floor() as i64;
    let (y, m, d) = civil_from_days(t.div_euclid(86400));
    let s = t.rem_euclid(86400);
    let (hh, mm, ss) = (s / 3600, s / 60 % 60, s % 60);
    if span >= 4.0 * 86400.0 {
        format!("{y}-{m:02}-{d:02}")
    } else if span >= 86400.0 {
        format!("{m:02}-{d:02} {hh:02}:{mm:02}")
    } else if span >= 600.0 {
        format!("{hh:02}:{mm:02}")
    } else {
        format!("{hh:02}:{mm:02}:{ss:02}")
    }
}

fn full_time(secs: f64) -> String {
    let (y, m, d) = civil_from_days((secs.floor() as i64).div_euclid(86400));
    format!("{y}-{m:02}-{d:02} {}", format_time(secs, 0.0))
}

fn format_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{n:.0}")
    } else {
        let s = format!("{n:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

/// Grid lines at round times: whole minutes, hours, days.
fn time_grid(input: GridInput) -> Vec<GridMark> {
    const STEPS: [f64; 22] = [
        1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 900.0, 1800.0, 3600.0, 7200.0,
        10800.0, 21600.0, 43200.0, 86400.0, 172800.0, 604800.0, 2592000.0, 31536000.0,
    ];
    let first = STEPS
        .iter()
        .position(|&s| s >= input.base_step_size)
        .unwrap_or(STEPS.len() - 1);
    let (min, max) = input.bounds;
    // Every round step up to the visible span: egui labels the ones with room between them.
    let mut levels: Vec<f64> = STEPS[first..]
        .iter()
        .copied()
        .take_while(|&s| s <= max - min)
        .collect();
    if levels.is_empty() {
        levels.push(STEPS[first]);
    }
    let mut marks: Vec<GridMark> = Vec::new();
    for (n, &step) in levels.iter().enumerate().rev() {
        let coarser = &levels[n + 1..];
        for i in (min / step).ceil() as i64..=(max / step).floor() as i64 {
            let value = i as f64 * step;
            // A time on a coarser step already has its (thicker) mark.
            if !coarser.iter().any(|c| value % c == 0.0) {
                marks.push(GridMark {
                    value,
                    step_size: step,
                });
            }
        }
    }
    marks
}

/// One chart: lines or points, one series per Y column and Split by value.
pub struct Chart {
    pub title: String,
    pub x_name: String,
    pub time: bool,
    pub points: bool,
    pub series: Vec<Series>,
}

pub struct Series {
    pub name: String,
    pub data: Vec<[f64; 2]>,
}

/// The Plot Data dialog: which table, and which columns go where.
pub struct Dialog {
    source: String,
    tables: Vec<Table>,
    table: usize,
    /// None: the row number.
    x: Option<usize>,
    ys: Vec<usize>,
    split: Option<usize>,
    points: bool,
    /// Add to this plot tab instead of a new one.
    target: Option<u64>,
}

pub enum Answer {
    Cancel,
    Plot(Chart, Option<u64>),
}

impl Dialog {
    /// `source` names the tab the text is from.
    pub fn new(source: String, text: &str) -> Self {
        let mut dialog = Self {
            source,
            tables: tables(text),
            table: 0,
            x: None,
            ys: Vec::new(),
            split: None,
            points: false,
            target: None,
        };
        dialog.pick_columns();
        dialog
    }

    /// A first guess: a time column across, the first number column up.
    fn pick_columns(&mut self) {
        let Some(t) = self.tables.get(self.table) else {
            return;
        };
        self.x = (t.columns.iter()).position(|c| matches!(c.kind, Kind::Time { .. }));
        self.ys = (t.columns.iter().enumerate())
            .find(|(i, c)| c.kind == Kind::Number && Some(*i) != self.x)
            .map(|(i, _)| i)
            .into_iter()
            .collect();
        self.split = None;
    }

    pub fn chart(&self) -> Chart {
        let t = &self.tables[self.table];
        let x_col = self.x.map(|i| &t.columns[i]);
        let mut series: Vec<Series> = Vec::new();
        let mut index: HashMap<(Option<String>, usize), usize> = HashMap::new();
        for row in 0..t.rows {
            let Some(x) = x_col.map_or(Some(row as f64), |c| c.value(row)) else {
                continue;
            };
            let group = self.split.map(|s| t.columns[s].text(row));
            for &y in &self.ys {
                let Some(v) = t.columns[y].value(row) else {
                    continue;
                };
                let key = (group.clone().map(|g| g.unwrap_or_default()), y);
                let i = *index.entry(key).or_insert_with(|| {
                    let y_name = &t.columns[y].name;
                    let name = match &group {
                        None => y_name.clone(),
                        Some(g) => {
                            let g = g.as_deref().unwrap_or("(empty)");
                            match self.ys.len() {
                                1 => g.to_owned(),
                                _ => format!("{g}: {y_name}"),
                            }
                        }
                    };
                    series.push(Series {
                        name,
                        data: Vec::new(),
                    });
                    series.len() - 1
                });
                series[i].data.push([x, v]);
            }
        }
        if !self.points {
            for s in &mut series {
                s.data.sort_by(|a, b| a[0].total_cmp(&b[0]));
            }
        }
        let ys: Vec<&str> = self.ys.iter().map(|&y| &*t.columns[y].name).collect();
        let mut title = format!("{}: {}", self.source, ys.join(", "));
        if let Some(s) = self.split {
            title += &format!(" by {}", t.columns[s].name);
        }
        Chart {
            title,
            x_name: x_col.map_or_else(|| "row".to_owned(), |c| c.name.clone()),
            time: x_col.is_some_and(|c| matches!(c.kind, Kind::Time { .. })),
            points: self.points,
            series,
        }
    }

    /// `plot_tabs`: the open plot tabs (id, name) a chart can be added to.
    pub fn show(&mut self, ctx: &egui::Context, plot_tabs: &[(u64, String)]) -> Option<Answer> {
        let mut answer = None;
        let modal = egui::Modal::new(egui::Id::unique("plot_dialog")).show(ctx, |ui| {
            ui.set_width(440.0);
            ui.label(egui::RichText::new(format!("Plot data from {}", self.source)).strong());
            ui.add_space(6.0);
            if self.tables.is_empty() {
                ui.label(
                    "No table found: the text (or the selection) isn't JSON, JSON lines, or \
                     CSV with a header row.",
                );
                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Close").clicked() {
                        answer = Some(Answer::Cancel);
                    }
                });
                return;
            }
            let before = self.table;
            egui::Grid::new("plot_grid")
                .num_columns(2)
                .spacing([16.0, 10.0])
                .show(ui, |ui| {
                    ui.label("Data");
                    egui::ComboBox::from_id_salt("plot_table")
                        .width(300.0)
                        .selected_text(&self.tables[self.table].label)
                        .show_ui(ui, |ui| {
                            for (i, t) in self.tables.iter().enumerate() {
                                ui.selectable_value(&mut self.table, i, &t.label);
                            }
                        });
                    ui.end_row();
                    let columns = &self.tables[self.table].columns;
                    let label = |i: Option<usize>| match i {
                        None => "Row number".to_owned(),
                        Some(i) => match columns[i].kind {
                            Kind::Time { .. } => format!("{} (time)", columns[i].name),
                            _ => columns[i].name.clone(),
                        },
                    };

                    ui.label("X");
                    egui::ComboBox::from_id_salt("plot_x")
                        .width(300.0)
                        .selected_text(label(self.x))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.x, None, label(None));
                            for (i, c) in columns.iter().enumerate() {
                                if c.kind != Kind::Text {
                                    ui.selectable_value(&mut self.x, Some(i), label(Some(i)));
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Y");
                    egui::ScrollArea::vertical()
                        .id_salt("plot_ys")
                        .max_height(160.0)
                        .show(ui, |ui| {
                            let numbers = columns.iter().enumerate();
                            let numbers = numbers.filter(|(_, c)| c.kind == Kind::Number);
                            let mut any = false;
                            for (i, c) in numbers {
                                any = true;
                                let mut on = self.ys.contains(&i);
                                if ui.checkbox(&mut on, &c.name).changed() {
                                    match on {
                                        true => self.ys.push(i),
                                        false => self.ys.retain(|&y| y != i),
                                    }
                                    self.ys.sort();
                                }
                            }
                            if !any {
                                ui.weak("No number columns");
                            }
                        });
                    ui.end_row();

                    ui.label("Split by");
                    let split_text = self.split.map_or("Nothing", |i| &*columns[i].name);
                    egui::ComboBox::from_id_salt("plot_split")
                        .width(300.0)
                        .selected_text(split_text)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.split, None, "Nothing");
                            for (i, c) in columns.iter().enumerate() {
                                if c.kind == Kind::Text {
                                    ui.selectable_value(&mut self.split, Some(i), &c.name);
                                }
                            }
                        });
                    ui.end_row();

                    ui.label("Style");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut self.points, false, "Lines");
                        ui.selectable_value(&mut self.points, true, "Points");
                    });
                    ui.end_row();

                    ui.label("Into");
                    if self
                        .target
                        .is_some_and(|t| !plot_tabs.iter().any(|p| p.0 == t))
                    {
                        self.target = None;
                    }
                    let name = |t: Option<u64>| {
                        let tab = t.and_then(|t| plot_tabs.iter().find(|p| p.0 == t));
                        tab.map_or("A new plot tab", |p| &*p.1).to_owned()
                    };
                    egui::ComboBox::from_id_salt("plot_target")
                        .width(300.0)
                        .selected_text(name(self.target))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.target, None, name(None));
                            for &(id, _) in plot_tabs {
                                ui.selectable_value(&mut self.target, Some(id), name(Some(id)));
                            }
                        });
                    ui.end_row();
                });
            if self.table != before {
                self.pick_columns();
            }
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let plot = ui.add_enabled(!self.ys.is_empty(), egui::Button::new("Plot"));
                if plot.clicked() {
                    answer = Some(Answer::Plot(self.chart(), self.target));
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(Answer::Cancel);
                }
            });
        });
        answer.or(modal.should_close().then_some(Answer::Cancel))
    }
}

/// A tab of charts.
pub struct PlotTab {
    pub name: String,
    pub charts: Vec<Chart>,
    /// Where the charts were drawn last, to save them as a picture.
    pub area: egui::Rect,
}

pub enum TabAction {
    None,
    SavePng,
}

impl PlotTab {
    pub fn show(&mut self, ui: &mut egui::Ui, tab_id: u64) -> TabAction {
        let mut action = TabAction::None;
        ui.horizontal(|ui| {
            if ui.button("Save as PNG…").clicked() {
                action = TabAction::SavePng;
            }
            if ui.button("Copy data as CSV").clicked() {
                ui.ctx().copy_text(self.csv());
            }
            ui.weak(
                "Drag or scroll to pan, Ctrl+scroll to zoom, double-click to reset; click a \
                 legend entry to hide it.",
            );
        });
        let n = self.charts.len().max(1) as f32;
        let gap = ui.spacing().item_spacing.y;
        // Each chart's title takes a row; the rest is shared, but never below 220 points.
        let row = ui.text_style_height(&egui::TextStyle::Body) + gap;
        let height = ((ui.available_height() - n * (row + gap)) / n).max(220.0);
        let link = egui::Id::unique("plot_x_link").with(tab_id);
        let area = egui::ScrollArea::vertical()
            .auto_shrink(false)
            .show(ui, |ui| {
                for (i, chart) in self.charts.iter().enumerate() {
                    ui.label(egui::RichText::new(&chart.title).strong());
                    let time = chart.time;
                    let mut plot = Plot::new(("plot", tab_id, i))
                        .height(height)
                        .legend(Legend::default())
                        .x_axis_label(chart.x_name.clone())
                        .label_formatter(move |pos: &HoverPosition<'_>| match pos {
                            HoverPosition::NearDataPoint {
                                plot_name,
                                position,
                                ..
                            } => {
                                let x = match time {
                                    true => full_time(position.x),
                                    false => format_num(position.x),
                                };
                                Some(format!("{plot_name}\n{x}\n{}", format_num(position.y)))
                            }
                            HoverPosition::Elsewhere { .. } => None,
                        });
                    if time {
                        plot = plot
                            .x_axis_formatter(|mark, range| {
                                format_time(mark.value, range.end() - range.start())
                            })
                            .x_grid_spacer(time_grid)
                            .link_axis(link, [true, false])
                            .link_cursor(link, [true, false]);
                    }
                    plot.show(ui, |plot_ui| {
                        for s in &chart.series {
                            let data = s.data.clone();
                            match chart.points {
                                true => plot_ui.points(Points::new(&s.name, data).radius(2.0)),
                                false => plot_ui.line(Line::new(&s.name, data)),
                            }
                        }
                    });
                }
            });
        self.area = area.inner_rect;
        action
    }

    /// All the charts' points: chart, series, x, y (times as ISO 8601, UTC).
    fn csv(&self) -> String {
        let mut w = csv::Writer::from_writer(Vec::new());
        // Writing to a Vec can't fail.
        let _ = w.write_record(["chart", "series", "x", "y"]);
        for chart in &self.charts {
            for s in &chart.series {
                for &[x, y] in &s.data {
                    let x = match chart.time {
                        true => full_time(x).replace(' ', "T") + "Z",
                        false => x.to_string(),
                    };
                    let _ = w.write_record([&chart.title, &s.name, &x, &y.to_string()]);
                }
            }
        }
        String::from_utf8(w.into_inner().unwrap_or_default()).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col<'a>(t: &'a Table, name: &str) -> &'a Column {
        t.columns.iter().find(|c| c.name == name).unwrap()
    }

    #[test]
    fn times_parse_and_format() {
        assert_eq!(parse_time("1970-01-01"), Some(0.0));
        assert_eq!(parse_time("2026-10-19T15:20"), Some(1792423200.0));
        assert_eq!(parse_time("2026-10-19 15:20:30.5Z"), Some(1792423230.5));
        assert_eq!(parse_time("2026-10-19T17:20:00+02:00"), Some(1792423200.0));
        assert_eq!(parse_time("2026-10-19T10:20:00-0500"), Some(1792423200.0));
        for bad in [
            "2026-13-01",
            "19-10-2026",
            "2026-10-19X",
            "2026-10-19T15",
            "hello",
        ] {
            assert_eq!(parse_time(bad), None, "{bad}");
        }
        assert_eq!(format_time(1792423230.0, 60.0), "15:20:30");
        assert_eq!(format_time(1792423230.0, 3600.0), "15:20");
        assert_eq!(format_time(1792423230.0, 86400.0), "10-19 15:20");
        assert_eq!(format_time(1792423230.0, 1e6), "2026-10-19");
        assert_eq!(full_time(951782400.0), "2000-02-29 00:00:00", "a leap day");
        for days in [-1000, 0, 11016, 20746, 100000] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }

        // 10:20 to 16:20 UTC: marks from the finest step up to the six hours that fit, each
        // time once and on its coarsest step.
        let marks = time_grid(GridInput {
            bounds: (1797589200.0, 1797589200.0 + 6.0 * 3600.0),
            base_step_size: 20.0,
        });
        let hours: Vec<(f64, f64)> = (marks.iter())
            .filter(|m| m.step_size >= 10800.0)
            .map(|m| (m.value % 86400.0 / 3600.0, m.step_size / 3600.0))
            .collect();
        assert_eq!(hours, [(12.0, 6.0), (15.0, 3.0)]);
        assert!(
            marks.iter().any(|m| m.step_size == 30.0),
            "down to the finest"
        );
        let mut values: Vec<f64> = marks.iter().map(|m| m.value).collect();
        values.sort_by(f64::total_cmp);
        values.dedup();
        assert_eq!(values.len(), marks.len(), "no time twice");
    }

    #[test]
    fn json_object_of_records_is_one_table_with_a_time_column() {
        let text = r#"{
            "a": {"metricName": "Sent", "dimensions": [{"value": "q1"}], "timestamp": 1797589260, "value": 2},
            "b": {"metricName": "Age", "dimensions": [{"value": "q1"}], "timestamp": 1797589560, "value": 7.5},
            "c": {"metricName": "Sent", "timestamp": 1797589860, "value": 3}
        }"#;
        let t = &tables(text)[0];
        assert_eq!(t.rows, 3);
        let names: Vec<_> = t.columns.iter().map(|c| &*c.name).collect();
        assert_eq!(
            names,
            [
                "key",
                "metricName",
                "dimensions.0.value",
                "timestamp",
                "value"
            ]
        );
        assert_eq!(col(t, "timestamp").kind, Kind::Time { millis: false });
        assert_eq!(col(t, "value").kind, Kind::Number);
        assert_eq!(col(t, "metricName").kind, Kind::Text);
        assert_eq!(
            col(t, "dimensions.0.value").cells[2],
            Cell::Empty,
            "missing"
        );

        // The dialog's first guess, then one line per metric.
        let mut d = Dialog::new("m.json".into(), text);
        assert_eq!((d.x, d.ys.clone()), (Some(3), vec![4]));
        d.split = Some(1);
        let chart = d.chart();
        assert!(chart.time);
        assert_eq!(chart.title, "m.json: value by metricName");
        let series: Vec<_> = chart
            .series
            .iter()
            .map(|s| (&*s.name, &s.data[..]))
            .collect();
        assert_eq!(
            series,
            [
                ("Sent", &[[1797589260.0, 2.0], [1797589860.0, 3.0]][..]),
                ("Age", &[[1797589560.0, 7.5]][..]),
            ]
        );
    }

    #[test]
    fn arrays_json_lines_and_csv() {
        // Numbers plot against their position.
        let d = Dialog::new("n".into(), "[3, 5, null, 2]");
        assert_eq!((d.x, d.ys.clone()), (None, vec![0]));
        assert_eq!(
            d.chart().series[0].data,
            [[0.0, 3.0], [1.0, 5.0], [3.0, 2.0]]
        );

        // Nested: tables are found below the top level, biggest first.
        let ts = tables(
            r#"{"meta": {"n": 1}, "small": [{"a": 1}, {"a": 2}], "big": [[1, 2], [3, 4], [5, 6]]}"#,
        );
        let labels: Vec<_> = ts.iter().map(|t| &*t.label).collect();
        assert_eq!(labels, ["big: 3 rows", "small: 2 rows"]);
        assert_eq!(ts[0].columns[1].name, "1");

        let lines = "{\"t\": \"2026-01-01T00:00Z\", \"v\": 1}\n\n{\"t\": \"2026-01-01T00:01Z\", \"v\": 2}\n";
        let t = &tables(lines)[0];
        assert_eq!(
            (t.label.as_str(), col(t, "t").kind),
            ("JSON lines: 2 rows", Kind::Time { millis: false })
        );

        let csv = "when;temp;place\n2026-01-01 10:00;\"1,5\";x\n2026-01-01 11:00;2;\n";
        let t = &tables(csv)[0];
        assert_eq!(t.label, "CSV: 2 rows");
        assert_eq!(col(t, "when").kind, Kind::Time { millis: false });
        assert_eq!(col(t, "temp").kind, Kind::Text, "1,5 isn't a number");
        assert_eq!(col(t, "place").cells[1], Cell::Empty);

        let ms = "ts,v\n1797589260000,1\n1797589320000,2\n";
        assert_eq!(col(&tables(ms)[0], "ts").kind, Kind::Time { millis: true });
        assert!(tables("just some text").is_empty());
    }
}
