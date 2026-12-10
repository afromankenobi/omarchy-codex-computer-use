# Reading a fixed-height grid in SAP GUI’s T000 Detailed Display

The T000 single-record dialog in SAP GUI for Java shows one field per row. In a tested 1656 × 1028 window capture, the first complete data row began 70 pixels below the top of the window. Consecutive rows began 54 pixels apart, and 15 complete rows were visible. Those measurements give `top`, `row_height`, and `row_count`.

Find the dialog’s current `window_id` with `list_windows`. Confirm that the field labels, values, and row spacing line up with the measured strips. For example, the label strip starts 12 pixels from the left edge of the captured window and spans 365 pixels. When the geometry matches, pass the window ID and the following `layout` to `read_window_rows`. Include `check` only if the visible unconverted values use the same formatting as the displayed values.

```json
{
  "top": 70,
  "row_height": 54,
  "row_count": 15,
  "labels": { "x": 12, "width": 365 },
  "values": { "x": 395, "width": 405 },
  "check": { "x": 819, "width": 405 }
}
```

For another grid, or after a change in font, zoom, or column widths, repeat the measurements on the current capture. Start below the headers, count only complete rows, and keep each strip inside its column borders. OCR line bounds from `describe_window` with `ocr: true` can help locate labels and estimate row spacing.

T000 also displays an unconverted value. Include that column as `check` only when its text should match the displayed value exactly across the rows being read. Omit `check` for grids with only a label and a value, or when formatting differences are expected.

The reader returns each visible label, value and physical slot, including labeled rows with blank values. After a requested vertical scroll, read again with fresh labels. To verify continuity, compare overlapping label/value pairs and check newly visible rows against the comparison column when applicable. Return text by default. If the user allows a crop on verification failure, pass `"fallback": "image"` on the original read.
