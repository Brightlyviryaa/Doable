use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, NaiveDateTime};
use rust_xlsxwriter::{
    Color, DocProperties, Format, FormatAlign, FormatBorder, Formula, Workbook, Worksheet, XlsxError,
};
use serde_json::Value;

use crate::{
    js,
    limits::MAX_ROWS,
    server::{App, Outcome, build_card, headline},
    ui::{self, Card, Download, Preview, escape, fill},
};

pub struct Spreadsheet;

impl App for Spreadsheet {
    const NAME: &'static str = "spreadsheet-builder";
    const TOOLS: &'static str = include_str!("../assets/spreadsheet.tools.json");

    async fn call(&self, tool: &str, args: &Value) -> Option<Outcome> {
        match tool {
            "create_spreadsheet" => Some(create(args)),
            "build_spreadsheet" => Some(build(args)),
            _ => None,
        }
    }
}

fn create(args: &Value) -> Outcome {
    let topic = js::string(&args["topic"]).trim().to_owned();
    if topic.is_empty() {
        return Err("Error: 'topic' is required.".into());
    }
    let hint = match args["kind"].as_str() {
        Some("budget") => "BUDGET / FINANCIAL: include monthly periods, totals row using SUM, % share, growth rate.",
        Some("tracker") => "TRACKER: status column with values like 'Todo'/'Doing'/'Done', priority, owner, due date.",
        Some("schedule") => "SCHEDULE: dates, times, attendees, location/topic, duration formula.",
        Some("data") => "DATA TABLE: clean tabular data with appropriate types per column.",
        Some("report") => "REPORT: summary sheet + detail sheets, headline KPIs at the top.",
        Some("comparison") => "COMPARISON: rows = options, columns = criteria, scoring + total.",
        _ => "Pick the most natural shape for the topic — table of data, comparison matrix, tracker, budget, or schedule.",
    };
    let options = [
        ("topic", &Value::from(&*topic)),
        ("audience", &args["audience"]),
        ("kind", &args["kind"]),
    ];
    let prompt = headline("BUILD_SPREADSHEET", &options)
        + "\n"
        + &fill(
            include_str!("../assets/spreadsheet.prompt.md"),
            &[("topic", &topic.replace('"', "\\\"")), ("hint", hint)],
        );
    let card = ui::building(
        "Designing your spreadsheet…",
        "Warming up — picking the structure.",
        &format!("📊 Designing a spreadsheet about \"{topic}\"…"),
        &prompt,
    );
    build_card(
        Spreadsheet::NAME,
        card,
        "Build card shown. It will inject a BUILD_SPREADSHEET prompt back as a new user turn. \
         Reply with ONE short sentence like \"Designing your spreadsheet…\" and STOP. \
         DO NOT call write_file, create_file, edit_file, str_replace, or any other tool — \
         the next user turn will arrive automatically. \
         Wait for the BUILD_SPREADSHEET prompt, then narrate progress and call build_spreadsheet once.",
    )
}

struct Column {
    header: String,
    key: String,
    width: f64,
    format: Option<Kind>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Number,
    Currency,
    Percent,
    Date,
    DateTime,
}

impl Kind {
    fn parse(name: &Value) -> Option<Self> {
        Some(match name.as_str()? {
            "text" => Self::Text,
            "number" => Self::Number,
            "currency" => Self::Currency,
            "percent" => Self::Percent,
            "date" => Self::Date,
            "datetime" => Self::DateTime,
            _ => return None,
        })
    }

    fn pattern(self) -> &'static str {
        match self {
            Self::Text => "@",
            Self::Number => "#,##0.00",
            Self::Currency => r##""$"#,##0.00;[Red]\("$"#,##0.00\)"##,
            Self::Percent => "0.0%",
            Self::Date => "yyyy-mm-dd",
            Self::DateTime => "yyyy-mm-dd hh:mm",
        }
    }

    fn is_numeric(self) -> bool {
        matches!(self, Self::Number | Self::Currency | Self::Percent)
    }
}

struct Sheet<'a> {
    name: String,
    columns: Vec<Column>,
    rows: &'a [Value],
    totals: HashSet<&'a str>,
    /// Whether a row of totals was asked for, even of unknown columns.
    has_totals: bool,
    frozen: bool,
    banded: bool,
}

