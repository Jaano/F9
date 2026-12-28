use f9_contracts::{InputEvent, KeyCode};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ListNavigation {
    First,
    Last,
    PageUp,
    PageDown,
}

impl ListNavigation {
    pub(crate) fn from_event(event: &InputEvent) -> Option<Self> {
        let InputEvent::Key { code, modifiers } = *event else {
            return None;
        };
        if modifiers.any_control() || modifiers.any_option() || modifiers.command {
            return None;
        }
        Self::from_key(code)
    }

    pub(crate) fn from_key(code: KeyCode) -> Option<Self> {
        match code {
            KeyCode::Home => Some(Self::First),
            KeyCode::End => Some(Self::Last),
            KeyCode::PageUp => Some(Self::PageUp),
            KeyCode::PageDown => Some(Self::PageDown),
            _ => None,
        }
    }

    pub(crate) fn is_boundary(self) -> bool {
        matches!(self, Self::First | Self::Last)
    }

    pub(crate) fn is_backward(self) -> bool {
        matches!(self, Self::First | Self::PageUp)
    }

    pub(crate) fn target(self, selected: usize, count: usize, visible_rows: usize) -> usize {
        let visible_rows = visible_rows.max(1);
        let last = count.saturating_sub(1);
        match self {
            Self::First => 0,
            Self::Last => last,
            Self::PageUp => selected.saturating_sub(visible_rows).min(last),
            Self::PageDown => selected.saturating_add(visible_rows).min(last),
        }
    }
}
