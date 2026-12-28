//! Proposes a source mask from the parts the selected names share.

use super::date::{Date, DateFormat};
use super::mask::{Field, FieldKind, NewMask, SourcePattern, Value, escape};

const fn is_separator(ch: char) -> bool {
    matches!(ch, '_' | '-' | '.' | ' ')
}

fn all_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

/// Letters only, counting the combining marks of decomposed names.
fn all_letters(text: &str) -> bool {
    let combining = |ch| matches!(ch, '\u{300}'..='\u{36f}' | '\u{1ab0}'..='\u{1aff}' | '\u{1dc0}'..='\u{1dff}');
    text.chars().next().is_some_and(char::is_alphabetic)
        && text.chars().all(|ch| ch.is_alphabetic() || combining(ch))
}

/// Eight digits that read as a date of a plausible year.
fn compact_date(text: &str) -> Option<Date> {
    DateFormat::Compact
        .parse(text)
        .filter(|date| (1900..2200).contains(&date.year))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AtomKind {
    Separator,
    Date(DateFormat, Date),
    InvalidDate,
    /// `v1.2` or `v1.2.3`.
    Version,
    Plain,
}

impl AtomKind {
    fn same_kind(self, other: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&other)
    }
}

#[derive(Debug, Clone, Copy)]
struct Atom<'a> {
    kind: AtomKind,
    text: &'a str,
    start: usize,
}

fn date_at(text: &str) -> Option<(AtomKind, usize)> {
    let shaped = |format: DateFormat| {
        let layout = format.layout().as_bytes();
        let head = text.as_bytes().get(..layout.len())?;
        let fits = layout.iter().zip(head).all(|(&expected, &byte)| {
            if matches!(expected, b'Y' | b'M' | b'D') {
                byte.is_ascii_digit()
            } else {
                byte == expected
            }
        });
        (fits && text[layout.len()..].chars().next().is_none_or(is_separator))
            .then_some(layout.len())
    };
    DateFormat::RECOGNISED
        .into_iter()
        .filter(|format| *format != DateFormat::Compact)
        .find_map(|format| {
            let length = shaped(format)?;
            let kind = format
                .parse(&text[..length])
                .map_or(AtomKind::InvalidDate, |date| AtomKind::Date(format, date));
            Some((kind, length))
        })
}

fn version_at(text: &str) -> Option<usize> {
    let mut rest = text.strip_prefix('v')?;
    let mut parts = 0;
    loop {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        rest = &rest[digits..];
        parts += 1;
        let next_is_number = rest
            .strip_prefix('.')
            .is_some_and(|after| after.starts_with(|ch: char| ch.is_ascii_digit()));
        if !next_is_number {
            break;
        }
        if parts == 3 {
            return None;
        }
        rest = &rest[1..];
    }
    let ends = rest.chars().next().is_none_or(is_separator);
    (parts >= 2 && ends).then(|| text.len() - rest.len())
}

fn atoms(text: &str) -> Vec<Atom<'_>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let boundary = text[..at].chars().next_back().is_none_or(is_separator);
        let structured = boundary
            .then(|| {
                date_at(rest).or_else(|| version_at(rest).map(|length| (AtomKind::Version, length)))
            })
            .flatten();
        let (kind, length) = structured.unwrap_or_else(|| {
            if rest.starts_with(is_separator) {
                (AtomKind::Separator, 1)
            } else {
                (
                    AtomKind::Plain,
                    rest.find(is_separator).unwrap_or(rest.len()),
                )
            }
        });
        out.push(Atom {
            kind,
            text: &rest[..length],
            start: at,
        });
        at += length;
    }
    out
}

/// The name without its extension, and the extension. Number and date suffixes are not
/// extensions, so rotated files keep them in the name.
fn split_extension(name: &str) -> (&str, &str) {
    let atoms = atoms(name);
    let dot = atoms
        .iter()
        .rposition(|atom| atom.text == "." && atom.start > 0 && atom.start + 1 < name.len());
    match dot {
        Some(at)
            if at + 2 == atoms.len()
                && atoms[at + 1].kind == AtomKind::Plain
                && !all_digits(atoms[at + 1].text) =>
        {
            name.split_at(atoms[at].start)
        }
        _ => (name, ""),
    }
}

/// Collects literals and fields into a mask.
struct Builder {
    mask: String,
    literal: String,
    fields: Vec<Field>,
    rows: Vec<Vec<Value>>,
    totals: [usize; 3],
    used: [usize; 3],
}

