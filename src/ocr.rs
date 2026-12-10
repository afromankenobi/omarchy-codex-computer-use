use crate::{session::timed_helper, windows::Window};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{path::Path, process::Stdio, time::Duration};

const LINE_LIMIT: usize = 80;
const CHAR_LIMIT: usize = 512;

#[derive(Serialize)]
pub(crate) struct Line {
    pub text: String,
    // Coordinates in the captured window image, in pixels.
    pub bounds: [u32; 4],
}

pub fn recognize(window: &Window, socket: &Path) -> Result<Value> {
    parse_tsv(&window_tsv(window, socket)?)
}

pub fn window_tsv(window: &Window, socket: &Path) -> Result<String> {
    let handle = stable_handle(window)?;
    read_tsv(socket, &["-T", handle], "11", Duration::from_secs(10))
}

pub(crate) fn stable_handle(window: &Window) -> Result<&str> {
    let handle = window
        .stable_id
        .as_deref()
        .context("Hyprland did not provide a stable toplevel ID")?;
    ensure!(
        !handle.is_empty() && handle.bytes().all(|c| c.is_ascii_hexdigit()),
        "Invalid toplevel ID"
    );
    Ok(handle)
}

pub fn visible_line(socket: &Path, geometry: &str) -> Result<String> {
    read_tsv(
        socket,
        &["-g", geometry, "-s", "2"],
        "7",
        Duration::from_secs(10),
    )
}

