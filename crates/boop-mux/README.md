# boop-mux

The terminal multiplexer seam `boop` drives: one `Multiplexer` trait over tmux
and herdr. `Backends` picks one by how a target is spelled: `herdr:w1:p2`, or
`herdr@work:w1:p2` for a named herdr session, goes to herdr; everything else is
tmux. Listings hold both. `herdr:=name` is the pane boop created under that
name; `target_on` spells a name for a chosen multiplexer.

## License

Dual licensed under MIT or Apache-2.0, at your option.
