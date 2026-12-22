//! Changes from the visual editor, written into the source of an element.

use std::ops::Range;

use oxc_allocator::Allocator;
use oxc_ast::{AstKind, ast::*};
use oxc_parser::Parser;
use oxc_semantic::{Semantic, SemanticBuilder};
use oxc_span::{GetSpan, SourceType, Span};
use serde_json::{Value, json};

use crate::tailwind;

enum Change<'c> {
    Text { old: &'c str, new: &'c str },
    Style { property: &'c str, value: &'c str },
}

/// Changes an element, as `rigo-api apart adjust`. Reading code takes a lot of
/// stack when it is nested deeply.
pub fn adjust(asked: &Value) -> Value {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let wanted = asked["changes"].as_array().map(Vec::as_slice).unwrap_or_default();
    let changes = wanted.iter().map(|change| {
        let text = |name: &str| change[name].as_str().unwrap_or_default();
        match change["type"].as_str() {
            Some("text") => Change::Text { old: text("oldText"), new: text("newText") },
            _ => Change::Style { property: text("property"), value: text("value") },
        }
    });
    let (line, column) = (asked["line"].as_u64().unwrap_or_default(), asked["column"].as_u64().unwrap_or_default());
    let changes: Vec<_> = changes.collect();
    let (source, done) = apply(&text(&asked["name"]), text(&asked["source"]), line, column, &changes);
    json!({ "source": source, "done": done.into_iter().map(Result::err).collect::<Vec<_>>() })
}

/// The first error in code, as `rigo-api apart check`.
pub fn check(asked: &Value) -> Option<String> {
    let (name, source) = (asked["name"].as_str()?, asked["source"].as_str()?);
    let kind = SourceType::from_path(name).ok()?;
    let kind = if kind.is_javascript() { kind.with_jsx(true) } else { kind };
    let memory = Allocator::default();
    let parsed = Parser::new(&memory, source, kind).parse();
    let place = |at: usize| {
        let before = source.get(..at).unwrap_or(source);
        let line = before.rsplit('\n').next().unwrap_or_default();
        format!("(line {}, col {})", before.matches('\n').count() + 1, line.encode_utf16().count() + 1)
    };
    if let Some(error) = parsed.diagnostics.first() {
        let at = error.labels.first().map(|label| place(label.offset() as usize)).unwrap_or_default();
        return Some(format!("{} {at}", error.message).trim_end().to_owned());
    }
    let outside = parsed.program.body.iter().find(|part| matches!(part, Statement::ReturnStatement(_)))?;
    Some(format!(
        "Top-level 'return' statement is not allowed. Wrap it in a function (e.g. 'export default function App() {{ \
         return ... }}'). {}",
        place(outside.span().start as usize)
    ))
}

/// What to put where, or nothing if all is as it should be.
type Edit = Option<(Range<usize>, String)>;

/// Makes the changes one after another. Those that cannot be made say why.
fn apply(name: &str, mut source: String, line: u64, column: u64, changes: &[Change]) -> (String, Vec<Result<(), String>>) {
    let found = offset(&source, line, column)
        .ok_or_else(|| format!("No such place in {name}"))
        .and_then(|at| edit(name, &source, at, |_, element| Ok(element.span.start as usize)));
    let mut at = match found {
        Ok(at) => at,
        Err(error) => {
            let failed = changes.iter().map(|_| Err(format!("Element location failed: {error}")));
            return (source, failed.collect());
        }
    };
    let mut done = Vec::with_capacity(changes.len());
    for change in changes {
        let made = edit(name, &source, at, |semantic, element| match change {
            Change::Text { old, new } => set_text(semantic, element, old, new),
            Change::Style { property, value } => set_style(element, property, value),
        });
        done.push(made.and_then(|made| {
            let Some((range, text)) = made else { return Ok(()) };
            let mut new = source.clone();
            new.replace_range(range.clone(), &text);
            // The element may come after what its text is defined with.
            let moved = if range.end <= at { at + text.len() - range.len() } else { at };
            edit(name, &new, moved, |_, _| Ok(())).map_err(|_| "The change would break the file".to_owned())?;
            (source, at) = (new, moved);
            Ok(())
        }));
    }
    (source, done)
}