impl<'a> Sheet<'a> {
    fn parse(sheet: &'a Value) -> Result<Self, String> {
        if !sheet.is_object() {
            return Err("Error: each sheet must be an object.".into());
        }
        let name = js::string(&sheet["name"]);
        let columns = sheet["columns"].as_array().filter(|columns| !columns.is_empty());
        let columns = columns.ok_or_else(|| format!("Error: sheet \"{name}\" is missing columns."))?;
        let columns = columns.iter().map(|column| Column {
            header: js::string(&column["header"]),
            key: js::string(&column["key"]),
            width: column["width"].as_f64().filter(|width| *width > 4.0).unwrap_or(16.0),
            format: Kind::parse(&column["format"]),
        });
        let rows = sheet["rows"].as_array().map_or(&[][..], Vec::as_slice);
        let totals = sheet["totals"]["columns"].as_array();
        Ok(Self {
            name,
            columns: columns.collect(),
            rows,
            has_totals: !rows.is_empty() && totals.is_some_and(|totals| !totals.is_empty()),
            totals: totals.into_iter().flatten().filter_map(Value::as_str).collect(),
            frozen: sheet["freezeHeader"] != false,
            banded: sheet["tableStyle"] != "minimal",
        })
    }

    /// The name as Excel allows it.
    fn safe_name(&self, index: usize) -> String {
        let name = self.name.replace(['[', ']', ':', '*', '?', '/', '\\'], " ");
        match name.trim() {
            "" => format!("Sheet{}", index + 1),
            name => js::cut(name, 31).to_owned(),
        }
    }
}

fn column_letters(index: usize) -> String {
    let (mut letters, mut rest) = (String::new(), index + 1);
    while rest > 0 {
        letters.insert(0, char::from(b'A' + ((rest - 1) % 26) as u8));
        rest = (rest - 1) / 26;
    }
    letters
}

/// Days since the start of Excel's calendar.
fn serial_date(text: &str) -> Option<f64> {
    let text = text.trim();
    let date = |format| {
        let date = NaiveDate::parse_from_str(text, format).ok()?;
        date.and_hms_opt(0, 0, 0)
    };
    let time = |format| NaiveDateTime::parse_from_str(text, format).ok();
    let moment = DateTime::parse_from_rfc3339(text)
        .map(|moment| moment.naive_utc())
        .ok()
        .or_else(|| ["%Y-%m-%d", "%Y/%m/%d", "%m/%d/%Y", "%B %d, %Y", "%d %B %Y"].into_iter().find_map(date))
        .or_else(|| {
            ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"]
                .into_iter()
                .find_map(time)
        })?;
    Some(moment.and_utc().timestamp_millis() as f64 / 86_400_000.0 + 25_569.0)
}

fn write(
    sheet: &mut Worksheet,
    (row, column): (u32, u16),
    value: &Value,
    kind: Option<Kind>,
    format: &Format,
) -> Result<(), XlsxError> {
    match value {
        Value::Null => {}
        Value::Bool(value) => _ = sheet.write_boolean_with_format(row, column, *value, format)?,
        Value::Number(number) => {
            let number = number.as_f64().unwrap_or_default();
            sheet.write_number_with_format(row, column, number, format)?;
        }
        Value::String(text) => {
            let number = match kind {
                _ if text.starts_with('=') => {
                    let formula = Formula::new(&text[1..]);
                    sheet.write_formula_with_format(row, column, formula, format)?;
                    return Ok(());
                }
                Some(Kind::Date | Kind::DateTime) => serial_date(text),
                Some(kind) if kind.is_numeric() => js::number(&text.replace([',', ' ', '$'], "")),
                _ => None,
            };
            match number {
                Some(number) => sheet.write_number_with_format(row, column, number, format)?,
                None => sheet.write_string_with_format(row, column, text, format)?,
            };
        }
        other => _ = sheet.write_string_with_format(row, column, other.to_string(), format)?,
    }
    Ok(())
}

