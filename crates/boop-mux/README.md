# boop-mux

The terminal multiplexer seam `boop` drives: one `Multiplexer` trait over tmux
and herdr. `Backends` picks one by how a target is spelled: `herdr:w1:p2`, or
`herdr@work:w1:p2` for a named herdr session, goes to herdr; everything else is
tmux. Listings hold both. New lanes run in tmux; `new_window` on a herdr
workspace runs a command in a new herdr tab.

## License

Dual licensed under MIT or Apache-2.0, at your option.
