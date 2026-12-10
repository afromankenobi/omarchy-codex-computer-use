# Omarchy Codex computer use

A Rust MCP server that lets an agent see a Wayland desktop and operate native apps. The default target is a nested Hyprland window with its own cursor and keyboard focus. Apps inside it run as your Unix user and can access your files. To work with windows already open on your main desktop, select `serve --current`.

Only connect MCP clients you trust with desktop input and capture. OCR runs locally, and the client receives the text or screenshots it requests. Both desktop modes run under your Unix account.

## Run with Codex

Clone the project, then build the server and register it once. Run these commands from an Omarchy terminal so the client gets the session runtime directory.

```sh
git clone https://github.com/afromankenobi/omarchy-codex-computer-use.git
cd omarchy-codex-computer-use
cargo build --release --locked
codex mcp add omarchy-codex-computer-use-nested --env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" -- "$PWD/target/release/omarchy-codex-computer-use" serve
```

Start the desktop when you want to use it. Keep the command running while the agent works.

```sh
./target/release/omarchy-codex-computer-use desktop
```

The nested desktop opens a Foot terminal. Launch the app you want to use there. In a new Codex chat, try **“Use the nested Omarchy desktop to take a screenshot and tell me what is open.”** Closing the nested compositor window ends the desktop. Inside it, Super+Return opens another terminal and Super+Shift+Escape exits the compositor, subject to the outer desktop's keybindings.

The release binary requires Hyprland with its control socket and Lua configuration (tested on 0.56.2), `grim`, `wtype`, and GNU `timeout`. Window inspection requires a session D-Bus and the AT-SPI registry. The nested launcher also uses `foot`, `flock`, and `dbus-run-session`. The Rust build requires Cargo, a C linker, pkg-config, libX11, libXtst, libxkbcommon, Leptonica (libleptonica), and libtesseract. On Omarchy you can install missing runtime packages with `omarchy pkg add`.

### Use your current desktop

Run `hyprctl monitors` to find the output name, then register a separate server for that monitor. Replace `eDP-1` with your output.

```sh
codex mcp add omarchy-codex-computer-use --env XDG_RUNTIME_DIR="$XDG_RUNTIME_DIR" --env WAYLAND_DISPLAY="$WAYLAND_DISPLAY" -- "$PWD/target/release/omarchy-codex-computer-use" serve --current --output eDP-1
```

To make the desktop skill available across projects, link the bundled skill once from this project directory.

```sh
mkdir -p "${CODEX_HOME:-$HOME/.codex}/skills"
ln -s "$PWD/skills/omarchy-codex-computer-use" "${CODEX_HOME:-$HOME/.codex}/skills/omarchy-codex-computer-use"
```

Open a new Codex chat and ask **“Use my desktop to list my open windows and tell me which workspaces they’re on.”**

This mode shares your real cursor and keyboard focus. The named output initially selects where to capture and point. A successful `focus_window` switches capture and pointer targeting to that window’s monitor for the rest of the connection or until another focus call. Keyboard input goes to the currently focused app in that session. Click the intended field before typing. Re-register if your login assigns a different Wayland display name. To remove either registration, use `codex mcp remove omarchy-codex-computer-use-nested` or `codex mcp remove omarchy-codex-computer-use`.

## Contribute a window procedure

If you use an application with a stable layout, you can teach Codex how to perform a specific task in it. Add a Markdown file to the skill’s [references folder](skills/omarchy-codex-computer-use/references/). The skill searches the headings in that folder, so adding the file makes the procedure discoverable.

- Name the app, screen, and action in the first heading. Describe how to recognize the starting screen and any layout or version details the steps depend on.
- Give the MCP tool calls in order with the arguments that matter. For coordinates, specify the origin, units, and tested window dimensions. Resolve the current window ID with `list_windows`.
- Describe what Codex should observe after the action and how to proceed if the window differs. For an example with measured columns and a check after scrolling, see [reading the SAP T000 detail grid](skills/omarchy-codex-computer-use/references/sap-t000.md).

## Tool contract