/// Where a line and column, in UTF-16 as JavaScript counts, are in the text.
fn offset(source: &str, line: u64, column: u64) -> Option<usize> {
    let line = source.split_inclusive('\n').nth(usize::try_from(line.checked_sub(1)?).ok()?)?;
    let start = line.as_ptr() as usize - source.as_ptr() as usize;
    let mut units = 0;
    for (at, letter) in line.char_indices() {
        if units >= column {
            return Some(start + at);
        }
        units += letter.len_utf16() as u64;
    }
    None
}

/// Reads the file and has something done with the innermost element there.
fn edit<T>(
    name: &str,
    source: &str,
    at: usize,
    work: impl FnOnce(&Semantic, &JSXElement) -> Result<T, String>,
) -> Result<T, String> {
    let kind = SourceType::from_path(name).map_err(|_| format!("{name} is not a file with JSX"))?;
    // Many write JSX in `.js` too.
    let kind = if kind.is_javascript() { kind.with_jsx(true) } else { kind };
    let memory = Allocator::default();
    let parsed = Parser::new(&memory, source, kind).parse();
    if parsed.fatal_error || !parsed.diagnostics.is_empty() {
        return Err(format!("{name} has errors"));
    }
    let semantic = SemanticBuilder::new().with_build_nodes(true).build(&parsed.program).semantic;
    let at = u32::try_from(at).map_err(|_| "The file is too large".to_owned())?;
    let elements = semantic.nodes().iter().filter_map(|node| match node.kind() {
        AstKind::JSXElement(element) => Some(element),
        _ => None,
    });
    let around = elements.filter(|element| element.span.start <= at && at < element.span.end);
    match around.min_by_key(|element| element.span.size()) {
        Some(element) => work(&semantic, element),
        None => Err(format!("No JSX element found in {name}")),
    }
}

fn range(span: Span) -> Range<usize> {
    span.start as usize..span.end as usize
}

/// A text in the source and what it says.
enum Text<'a> {
    Plain(&'a JSXText<'a>),
    Quoted(&'a StringLiteral<'a>),
    Template(&'a TemplateLiteral<'a>),
}

impl<'a> Text<'a> {
    fn of(expression: &'a Expression<'a>) -> Option<Self> {
        match expression {
            Expression::StringLiteral(text) => Some(Self::Quoted(text)),
            Expression::TemplateLiteral(text) if text.is_no_substitution_template() => Some(Self::Template(text)),
            _ => None,
        }
    }

    fn value(&self) -> Option<&'a str> {
        match self {
            Self::Plain(text) => Some(text.value.as_str()),
            Self::Quoted(text) => text.value.as_str(),
            Self::Template(text) => text.single_quasi()?.as_str(),
        }
    }

    /// The source for another text in its place.
    fn write(&self, semantic: &Semantic, new: &str) -> (Range<usize>, String) {
        match self {
            Self::Plain(text) => {
                let old = text.span.source_text(semantic.source_text());
                let start = text.span.start as usize + old.len() - old.trim_start().len();
                (start..start + old.trim().len(), as_jsx(new))
            }
            Self::Quoted(text) => (range(text.span), quoted(text.span.source_text(semantic.source_text()), new)),
            Self::Template(text) => (range(text.span), quoted("`", new)),
        }
    }
}

/// As text between tags.
fn as_jsx(text: &str) -> String {
    let mut made = String::with_capacity(text.len());
    for (at, letter) in text.char_indices() {
        match letter {
            '<' => made.push_str("&lt;"),
            '>' => made.push_str("&gt;"),
            '{' => made.push_str("&#123;"),
            '}' => made.push_str("&#125;"),
            // Only where it would be read as another letter.
            '&' if text[at + 1..].starts_with(|c: char| c == '#' || c.is_ascii_alphanumeric()) => made.push_str("&amp;"),
            _ => made.push(letter),
        }
    }
    made
}

