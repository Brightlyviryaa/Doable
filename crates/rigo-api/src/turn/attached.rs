//! Files that a user attached to a message. The AI gets pictures as files, and
//! the text of everything else in the message.

use std::{
    borrow::Cow,
    fs::write,
    io::{Cursor, Read, Write, stdin, stdout},
    process::Stdio,
    sync::LazyLock,
};

use base64::{Engine, engine::general_purpose::GeneralPurpose, engine::{DecodePaddingMode, GeneralPurposeConfig}};
use calamine::{Data, Reader as _, Xls, open_workbook_from_rs};
use quick_xml::{Reader, events::Event};
use rustix::process::{Resource, Rlimit, setrlimit};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, process::Command, sync::Semaphore, time::timeout};
use zip::ZipArchive;

use crate::limits::{MAX_ATTACHED, MAX_READER_MEMORY, MAX_EXTRACTORS, MAX_UNPACKED, READER_TIMEOUT};

/// Browsers and scripts end base64 in different ways.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

type Outcome<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// What to tell the AI, and the pictures. They are deleted when this is dropped.
#[derive(Default)]
pub struct Attached {
    pub prompt: String,
    /// With their names.
    pub pictures: Vec<(String, String)>,
    folder: Option<TempDir>,
}

enum Kind {
    Picture,
    Text,
    /// With the name that `rigo-api read` has for it.
    Document(&'static str),
    Unknown,
}

fn kind(mime: &str, name: &str) -> Kind {
    const TEXT: [&str; 14] = [
        "json", "javascript", "typescript", "xml", "xhtml+xml", "x-yaml", "yaml", "toml", "x-sh", "x-shellscript", "sql",
        "graphql", "x-httpd-php", "x-python-code",
    ];
    let part = mime.strip_prefix("application/");
    if mime.starts_with("image/") {
        return Kind::Picture;
    } else if mime.starts_with("text/") || part.is_some_and(|part| TEXT.contains(&part)) {
        return Kind::Text;
    }
    let office = "vnd.openxmlformats-officedocument.";
    let end = name.rsplit_once('.').map(|(_, end)| end.to_lowercase()).unwrap_or_default();
    let known = match part.map(|part| part.strip_prefix(office).unwrap_or(part)) {
        Some("pdf") => "pdf",
        Some("wordprocessingml.document") => "docx",
        Some("msword") => "doc",
        Some("spreadsheetml.sheet") => "xlsx",
        Some("vnd.ms-excel") => "xls",
        Some("presentationml.presentation") => "pptx",
        Some("vnd.ms-powerpoint") => "ppt",
        // Some browsers do not know the kind.
        _ => &end,
    };
    let kinds = ["pdf", "docx", "doc", "xlsx", "xls", "pptx", "ppt"];
    kinds.into_iter().find(|kind| *kind == known).map_or(Kind::Unknown, Kind::Document)
}

/// The content of a data address.
fn content(data: &str) -> Option<Vec<u8>> {
    let coded = match data.strip_prefix("data:") {
        Some(rest) => rest.split_once(";base64,")?.1,
        None if data.len() > 100 => data,
        None => return None,
    };
    let coded: Cow<'_, str> =
        if coded.contains(char::is_whitespace) { coded.split_whitespace().collect::<String>().into() } else { coded.into() };
    BASE64.decode(coded.as_bytes()).ok().filter(|bytes| !bytes.is_empty())
}

fn unescaped(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut plain = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let coded = (byte == b'%').then(|| text.get(at + 1..at + 3)).flatten();
        match coded.and_then(|code| u8::from_str_radix(code, 16).ok()) {
            Some(byte) => {
                plain.push(byte);
                at += 3;
            }
            None => {
                plain.push(byte);
                at += 1;
            }
        }
    }
    String::from_utf8_lossy(&plain).into_owned()
}

fn plain(data: &str) -> String {
    let Some((about, rest)) = data.strip_prefix("data:").and_then(|data| data.split_once(',')) else {
        return data.to_owned();
    };
    if about.ends_with(";base64") {
        content(data).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default()
    } else {
        unescaped(rest)
    }
}

fn section(name: &str, text: &str) -> String {
    let mut text = Cow::Borrowed(text);
    if let Some((end, _)) = text.char_indices().nth(MAX_ATTACHED) {
        text = format!("{}\n... [truncated — file exceeds {MAX_ATTACHED} characters]", &text[..end]).into();
    }
    format!("\n\n--- Attached file: {name} ---\n{text}\n--- End of {name} ---")
}

