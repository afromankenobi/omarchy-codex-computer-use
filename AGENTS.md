# Repository Guidelines

## Project structure

This Rust 2024 crate builds a local MCP server for Omarchy. `src/main.rs` handles the CLI and JSON-RPC over stdio. Start in `src/computer.rs` when changing an MCP tool’s schema or dispatch. Desktop targeting lives in `src/session.rs`, window discovery in `src/windows.rs`, and text recognition in `src/ocr.rs`.

The tool contract is documented in `README.md`. The desktop workflow lives in `skills/omarchy-codex-computer-use/SKILL.md`. App-specific procedures live in its `references/` folder. Update the relevant examples when tool arguments, coordinate units, or responses change.

## Build and run locally

- `cargo build --release --locked` builds the release binary using the committed lockfile. See `README.md` for native build dependencies.
- `./target/release/omarchy-codex-computer-use desktop` opens a nested Hyprland desktop. Leave it running while testing.
- `./target/release/omarchy-codex-computer-use serve` starts the stdio server for that desktop. Use the README’s Codex registration command to connect a client. Reserve server stdout for JSON-RPC and send diagnostics to stderr.

## Coding style

Use four-space indentation, `snake_case` for modules, functions, and MCP tool names, and `UpperCamelCase` for Rust types. Run `cargo fmt --check` to verify formatting and `cargo clippy --locked --all-targets -- -D warnings` to catch lint failures.

## Testing

Run `cargo test --locked` for the Rust unit suite. Place unit tests beside the implementation in a `#[cfg(test)]` module and name them for observable behavior, as in `expected_text_matches_whole_words_in_order`.

For changes to desktop interaction, rebuild the release binary and run `/usr/bin/python3 tests/gui_smoke.py target/release/omarchy-codex-computer-use` from an active Omarchy session with GTK 4 and Python GObject bindings. The script launches a disposable nested desktop and checks window discovery, focus, accessibility, screenshots, and input against a GTK window.

## Commits and pull requests

Use a short imperative subject that names the affected behavior. In a pull request, describe the user-visible change, link any related issue, and list the checks you ran. For desktop input changes, identify the session mode and input backend you exercised.
