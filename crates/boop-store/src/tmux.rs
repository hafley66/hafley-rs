//! Layer 1 seam: the `Multiplexer` trait and its backends live in
//! the `boop-mux` crate. This module is a thin re-export plus the one shared
//! `&dyn Multiplexer` instance the CLI binds to.
pub use boop_mux::{
    herdr_panes, kill_test_server, parse_event, rows_from_capture, target_on, ControlClient,
    ControlEvent, Herdr, HerdrPane, HerdrTarget, History, LiveSessions, Multiplexer, Notification,
    Screen, TerminalRow, TerminalSize, TerminalSnapshot, TerminalTarget, Tmux, Viewport,
};

/// The one shared multiplexer instance. Stateless (the socket is a per-call
/// argument), so one `&dyn Multiplexer` serves every call site.
pub fn mux() -> &'static dyn Multiplexer {
    static MUX: boop_mux::Backends = boop_mux::Backends;
    &MUX
}
