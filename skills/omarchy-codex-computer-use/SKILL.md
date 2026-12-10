---
name: omarchy-codex-computer-use
description: Use the user's actual Omarchy desktop when they say “use my desktop” or ask to find, read, or operate an open native app across monitors or workspaces.
---

# Use my Omarchy desktop

Use the Codex MCP server named `omarchy-codex-computer-use`. Discover its tools by server and tool name if they are deferred. This registration targets the current Hyprland session and shares the user's focus, pointer and keyboard.

- Start with `list_windows` to resolve the current window ID, workspace and monitor. Use the title, app and requested workspace to distinguish candidates. A reopened window or a new dialog can have a different ID.
- Once you know the app and requested operation, check the Markdown headings in this skill’s [references folder](references/) for the app, screen, and task. Read the matching procedure before choosing tool calls. Confirm its distinguishing features in the current window, including layout and scale if the procedure uses coordinates. Follow the steps relevant to the request and verify the documented result. If no procedure fits, use the general workflow below.
- For a read, start with `describe_window` or `inspect_window`. These can inspect an inactive workspace in place. If visible text is needed and accessibility omits it, use local OCR with `describe_window` and `ocr: true`, respecting any user restriction on OCR. Keep observations text-only by default. Use a screenshot when requested, or a targeted failure crop when appropriate.
- For a fixed-height grid, pass the complete rows and column interiors in window-image pixels to `read_window_rows`. Measure them from the current capture if the layout is unknown or has changed.
- For input, target the fresh window ID. Prefer `click_label` for a unique visible label. Use `verify_window_text` when an exact field value matters before submission. Targeted pointer input uses window-relative **logical** pixels. Local OCR reports **image** pixels, which can differ on scaled monitors.
- Check the result of an action. For a new dialog, discover it again and inspect the new window. If a click was sent and the outcome is uncertain, observe before issuing further input.
