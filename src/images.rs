//! Images as pixels: reading and writing them, cropping, resizing, and joining several into one sheet.

use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use std::borrow::Borrow;
use std::io::Cursor;

const MAX_PNG_BYTES: usize = 32 * 1024 * 1024;
const MAX_SIDE: u32 = 16 * 1024;

#[derive(Clone)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    /// Four bytes for each pixel, row by row.
    pub rgba: Vec<u8>,
}

pub fn check_png_size(bytes: usize) -> Result<(), String> {
    if bytes > MAX_PNG_BYTES { Err(format!("PNG input length {bytes} exceeds the {MAX_PNG_BYTES}-byte limit.")) } else { Ok(()) }
}

pub fn decode_base64(text: &str) -> Result<Vec<u8>, String> {
    const ANY_PADDING: GeneralPurpose = GeneralPurpose::new(&base64::alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent));
    check_png_size(text.len() / 4 * 3)?;
    ANY_PADDING.decode(text).map_err(|_| "Invalid PNG base64 data.".into())
}

/// Reads a PNG after checking its size, so that a small file cannot unpack into a huge one.
pub fn decode_png(bytes: &[u8], max_pixels: u64) -> Result<Image, String> {
    check_png_size(bytes.len())?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err("Unsupported image format. Only PNG images are supported.".into());
    }
    let invalid = |e: png::DecodingError| format!("Invalid PNG: {e}");
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8() | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().map_err(invalid)?;
    let (width, height) = (reader.info().width, reader.info().height);
    if width > MAX_SIDE || height > MAX_SIDE {
        return Err(format!("PNG dimensions {width}x{height} exceed the {MAX_SIDE}-pixel dimension limit."));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > max_pixels {
        return Err(format!("PNG pixel count {pixels} exceeds the {max_pixels}-pixel limit."));
    }
    let mut data = vec![0; reader.output_buffer_size().ok_or("PNG is too large.")?];
    let frame = reader.next_frame(&mut data).map_err(invalid)?;
    data.truncate(frame.buffer_size());
    let rgba = match frame.color_type {
        png::ColorType::Rgba => data,
        png::ColorType::GrayscaleAlpha => data.chunks_exact(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        other => return Err(format!("Unsupported PNG color type {other:?}.")),
    };
    Ok(Image { width, height, rgba })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Image {
    /// Whether every pixel has the same color: what Studio returns when it had no frame to read.
    pub fn is_blank(&self) -> bool {
        self.rgba.chunks_exact(4).all(|p| p[..3] == self.rgba[..3])
    }

    /// `part` of this image at another size, blending neighboring pixels. At the same size the pixels stay exact.
    pub fn crop(&self, part: Rect, width: u32, height: u32) -> Self {
        let (left, top) = (part.x.min(self.width - 1), part.y.min(self.height - 1));
        let (from_w, from_h) = (part.width.clamp(1, self.width - left), part.height.clamp(1, self.height - top));
        let at = |x: usize, y: usize| ((top as usize + y) * self.width as usize + left as usize + x) * 4;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        if (from_w, from_h) == (width, height) {
            for y in 0..height as usize {
                rgba.extend_from_slice(&self.rgba[at(0, y)..at(0, y) + width as usize * 4]);
            }
            return Self { width, height, rgba };
        }
        // For each output position: the pixel before it, the one after, and how far it is between them.
        let steps = |to: u32, from: u32| -> Vec<(usize, usize, f64)> {
            let (scale, last) = (f64::from(from) / f64::from(to), from as usize - 1);
            (0..to).map(|i| {
                let position = ((f64::from(i) + 0.5) * scale - 0.5).clamp(0.0, last as f64);
                (position as usize, (position as usize + 1).min(last), position.fract())
            }).collect()
        };
        let columns = steps(width, from_w);
        for (y0, y1, down) in steps(height, from_h) {
            for (x0, x1, right) in &columns {
                let corners = [at(*x0, y0), at(*x1, y0), at(*x0, y1), at(*x1, y1)];
                rgba.extend((0..4).map(|c| {
                    let [a, b, d, e] = corners.map(|i| f64::from(self.rgba[i + c]));
                    let (above, below) = (a * (1.0 - right) + b * right, d * (1.0 - right) + e * right);
                    (above * (1.0 - down) + below * down + 0.5) as u8
                }));
            }
        }
        Self { width, height, rgba }
    }

    /// Without color subsampling, so that text stays sharp.
    pub fn to_jpeg(&self, quality: u8) -> Result<Vec<u8>, String> {
        let mut out = vec![];
        let mut encoder = jpeg_encoder::Encoder::new(&mut out, quality);
        encoder.set_sampling_factor(jpeg_encoder::SamplingFactor::R_4_4_4);
        encoder.encode(&self.rgba, self.width as u16, self.height as u16, jpeg_encoder::ColorType::Rgba).map_err(|e| format!("Could not write the JPEG: {e}"))?;
        Ok(out)
    }

    /// Smaller by averaging. Never larger: the target must fit in this image.
    fn shrunk(&self, width: u32, height: u32) -> Self {
        let span = |i: u32, to: u32, from: u32| {
            let edge = |i: u32| (f64::from(i) * (f64::from(from) / f64::from(to))) as usize;
            edge(i)..edge(i + 1).clamp(edge(i) + 1, (from as usize).max(edge(i) + 1))
        };
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let (rows, columns) = (span(y, height, self.height), span(x, width, self.width));
                let count = (rows.len() * columns.len()) as u32;
                let mut sum = [0u32; 3];
                for row in rows {
                    let start = row.min(self.height as usize - 1) * self.width as usize * 4;
                    for pixel in self.rgba[start + columns.start * 4..start + columns.end * 4].chunks_exact(4) {
                        (0..3).for_each(|c| sum[c] += u32::from(pixel[c]));
                    }
                }
                rgba.extend(sum.map(|s| ((s + count / 2) / count) as u8));
                rgba.push(255);
            }
        }
        Self { width, height, rgba }
    }

    fn fill(&mut self, x: u32, y: u32, width: u32, height: u32, limit: Rect, gray: u8) {
        for row in y..(y + height).min(limit.y + limit.height) {
            for column in x..(x + width).min(limit.x + limit.width) {
                let at = (row as usize * self.width as usize + column as usize) * 4;
                self.rgba[at..at + 4].copy_from_slice(&[gray, gray, gray, 255]);
            }
        }
    }

    pub fn to_png(&self) -> Result<Vec<u8>, String> {
        let mut out = vec![];
        let mut encoder = png::Encoder::new(&mut out, self.width, self.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let written = encoder.write_header().and_then(|mut writer| writer.write_image_data(&self.rgba));
        written.map_err(|e| format!("Could not write the PNG: {e}"))?;
        Ok(out)
    }

    /// Smaller by leaving pixels out, so that no side is longer than `longest`.
    pub fn at_most(self, longest: u32) -> Self {
        let side = self.width.max(self.height);
        if side <= longest {
            return self;
        }
        let scaled = |n: u32| (u64::from(n) * u64::from(longest) / u64::from(side)).max(1) as u32;
        let (width, height) = (scaled(self.width), scaled(self.height));
        let from = |at: u32, size: u32| (u64::from(at) * u64::from(side) / u64::from(longest)).min(u64::from(size) - 1) as usize;
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            let row = from(y, self.height) * self.width as usize;
            for x in 0..width {
                let at = (row + from(x, self.width)) * 4;
                rgba.extend_from_slice(&self.rgba[at..at + 4]);
            }
        }
        Self { width, height, rgba }
    }
}

