//! Writes PowerPoint files: slides with shapes and text. The XML of a slide is
//! the same as that of PptxGenJS, which the original used.

use std::io::{Cursor, Write};

use zip::{ZipWriter, write::SimpleFileOptions};

use crate::ui::{escape, fill};

/// Slides are 13.333 by 7.5 inches. Positions are in inches.
pub type Rect = [f64; 4];

const EMU: f64 = 914_400.0;
const HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
"#;
const SPACES: &str = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main""#;
const OFFICE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";

/// A color as six hexadecimal digits, with how much shows through in percent.
#[derive(Clone, Copy)]
pub struct Paint<'a>(pub &'a str, pub u32);

pub struct Line<'a> {
    pub paint: Paint<'a>,
    /// In points.
    pub width: f64,
}

/// What a shape without a line gets.
pub const PLAIN: Line = Line { paint: Paint("333333", 0), width: 1.0 };

pub enum Shape {
    Rect,
    /// With the radius of its corners.
    Round(f64),
    Ellipse,
    Line,
}

#[derive(Clone, Copy, Default)]
pub struct Style<'a> {
    pub font: &'a str,
    pub size: u32,
    pub color: &'a str,
    pub bold: bool,
    pub italic: bool,
    /// `ctr` or `r`; empty for the left.
    pub align: &'static str,
    /// Text starts at the top of its box, and not in the middle.
    pub top: bool,
    pub spacing: u32,
}

pub struct Bullets {
    pub code: &'static str,
    /// Space after each, in points.
    pub after: u32,
}

pub struct Slide {
    xml: String,
    objects: usize,
}

fn emu(inches: f64) -> i64 {
    (inches * EMU + 0.5).floor() as i64
}

/// Text for XML, which does not allow most control characters.
fn xml(text: &str) -> String {
    let allowed = |c: &char| !c.is_control() || matches!(c, '\t' | '\n' | '\r' | '\u{7f}'..='\u{9f}');
    let text: String = text.chars().filter(allowed).filter(|c| !matches!(c, '\u{fffe}' | '\u{ffff}')).collect();
    escape(&text).replace("&#39;", "&apos;")
}