impl Attached {
    fn picture(&mut self, name: &str, mime: &str, bytes: &[u8]) -> std::io::Result<()> {
        if self.folder.is_none() {
            self.folder = Some(tempfile::Builder::new().prefix("rigo-attached-").tempdir()?);
        }
        let Some(folder) = &self.folder else { return Ok(()) };
        let mut file: String =
            name.chars().map(|one| if one.is_ascii_alphanumeric() || "._-".contains(one) { one } else { '_' }).take(100).collect();
        if !file.contains('.') {
            file.push('.');
            file.push_str(match mime {
                "image/jpeg" => "jpg",
                "image/svg+xml" => "svg",
                other => other.strip_prefix("image/").filter(|kind| kind.chars().all(char::is_alphanumeric)).unwrap_or("bin"),
            });
        }
        let path = folder.path().join(format!("{}-{file}", self.pictures.len()));
        write(&path, bytes)?;
        self.pictures.push((path.to_string_lossy().into_owned(), name.to_owned()));
        Ok(())
    }
}

/// `program` is this one, which reads documents on its own.
pub async fn attached(program: &str, attachments: &[Value], prompt: &str) -> Attached {
    let mut found = Attached::default();
    let (mut documents, mut notes) = (String::new(), String::new());
    for one in attachments {
        let text = |field: &str, usual| one[field].as_str().filter(|text| !text.is_empty()).unwrap_or(usual);
        let (mime, name) = (text("type", "application/octet-stream"), text("name", "unnamed"));
        let data = one["data"].as_str().unwrap_or_default();
        let note = match kind(mime, name) {
            Kind::Picture => match content(data) {
                None => format!("image: {name} — could not decode image data"),
                Some(bytes) => match found.picture(name, mime, &bytes) {
                    Ok(()) => continue,
                    Err(error) => {
                        tracing::warn!("an attached picture was not saved: {error}");
                        format!("image: {name} — failed to save for processing")
                    }
                },
            },
            Kind::Text => {
                documents.push_str(&section(name, &plain(data)));
                continue;
            }
            Kind::Document(kind) => match content(data) {
                None => format!("document: {name} — could not decode file data"),
                Some(bytes) => match read_apart(program, kind, &bytes).await {
                    Ok(text) if !text.trim().is_empty() => {
                        documents.push_str(&section(name, &text));
                        continue;
                    }
                    Ok(_) => format!(
                        "document: {name} — it has no text (perhaps it is scanned). Ask the user to provide a text version \
                         or describe the contents."
                    ),
                    Err(error) => {
                        tracing::info!("an attached {kind} could not be read: {error}");
                        let old = matches!(kind, "doc" | "ppt").then(|| format!(" — try saving as .{kind}x"));
                        format!("document: {name} — failed to extract text content{}", old.unwrap_or_default())
                    }
                },
            },
            Kind::Unknown => format!("file: {name} ({mime}) — this file type could not be processed for inline viewing"),
        };
        notes.push_str(&format!("\n\n[Attached {note}]"));
    }
    found.prompt = prompt.to_owned();
    if !documents.is_empty() {
        // The end of a long document is what a model remembers best, so what the
        // user wants is repeated after it.
        found.prompt.push_str(&format!(
            "\n\n========== ATTACHED DOCUMENTS (use these to fulfill the user's request) =========={documents}\n\
             ========== END OF ATTACHED DOCUMENTS ==========\n\n\
             ========== USER REQUEST (REPEATED — execute this against the documents above) ==========\n{prompt}\n\
             ========== END OF USER REQUEST =========="
        ));
    }
    found.prompt.push_str(&notes);
    found
}

/// Has another process read a document. One that needs too much memory or time
/// ends only that.
async fn read_apart(program: &str, kind: &str, bytes: &[u8]) -> Outcome<String> {
    static READERS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(MAX_EXTRACTORS));
    let _one = READERS.acquire().await?;
    let mut child = Command::new(program)
        .args(["read", kind])
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let (Some(mut input), Some(output)) = (child.stdin.take(), child.stdout.take()) else { return Err("no pipes".into()) };
    let work = async {
        let mut text = Vec::new();
        // It reads everything before it answers.
        input.write_all(bytes).await?;
        drop(input);
        output.take(MAX_ATTACHED as u64 * 4 + 4).read_to_end(&mut text).await?;
        if child.wait().await?.success() { Ok(String::from_utf8_lossy(&text).into_owned()) } else { Err("it failed".into()) }
    };
    timeout(READER_TIMEOUT, work).await?
}

