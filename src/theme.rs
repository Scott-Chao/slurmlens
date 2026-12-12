//! Shared terminal palette for panel borders, selection, job states and warnings.

use ratatui::style::Color::{self, Rgb};

pub const BACKGROUND: Color = Rgb(26, 27, 38);
pub const TEXT: Color = Rgb(211, 220, 247);
pub const MUTED: Color = Rgb(152, 166, 198);
pub const EDGE: Color = Rgb(101, 118, 151);
pub const BLUE: Color = Rgb(122, 162, 247);
pub const SELECTED: Color = Rgb(40, 57, 91);
pub const GREEN: Color = Rgb(121, 220, 172);
pub const AMBER: Color = Rgb(235, 188, 110);
pub const RED: Color = Rgb(255, 131, 142);