/// Several frames in one image, numbered from 1, left to right and then top to bottom.
pub struct Sheet {
    pub image: Image,
    pub columns: u32,
    pub rows: u32,
    pub tile: (u32, u32),
}

/// Every tile has the first frame's shape.
pub fn contact_sheet(frames: &[impl Borrow<Image>]) -> Sheet {
    const MAX_WIDTH: u32 = 2048;
    const GAP: u32 = 4;
    const DOT: u32 = 3;
    const PAD: u32 = 2;
    /// Three dots by five for each digit, row by row from the highest bit.
    const DIGITS: [u16; 10] = [0b111_101_101_101_111, 0b010_110_010_010_111, 0b111_001_111_100_111, 0b111_001_111_001_111, 0b101_101_111_001_001, 0b111_100_111_001_111, 0b111_100_111_101_111, 0b111_001_001_001_001, 0b111_101_111_101_111, 0b111_101_111_001_111];
    let first: &Image = frames[0].borrow();
    let count = frames.len() as u32;
    let columns = f64::from(count).sqrt().ceil() as u32;
    let rows = count.div_ceil(columns);
    let tile_w = first.width.min((MAX_WIDTH - GAP * (columns + 1)) / columns).max(1);
    let tile_h = ((f64::from(first.height) * f64::from(tile_w) / f64::from(first.width)).round() as u32).max(1);
    let (width, height) = (columns * tile_w + GAP * (columns + 1), rows * tile_h + GAP * (rows + 1));
    let mut sheet = Image { width, height, rgba: [32, 32, 32, 255].repeat(width as usize * height as usize) };
    for (index, frame) in (0..).zip(frames) {
        let place = Rect { x: GAP + index % columns * (tile_w + GAP), y: GAP + index / columns * (tile_h + GAP), width: tile_w, height: tile_h };
        let tile = frame.borrow().shrunk(tile_w, tile_h);
        for (row, pixels) in (0..).zip(tile.rgba.chunks_exact(tile_w as usize * 4)) {
            let start = ((place.y + row) as usize * width as usize + place.x as usize) * 4;
            sheet.rgba[start..start + pixels.len()].copy_from_slice(pixels);
        }
        let label = (index + 1).to_string();
        sheet.fill(place.x, place.y, label.len() as u32 * DOT * 4 - DOT + PAD * 2, 5 * DOT + PAD * 2, place, 0);
        for (position, digit) in (0..).zip(label.bytes()) {
            for dot in (0..15).filter(|dot| DIGITS[usize::from(digit - b'0')] >> (14 - dot) & 1 == 1) {
                sheet.fill(place.x + PAD + position * DOT * 4 + dot % 3 * DOT, place.y + PAD + dot / 3 * DOT, DOT, DOT, place, 255);
            }
        }
    }
    Sheet { image: sheet, columns, rows, tile: (tile_w, tile_h) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_and_limits() {
        let image = Image { width: 4, height: 2, rgba: (0..32).collect() };
        let png = image.to_png().unwrap();
        let back = decode_png(&png, 8).unwrap();
        assert_eq!((back.width, back.height, &back.rgba), (4, 2, &image.rgba));
        assert!(decode_png(&png, 7).err().unwrap().contains("pixel count 8"));
        assert!(decode_png(&png[..png.len() - 20], 8).is_err() && decode_png(b"GIF89a", 8).is_err());
        let small = back.at_most(2);
        assert_eq!((small.width, small.height, small.rgba), (2, 1, vec![0, 1, 2, 3, 8, 9, 10, 11]));
    }

    #[test]
    fn crops_and_scales() {
        let gray = |width: u32, values: &[u8]| Image { width, height: values.len() as u32 / width, rgba: values.iter().flat_map(|v| [*v, *v, *v, 255]).collect() };
        let values = |image: Image| image.rgba.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>();
        let image = gray(3, &[0, 10, 20, 30, 40, 50]);
        assert_eq!(values(image.crop(Rect { x: 1, y: 1, width: 2, height: 1 }, 2, 1)), [40, 50]);
        assert_eq!(values(image.crop(Rect { x: 0, y: 0, width: 3, height: 1 }, 6, 1)), [0, 3, 8, 13, 18, 20]);
        // A part that reaches past the edge is cut at the edge.
        assert_eq!(values(image.crop(Rect { x: 2, y: 0, width: 9, height: 9 }, 1, 2)), [20, 50]);
        assert_eq!(values(gray(4, &[0, 10, 20, 40]).shrunk(2, 1)), [5, 30]);
        assert!(gray(2, &[7, 7]).is_blank() && !image.is_blank());
    }

    #[test]
    fn numbers_the_frames_of_a_sheet() {
        let frame = || Image { width: 40, height: 30, rgba: [0, 0, 200, 255].repeat(40 * 30) };
        let sheet = contact_sheet(&[frame(), frame(), frame()]);
        assert_eq!((sheet.columns, sheet.rows, sheet.tile, sheet.image.width, sheet.image.height), (2, 2, (40, 30), 92, 72));
        let pixel = |x: usize, y: usize| sheet.image.rgba[(y * 92 + x) * 4..][..3].to_vec();
        assert_eq!((pixel(0, 0), pixel(43, 33)), (vec![32; 3], vec![0, 0, 200]));
        // The "1" has a dot in the middle of its first row and none beside it.
        assert_eq!((pixel(4 + 2 + 3, 4 + 2), pixel(4 + 2, 4 + 2)), (vec![255; 3], vec![0; 3]));
        assert!(sheet.image.to_jpeg(92).unwrap().starts_with(&[0xff, 0xd8]));
    }
}
