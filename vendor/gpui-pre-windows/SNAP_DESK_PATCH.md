# gpui-pre-windows 0.3.12 (patched)

Copied from crates.io `gpui-pre-windows` 0.3.12 (Apache-2.0, see LICENSE-APACHE) and wired in through
`[patch.crates-io]` in the workspace `Cargo.toml`. The changes are in `src/window.rs`:

- `WindowBorderOffset` records the real left/top distance from the window corner to the client area
  (`ClientToScreen`), and `calculate_window_rect` / `calculate_client_rect` use it instead of splitting
  the frame in half.
- `WindowsWindow::new` creates the window at its target bounds (`initial_device_bounds`) instead of
  `CW_USEDEFAULT`, so it has the target display's DPI before the frame is measured and it is placed.

Without the first change, windows without an OS title bar (capture overlay, pins, recording frames) are placed half a
frame too high: `handle_calc_client_size` keeps their client top at the window top, but the placement
assumed half of the frame sat above it (4 px at 100% scale). Upstream 0.3.14 still has the half split.

Without the second change, a window opened on a display whose scale differs from the one Windows picked
is moved across displays, and the size suggested by `WM_DPICHANGED` scales its physical size a second
time: capture overlays end up too large or too small (issues #206 and #218). Upstream fixed this in
zed-industries/gpui#350, which is not in `gpui-pre-windows` 0.3.16 or `gpui_platform_windows` 0.3.0.

Drop this directory and the patch entry once a release has both fixes.
