// Native image and OCR allocations are scoped to a single observation.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
};

type Handle = *mut c_void;
#[link(name = "leptonica")]
unsafe extern "C" {
    fn pixReadMemPng(buf: *const u8, len: usize) -> Handle;
    fn pixGetWidth(p: Handle) -> i32;
    fn pixGetHeight(p: Handle) -> i32;
    fn boxCreate(x: i32, y: i32, w: i32, h: i32) -> Handle;
    fn boxDestroy(b: *mut Handle);
    fn pixClipRectangle(p: Handle, b: Handle, out: *mut Handle) -> Handle;
    fn pixCreate(w: i32, h: i32, depth: i32) -> Handle;
    fn pixSetAll(p: Handle) -> i32;
    fn pixSetPixel(p: Handle, x: i32, y: i32, value: u32) -> i32;
    fn pixConvertTo8(p: Handle, cmap: i32) -> Handle;
    fn pixAddBorderGeneral(p: Handle, l: i32, r: i32, t: i32, b: i32, value: u32) -> Handle;
    fn pixScale(p: Handle, x: f32, y: f32) -> Handle;
    fn pixDestroy(p: *mut Handle);
    fn pixGetPixel(p: Handle, x: i32, y: i32, val: *mut u32) -> i32;
    fn pixWriteMemPng(data: *mut *mut u8, len: *mut usize, p: Handle, gamma: f32) -> i32;
    fn lept_free(data: *mut c_void);
}
#[link(name = "tesseract")]
unsafe extern "C" {
    fn TessBaseAPICreate() -> Handle;
    fn TessBaseAPIInit3(t: Handle, datapath: *const c_char, lang: *const c_char) -> c_int;
    fn TessBaseAPISetPageSegMode(t: Handle, mode: c_int);
    fn TessBaseAPISetImage2(t: Handle, p: Handle);
    fn TessBaseAPIGetTsvText(t: Handle, page: c_int) -> *mut c_char;
    fn TessDeleteText(text: *const c_char);
    fn TessBaseAPIDelete(t: Handle);
}

pub struct Image(Handle);
impl Drop for Image {
    fn drop(&mut self) {
        unsafe { pixDestroy(&mut self.0) }
    }
}