/// As a text in JavaScript, in the same quotes as the one before.
fn quoted(before: &str, text: &str) -> String {
    let quote = before.chars().next().unwrap_or('"');
    let mut made = String::from(quote);
    for (at, letter) in text.char_indices() {
        match letter {
            '\n' if quote != '`' => made.push_str("\\n"),
            '\r' => made.push_str("\\r"),
            '\u{2028}' => made.push_str("\\u2028"),
            '\u{2029}' => made.push_str("\\u2029"),
            '\\' => made.push_str("\\\\"),
            '$' if quote == '`' && text[at + 1..].starts_with('{') => made.push_str("\\$"),
            _ if letter == quote => made.extend(['\\', letter]),
            _ => made.push(letter),
        }
    }
    made.push(quote);
    made
}

/// Text as a browser shows it.
fn squeezed(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn set_text(semantic: &Semantic, element: &JSXElement, old: &str, new: &str) -> Result<Edit, String> {
    if old.is_empty() || new.is_empty() {
        return Err("Text changes require both oldText and newText".into());
    }
    if old == new {
        return Ok(None);
    }
    // Space between tags is not shown, nor are comments.
    let shown = element.children.iter().filter(|child| match child {
        JSXChild::Text(text) => !text.value.trim().is_empty(),
        JSXChild::ExpressionContainer(inner) => !matches!(inner.expression, JSXExpression::EmptyExpression(_)),
        _ => true,
    });
    let texts: Vec<_> = shown.clone().filter_map(|child| match child {
        JSXChild::Text(text) => Some(Text::Plain(text)),
        JSXChild::ExpressionContainer(inner) => find_text(semantic, inner.expression.as_expression()?),
        _ => None,
    }).collect();
    let wanted = squeezed(old);
    if let Some(text) = texts.iter().find(|text| text.value().is_some_and(|value| squeezed(value) == wanted)) {
        return Ok(Some(text.write(semantic, new)));
    }
    // A part of a text: the rest stays.
    for text in &texts {
        let Some(value) = text.value().map(squeezed) else { continue };
        if !wanted.is_empty() && value.contains(&wanted) {
            return Ok(Some(text.write(semantic, &value.replacen(&wanted, new, 1))));
        }
    }
    // The text on the page may be older, but there is only one it can be.
    match &texts[..] {
        [text] if shown.count() == 1 => Ok(Some(text.write(semantic, new))),
        _ => Err(format!("Could not find text \"{old}\" in the JSX element")),
    }
}

/// The text of `{"text"}`, `{name}` or `{names.one}`.
fn find_text<'a>(semantic: &Semantic<'a>, expression: &'a Expression<'a>) -> Option<Text<'a>> {
    match expression {
        Expression::Identifier(name) => Text::of(defined(semantic, name)?),
        Expression::StaticMemberExpression(member) => {
            let Expression::Identifier(name) = &member.object else { return None };
            let Expression::ObjectExpression(object) = defined(semantic, name)? else { return None };
            object.properties.iter().find_map(|property| match property {
                ObjectPropertyKind::ObjectProperty(property) if property.key.is_specific_static_name(&member.property.name) => {
                    Text::of(&property.value)
                }
                _ => None,
            })
        }
        _ => Text::of(expression),
    }
}

/// What a variable in the same file is defined as.
fn defined<'a>(semantic: &Semantic<'a>, name: &IdentifierReference<'a>) -> Option<&'a Expression<'a>> {
    let scoping = semantic.scoping();
    let symbol = scoping.get_reference(name.reference_id()).symbol_id()?;
    match semantic.symbol_declaration(symbol).kind() {
        AstKind::VariableDeclarator(variable) if variable.id.is_binding_identifier() => variable.init.as_ref(),
        _ => None,
    }
}

