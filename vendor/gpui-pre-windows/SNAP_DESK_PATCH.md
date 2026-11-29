# gpui-pre-windows 0.3.12 (patched)

Copied from crates.io `gpui-pre-windows` 0.3.12 (Apache-2.0, see LICENSE-APACHE) and wired in through
`[patch.crates-io]` in the workspace `Cargo.toml`. The only change is in `src/window.rs`:

- `WindowBorderOffset` records the real left/top distance from the window corner to the client area
  (`ClientToScreen`), and `calculate_window_rect` / `calculate_client_rect` use it instead of splitting
  the frame in half.

Without it, windows without an OS title bar (capture overlay, pins, recording frames) are placed half a
frame too high: `handle_calc_client_size` keeps their client top at the window top, but the placement
assumed half of the frame sat above it (4 px at 100% scale). Upstream 0.3.14 still has the half split.

Drop this directory and the patch entry once upstream fixes it.