impl Builder {
    fn new(names: usize, totals: [usize; 3]) -> Self {
        Self {
            mask: String::new(),
            literal: String::new(),
            fields: Vec::new(),
            rows: vec![Vec::new(); names],
            totals,
            used: [0; 3],
        }
    }

    fn literal(&mut self, text: &str) {
        self.literal.push_str(text);
    }

    fn flush(&mut self) {
        self.mask.push_str(&escape(&self.literal));
        self.literal.clear();
    }

    fn field(&mut self, kind: FieldKind, format: DateFormat, values: impl Iterator<Item = Value>) {
        self.flush();
        let slot = kind as usize;
        self.used[slot] += 1;
        let field = Field {
            kind,
            index: self.used[slot],
            indexed: self.totals[slot] > 1,
            format,
        };
        self.mask.push_str(&field.placeholder());
        self.fields.push(field);
        for (row, value) in self.rows.iter_mut().zip(values) {
            row.push(value);
        }
    }

    /// The pattern, when its mask rebuilds every name exactly.
    fn finish(mut self, names: &[String]) -> Option<SourcePattern> {
        self.flush();
        checked(
            SourcePattern {
                mask: self.mask,
                fields: self.fields,
                rows: self.rows.into_iter().map(Some).collect(),
            },
            names,
        )
    }
}

fn checked(pattern: SourcePattern, names: &[String]) -> Option<SourcePattern> {
    let mask = NewMask::parse(&pattern.mask, &pattern).ok()?;
    names
        .iter()
        .enumerate()
        .all(|(row, name)| mask.expand(&pattern, row, name).as_ref() == Some(name))
        .then_some(pattern)
}

fn text_value(text: &str) -> Value {
    Value {
        raw: text.to_owned(),
        date: None,
    }
}

/// `known_hosts` and `known_hosts.old`: one name is the start of all the others.
fn base_and_suffix(names: &[String]) -> Option<SourcePattern> {
    let base = names.iter().min_by_key(|name| name.len())?;
    let extends = |name: &String| {
        name.strip_prefix(base.as_str())
            .is_some_and(|tail| tail.is_empty() || tail.starts_with(is_separator))
    };
    if base.chars().all(is_separator)
        || !names.iter().all(extends)
        || names.iter().all(|name| name == base)
    {
        return None;
    }
    let mut builder = Builder::new(names.len(), [0, 0, 1]);
    builder.literal(base);
    builder.field(
        FieldKind::Text,
        DateFormat::Dash,
        names.iter().map(|name| text_value(&name[base.len()..])),
    );
    builder.finish(names)
}

/// What the atoms at one position have in common.
enum Slot {
    Literal,
    Date(DateFormat),
    /// Per part of the version.
    Version(usize),
    /// A number between a shared prefix and suffix, by their byte lengths.
    Number(usize, usize),
    /// Text after a shared prefix of this many bytes.
    Text(usize),
}

/// The byte length of the start that all `texts` share, stopping where `stop` says.
fn shared_prefix<'a>(
    texts: impl Iterator<Item = &'a str> + Clone,
    stop: impl Fn(char) -> bool,
) -> usize {
    let Some(first) = texts.clone().next() else {
        return 0;
    };
    first
        .char_indices()
        .take_while(|&(at, ch)| {
            !stop(ch)
                && texts
                    .clone()
                    .all(|text| text.get(at..).is_some_and(|tail| tail.starts_with(ch)))
        })
        .last()
        .map_or(0, |(at, ch)| at + ch.len_utf8())
}

/// `N123` and `N124`: a shared prefix and suffix around digits.
fn affixed_number<'a>(texts: impl Iterator<Item = &'a str> + Clone) -> Option<Slot> {
    let digit = |ch: char| ch.is_ascii_digit();
    let prefix = shared_prefix(texts.clone(), digit);
    let first = texts.clone().next()?;
    let shortest = texts.clone().map(str::len).min()?;
    let mut suffix = 0;
    for ch in first.chars().rev() {
        let longer = suffix + ch.len_utf8();
        let shared = !digit(ch)
            && prefix + longer <= shortest
            && texts
                .clone()
                .all(|text| text.ends_with(&first[first.len() - longer..]));
        if !shared {
            break;
        }
        suffix = longer;
    }
    let numbers = texts.clone().all(|text| {
        text.get(prefix..text.len().saturating_sub(suffix))
            .is_some_and(all_digits)
    });
    (prefix + suffix > 0 && numbers).then_some(Slot::Number(prefix, suffix))
}

