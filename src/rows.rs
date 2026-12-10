use crate::{
    label::Fallback,
    ocr,
    row_image::{Engine, Image},
    session::{Target, helper},
    windows::{self, Hypr},
};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Column {
    x: i32,
    width: i32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    top: i32,
    row_height: i32,
    row_count: usize,
    labels: Column,
    values: Column,
    check: Option<Column>,
}

impl Layout {
    fn height(&self) -> i32 {
        self.row_height * self.row_count as i32
    }
    fn validate(&self, size: [i32; 2]) -> Result<()> {
        ensure!(
            (1..=64).contains(&self.row_count) && (8..=256).contains(&self.row_height),
            "Invalid row count or height"
        );
        ensure!(
            self.top >= 0 && self.top <= size[1] - self.height(),
            "Rows outside window image"
        );
        let mut cols = vec![self.labels, self.values];
        cols.extend(self.check);
        cols.sort_by_key(|c| c.x);
        for c in &cols {
            ensure!(
                (4..=2048).contains(&c.width) && c.x >= 0 && c.x <= size[0] - c.width,
                "Invalid column bounds"
            );
            ensure!(
                i64::from(c.width) * i64::from(self.height()) <= 4_194_304,
                "Column image too large"
            );
        }
        ensure!(
            cols.windows(2).all(|a| a[0].x + a[0].width <= a[1].x),
            "Column interiors overlap"
        );
        Ok(())
    }
}

// Never zip the OCR lines: Tesseract routinely leaves out blank cells.
// Bind each line to a physical slot and re-read individually on ambiguity.
fn slots(lines: Vec<ocr::Line>, layout: &Layout) -> Result<Vec<Vec<String>>> {
    let mut slots = vec![Vec::new(); layout.row_count];
    for line in lines {
        let [_, y, _, h] = line.bounds;
        // Both axes of each strip were enlarged by exactly 1.5.
        let middle = (2. * y as f64 + h as f64) / 3.;
        let index = (middle / f64::from(layout.row_height)).floor() as usize;
        let slot = slots
            .get_mut(index)
            .context("OCR line outside supplied rows")?;
        let within = middle - index as f64 * f64::from(layout.row_height);
        if within < f64::from(layout.row_height) * 0.16
            || within > f64::from(layout.row_height) * 0.84
            || h as f64 > 1.5 * f64::from(layout.row_height)
        {
            // Two entries trigger the per-cell read below.
            slot.push(String::new());
        }
        slot.push(line.text);
    }
    Ok(slots)
}

struct Strip {
    pixels: Image,
    text: Vec<Vec<String>>,
}

impl Strip {
    fn read(frame: &Image, c: Column, layout: &Layout, ocr: &mut Engine) -> Result<Self> {
        let pixels = frame.crop(c.x, layout.top, c.width, layout.height())?;
        let lines = ocr.lines(&pixels.scaled(1.5)?, false)?;
        Ok(Self {
            pixels: pixels.gray()?,
            text: slots(lines, layout)?,
        })
    }
    fn cell(&self, i: usize, row_height: i32, force: bool, ocr: &mut Engine) -> Result<String> {
        let pad = row_height / 7;
        let cell = self.pixels.crop(
            1,
            i as i32 * row_height + pad,
            self.pixels.size()[0] - 2,
            row_height - 2 * pad,
        )?;
        if cell.background_only()? {
            return Ok(String::new());
        }
        let lines = if let Some(mask) = cell.focus_mask()? {
            ocr.lines(&mask, true)?
        } else if !force && let [one] = self.text[i].as_slice() {
            return Ok(one.clone());
        } else {
            ocr.lines(&cell.scaled(2.)?, true)?
        };
        ensure!(
            lines.len() == 1,
            "Cell contains marks but no unique OCR line"
        );
        Ok(lines.into_iter().next().unwrap().text)
    }
}