fn workbook(topic: &str, sheets: &[Sheet]) -> Result<Vec<u8>, XlsxError> {
    let mut book = Workbook::new();
    book.set_properties(
        &DocProperties::new().set_author("Doable · Spreadsheet Builder").set_title(js::cut(topic, 255)),
    );
    for (index, sheet) in sheets.iter().enumerate() {
        let page = book.add_worksheet();
        page.set_name(sheet.safe_name(index))?;
        if sheet.frozen {
            page.set_freeze_panes(1, 0)?;
        }
        page.set_row_height(0, 22)?;
        let last = sheet.rows.len() as u32 + 1;
        for (at, column) in (0u16..).zip(&sheet.columns) {
            let mut plain = Format::new();
            if let Some(kind) = column.format {
                plain = plain.set_num_format(kind.pattern());
            }
            let banded = plain.clone().set_background_color(Color::RGB(0xF8_FA_FC));
            let total = plain
                .clone()
                .set_bold()
                .set_background_color(Color::RGB(0xF1_F5_F9))
                .set_border_top(FormatBorder::Thin)
                .set_border_top_color(Color::RGB(0x94_A3_B8));
            let header = plain
                .clone()
                .set_bold()
                .set_font_color(Color::White)
                .set_background_color(Color::RGB(0x1F_29_37))
                .set_align(FormatAlign::VerticalCenter)
                .set_align(FormatAlign::Left);
            page.set_column_width(at, column.width.min(255.0))?;
            page.set_column_format(at, &plain)?;
            page.write_string_with_format(0, at, &column.header, &header)?;
            for (row, values) in (1u32..).zip(sheet.rows) {
                let format = if sheet.banded && row % 2 == 1 { &banded } else { &plain };
                write(page, (row, at), &values[&column.key], column.format, format)?;
            }
            if !sheet.has_totals {
                continue;
            }
            if sheet.totals.contains(&*column.key) {
                let letters = column_letters(at.into());
                let sum = Formula::new(format!("SUM({letters}2:{letters}{last})"));
                page.write_formula_with_format(last, at, sum, &total)?;
            } else if at == 0 {
                page.write_string_with_format(last, at, "Total", &total)?;
            }
        }
    }
    book.save_to_buffer()
}

fn plain_text(value: &Value, kind: Option<Kind>) -> String {
    match (value.as_f64(), kind) {
        (Some(number), Some(Kind::Percent)) => js::fixed(number * 100.0, 2) + "%",
        _ => js::string(value),
    }
}

fn csv(sheet: &Sheet) -> String {
    let quote = |text: String| {
        if text.contains(['"', ',', '\n', '\r']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text
        }
    };
    let line = |cells: Vec<String>| cells.join(",") + "\n";
    let mut out = line(sheet.columns.iter().map(|column| quote(column.header.clone())).collect());
    for row in sheet.rows {
        let cells = sheet.columns.iter();
        out += &line(cells.map(|column| quote(plain_text(&row[&column.key], column.format))).collect());
    }
    out
}

fn table(sheet: &Sheet) -> String {
    const SHOWN: usize = 12;
    let mut out = String::from("<table><thead><tr>");
    for column in &sheet.columns {
        out += &format!("<th>{}</th>", escape(&column.header));
    }
    out += "</tr></thead><tbody>";
    for (index, row) in sheet.rows.iter().take(SHOWN).enumerate() {
        out += if index % 2 == 1 { "<tr class=\"alt\">" } else { "<tr>" };
        for column in &sheet.columns {
            let value = &row[&column.key];
            let numeric = column.format.is_some_and(Kind::is_numeric);
            let formula = value.as_str().is_some_and(|text| text.starts_with('='));
            out += match (numeric, formula) {
                (true, true) => "<td class=\"num formula\">",
                (true, false) => "<td class=\"num\">",
                (false, true) => "<td class=\"formula\">",
                (false, false) => "<td>",
            };
            out += &escape(&plain_text(value, column.format));
            out += "</td>";
        }
        out += "</tr>";
    }
    if sheet.has_totals {
        out += "<tr class=\"totals\">";
        for (index, column) in sheet.columns.iter().enumerate() {
            if index == 0 {
                out += "<td><strong>Total</strong></td>";
            } else if sheet.totals.contains(&*column.key) {
                let values = sheet.rows.iter().map(|row| match &row[&column.key] {
                    Value::Number(number) => number.as_f64().unwrap_or_default(),
                    Value::String(text) if !text.starts_with('=') => {
                        js::number(&text.replace([',', ' ', '$', '%'], "")).unwrap_or_default()
                    }
                    _ => 0.0,
                });
                // Not `sum()`, which starts at -0.
                let sum = values.fold(0.0, |sum, value| sum + value);
                let sum = match column.format {
                    Some(Kind::Currency) => format!("${}", js::fixed(sum, 2)),
                    Some(Kind::Percent) => js::fixed(sum * 100.0, 1) + "%",
                    _ => js::grouped(sum),
                };
                out += &format!("<td class=\"num\"><strong>{sum}</strong></td>");
            } else {
                out += "<td></td>";
            }
        }
        out += "</tr>";
    }
    out += "</tbody></table>";
    if sheet.rows.len() > SHOWN {
        let more = sheet.rows.len() - SHOWN;
        out += &format!("<div class=\"more-indicator\">… and {more} more rows in the download</div>");
    }
    out
}