/// `AA` and `AB`: a shared prefix before letters.
fn prefixed_text<'a>(texts: impl Iterator<Item = &'a str> + Clone) -> Option<usize> {
    let prefix = shared_prefix(texts.clone(), |_| false);
    let letters = texts
        .clone()
        .all(|text| text.get(prefix..).is_some_and(all_letters));
    (prefix > 0 && letters).then_some(prefix)
}

enum Slots {
    Found(Vec<Slot>),
    /// The names differ in shape; anchored segments may still fit.
    Irregular,
    None,
}

fn slots(names: &[Vec<Atom<'_>>]) -> Slots {
    let count = names[0].len();
    if count == 0 || names.iter().any(|atoms| atoms.len() != count) {
        return Slots::Irregular;
    }
    let mut out = Vec::with_capacity(count);
    let (mut varies, mut generic, mut stem) = (false, false, false);
    for at in 0..count {
        let column = names.iter().map(|atoms| atoms[at]);
        let first = names[0][at];
        let texts = column.clone().map(|atom| atom.text);
        let same_text = texts.clone().all(|text| text == first.text);
        if column
            .clone()
            .any(|atom| atom.kind == AtomKind::InvalidDate)
        {
            return Slots::None;
        }
        if column.clone().any(|atom| !atom.kind.same_kind(first.kind)) {
            return Slots::Irregular;
        }
        let slot = match first.kind {
            AtomKind::Separator if !same_text => return Slots::Irregular,
            AtomKind::Separator => Slot::Literal,
            AtomKind::Date(format, _) => {
                if column
                    .clone()
                    .any(|atom| !matches!(atom.kind, AtomKind::Date(other, _) if other == format))
                {
                    return Slots::None;
                }
                varies |= !same_text;
                Slot::Date(format)
            }
            AtomKind::Version if same_text => {
                stem = true;
                Slot::Literal
            }
            AtomKind::Version => {
                let parts = |text: &str| text.split('.').count();
                if texts.clone().any(|text| parts(text) != parts(first.text)) {
                    return Slots::None;
                }
                varies = true;
                Slot::Version(parts(first.text))
            }
            _ if texts.clone().all(|text| compact_date(text).is_some()) => {
                varies |= !same_text;
                Slot::Date(DateFormat::Compact)
            }
            _ if same_text => {
                stem = true;
                Slot::Literal
            }
            _ => {
                varies = true;
                generic = true;
                if texts.clone().all(all_digits) {
                    Slot::Number(0, 0)
                } else if texts.clone().all(all_letters) {
                    Slot::Text(0)
                } else if let Some(slot) = affixed_number(texts.clone()) {
                    stem = true;
                    slot
                } else {
                    return Slots::Irregular;
                }
            }
        };
        out.push(slot);
    }
    if !varies {
        return Slots::None;
    }
    // Without a shared word, the letters must share their start.
    if generic && !stem {
        for (at, slot) in out.iter_mut().enumerate() {
            if let Slot::Text(prefix) = slot
                && let Some(length) = prefixed_text(names.iter().map(|atoms| atoms[at].text))
            {
                *prefix = length;
                stem = true;
            }
        }
        if !stem {
            return Slots::None;
        }
    }
    Slots::Found(out)
}

fn from_slots(
    names: &[String],
    atoms: &[Vec<Atom<'_>>],
    slots: &[Slot],
    extension: &str,
) -> Option<SourcePattern> {
    let mut totals = [0; 3];
    for slot in slots {
        match slot {
            Slot::Literal => {}
            Slot::Date(_) => totals[FieldKind::Date as usize] += 1,
            Slot::Version(parts) => totals[FieldKind::Number as usize] += parts,
            Slot::Number(..) => totals[FieldKind::Number as usize] += 1,
            Slot::Text(_) => totals[FieldKind::Text as usize] += 1,
        }
    }
    let mut builder = Builder::new(names.len(), totals);
    for (at, slot) in slots.iter().enumerate() {
        let column = atoms.iter().map(|atoms| atoms[at]);
        let first = atoms[0][at].text;
        match *slot {
            Slot::Literal => builder.literal(first),
            Slot::Date(format) => builder.field(
                FieldKind::Date,
                format,
                column.map(|atom| Value {
                    raw: atom.text.to_owned(),
                    date: format.parse(atom.text),
                }),
            ),
            Slot::Version(parts) => {
                builder.literal("v");
                for part in 0..parts {
                    if part > 0 {
                        builder.literal(".");
                    }
                    builder.field(
                        FieldKind::Number,
                        DateFormat::Dash,
                        column.clone().map(|atom| {
                            text_value(atom.text[1..].split('.').nth(part).unwrap_or_default())
                        }),
                    );
                }
            }
            Slot::Number(prefix, suffix) => {
                builder.literal(&first[..prefix]);
                builder.field(
                    FieldKind::Number,
                    DateFormat::Dash,
                    column.map(|atom| text_value(&atom.text[prefix..atom.text.len() - suffix])),
                );
                builder.literal(&first[first.len() - suffix..]);
            }
            Slot::Text(prefix) => {
                builder.literal(&first[..prefix]);
                builder.field(
                    FieldKind::Text,
                    DateFormat::Dash,
                    column.map(|atom| text_value(&atom.text[prefix..])),
                );
            }
        }
    }
    builder.literal(extension);
    builder.finish(names)
}

/// A literal or date that every name has at the same distance from an end.
enum Anchor<'a> {
    Literal(&'a str),
    Date(DateFormat),
}

fn anchor<'a>(column: impl Iterator<Item = Atom<'a>> + Clone) -> Option<Anchor<'a>> {
    let first = column.clone().next()?;
    if column.clone().any(|atom| !atom.kind.same_kind(first.kind)) {
        return None;
    }
    if let AtomKind::Date(format, _) = first.kind {
        return column
            .clone()
            .all(|atom| matches!(atom.kind, AtomKind::Date(other, _) if other == format))
            .then_some(Anchor::Date(format));
    }
    if first.kind == AtomKind::Plain && column.clone().all(|atom| compact_date(atom.text).is_some())
    {
        return Some(Anchor::Date(DateFormat::Compact));
    }
    column
        .clone()
        .all(|atom| atom.text == first.text)
        .then_some(Anchor::Literal(first.text))
}