fn set_style(element: &JSXElement, property: &str, value: &str) -> Result<Edit, String> {
    let cannot = |what: &str| Err(format!("Cannot modify className {what}"));
    if property.is_empty() || value.is_empty() {
        return Err("Style changes require both property and value".into());
    }
    let class = tailwind::class(property, value)
        .ok_or_else(|| format!("Cannot convert CSS property \"{property}: {value}\" to a Tailwind class"))?;
    let tag = &element.opening_element;
    let attribute = tag.attributes.iter().find_map(|item| match item {
        JSXAttributeItem::Attribute(attribute) if attribute.is_identifier("className") || attribute.is_identifier("class") => {
            Some(attribute)
        }
        _ => None,
    });
    let Some(attribute) = attribute else {
        let last = tag.attributes.last().map(GetSpan::span);
        let last = last.or(tag.type_arguments.as_ref().map(|types| types.span)).unwrap_or(tag.name.span());
        return Ok(Some((last.end as usize..last.end as usize, format!(" className=\"{class}\""))));
    };
    let Some(value) = &attribute.value else {
        return Ok(Some((range(attribute.span), format!("{}=\"{class}\"", attribute.name.get_identifier().name))));
    };
    match value {
        JSXAttributeValue::StringLiteral(text) => put_quoted(text, property, &class),
        JSXAttributeValue::ExpressionContainer(inner) => match inner.expression.as_expression() {
            Some(Expression::StringLiteral(text)) => put_quoted(text, property, &class),
            Some(Expression::TemplateLiteral(text)) => put_first(text, property, &class),
            Some(Expression::CallExpression(call)) => match call.arguments.first() {
                Some(Argument::StringLiteral(text)) => put_quoted(text, property, &class),
                Some(Argument::TemplateLiteral(text)) => put_first(text, property, &class),
                _ => cannot("whose classes are not written in the call"),
            },
            Some(_) => cannot("that is an expression"),
            None => cannot("that is empty"),
        },
        _ => cannot("that is an element"),
    }
}

/// Classes are put back as they were written, so nothing in them needs quotes.
fn put_quoted(text: &StringLiteral, property: &str, class: &str) -> Result<Edit, String> {
    let raw = text.raw.as_ref().map(|raw| raw.as_str()).filter(|raw| raw.len() >= 2);
    let Some(raw) = raw else { return Err("Cannot modify className without a text".into()) };
    let inside = text.span.start as usize + 1..text.span.end as usize - 1;
    Ok(Some((inside, tailwind::put(&raw[1..raw.len() - 1], property, class))))
}