Any image-capable MCP client can start the binary with `serve` over stdio. It uses newline-delimited JSON-RPC and supports the MCP initialize handshake through revision 2025-11-25. Set `XDG_RUNTIME_DIR` in the server environment. Current-desktop mode also uses `WAYLAND_DISPLAY`.

| Tool | Arguments | Effect |
| --- | --- | --- |
| `list_windows` | `{}` | Returns mapped windows on all monitors, instantiated workspaces, and current focus |
| `focus_window` | `window_id` | Switches workspace and verifies that the chosen window gained focus |
| `describe_window` | `window_id`, optional `ocr` (default `false`) | Returns text with window identity, location, focus, and a compact accessibility summary. Explicit `ocr: true` also reads rendered text locally. |
| `inspect_window` | `window_id`, optional `max_nodes` | Reads AT-SPI control names, roles, states, and parent links without changing focus |
| `screenshot` | `{}` | Returns a PNG image plus the output name and dimensions |
| `move` | `x, y` | Moves to a pixel in the screenshot |
| `click_label` | `window_id, label`, optional `expect_text, fallback` | Sends at most one click. Text by default. An explicit image fallback can return a visible crop on failure. |
| `capture_window_region` | `window_id, region` | Returns a PNG of the requested visible part of the already focused window. |
| `read_window_rows` | `window_id, layout`, optional `fallback` | Reads visible single-line rows from one window capture. Each result includes its current label, value and zero-based slot. |
| `verify_window_text` | `window_id, region, expected`, optional `fallback` | Runs local OCR on one field and checks the entire line, including capitalization and punctuation. Returns text on success. |
| `click` | `x, y`, optional `button, count, window_id` | Left, middle, or right click, once or twice |
| `drag` | `x, y, to_x, to_y` | Holds the left button while moving between two pixels |
| `scroll` | `x, y, direction, steps`, optional `window_id` | Sends 1–32 wheel steps. With `window_id`, coordinates are window-relative and no prior screenshot is needed. |
| `type_text` | `text`, optional `window_id` | Types up to 4096 characters using the target window’s keyboard backend |
| `press_key` | `key`, optional `modifiers, window_id` | Sends an XKB keysym, e.g. `{"key":"a","modifiers":["ctrl"]}` |

Use `list_windows` to find an app even on an inactive or special workspace. The inventory includes workspace IDs and names as reported by Hyprland, including monitor-specific numbering. A window ID is its current Hyprland address. Refresh the list after closing or reopening an app. Discovery, focus, and inspection work before the first screenshot.

`inspect_window` matches the compositor PID and the accessible top-level window. It can also match the only window when the process has one mapped window and one accessible top-level. The default limit is 120 nodes, up to 500. Node IDs and parent references apply within one result. `truncated` indicates a limit was reached and `unreadable_branches` counts failed subtree reads. An app must publish a matching window on the session accessibility bus. Use a screenshot if the app omits its tree. The tool reads widget metadata and skips password-field names and children. The nested launcher records its private D-Bus endpoint at startup. Restart an older nested desktop once to enable inspection.

For a text description, call `describe_window` with only the window ID. This mode reads Hyprland and AT-SPI metadata and works even when the app exposes no controls. When the user requests OCR, pass `{"window_id":"0x…","ocr":true}`. The server streams the targeted Wayland window from `grim -T` into Tesseract over a local pipe. The MCP response contains text only. Each recognized line includes window-image pixel bounds in `[left, top, width, height]` order. These positions are relative to the captured window. The response includes up to 80 lines of 512 characters each and flags truncation. OCR labels can include recognition errors and do not establish whether a control is selected or enabled.

Single-field verification also uses ImageMagick 7 (`magick`) to trim the field background and pad the text before recognition.

Local OCR requires a version of `grim` with `-T` support, Hyprland toplevel image capture, `tesseract`, and English trained data (`tesseract-data-eng` on Arch). It can read an inactive workspace when the compositor supplies the window buffer. Capture or recognition failures appear in the `ocr` section alongside the metadata. The tool keeps the current workspace and focus throughout both modes.