fn pair(
    i: usize,
    layout: &Layout,
    labels: &Strip,
    values: &Strip,
    check: Option<&Strip>,
    ocr: &mut Engine,
) -> Result<Option<Value>> {
    let h = layout.row_height;
    let label = labels.cell(i, h, false, ocr)?;
    let mut value = values.cell(i, h, false, ocr)?;
    if let Some(check) = check {
        let compare = check.cell(i, h, false, ocr)?;
        if compare != value {
            value = values.cell(i, h, true, ocr)?;
            let compare = check.cell(i, h, true, ocr)?;
            ensure!(
                compare == value,
                "Value columns disagree for {label:?}: {value:?} versus {compare:?}"
            );
        }
    }
    if label.is_empty() {
        ensure!(value.is_empty(), "Recognized a value without a label");
        return Ok(None);
    }
    Ok(Some(json!({"slot":i,"label":label,"value":value})))
}

pub fn read(target: &Target, id: &str, layout: &Layout, fallback: Fallback) -> Result<Value> {
    let hypr = Hypr::for_target(target)?;
    let clients = hypr.clients()?;
    let window = windows::window(&clients, id)?;
    let handle = ocr::stable_handle(window)?;
    let output = helper("grim", &target.socket()?)
        .args(["-T", handle, "-"])
        .output()?;
    ensure!(
        output.status.success(),
        "Window capture failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    let frame = Image::decode(&output.stdout)?;
    drop(output);
    layout.validate(frame.size())?;
    let mut engine = Engine::english()?;
    let labels = Strip::read(&frame, layout.labels, layout, &mut engine)?;
    let values = Strip::read(&frame, layout.values, layout, &mut engine)?;
    let check = layout
        .check
        .map(|c| Strip::read(&frame, c, layout, &mut engine))
        .transpose()?;
    let mut rows = Vec::new();
    let mut failure = None;
    for i in 0..layout.row_count {
        match pair(i, layout, &labels, &values, check.as_ref(), &mut engine) {
            Ok(Some(row)) => rows.push(row),
            Ok(None) => (),
            Err(err) => {
                failure = Some((i, err));
                break;
            }
        }
    }
    let current = hypr.clients()?;
    let now = windows::window(&current, id)?;
    ensure!(
        now.stable_id == window.stable_id
            && now.pid == window.pid
            && now.title == window.title
            && now.size == window.size
            && now.workspace == window.workspace,
        "Window changed while reading rows"
    );
    let mut info =
        json!({"window_id":id,"window_image_size":frame.size(),"compared_values":check.is_some()});
    if let Some((i, error)) = failure {
        info["status"] = json!("unverified");
        info["slot"] = json!(i);
        info["reason"] = json!(format!("{error:#}"));
        let mut content = vec![json!({"type":"text","text":info.to_string()})];
        if fallback == Fallback::Image {
            let start = layout.labels.x.min(layout.values.x);
            let end =
                (layout.labels.x + layout.labels.width).max(layout.values.x + layout.values.width);
            let row = frame.crop(
                start,
                layout.top + i as i32 * layout.row_height,
                (end - start).min(1024),
                layout.row_height,
            )?;
            content.push(row.png_block()?);
        }
        let mut result = json!({"isError":true});
        result["content"] = Value::Array(content);
        return Ok(result);
    }
    info["status"] = json!("read");
    info["rows"] = Value::Array(rows);
    Ok(json!({"content":[{"type":"text","text":info.to_string()}]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn absent_and_ambiguous_lines_keep_their_slots() {
        let c = Column { x: 0, width: 20 };
        let layout = Layout {
            top: 0,
            row_height: 20,
            row_count: 3,
            labels: c,
            values: Column { x: 22, ..c },
            check: None,
        };
        let line = |y, text: &str| ocr::Line {
            text: text.into(),
            bounds: [0, y, 5, 8],
        };
        let found = slots(vec![line(10, "a"), line(70, "b"), line(72, "c")], &layout).unwrap();
        assert_eq!(found[0], ["a"]);
        assert!(found[1].is_empty());
        assert_eq!(found[2], ["b", "c"]);
        assert!(layout.validate([42, 60]).is_ok());
        assert!(layout.validate([42, 59]).is_err());
        assert!(
            Layout {
                check: Some(c),
                ..layout
            }
            .validate([42, 60])
            .is_err()
        );
    }
}