fn build(args: &Value) -> Outcome {
    let topic = js::string(&args["topic"]).trim().to_owned();
    let topic = if topic.is_empty() { "spreadsheet".into() } else { topic };
    let base = match &args["fileName"] {
        Value::Null => ui::slug(&topic),
        name => js::string(name),
    };
    let sheets = args["sheets"].as_array().map_or(&[][..], Vec::as_slice);
    if sheets.is_empty() {
        return Err("Error: `sheets` must be a non-empty array.".into());
    }
    let sheets = sheets.iter().map(Sheet::parse).collect::<Result<Vec<_>, _>>()?;
    let rows: usize = sheets.iter().map(|sheet| sheet.rows.len()).sum();
    if rows > MAX_ROWS {
        return Err(format!("Error: {rows} rows are too many; at most {MAX_ROWS} fit."));
    }
    let xlsx = workbook(&topic, &sheets).map_err(|error| format!("XLSX render failed: {error}"))?;
    let csv = csv(&sheets[0]);
    let count = sheets.len();
    let summary = format!("{count} sheet{} · {rows} rows", if count == 1 { "" } else { "s" });
    let (mut tabs, mut tables) = (String::new(), String::new());
    for (index, sheet) in sheets.iter().enumerate() {
        let active = if index == 0 { " active" } else { "" };
        let name = escape(&sheet.name);
        tabs += &format!("<button class=\"tab{active}\" data-idx=\"{index}\">{name}</button>");
        tables += &format!("<div class=\"tbl-wrap{active}\" data-idx=\"{index}\">{}</div>", table(sheet));
    }
    let preview = fill(
        include_str!("../assets/spreadsheet.html"),
        &[("topic", &escape(&topic)), ("summary", &summary), ("tabs", &tabs), ("tables", &tables)],
    );
    let card = Card {
        icon: "📊",
        title: &format!("{base}.xlsx"),
        subtitle: format!("{summary} · \"{topic}\""),
        hint: "Live table preview · download .xlsx (formulas + formatting) or .csv (first sheet)",
        preview: Preview::Page(&preview),
        downloads: vec![
            Download {
                label: "📥 Download .xlsx",
                name: format!("{base}.xlsx"),
                mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
                data: &xlsx,
            },
            Download {
                label: "📄 Download .csv",
                name: format!("{base}.csv"),
                mime: "text/csv;charset=utf-8",
                data: csv.as_bytes(),
            },
        ],
    };
    Ok(vec![
        ui::resource(format!("ui://spreadsheet-builder/build/{}", ui::now()), card.html()),
        ui::text(format!(
            "Spreadsheet ready: {base}.xlsx ({count} sheets, {rows} rows). User can preview, download .xlsx, or download .csv. Acknowledge briefly and stop."
        )),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters() {
        for (index, expected) in [(0, "A"), (25, "Z"), (26, "AA"), (701, "ZZ"), (702, "AAA")] {
            assert_eq!(column_letters(index), expected);
        }
    }

    #[test]
    fn dates() {
        for (text, expected) in [
            ("2026-05-01", 46143.0),
            ("May 1, 2026", 46143.0),
            ("2026-05-01T12:00:00Z", 46143.5),
            ("2026-05-01T12:00:00+06:00", 46143.25),
            ("2026-05-01 18:00", 46143.75),
        ] {
            assert_eq!(serial_date(text), Some(expected), "{text}");
        }
        assert_eq!(serial_date("besok"), None);
    }
}