/// In the part before the first `${`.
fn put_first(text: &TemplateLiteral, property: &str, class: &str) -> Result<Edit, String> {
    let Some(first) = text.quasis.first() else { return Err("Cannot modify className without a text".into()) };
    let raw = first.value.raw.as_str();
    let start = text.span.start as usize + 1;
    let inside = start..start + raw.len();
    if first.tail {
        return Ok(Some((inside, tailwind::put(raw, property, class))));
    }
    // `p-${size}`: its last word goes on with the value.
    let split = raw.rfind(char::is_whitespace).map_or(0, |at| at + raw[at..].chars().next().map_or(1, char::len_utf8));
    let (whole, begun) = raw.split_at(split);
    Ok(Some((inside, format!("{} {begun}", tailwind::put(whole, property, class)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Changes the element at `^` in a component around this.
    fn changed(body: &str, change: Change) -> Result<String, String> {
        let at = body.find('^').unwrap();
        let source = format!("// é\n{}", body.replacen('^', "", 1));
        let before = &source[..at + "// é\n".len()];
        let line = before.matches('\n').count() as u64 + 1;
        let column = before.rsplit('\n').next().unwrap().encode_utf16().count() as u64;
        let (new, mut done) = apply("src/App.tsx", source, line, column, &[change]);
        done.remove(0).map(|()| new.split_once('\n').unwrap().1.to_owned())
    }

    #[test]
    fn texts_are_changed_where_they_are_defined() {
        for (body, old, new, wanted) in [
            ("a = ^<p>\n  Hello &amp; you\n</p>", "Hello & you", "Bye", "a = <p>\n  Bye\n</p>"),
            ("a = ^<p>Hi</p>", "Hi", "a < b {c} & d &amp;", "a = <p>a &lt; b &#123;c&#125; & d &amp;amp;</p>"),
            ("a = ^<p>{'Hi'}</p>", "Hi", "it's", "a = <p>{'it\\'s'}</p>"),
            ("a = ^<p>{`Hi`}</p>", "Hi", "`${x}", "a = <p>{`\\`\\${x}`}</p>"),
            ("const t = \"Hi\"; a = ^<p>{t}</p>", "Hi", "Bye", "const t = \"Bye\"; a = <p>{t}</p>"),
            ("const t = { b: 'Hi' }; a = ^<p>{t.b}</p>", "Hi", "Bye", "const t = { b: 'Bye' }; a = <p>{t.b}</p>"),
            ("a = <p>😀 ^<b>Hi</b></p>", "Hi", "Bye", "a = <p>😀 <b>Bye</b></p>"),
            ("a = ^<p>Hello you <b>x</b></p>", "you", "all", "a = <p>Hello all <b>x</b></p>"),
            ("a = ^<p>New</p>", "Old", "Newer", "a = <p>Newer</p>"),
        ] {
            assert_eq!(changed(body, Change::Text { old, new }).as_deref(), Ok(wanted), "{body}");
        }
        for body in [
            // It would lose what else is in there.
            "a = ^<p>Hello {name}</p>",
            "const t = 'Hello Ani'; a = all.map((t) => ^<p>{t}</p>)",
            "a = ^<img />",
            "a = ^<p>Hello Ani",
            "^a = 1",
        ] {
            assert!(changed(body, Change::Text { old: "Hello Ani", new: "x" }).is_err(), "{body}");
        }
    }

    #[test]
    fn styles_are_changed_in_the_classes() {
        for (tag, wanted) in [
            ("<p className=\"a p-2\">", "<p className=\"a p-4\">"),
            ("<p>", "<p className=\"p-4\">"),
            ("<p id=\"b\" {...c}>", "<p id=\"b\" {...c} className=\"p-4\">"),
            ("<p class>", "<p class=\"p-4\">"),
            ("<p className={'a'}>", "<p className={'a p-4'}>"),
            ("<p className={`a p-2`}>", "<p className={`a p-4`}>"),
            ("<p className={`p-2 a ${b} p-3`}>", "<p className={`a p-4 ${b} p-3`}>"),
            ("<p className={`a w-${b}`}>", "<p className={`a p-4 w-${b}`}>"),
            ("<p className={cn(\"p-2\", c)}>", "<p className={cn(\"p-4\", c)}>"),
            ("<p className=\"before:content-['x']\">", "<p className=\"before:content-['x'] p-4\">"),
        ] {
            let change = Change::Style { property: "padding", value: "16px" };
            assert_eq!(changed(&format!("a = ^{tag}</p>"), change), Ok(format!("a = {wanted}</p>")));
        }
        for tag in ["<p className={b ? 'a' : 'c'}>", "<p className={cn(b)}>", "<p className={}>"] {
            let change = Change::Style { property: "padding", value: "16px" };
            assert!(changed(&format!("a = ^{tag}</p>"), change).is_err(), "{tag}");
        }
    }

    #[test]
    fn changes_follow_one_another() {
        let source = "const t = 'Hi';\nexport const A = () => <p className=\"p-2\">{t}</p>;\n";
        let changes = [
            Change::Text { old: "Hi", new: "Much longer than before" },
            Change::Style { property: "padding", value: "1rem" },
            Change::Style { property: "zoom", value: "2" },
            Change::Style { property: "color", value: "white" },
        ];
        let (new, done) = apply("A.jsx", source.into(), 2, 23, &changes);
        let line = "export const A = () => <p className=\"p-4 text-white\">{t}</p>;";
        assert_eq!(new, format!("const t = 'Much longer than before';\n{line}\n"));
        assert_eq!(done.iter().map(Result::is_ok).collect::<Vec<_>>(), [true, true, false, true]);
        let (same, done) = apply("A.jsx", source.into(), 9, 0, &changes[..1]);
        assert_eq!((same.as_str(), done[0].is_err()), (source, true));
    }
}
