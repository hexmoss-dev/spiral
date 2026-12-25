//! Enumerated preferences and view options shared across Spiral.

use crate::tr;
use meridian_toolkit::settings::Choices;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum ViewMode {
    #[default]
    Grid,
    List,
    Columns,
}

impl ViewMode {
    pub fn nick(self) -> &'static str {
        match self {
            Self::Grid => "grid",
            Self::List => "list",
            Self::Columns => "columns",
        }
    }

    pub fn from_nick(nick: &str) -> Option<Self> {
        match nick {
            "grid" => Some(Self::Grid),
            "list" => Some(Self::List),
            "columns" => Some(Self::Columns),
            _ => None,
        }
    }

    /// The next view when cycling with the toolbar view button.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Grid => Self::List,
            Self::List if crate::prefs::column_view() => Self::Columns,
            _ => Self::Grid,
        }
    }

    pub fn icon(self) -> &'static str {
        match self {
            Self::Grid => "view-grid-symbolic",
            Self::List => "view-list-symbolic",
            Self::Columns => "view-columns-symbolic",
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Grid => tr!("grid-view"),
            Self::List => tr!("list-view"),
            Self::Columns => tr!("column-view"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum SortKey {
    #[default]
    Name,
    Size,
    Type,
    Modified,
    /// When an item was put in the trash; only the trash has it to sort by.
    Trashed,
}

impl SortKey {
    pub fn nick(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Size => "size",
            Self::Type => "type",
            Self::Modified => "modified",
            Self::Trashed => "trashed",
        }
    }

    pub fn from_nick(nick: &str) -> Option<Self> {
        match nick {
            "name" => Some(Self::Name),
            "size" => Some(Self::Size),
            "type" => Some(Self::Type),
            "modified" => Some(Self::Modified),
            "trashed" => Some(Self::Trashed),
            _ => None,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Name => tr!("name"),
            Self::Size => tr!("size"),
            Self::Type => tr!("type"),
            Self::Modified => tr!("modified"),
            Self::Trashed => tr!("trashed"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum SizeUnits {
    #[default]
    Decimal,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum ClickPolicy {
    #[default]
    Double,
    Single,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum DateFormat {
    #[default]
    Relative,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum Scope {
    #[default]
    Local,
    Always,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum Arrangement {
    #[default]
    Grid,
    Auto,
    Free,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum StartLocation {
    #[default]
    Home,
    Computer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Choices)]
#[serde(rename_all = "kebab-case")]
pub enum Alignment {
    Left,
    #[default]
    Right,
}
