//! Calendar dates as they appear in file names.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Date {
    pub year: u16,
    month: u8,
    day: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DateFormat {
    Dash,
    Dot,
    Underscore,
    DayFirst,
    Compact,
    /// Only written, never recognised in a name.
    DayFirstDot,
}

impl DateFormat {
    /// The layouts a date is recognised in.
    pub const RECOGNISED: [Self; 5] = [
        Self::Dash,
        Self::Dot,
        Self::Underscore,
        Self::DayFirst,
        Self::Compact,
    ];

    pub const fn layout(self) -> &'static str {
        match self {
            Self::Dash => "YYYY-MM-DD",
            Self::Dot => "YYYY.MM.DD",
            Self::Underscore => "YYYY_MM_DD",
            Self::DayFirst => "DD-MM-YYYY",
            Self::Compact => "YYYYMMDD",
            Self::DayFirstDot => "DD.MM.YYYY",
        }
    }

    pub fn from_layout(layout: &str) -> Option<Self> {
        Self::RECOGNISED
            .into_iter()
            .chain([Self::DayFirstDot])
            .find(|format| format.layout() == layout)
    }

    pub fn parse(self, text: &str) -> Option<Date> {
        let layout = self.layout().as_bytes();
        if text.len() != layout.len() {
            return None;
        }
        let (mut year, mut month, mut day) = (0_u16, 0_u16, 0_u16);
        for (&expected, &byte) in layout.iter().zip(text.as_bytes()) {
            let slot = match expected {
                b'Y' => &mut year,
                b'M' => &mut month,
                b'D' => &mut day,
                _ if byte == expected => continue,
                _ => return None,
            };
            if !byte.is_ascii_digit() {
                return None;
            }
            *slot = *slot * 10 + u16::from(byte - b'0');
        }
        let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
        let days = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        (year > 0 && day > 0 && day <= days).then(|| Date {
            year,
            month: u8::try_from(month).unwrap_or(1),
            day: u8::try_from(day).unwrap_or(1),
        })
    }

    pub fn format(self, date: Date) -> String {
        self.layout()
            .replace("YYYY", &format!("{:04}", date.year))
            .replace("MM", &format!("{:02}", date.month))
            .replace("DD", &format!("{:02}", date.day))
    }
}