For a fixed-height grid, `read_window_rows` captures a single toplevel image and reads the label and value strips locally. Supply the top of the first complete data row, row height, number of visible slots, and the horizontal interiors of the columns in **window-image pixels**. Exclude column headers. Recalibrate after resizing, zooming, or horizontal scrolling. After a vertical scroll, call the tool again to read the newly visible labels. See [how to measure a grid using SAP GUI’s T000 Detailed Display](skills/omarchy-codex-computer-use/references/sap-t000.md).

The optional `check` column must contain a second rendering expected to match the displayed values exactly. An unconverted column is suitable when its formatting matches. The tool compares by physical row, preserves empty values, and skips empty slots. OCR text is an observation and can contain recognition errors. A row-level disagreement or unreadable cell returns a tool error. The default response is text. An explicit `"fallback":"image"` includes a crop of the failed row from that same capture. The operation leaves focus and scroll position alone.

To click recognized text, pass the window ID and an exact label such as `"Help"` to `click_label`. The tool focuses the window, finds the label in fresh local OCR, and confirms it in a small visible region at the projected click position. Matching ignores case, checks whole consecutive words on a single line, and requires a unique match across the window. On failure the window can remain focused. On success it reports the click position. A subsequent observation can verify the app’s response.

To verify a menu, use `{"window_id":"0x…","label":"Help","expect_text":"About Deskflow","fallback":"image"}`. After one click, the server polls local OCR near the label with a four-second observation budget. It matches the expected words consecutively on one OCR line, ignoring case and punctuation. Verification establishes that the text is visible after dispatch. Apps that update outside the observed region can time out.

| Status | Meaning |
| --- | --- |
| `verified` | Expected text was observed. The response includes the matching OCR line. |
| `click_sent` | Click dispatch succeeded and the request omitted verification. |
| `no_click` | The server stopped before sending a button event. |
| `dispatch_uncertain` | A failure during button dispatch left its outcome uncertain. |
| `click_sent_unverified` | The server sent the click and could not verify the requested text. |

The last three statuses return an MCP tool error. An image appears only on failure with `"fallback":"image"`. The server captures up to 400 × 144 logical pixels of the visible desktop around the located label, or the window’s upper-left corner for a missing label. This includes overlapping menus. It checks focus and geometry before and after capture and skips the image if the target changes. Polling performs observations only.

For a separate image request, call `capture_window_region` with e.g. `{"window_id":"0x…","region":{"x":0,"y":0,"width":320,"height":100}}`. Coordinates start at the window’s top-left corner in logical pixels. Sizes up to 1024 × 768 are clipped to the window and monitor. The tool returns the actual window-relative rectangle and a scale-1 PNG.

Supply `window_id` to `click`, `scroll`, `type_text`, or `press_key` to focus a window and send input without a screenshot. Targeted click and scroll coordinates are window-relative logical pixels. Targeted keyboard calls return the backend and window ID. For commands, call `verify_window_text` on the field interior with the literal expected value before sending Return. Set `fallback: "image"` to receive that crop if verification fails. The verifier only observes.

For untargeted input, take a screenshot first and again after switching focus. Coordinates use its top-left origin. Input calls acknowledge dispatch. Take a fresh screenshot to observe the result, especially after opening a window, moving focus, or resizing the output. A tool failure returns an MCP result with `isError: true`.

Rust sends mouse events directly through the Wayland virtual pointer protocol. The server binds the pointer to the captured output. It captures through `grim`. Native Wayland keyboard input goes through `wtype` on the same socket, with literal text piped over stdin. For a window marked `xwayland` by Hyprland, the server locates the compositor’s XWayland process and sends XTEST events using its active keyboard layout. It checks that the entire string can be typed before dispatch and returns an error for unmapped characters. The nested compositor runs under a separate D-Bus session with runtime files under `$XDG_RUNTIME_DIR/ocu`.

## Verify

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo build --release --locked
/usr/bin/python3 tests/gui_smoke.py target/release/omarchy-codex-computer-use
```

The last command needs a running Omarchy session, GTK 4, and Python GObject bindings. It opens a temporary nested desktop, sends MCP calls through stdio, and verifies discovery, focus, accessibility inspection, screenshots, and input events against a fullscreen GTK window.

The separate-desktop workflow takes inspiration from [enricofranke/omarchy-computer-use](https://github.com/enricofranke/omarchy-computer-use).

## License

[MIT](LICENSE)
