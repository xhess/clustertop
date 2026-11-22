//! Terminal UI widgets, theming engine, and state for `clustertop`.

pub mod app;
pub mod theme;
pub mod view;

pub use app::{run_tui, TuiState, DEFAULT_HISTORY_CAP};
pub use theme::{Theme, ThemeColor};
pub use view::render;