impl Image {
    fn owned(p: Handle) -> Result<Self> {
        ensure!(!p.is_null(), "Leptonica could not create image");
        Ok(Self(p))
    }
    pub fn decode(data: &[u8]) -> Result<Self> {
        Self::owned(unsafe { pixReadMemPng(data.as_ptr(), data.len()) })
    }
    pub fn size(&self) -> [i32; 2] {
        unsafe { [pixGetWidth(self.0), pixGetHeight(self.0)] }
    }
    pub fn crop(&self, x: i32, y: i32, w: i32, h: i32) -> Result<Self> {
        let [width, height] = self.size();
        ensure!(
            x >= 0 && y >= 0 && w > 0 && h > 0 && x <= width - w && y <= height - h,
            "Column or row outside window image"
        );
        unsafe {
            let mut rect = boxCreate(x, y, w, h);
            ensure!(!rect.is_null(), "Cannot allocate image rectangle");
            let cropped = pixClipRectangle(self.0, rect, ptr::null_mut());
            boxDestroy(&mut rect);
            Self::owned(cropped)
        }
    }
    pub fn scaled(&self, scale: f32) -> Result<Self> {
        Self::owned(unsafe { pixScale(self.0, scale, scale) })
    }
    // Within a single text row the top margin establishes the background.
    // A vertical grid rule has the same pixels throughout that row; a glyph
    // differs from its own column's margin, even in low-contrast themes.
    pub fn background_only(&self) -> Result<bool> {
        let [w, h] = self.size();
        let mut margin = vec![0; w as usize];
        for y in 0..h {
            for (x, bg) in margin.iter_mut().enumerate() {
                let mut value = 0;
                ensure!(
                    unsafe { pixGetPixel(self.0, x as i32, y, &mut value) } == 0,
                    "Cannot inspect cell"
                );
                if y == 0 {
                    *bg = value;
                } else if value != *bg {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    pub fn gray(&self) -> Result<Self> {
        Self::owned(unsafe { pixConvertTo8(self.0, 0) })
    }

    fn pixel(&self, x: i32, y: i32) -> Result<u32> {
        let mut value = 0;
        ensure!(
            unsafe { pixGetPixel(self.0, x, y, &mut value) } == 0,
            "Cannot inspect cell"
        );
        Ok(value)
    }

    // The Java grid draws a dark block cursor behind the first character and
    // a focus outline beside the neighbouring cell. Normalize the polarity
    // only when both margins show the same high-contrast vertical decoration.
    pub fn focus_mask(&self) -> Result<Option<Self>> {
        let [w, h] = self.size();
        let first = h / 5;
        let last = h - 1 - first;
        let mut background = Vec::with_capacity(w as usize);
        let mut low = 255;
        let mut high = 0;
        for x in 0..w {
            let a = self.pixel(x, first)?;
            let b = self.pixel(x, last)?;
            if a.abs_diff(b) < 16 {
                low = low.min(a);
                high = high.max(a);
            }
            background.push((a + b) / 2);
        }
        if high < low + 80 {
            return Ok(None);
        }
        let mask = Self::owned(unsafe { pixCreate(w, h, 8) })?;
        ensure!(
            unsafe { pixSetAll(mask.0) } == 0,
            "Cannot initialize focus mask"
        );
        let (mut left, mut right, mut top, mut bottom) = (w, -1, h, -1);
        for y in first..=last {
            for (x, bg) in background.iter().enumerate() {
                let x = x as i32;
                if self.pixel(x, y)?.abs_diff(*bg) > 20 {
                    ensure!(
                        unsafe { pixSetPixel(mask.0, x, y, 0) } == 0,
                        "Cannot normalize selected text"
                    );
                    left = left.min(x);
                    right = right.max(x);
                    top = top.min(y);
                    bottom = bottom.max(y);
                }
            }
        }
        if right < left {
            return Ok(None);
        }
        let tight = mask
            .crop(left, top, right - left + 1, bottom - top + 1)?
            .scaled(2.5)?;
        Ok(Some(Self::owned(unsafe {
            pixAddBorderGeneral(tight.0, 12, 12, 12, 12, 255)
        })?))
    }
    pub fn png_block(&self) -> Result<serde_json::Value> {
        let mut buf = ptr::null_mut();
        let mut len = 0;
        unsafe {
            let status = pixWriteMemPng(&mut buf, &mut len, self.0, 0.);
            let result = if status == 0 && !buf.is_null() {
                crate::computer::encode_png(std::slice::from_raw_parts(buf, len))
                    .map(|(_, block)| block)
            } else {
                Err(anyhow::anyhow!("Cannot encode fallback crop"))
            };
            lept_free(buf.cast());
            result
        }
    }
}

pub struct Engine(Handle);

impl Drop for Engine {
    fn drop(&mut self) {
        unsafe { TessBaseAPIDelete(self.0) }
    }
}
impl Engine {
    pub fn english() -> Result<Self> {
        let handle = unsafe { TessBaseAPICreate() };
        ensure!(!handle.is_null(), "Cannot allocate Tesseract engine");
        let engine = Self(handle);
        ensure!(
            unsafe { TessBaseAPIInit3(handle, ptr::null(), c"eng".as_ptr()) } == 0,
            "Cannot initialize English OCR"
        );
        Ok(engine)
    }

    pub fn lines(&mut self, pixels: &Image, single_line: bool) -> Result<Vec<crate::ocr::Line>> {
        let text = unsafe {
            TessBaseAPISetPageSegMode(self.0, if single_line { 7 } else { 6 });
            TessBaseAPISetImage2(self.0, pixels.0);
            let data = TessBaseAPIGetTsvText(self.0, 0);
            ensure!(!data.is_null(), "No Tesseract TSV result");
            let owned = CStr::from_ptr(data).to_str().map(str::to_owned);
            TessDeleteText(data);
            owned.context("Invalid OCR text")?
        };
        let (lines, truncated) = crate::ocr::parse_lines(text.lines())?;
        ensure!(!truncated, "Column OCR exceeded line or text limit");
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn white_cell() -> Image {
        let image = Image::owned(unsafe { pixCreate(40, 40, 8) }).unwrap();
        assert_eq!(unsafe { pixSetAll(image.0) }, 0);
        image
    }

    fn paint(image: &Image, x: i32, y: i32, shade: u32) {
        assert_eq!(unsafe { pixSetPixel(image.0, x, y, shade) }, 0);
    }

    #[test]
    fn vertical_rule_is_blank_but_faint_ink_is_visible() {
        let cell = white_cell();
        for y in 0..40 {
            paint(&cell, 1, y, 16);
        }
        assert!(cell.background_only().unwrap());
        paint(&cell, 18, 20, 232);
        assert!(!cell.background_only().unwrap());
    }

    #[test]
    fn focus_outline_and_inverse_cursor_preserve_the_same_glyph() {
        let label = white_cell();
        let selected = white_cell();
        for y in 0..40 {
            paint(&label, 1, y, 16);
            paint(&selected, 1, y, 16);
        }
        for y in 6..35 {
            for x in 4..15 {
                paint(&selected, x, y, 30);
            }
        }
        for y in 12..26 {
            for x in 6..12 {
                if x < 8 || y >= 24 {
                    paint(&label, x, y, 0);
                    paint(&selected, x, y, 255);
                }
            }
        }
        let plain = label.focus_mask().unwrap().unwrap();
        let focused = selected.focus_mask().unwrap().unwrap();
        assert_eq!(plain.size(), focused.size());
        assert!(!plain.background_only().unwrap());
        let [w, h] = plain.size();
        for y in 0..h {
            for x in 0..w {
                assert_eq!(plain.pixel(x, y).unwrap(), focused.pixel(x, y).unwrap());
            }
        }
    }
}