/// `rigo-api read <kind>`: writes the text of the document that it is given.
pub fn read_here(kind: &str) -> Outcome<()> {
    let limit = |resource, most| setrlimit(resource, Rlimit { current: Some(most), maximum: Some(most) });
    limit(Resource::As, MAX_READER_MEMORY)?;
    limit(Resource::Cpu, READER_TIMEOUT.as_secs())?;
    limit(Resource::Core, 0)?;
    let mut bytes = Vec::new();
    stdin().read_to_end(&mut bytes)?;
    let text = read(kind, bytes)?;
    let end = text.char_indices().nth(MAX_ATTACHED + 1).map_or(text.len(), |(end, _)| end);
    stdout().write_all(&text.as_bytes()[..end])?;
    Ok(())
}

fn read(kind: &str, bytes: Vec<u8>) -> Outcome<String> {
    match kind {
        "pdf" => Ok(pdf_extract::extract_text_from_mem(&bytes)?),
        "xls" => sheets(bytes),
        "docx" => {
            let mut text = String::new();
            words(&part(&mut open(bytes)?, "word/document.xml")?, "p", "\n\n", &mut text)?;
            Ok(text)
        }
        "pptx" => slides(&mut open(bytes)?),
        "xlsx" => workbook(&mut open(bytes)?),
        _ => Err("documents of this kind cannot be read".into()),
    }
}

type Package = ZipArchive<Cursor<Vec<u8>>>;

fn open(bytes: Vec<u8>) -> Outcome<Package> {
    Ok(ZipArchive::new(Cursor::new(bytes))?)
}

fn part(package: &mut Package, name: &str) -> Outcome<String> {
    let mut text = String::new();
    let size = package.by_name(name)?.take(MAX_UNPACKED).read_to_string(&mut text)?;
    if size as u64 == MAX_UNPACKED { Err("it is too large".into()) } else { Ok(text) }
}

fn is_full(text: &str) -> bool {
    text.len() > MAX_ATTACHED * 4
}

/// The text in XML, with something after each paragraph.
fn words(xml: &str, paragraph: &str, after: &str, text: &mut String) -> Outcome<()> {
    let mut reader = Reader::from_str(xml);
    let mut inside = false;
    while !is_full(text) {
        match reader.read_event()? {
            Event::Start(tag) => inside = tag.local_name().as_ref() == "t",
            Event::Empty(tag) => match tag.local_name().as_ref() {
                "tab" => text.push('\t'),
                "br" => text.push('\n'),
                _ => {}
            },
            Event::End(tag) => {
                inside = false;
                if tag.local_name().as_ref() == paragraph {
                    text.push_str(after);
                }
            }
            Event::Text(part) if inside => text.push_str(&part),
            Event::CData(part) if inside => text.push_str(&part),
            Event::GeneralRef(part) if inside => text.push_str(&entity(&part)),
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(())
}

fn entity(name: &str) -> String {
    let coded = name.strip_prefix('#').and_then(|code| match code.strip_prefix('x') {
        Some(code) => u32::from_str_radix(code, 16).ok(),
        None => code.parse().ok(),
    });
    match name {
        "amp" => "&".into(),
        "lt" => "<".into(),
        "gt" => ">".into(),
        "quot" => "\"".into(),
        "apos" => "'".into(),
        _ => coded.and_then(char::from_u32).map(String::from).unwrap_or_default(),
    }
}

fn slides(package: &mut Package) -> Outcome<String> {
    let number = |name: Result<Cow<'_, str>, _>| name.ok()?.strip_prefix("ppt/slides/slide")?.strip_suffix(".xml")?.parse::<u32>().ok();
    let mut numbers: Vec<_> = package.file_names().filter_map(number).collect();
    numbers.sort_unstable();
    let mut text = String::new();
    for number in numbers {
        if is_full(&text) {
            break;
        }
        text.push_str(&format!("## Slide {number}\n"));
        words(&part(package, &format!("ppt/slides/slide{number}.xml"))?, "p", "\n", &mut text)?;
        text.push('\n');
    }
    Ok(text)
}

fn cell(text: &str) -> String {
    if text.contains([',', '"', '\n']) { format!("\"{}\"", text.replace('"', "\"\"")) } else { text.to_owned() }
}

fn value(data: &Data) -> String {
    match data {
        Data::Bool(is) => is.to_string().to_uppercase(),
        Data::DateTime(date) => match date.as_datetime() {
            Some(date) if date.time() == chrono::NaiveTime::MIN => date.date().to_string(),
            Some(date) => date.to_string(),
            None => date.as_f64().to_string(),
        },
        data => data.to_string(),
    }
}

/// Adds a cell to a table; those between it and the last one are empty. A file
/// can say that its only cell is the last of a billion.
struct Table<'a> {
    text: &'a mut String,
    row: u32,
    column: u32,
    begun: bool,
}

impl Table<'_> {
    fn add(&mut self, row: u32, column: u32, cell: &str) {
        if !self.begun || row > self.row {
            if self.begun {
                self.text.push('\n');
            }
            (self.row, self.column, self.begun) = (row, 0, true);
        }
        for _ in self.column..column.min(self.column + 1000) {
            self.text.push(',');
        }
        self.column = column;
        self.text.push_str(cell);
    }
}