pub fn read_field(socket: &Path, geometry: &str, budget: Duration) -> Result<String> {
    let tsv = read_ocr(socket, &["-g", geometry, "-s", "1"], "7", budget, true)?;
    let report = parse_tsv(&tsv)?;
    ensure!(report["truncated"] == false, "OCR result was truncated");
    let lines = report["lines"].as_array().context("Missing OCR lines")?;
    Ok(lines
        .iter()
        .filter_map(|l| l["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n"))
}

pub fn observe_text(
    socket: &Path,
    geometry: &str,
    expected: &str,
    budget: Duration,
) -> Result<Option<String>> {
    let tsv = read_tsv(socket, &["-g", geometry, "-s", "2"], "11", budget)?;
    let report = parse_tsv(&tsv)?;
    let lines = report["lines"].as_array().context("Missing OCR lines")?;
    Ok(lines
        .iter()
        .filter_map(|row| row["text"].as_str())
        .find(|s| contains_phrase(s, expected))
        .map(str::to_owned))
}

fn contains_phrase(line: &str, expected: &str) -> bool {
    let tokens = |s: &str| {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>()
    };
    let wanted = tokens(expected);
    !wanted.is_empty() && tokens(line).windows(wanted.len()).any(|w| w == wanted)
}

fn read_tsv(socket: &Path, grab: &[&str], segmentation: &str, budget: Duration) -> Result<String> {
    read_ocr(socket, grab, segmentation, budget, false)
}

fn read_ocr(
    socket: &Path,
    grab: &[&str],
    segmentation: &str,
    budget: Duration,
    field: bool,
) -> Result<String> {
    let mut capture = timed_helper("grim", socket, budget)
        .args(grab)
        .arg("-")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Starting grim window capture")?;
    let mut normalize = None;
    let recognition = (|| -> Result<_> {
        let mut pixels = capture.stdout.take().context("Missing capture pipe")?;
        if field {
            // Give the single-line recognizer consistent margins without cropping glyphs.
            normalize = Some(
                timed_helper("magick", socket, budget)
                    .args([
                        "-",
                        "-set",
                        "option:field_bg",
                        "%[pixel:p{0,0}]",
                        "-fuzz",
                        "3%",
                        "-trim",
                        "+repage",
                        "-bordercolor",
                        "%[field_bg]",
                        "-border",
                        "10",
                        "png:-",
                    ])
                    .stdin(Stdio::from(pixels))
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .context("Starting ImageMagick for field OCR")?,
            );
            pixels = normalize
                .as_mut()
                .and_then(|child| child.stdout.take())
                .context("Missing normalized pixels")?;
        }
        timed_helper("tesseract", socket, budget)
            .args(["stdin", "stdout", "-l", "eng", "--psm", segmentation, "tsv"])
            .stdin(Stdio::from(pixels))
            .output()
            .context("Starting local Tesseract")
    })();
    // Drop the pipe readers and reap every started upstream process even if a
    // later stage could not start. Dropping std::process::Child alone doesn't wait.
    let capture = capture.wait_with_output();
    let normalized = normalize
        .map(std::process::Child::wait_with_output)
        .transpose()?;
    let ocr = recognition?;
    if let Some(result) = normalized {
        ensure!(
            result.status.success(),
            "Field preprocessing failed: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
    }
    let capture = capture?;
    ensure!(
        capture.status.success(),
        "grim window capture failed ({}): {}",
        capture.status,
        String::from_utf8_lossy(&capture.stderr).trim()
    );
    ensure!(
        ocr.status.success(),
        "Tesseract failed ({}): {}",
        ocr.status,
        String::from_utf8_lossy(&ocr.stderr).trim()
    );
    Ok(String::from_utf8(ocr.stdout)?)
}

#[derive(Debug, PartialEq)]
pub struct LabelBox {
    pub page: [u32; 2],
    pub bounds: [u32; 4],
}

fn rect(cols: &[&str]) -> Result<[u32; 4]> {
    Ok([
        cols[6].parse()?,
        cols[7].parse()?,
        cols[8].parse()?,
        cols[9].parse()?,
    ])
}

// Match complete consecutive words on one OCR line, including lines past the description limit.
pub fn locate(tsv: &str, label: &str) -> Result<LabelBox> {
    let wanted: Vec<_> = label.split_whitespace().map(str::to_lowercase).collect();
    ensure!(
        !wanted.is_empty() && label.len() <= 512,
        "Expected a nonempty label of at most 512 bytes"
    );
    let mut page = [0, 0];
    let mut words = std::collections::VecDeque::new();
    let mut found = None;
    for row in tsv.lines().skip(1) {
        let cols: Vec<_> = row.splitn(12, '\t').collect();
        ensure!(cols.len() == 12, "Malformed Tesseract TSV row");
        match cols[0] {
            "1" => {
                let [_, _, w, h] = rect(&cols)?;
                page = [w, h];
            }
            "4" => words.clear(),
            "5" => {
                let word = cols[11].trim();
                if word.is_empty() {
                    continue;
                }
                words.push_back((word.to_lowercase(), rect(&cols)?));
                if words.len() > wanted.len() {
                    words.pop_front();
                }
                if !words.iter().map(|(text, _)| text).eq(wanted.iter()) {
                    continue;
                }
                ensure!(
                    found.is_none(),
                    "Multiple OCR matches for {label:?}; use a more specific label"
                );
                let mut left = u32::MAX;
                let mut top = u32::MAX;
                let mut right = 0;
                let mut bottom = 0;
                for (_, [x, y, w, h]) in &words {
                    left = left.min(*x);
                    top = top.min(*y);
                    right = right.max(x.checked_add(*w).context("Invalid OCR box")?);
                    bottom = bottom.max(y.checked_add(*h).context("Invalid OCR box")?);
                }
                ensure!(
                    left < right && top < bottom && right <= page[0] && bottom <= page[1],
                    "OCR match outside the page"
                );
                found = Some(LabelBox {
                    page,
                    bounds: [left, top, right - left, bottom - top],
                });
            }
            _ => (),
        }
    }
    found.with_context(|| format!("No exact OCR match for {label:?}"))
}

fn parse_tsv(tsv: &str) -> Result<Value> {
    let mut rows = tsv.lines();
    ensure!(
        rows.next()
            .is_some_and(|s| s.starts_with("level\tpage_num\t")),
        "Unexpected Tesseract TSV header"
    );
    let (lines, truncated) = parse_lines(rows)?;
    Ok(
        json!({"status":"ok","engine":"tesseract","language":"eng","bounds_format":"window image pixels [left,top,width,height]","lines":lines,"truncated":truncated}),
    )
}

pub(crate) fn parse_lines<'a>(rows: impl Iterator<Item = &'a str>) -> Result<(Vec<Line>, bool)> {
    let mut lines: Vec<Line> = Vec::new();
    let mut bounds = None;
    let mut chars = 0;
    let mut truncated = false;
    for row in rows {
        let cols: Vec<_> = row.splitn(12, '\t').collect();
        ensure!(cols.len() == 12, "Malformed Tesseract TSV row");
        match cols[0] {
            "4" => {
                bounds = Some(rect(&cols)?);
                chars = 0;
            }
            "5" if !cols[11].trim().is_empty() => {
                if let Some(rect) = bounds.take() {
                    if lines.len() == LINE_LIMIT {
                        truncated = true;
                        break;
                    }
                    lines.push(Line {
                        text: String::new(),
                        bounds: rect,
                    });
                }
                let line = lines.last_mut().context("OCR word outside a line")?;
                if chars >= CHAR_LIMIT {
                    truncated = true;
                    continue;
                }
                if chars > 0 {
                    line.text.push(' ');
                    chars += 1;
                }
                for c in cols[11].trim().chars() {
                    if chars == CHAR_LIMIT {
                        truncated = true;
                        break;
                    }
                    line.text.push(c);
                    chars += 1;
                }
            }
            _ => (),
        }
    }
    Ok((lines, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn expected_text_matches_whole_words_in_order() {
        assert!(contains_phrase("@ About Deskflow...", "about Deskflow"));
        assert!(!contains_phrase("About Deskflowing", "About Deskflow"));
        assert!(!contains_phrase("Deskflow About", "About Deskflow"));
        assert!(!contains_phrase("Deskflow", "."));
    }

    #[test]
    fn label_uses_word_boxes_and_rejects_ambiguity() {
        let page = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n1\t1\t0\t0\t0\t0\t0\t0\t200\t100\t-1\t\n";
        let line = "4\t1\t1\t1\t1\t0\t0\t0\t170\t20\t-1\t\n";
        let view = "5\t1\t1\t1\t1\t1\t20\t2\t40\t15\t97\tView\n";
        let help = "5\t1\t1\t1\t1\t2\t110\t2\t40\t15\t99\tHelp\n";
        let tsv = [page, line, view, help].concat();
        assert_eq!(locate(&tsv, "help").unwrap().bounds, [110, 2, 40, 15]);
        assert_eq!(locate(&tsv, "View Help").unwrap().bounds, [20, 2, 130, 15]);
        assert!(locate(&tsv, "Hel").is_err());
        assert!(locate(&[tsv.as_str(), line, help].concat(), "Help").is_err());
        assert!(locate(&[page, line, view, line, help].concat(), "View Help").is_err());
    }

    #[test]
    fn reads_lines_and_preserves_pixel_bounds() {
        let data = "level\tpage_num\tblock_num\tpar_num\tline_num\tword_num\tleft\ttop\twidth\theight\tconf\ttext\n4\t1\t1\t1\t1\t0\t12\t8\t90\t14\t-1\t\n5\t1\t1\t1\t1\t1\t12\t8\t40\t14\t91\tFind\n5\t1\t1\t1\t1\t2\t56\t8\t46\t14\t95\tnext\n";
        let out = parse_tsv(data).unwrap();
        assert_eq!(
            out["lines"],
            json!([{"text":"Find next","bounds":[12,8,90,14]}])
        );
        assert_eq!(out["truncated"], false);
        assert!(parse_tsv("unexpected data").is_err());
    }
}
