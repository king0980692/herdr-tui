//! Project → Supervisor Run → Worker over hc's live terminals.
//!
//! The only input is hc terminal records (`hc ls` rows merged with `hc get`),
//! the same address-plus-facts shape as herdr's `hc::state::Terminal`. No
//! Supervisor state files or run folders are read.
//!
//! - [`classify`] is pure: terminals in, [`Model`] out.
//! - [`ViewState`] is client presentation state (folds, scroll, pointer).
//! - [`render`] only draws and returns [`Hits`]; [`on_mouse`] turns pointer
//!   events into fold/scroll changes and neutral [`Action`]s that the host
//!   maps to its own features (herdr-tui: focus the pane running a terminal).

mod model;
mod view;

pub use model::{
    classify, Entry, Execution, MachineGroup, Model, Project, Run, Status, Terminal, TerminalRef,
    Worker,
};
pub use view::{
    on_mouse, render, rows, Action, Hits, MouseOutcome, Palette, Role, Row, RowTarget, ViewState,
};