fn workbook(package: &mut Package) -> Outcome<String> {
    // Unpacked and counted first, since the library trusts what the file says.
    let mut size = 0;
    for at in 0..package.len() {
        size += std::io::copy(&mut package.by_index(at)?.take(MAX_UNPACKED), &mut std::io::sink())?;
        if size >= MAX_UNPACKED {
            return Err("it is too large".into());
        }
    }
    let bytes = std::mem::replace(package, open(EMPTY.into())?).into_inner();
    let mut book: calamine::Xlsx<_> = open_workbook_from_rs(bytes)?;
    let mut text = String::new();
    for name in book.sheet_names() {
        if is_full(&text) {
            break;
        }
        text.push_str(&format!("## Sheet: {name}\n"));
        let mut table = Table { text: &mut text, row: 0, column: 0, begun: false };
        let mut cells = book.worksheet_cells_reader(&name)?;
        while let Some(one) = cells.next_cell()? {
            let ((row, column), data) = (one.get_position(), Data::from(one.get_value().clone()));
            if data != Data::Empty {
                table.add(row, column, &cell(&value(&data)));
            }
            if is_full(table.text) {
                break;
            }
        }
        text.push_str("\n\n");
    }
    Ok(text)
}

/// A package with nothing in it.
const EMPTY: &[u8] = b"PK\x05\x06\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

fn sheets(bytes: Vec<u8>) -> Outcome<String> {
    let mut book: Xls<_> = open_workbook_from_rs(Cursor::new(bytes))?;
    let mut text = String::new();
    for (name, range) in book.worksheets() {
        text.push_str(&format!("## Sheet: {name}\n"));
        let mut table = Table { text: &mut text, row: 0, column: 0, begun: false };
        let (top, left) = range.start().unwrap_or_default();
        for (row, column, data) in range.used_cells() {
            table.add(top + row as u32, left + column as u32, &cell(&value(data)));
            if is_full(table.text) {
                break;
            }
        }
        text.push_str("\n\n");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;

    #[test]
    fn documents_have_text() {
        let text = |kind: &str| {
            let bytes = fs::read(format!("{}/tests/documents/a.{kind}", env!("CARGO_MANIFEST_DIR"))).unwrap();
            read(kind, bytes).unwrap()
        };
        assert_eq!(text("docx"), "Plan & scope\n\nOne\ttab \"x\" <y>\n\nleft\n\nright\n\n");
        let pdf = text("pdf");
        assert!(pdf.contains("Plan & scope") && pdf.contains("tab \"x\" <y>"), "{pdf}");
        assert_eq!(text("pptx"), "## Slide 1\nHello deck\nPoint one\nPoint two\n\n");
        let table = "## Sheet: Sales\nname,,\"a,b\"\n1.5,2026-01-02,TRUE\n";
        assert_eq!(text("xlsx"), format!("{table}\n## Sheet: Two\n,x\n\n"));
        assert_eq!(text("xls"), format!("{table}2\n\n## Sheet: Two\n,x\n\n"));
        assert!(read("pdf", b"%PDF-1.4 junk".into()).is_err() && read("doc", Vec::new()).is_err());
    }

    #[test]
    fn what_unpacks_to_too_much_is_refused() {
        let mut package = ZipWriter::new(Cursor::new(Vec::new()));
        package.start_file("word/document.xml", SimpleFileOptions::default()).unwrap();
        for _ in 0..=MAX_UNPACKED >> 20 {
            package.write_all(&vec![b' '; 1 << 20]).unwrap();
        }
        let bytes = package.finish().unwrap().into_inner();
        assert!(bytes.len() < 1 << 20);
        assert_eq!(read("docx", bytes.clone()).unwrap_err().to_string(), "it is too large");
        assert_eq!(read("xlsx", bytes).unwrap_err().to_string(), "it is too large");
    }

    #[test]
    fn data_addresses_have_content() {
        assert_eq!(plain("data:text/plain;base64,aGkgw6k"), "hi é");
        assert_eq!(plain("data:text/plain,a%20b%2"), "a b%2");
        assert_eq!(plain("as it is"), "as it is");
        assert_eq!(content("data:image/png;base64,"), None);
        let long = section("a", &"é".repeat(MAX_ATTACHED + 1));
        assert!(long.contains("truncated") && long.len() < MAX_ATTACHED * 2 + 200);
    }
}