fn paint(Paint(color, transparency): Paint) -> String {
    if transparency == 0 {
        return format!(r#"<a:solidFill><a:srgbClr val="{color}"/></a:solidFill>"#);
    }
    let alpha = 1000 * (100 - transparency.min(100));
    format!(r#"<a:solidFill><a:srgbClr val="{color}"><a:alpha val="{alpha}"/></a:srgbClr></a:solidFill>"#)
}

impl Slide {
    pub fn new(background: &str) -> Self {
        let background = paint(Paint(background, 0));
        Self {
            xml: format!(
                r#"<p:bg><p:bgPr>{background}</p:bgPr></p:bg><p:spTree><p:nvGrpSpPr><p:cNvPr id="1" name=""/><p:cNvGrpSpPr/><p:nvPr/></p:nvGrpSpPr><p:grpSpPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="0" cy="0"/><a:chOff x="0" y="0"/><a:chExt cx="0" cy="0"/></a:xfrm></p:grpSpPr>"#
            ),
            objects: 0,
        }
    }

    fn open(&mut self, name: &str, shape: &Shape, [x, y, w, h]: Rect) {
        let (id, index) = (self.objects + 2, self.objects);
        self.objects += 1;
        let (x, y, w, h) = (emu(x), emu(y), emu(w), emu(h));
        let (kind, corners) = match shape {
            Shape::Rect => ("rect", String::new()),
            Shape::Ellipse => ("ellipse", String::new()),
            Shape::Line => ("line", String::new()),
            Shape::Round(radius) => {
                let part = (radius * EMU * 100_000.0 / w.min(h) as f64).round();
                ("roundRect", format!(r#"<a:gd name="adj" fmla="val {part}"/>"#))
            }
        };
        self.xml += &format!(
            r#"<p:sp><p:nvSpPr><p:cNvPr id="{id}" name="{name} {index}"></p:cNvPr><p:cNvSpPr/><p:nvPr></p:nvPr></p:nvSpPr><p:spPr><a:xfrm><a:off x="{x}" y="{y}"/><a:ext cx="{w}" cy="{h}"/></a:xfrm><a:prstGeom prst="{kind}"><a:avLst>{corners}</a:avLst></a:prstGeom>"#
        );
    }

    pub fn shape(&mut self, shape: Shape, at: Rect, filling: Option<Paint>, line: Line) {
        self.open("Shape", &shape, at);
        self.xml += &format!(
            r#"{}<a:ln w="{}">{}<a:prstDash val="solid"/></a:ln></p:spPr></p:sp>"#,
            filling.map_or("<a:noFill/>".into(), paint),
            line.width * 12_700.0,
            paint(line.paint),
        );
    }

    pub fn text(&mut self, text: &str, at: Rect, style: Style) {
        self.paragraphs(&[text], at, style, None);
    }

    /// Every item becomes a paragraph, and so does every line in it.
    pub fn list<T: AsRef<str>>(&mut self, items: &[T], at: Rect, style: Style, bullets: &Bullets) {
        if items.is_empty() {
            return self.paragraphs(&[""], at, Style { size: 0, ..style }, None);
        }
        self.paragraphs(items, at, style, Some(bullets));
    }

    fn paragraphs<T: AsRef<str>>(&mut self, items: &[T], at: Rect, style: Style, bullets: Option<&Bullets>) {
        self.open("Text", &Shape::Rect, at);
        let anchor = if style.top { "t" } else { "ctr" };
        self.xml += &format!(
            r#"<a:noFill/><a:ln></a:ln></p:spPr><p:txBody><a:bodyPr wrap="square" rtlCol="0" anchor="{anchor}"></a:bodyPr><a:lstStyle/>"#
        );
        let paragraph = match bullets {
            Some(Bullets { code, after }) => format!(
                r#"<a:pPr marL="342900" indent="-342900"><a:spcAft><a:spcPts val="{}"/></a:spcAft><a:buSzPct val="100000"/><a:buChar char="&#x{code};"/></a:pPr>"#,
                after * 100
            ),
            None => {
                let align = if style.align.is_empty() { String::new() } else { format!(r#"algn="{}" "#, style.align) };
                format!(r#"<a:pPr {align}indent="0" marL="0"><a:buNone/></a:pPr>"#)
            }
        };
        let size = if style.size == 0 { String::new() } else { format!(r#" sz="{}""#, style.size * 100) };
        let mut marks = String::new();
        if style.bold {
            marks += r#" b="1""#;
        }
        if style.italic {
            marks += r#" i="1""#;
        }
        if style.spacing > 0 {
            marks += &format!(r#" spc="{}" kern="0""#, style.spacing * 100);
        }
        let (font, color) = (xml(style.font), paint(Paint(style.color, 0)));
        for line in items.iter().flat_map(|item| item.as_ref().split('\n')) {
            self.xml += &format!("<a:p>{paragraph}");
            let line = line.trim_end_matches('\r');
            if !line.is_empty() {
                self.xml += &format!(
                    r#"<a:r><a:rPr lang="en-US"{size}{marks} dirty="0">{color}<a:latin typeface="{font}" pitchFamily="34" charset="0"/><a:ea typeface="{font}" pitchFamily="34" charset="-122"/><a:cs typeface="{font}" pitchFamily="34" charset="-120"/></a:rPr><a:t>{}</a:t></a:r>"#,
                    xml(line)
                );
            }
            self.xml += &format!(r#"<a:endParaRPr lang="en-US"{size} dirty="0"/></a:p>"#);
        }
        self.xml += "</p:txBody></p:sp>";
    }

    fn finish(&self, number: usize) -> String {
        format!(
            r#"{HEAD}<p:sld {SPACES}><p:cSld name="Slide {number}">{}</p:spTree></p:cSld><p:clrMapOvr><a:masterClrMapping/></p:clrMapOvr></p:sld>"#,
            self.xml
        )
    }
}

/// The parts that are the same in every file: name, content and type.
const PARTS: [(&str, &str, &str); 6] = [
    ("ppt/slideMasters/slideMaster1.xml", include_str!("../assets/pptx/master.xml"), "slideMaster"),
    ("ppt/slideLayouts/slideLayout1.xml", include_str!("../assets/pptx/layout.xml"), "slideLayout"),
    ("ppt/theme/theme1.xml", include_str!("../assets/pptx/theme.xml"), "theme"),
    ("ppt/presProps.xml", include_str!("../assets/pptx/presProps.xml"), "presProps"),
    ("ppt/viewProps.xml", include_str!("../assets/pptx/viewProps.xml"), "viewProps"),
    ("ppt/tableStyles.xml", include_str!("../assets/pptx/tableStyles.xml"), "tableStyles"),
];

pub fn write(title: &str, slides: &[Slide]) -> Result<Vec<u8>, String> {
    let mut types = format!(
        r#"{HEAD}<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/><Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>"#
    );
    let presentation = "application/vnd.openxmlformats-officedocument.presentationml";
    let mut declare = |name: &str, kind: &str| {
        types += &format!(r#"<Override PartName="/{name}" ContentType="{kind}+xml"/>"#);
    };
    declare("ppt/presentation.xml", &format!("{presentation}.presentation.main"));
    let mut links = format!(r#"{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#);
    let mut link = |id: usize, kind: &str, target: &str| {
        links += &format!(r#"<Relationship Id="rId{id}" Type="{OFFICE}/{kind}" Target="{target}"/>"#);
    };
    let mut list = String::new();
    let mut files: Vec<(String, String)> = Vec::new();
    for (index, slide) in slides.iter().enumerate() {
        let number = index + 1;
        let name = format!("ppt/slides/slide{number}.xml");
        declare(&name, &format!("{presentation}.slide"));
        link(index + 2, "slide", &format!("slides/slide{number}.xml"));
        list += &format!(r#"<p:sldId id="{}" r:id="rId{}"/>"#, 256 + index, index + 2);
        files.push((name, slide.finish(number)));
        files.push((
            format!("ppt/slides/_rels/slide{number}.xml.rels"),
            format!(
                r#"{HEAD}<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="{OFFICE}/slideLayout" Target="../slideLayouts/slideLayout1.xml"/></Relationships>"#
            ),
        ));
    }
    let mut id = slides.len() + 2;
    for (name, content, kind) in PARTS {
        let theme = "application/vnd.openxmlformats-officedocument.theme";
        declare(name, &if kind == "theme" { theme.into() } else { format!("{presentation}.{kind}") });
        // The master leads to the layout.
        match kind {
            "slideMaster" => link(1, kind, "slideMasters/slideMaster1.xml"),
            "slideLayout" => {}
            _ => {
                link(id, kind, name.trim_start_matches("ppt/"));
                id += 1;
            }
        }
        files.push((name.into(), content.into()));
    }
    types += "</Types>";
    links += "</Relationships>";
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ");
    let core = format!(
        r#"{HEAD}<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:dcterms="http://purl.org/dc/terms/" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance"><dc:title>{}</dc:title><dc:creator>Doable</dc:creator><cp:lastModifiedBy>Doable</cp:lastModifiedBy><cp:revision>1</cp:revision><dcterms:created xsi:type="dcterms:W3CDTF">{now}</dcterms:created><dcterms:modified xsi:type="dcterms:W3CDTF">{now}</dcterms:modified></cp:coreProperties>"#,
        xml(title)
    );
    let app = format!(
        r#"{HEAD}<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Microsoft Office PowerPoint</Application><Slides>{}</Slides><Company>Doable</Company></Properties>"#,
        slides.len()
    );
    // The types come first, which some readers rely on.
    files.insert(0, ("[Content_Types].xml".into(), types));
    files.extend([
        ("_rels/.rels".into(), include_str!("../assets/pptx/package.rels").into()),
        ("docProps/core.xml".into(), core),
        ("docProps/app.xml".into(), app),
        ("ppt/presentation.xml".into(), fill(include_str!("../assets/pptx/presentation.xml"), &[("slides", &list)])),
        ("ppt/_rels/presentation.xml.rels".into(), links),
        ("ppt/slideMasters/_rels/slideMaster1.xml.rels".into(), include_str!("../assets/pptx/master.rels").into()),
        ("ppt/slideLayouts/_rels/slideLayout1.xml.rels".into(), include_str!("../assets/pptx/layout.rels").into()),
    ]);
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, content) in files {
        zip.start_file(name, SimpleFileOptions::default()).map_err(|error| error.to_string())?;
        zip.write_all(content.as_bytes()).map_err(|error| error.to_string())?;
    }
    Ok(zip.finish().map_err(|error| error.to_string())?.into_inner())
}
