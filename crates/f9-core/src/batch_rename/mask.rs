//! The source mask, which names the changing parts of the selected names, and the new mask,
//! which builds names from those parts.

use std::collections::HashSet;
use std::fmt::Write;

use super::date::{Date, DateFormat};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum FieldKind {
    Date,
    Number,
    Text,
}

impl FieldKind {
    const fn key(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::Number => "n",
            Self::Text => "s",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::Number => "number",
            Self::Text => "text",
        }
    }
}

/// One changing part of the names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Field {
    pub kind: FieldKind,
    /// Counted from 1 within its kind.
    pub index: usize,
    /// Whether the name carries the index, as `{date1}` does.
    pub indexed: bool,
    pub format: DateFormat,
}

impl Field {
    fn name(&self) -> String {
        if self.indexed {
            format!("{}{}", self.kind.key(), self.index)
        } else {
            self.kind.key().to_owned()
        }
    }

    /// How the field is written in a source mask.
    pub fn placeholder(&self) -> String {
        match self.kind {
            FieldKind::Date => format!("{{{}:{}}}", self.name(), self.format.layout()),
            _ => format!("{{{}}}", self.name()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Value {
    pub raw: String,
    pub date: Option<Date>,
}

/// What a source mask finds in each selected name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePattern {
    pub(super) mask: String,
    pub(super) fields: Vec<Field>,
    /// Per name, the values of the fields; `None` when the mask does not match it.
    pub(super) rows: Vec<Option<Vec<Value>>>,
}

enum Token<'a> {
    Char(char),
    Field {
        name: &'a str,
        modifier: Option<&'a str>,
    },
    /// A date layout written without braces.
    Layout(DateFormat),
}

fn tokens(mask: &str) -> Result<Vec<Token<'_>>, String> {
    if mask.is_empty() {
        return Err("The mask is empty".to_owned());
    }
    let mut out = Vec::new();
    let mut rest = mask;
    while let Some(ch) = rest.chars().next() {
        match ch {
            '\\' => {
                let escaped = rest[1..]
                    .chars()
                    .next()
                    .ok_or("Incomplete escape at the end of the mask")?;
                out.push(Token::Char(escaped));
                rest = &rest[1 + escaped.len_utf8()..];
            }
            '}' => return Err("Unmatched '}' in the mask".to_owned()),
            '{' => {
                let close = rest.find('}').ok_or("Unclosed '{' in the mask")?;
                let inside = &rest[1..close];
                if inside.is_empty() || inside.contains('{') {
                    return Err("Malformed field in the mask".to_owned());
                }
                let (name, modifier) = inside
                    .split_once(':')
                    .map_or((inside, None), |(name, modifier)| (name, Some(modifier)));
                out.push(Token::Field { name, modifier });
                rest = &rest[close + 1..];
            }
            _ => {
                if let Some(format) = layout_at(rest) {
                    out.push(Token::Layout(format));
                    rest = &rest[format.layout().len()..];
                } else {
                    out.push(Token::Char(ch));
                    rest = &rest[ch.len_utf8()..];
                }
            }
        }
    }
    Ok(out)
}

fn layout_at(text: &str) -> Option<DateFormat> {
    DateFormat::RECOGNISED
        .into_iter()
        .find(|format| text.starts_with(format.layout()))
}

/// `literal` as a mask writes it.
pub(super) fn escape(literal: &str) -> String {
    let mut out = String::with_capacity(literal.len());
    for (at, ch) in literal.char_indices() {
        if matches!(ch, '\\' | '{' | '}') || layout_at(&literal[at..]).is_some() {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// `date2` as its kind and index; the flag says whether an index was written.
fn field_name(name: &str) -> Option<(FieldKind, usize, bool)> {
    [FieldKind::Date, FieldKind::Number, FieldKind::Text]
        .into_iter()
        .find_map(|kind| {
            let digits = name.strip_prefix(kind.key())?;
            if digits.is_empty() {
                Some((kind, 1, false))
            } else if digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
                None
            } else {
                Some((kind, digits.parse().ok()?, true))
            }
        })
}

enum Piece {
    Literal(String),
    /// A field, with the date layout the mask asks for.
    Field(usize, Option<DateFormat>),
}

impl SourcePattern {
    /// The pattern of names with nothing in common: only `{name}` and `{c}` apply.
    #[must_use]
    pub fn whole_names(count: usize) -> Self {
        Self {
            mask: "{name}".to_owned(),
            fields: Vec::new(),
            rows: vec![Some(Vec::new()); count],
        }
    }

    #[must_use]
    pub fn mask(&self) -> &str {
        &self.mask
    }

    /// The pattern a user-written source mask finds in `names`.
    ///
    /// # Errors
    /// Returns why the mask cannot be read.
    pub fn parse(mask: &str, names: &[String]) -> Result<Self, String> {
        if mask == "{name}" {
            return Ok(Self::whole_names(names.len()));
        }
        let mut pieces: Vec<Piece> = Vec::new();
        let mut fields: Vec<Field> = Vec::new();
        let mut seen = HashSet::new();
        let (mut braced_dates, mut layouts) = (false, 0);
        for token in tokens(mask)? {
            let (kind, index, indexed, format) = match token {
                Token::Char(ch) => {
                    if let Some(Piece::Literal(text)) = pieces.last_mut() {
                        text.push(ch);
                    } else {
                        pieces.push(Piece::Literal(ch.to_string()));
                    }
                    continue;
                }
                Token::Layout(format) => {
                    layouts += 1;
                    (FieldKind::Date, layouts, true, Some(format))
                }
                Token::Field { name: "name", .. } => {
                    return Err("{name} can only be the whole source mask".to_owned());
                }
                Token::Field { name, modifier } => {
                    let (kind, index, indexed) = field_name(name)
                        .ok_or_else(|| format!("Unknown field {{{name}}} in the source mask"))?;
                    let format = match (kind, modifier) {
                        (_, None) => None,
                        (FieldKind::Date, Some(layout)) => Some(
                            DateFormat::from_layout(layout)
                                .ok_or_else(|| format!("Unsupported date format {layout}"))?,
                        ),
                        _ => return Err(format!("{{{name}}} takes no modifier here")),
                    };
                    braced_dates |= kind == FieldKind::Date;
                    (kind, index, indexed, format)
                }
            };
            if braced_dates && layouts > 0 {
                return Err("Use either {date} fields or date layouts, not both".to_owned());
            }
            if !seen.insert((kind, index)) {
                return Err("The source mask names a field twice".to_owned());
            }
            pieces.push(Piece::Field(fields.len(), format));
            fields.push(Field {
                kind,
                index,
                indexed,
                format: format.unwrap_or(DateFormat::Dash),
            });
        }
        if layouts == 1 {
            for field in &mut fields {
                if field.kind == FieldKind::Date {
                    field.indexed = false;
                }
            }
        }
        let rows = names
            .iter()
            .map(|name| {
                let mut values = vec![None; fields.len()];
                let mut failed = HashSet::new();
                matches(&pieces, &fields, name, 0, 0, &mut values, &mut failed)
                    .then(|| values.into_iter().flatten().collect())
            })
            .collect();
        Ok(Self {
            mask: mask.to_owned(),
            fields,
            rows,
        })
    }

    /// The fields a new mask can use, with what each one holds.
    #[must_use]
    pub fn guide(&self) -> String {
        if self.fields.is_empty() {
            return "{name}  Full name    {c}  Counter".to_owned();
        }
        let mut out = String::new();
        for field in &self.fields {
            let label = field.kind.label();
            let described = match (field.indexed, field.kind, field.index) {
                (false, ..) => capitalised(label),
                (true, FieldKind::Date, 1) => "First date".to_owned(),
                (true, FieldKind::Date, 2) => "Second date".to_owned(),
                (true, _, index) => format!("{} {index}", capitalised(label)),
            };
            let _ = write!(out, "{{{}}}  {described}    ", field.name());
        }
        out.push_str("{c}  Counter");
        out
    }
}

fn capitalised(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        .unwrap_or_default()
}

/// Matches `pieces[piece..]` against `name[at..]`, remembering dead ends.
fn matches(
    pieces: &[Piece],
    fields: &[Field],
    name: &str,
    piece: usize,
    at: usize,
    values: &mut [Option<Value>],
    failed: &mut HashSet<(usize, usize)>,
) -> bool {
    let Some(current) = pieces.get(piece) else {
        return at == name.len();
    };
    if failed.contains(&(piece, at)) {
        return false;
    }
    let rest = &name[at..];
    let mut take = |length: usize, value: Option<(usize, Value)>, failed: &mut HashSet<_>| {
        if let Some((field, value)) = value {
            values[field] = Some(value);
        }
        matches(pieces, fields, name, piece + 1, at + length, values, failed)
    };
    let found = match current {
        Piece::Literal(text) => rest.starts_with(text.as_str()) && take(text.len(), None, failed),
        Piece::Field(field, format) => {
            let value = |length: usize, date| {
                let raw = rest[..length].to_owned();
                Some((*field, Value { raw, date }))
            };
            match fields[*field].kind {
                FieldKind::Date => DateFormat::RECOGNISED
                    .into_iter()
                    .chain([DateFormat::DayFirstDot])
                    .filter(|candidate| format.is_none_or(|format| format == *candidate))
                    .any(|candidate| {
                        let length = candidate.layout().len();
                        rest.get(..length)
                            .and_then(|text| candidate.parse(text))
                            .is_some_and(|date| take(length, value(length, Some(date)), failed))
                    }),
                FieldKind::Number => {
                    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
                    (1..=digits)
                        .rev()
                        .any(|length| take(length, value(length, None), failed))
                }
                // The shortest text that lets the rest match, which may be none.
                FieldKind::Text => rest
                    .char_indices()
                    .map(|(length, _)| length)
                    .chain([rest.len()])
                    .any(|length| take(length, value(length, None), failed)),
            }
        }
    };
    if !found {
        failed.insert((piece, at));
    }
    found
}

#[derive(Debug)]
enum Part {
    Literal(String),
    Name,
    Counter(i64),
    Field {
        field: usize,
        format: Option<DateFormat>,
        offset: Option<i64>,
    },
}

/// A new mask, read against a [`SourcePattern`].
#[derive(Debug)]
pub struct NewMask(Vec<Part>);

fn offset(modifier: Option<&str>) -> Result<Option<i64>, String> {
    let Some(text) = modifier else {
        return Ok(None);
    };
    let digits = text.strip_prefix(['+', '-']).unwrap_or_default();
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()))
        .then(|| text.parse().ok())
        .flatten()
        .map(Some)
        .ok_or_else(|| "A number modifier is +N or -N, such as {c:+10}".to_owned())
}

/// `digits` moved by `offset`, keeping its zero padding.
fn shifted(digits: &str, offset: i64) -> String {
    let Ok(value) = digits.parse::<i128>() else {
        return digits.to_owned();
    };
    let result = value.saturating_add(i128::from(offset));
    let width = if digits.starts_with('0') {
        digits.len()
    } else {
        0
    };
    let sign = if result < 0 { "-" } else { "" };
    format!("{sign}{:0>width$}", result.unsigned_abs())
}

impl NewMask {
    /// # Errors
    /// Returns why the mask cannot be used with `source`.
    pub fn parse(mask: &str, source: &SourcePattern) -> Result<Self, String> {
        let dates: Vec<usize> = (0..source.fields.len())
            .filter(|&at| source.fields[at].kind == FieldKind::Date)
            .collect();
        let mut parts = Vec::new();
        let (mut braced_dates, mut layouts) = (false, 0);
        for token in tokens(mask)? {
            let part = match token {
                Token::Char(ch) => {
                    if let Some(Part::Literal(text)) = parts.last_mut() {
                        text.push(ch);
                        continue;
                    }
                    Part::Literal(ch.to_string())
                }
                Token::Layout(format) => {
                    let field = *dates.get(layouts).ok_or(if dates.is_empty() {
                        "The source mask has no date"
                    } else {
                        "More date layouts than the source mask has dates"
                    })?;
                    layouts += 1;
                    Part::Field {
                        field,
                        format: Some(format),
                        offset: None,
                    }
                }
                Token::Field {
                    name: "name",
                    modifier: None,
                } => Part::Name,
                Token::Field {
                    name: "c",
                    modifier,
                } => Part::Counter(offset(modifier)?.unwrap_or(0)),
                Token::Field { name, modifier } => {
                    let (kind, index, _) =
                        field_name(name).ok_or_else(|| format!("Unknown field {{{name}}}"))?;
                    let field = source
                        .fields
                        .iter()
                        .position(|field| field.kind == kind && field.index == index)
                        .ok_or_else(|| format!("The source mask has no {{{name}}}"))?;
                    let (mut format, mut moved) = (None, None);
                    match kind {
                        FieldKind::Date => {
                            braced_dates = true;
                            if let Some(layout) = modifier {
                                format =
                                    Some(DateFormat::from_layout(layout).ok_or_else(|| {
                                        format!("Unsupported date format {layout}")
                                    })?);
                            }
                        }
                        FieldKind::Number => moved = offset(modifier)?,
                        FieldKind::Text if modifier.is_some() => {
                            return Err(format!("{{{name}}} takes no modifier"));
                        }
                        FieldKind::Text => {}
                    }
                    Part::Field {
                        field,
                        format,
                        offset: moved,
                    }
                }
            };
            parts.push(part);
        }
        if braced_dates && layouts > 0 {
            return Err("Use either {date} fields or date layouts, not both".to_owned());
        }
        if layouts > 0 && layouts != dates.len() {
            return Err(format!("Date layouts must cover all {} dates", dates.len()));
        }
        Ok(Self(parts))
    }

    /// The new name of item `row`, or `None` when the source mask does not match it.
    #[must_use]
    pub fn expand(&self, source: &SourcePattern, row: usize, name: &str) -> Option<String> {
        let values = source.rows.get(row)?.as_ref()?;
        let mut out = String::new();
        for part in &self.0 {
            match part {
                Part::Literal(text) => out.push_str(text),
                Part::Name => out.push_str(name),
                Part::Counter(by) => out.push_str(&shifted(&(row + 1).to_string(), *by)),
                Part::Field {
                    field,
                    format,
                    offset,
                } => {
                    let value = &values[*field];
                    match (format, value.date, offset) {
                        (Some(format), Some(date), _) => out.push_str(&format.format(date)),
                        (_, _, Some(by)) => out.push_str(&shifted(&value.raw, *by)),
                        _ => out.push_str(&value.raw),
                    }
                }
            }
        }
        Some(out)
    }
}