/// The middle of each name cut at the separators all middles share, or whole.
fn segments<'a>(middles: &[&'a [Atom<'a>]]) -> (Vec<Vec<String>>, Vec<&'a str>) {
    let join = |atoms: &[Atom<'_>]| atoms.iter().map(|atom| atom.text).collect::<String>();
    let cuts: Vec<Vec<usize>> = middles
        .iter()
        .map(|atoms| {
            (0..atoms.len())
                .filter(|&at| atoms[at].kind == AtomKind::Separator)
                .collect()
        })
        .collect();
    let most = cuts.iter().map(Vec::len).min().unwrap_or(0);
    let shared: Vec<&str> = (0..most)
        .map(|cut| middles[0][cuts[0][cut]].text)
        .enumerate()
        .take_while(|&(cut, text)| {
            middles
                .iter()
                .zip(&cuts)
                .all(|(atoms, cuts)| atoms[cuts[cut]].text == text)
        })
        .map(|(_, text)| text)
        .collect();
    let split: Option<Vec<Vec<String>>> = middles
        .iter()
        .zip(&cuts)
        .map(|(atoms, cuts)| {
            let mut start = 0;
            (0..=shared.len())
                .map(|part| {
                    let end = if part < shared.len() {
                        cuts[part]
                    } else {
                        atoms.len()
                    };
                    let text = (end > start).then(|| join(&atoms[start..end]));
                    start = end + 1;
                    text
                })
                .collect()
        })
        .collect();
    match split {
        Some(split) => (split, shared),
        None => (
            middles.iter().map(|atoms| vec![join(atoms)]).collect(),
            Vec::new(),
        ),
    }
}

/// Names that share a start or an end around parts of different shapes, such as
/// `sdc-kernel.txt` and `sdc-smart-after-20261102.txt`.
fn anchored(names: &[String], atoms: &[Vec<Atom<'_>>], extension: &str) -> Option<SourcePattern> {
    if atoms
        .iter()
        .any(|atoms| atoms.is_empty() || atoms.iter().any(|a| a.kind == AtomKind::InvalidDate))
    {
        return None;
    }
    let shortest = atoms.iter().map(Vec::len).min()?;
    let lead: Vec<Anchor<'_>> = (0..shortest)
        .map_while(|at| anchor(atoms.iter().map(move |atoms| atoms[at])))
        .collect();
    let mut tail: Vec<Anchor<'_>> = (0..shortest - lead.len())
        .map_while(|back| anchor(atoms.iter().map(move |atoms| atoms[atoms.len() - 1 - back])))
        .collect();
    tail.reverse();
    let meaningful = |anchor: &Anchor<'_>| match anchor {
        Anchor::Date(_) => true,
        Anchor::Literal(text) => !text.chars().all(is_separator),
    };
    if !lead.iter().chain(&tail).any(meaningful) {
        return None;
    }
    let middles: Vec<&[Atom<'_>]> = atoms
        .iter()
        .map(|atoms| {
            atoms
                .get(lead.len()..atoms.len() - tail.len())
                .filter(|middle| !middle.is_empty())
        })
        .collect::<Option<_>>()?;
    let (parts, cuts) = segments(&middles);

    // The kind of each middle part; `None` for one that all names share.
    let kinds: Vec<Option<(FieldKind, DateFormat)>> = (0..=cuts.len())
        .map(|part| {
            let column = parts.iter().map(|row| row[part].as_str());
            if column.clone().all(|text| text == parts[0][part]) {
                return None;
            }
            let date = DateFormat::RECOGNISED.into_iter().find(|format| {
                column.clone().all(|text| match format {
                    DateFormat::Compact => compact_date(text).is_some(),
                    _ => format.parse(text).is_some(),
                })
            });
            Some(match date {
                Some(format) => (FieldKind::Date, format),
                None if column.clone().all(all_digits) => (FieldKind::Number, DateFormat::Dash),
                None => (FieldKind::Text, DateFormat::Dash),
            })
        })
        .collect();
    if kinds.iter().all(Option::is_none) {
        return None;
    }
    let mut totals = [0; 3];
    for (kind, _) in kinds.iter().flatten() {
        totals[*kind as usize] += 1;
    }
    totals[FieldKind::Date as usize] += lead
        .iter()
        .chain(&tail)
        .filter(|anchor| matches!(anchor, Anchor::Date(_)))
        .count();

    let mut builder = Builder::new(names.len(), totals);
    let add_anchor =
        |builder: &mut Builder, anchor: &Anchor<'_>, at: &dyn Fn(&[Atom<'_>]) -> usize| {
            match *anchor {
                Anchor::Literal(text) => builder.literal(text),
                Anchor::Date(format) => builder.field(
                    FieldKind::Date,
                    format,
                    atoms.iter().map(|atoms| {
                        let text = atoms[at(atoms)].text;
                        Value {
                            raw: text.to_owned(),
                            date: format.parse(text),
                        }
                    }),
                ),
            }
        };
    for (at, anchor) in lead.iter().enumerate() {
        add_anchor(&mut builder, anchor, &|_| at);
    }
    for (part, kind) in kinds.iter().enumerate() {
        if part > 0 {
            builder.literal(cuts[part - 1]);
        }
        match kind {
            None => builder.literal(&parts[0][part]),
            Some((kind, format)) => builder.field(
                *kind,
                *format,
                parts.iter().map(|row| Value {
                    raw: row[part].clone(),
                    date: (*kind == FieldKind::Date)
                        .then(|| format.parse(&row[part]))
                        .flatten(),
                }),
            ),
        }
    }
    for (at, anchor) in tail.iter().enumerate() {
        let back = tail.len() - at;
        add_anchor(&mut builder, anchor, &|atoms| atoms.len() - back);
    }
    builder.literal(extension);
    builder.finish(names)
}

impl SourcePattern {
    /// The mask `names` share, when they have a recognisable one.
    #[must_use]
    pub fn detect(names: &[String]) -> Option<Self> {
        if names.len() < 2 || names.iter().any(String::is_empty) {
            return None;
        }
        let split: Vec<(&str, &str)> = names.iter().map(|name| split_extension(name)).collect();
        let extension = split[0].1;
        if split.iter().any(|(_, other)| *other != extension) {
            return base_and_suffix(names);
        }
        let atoms: Vec<Vec<Atom<'_>>> = split.iter().map(|(base, _)| atoms(base)).collect();
        match slots(&atoms) {
            Slots::Found(slots) => from_slots(names, &atoms, &slots, extension),
            Slots::Irregular => {
                anchored(names, &atoms, extension).or_else(|| base_and_suffix(names))
            }
            Slots::None => None,
        }
    }
}
