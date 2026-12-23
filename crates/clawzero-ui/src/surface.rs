use clawzero_common::{DISPLAY_HEIGHT, DISPLAY_WIDTH};
use embedded_graphics::{
    pixelcolor::{raw::RawU16, Rgb565},
    prelude::*,
};

/// 320x170 RGB565 software framebuffer shared by both the desktop simulator and `/dev/fb0`.
pub struct Canvas {
    width: u32,
    height: u32,
    pixels: Vec<u16>,
}

impl Canvas {
    /// Allocate a cleared 320x170 RGB565 canvas.
    pub fn new() -> Self {
        Self::with_size(DISPLAY_WIDTH, DISPLAY_HEIGHT)
    }

    /// Allocate a cleared RGB565 canvas of arbitrary dimensions.
    pub fn with_size(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            pixels: vec![0u16; (width * height) as usize],
        }
    }

    pub fn clear_rgb565(&mut self, color: Rgb565) {
        let raw = RawU16::from(color).into_inner();
        self.pixels.fill(raw);
    }

    /// Blit a grayscale Y-plane directly into the top `dst_h` rows of the RGB565 pixel slice
    /// with zero heap allocations.
    #[cfg(any(all(feature = "device", target_os = "linux"), test))]
    pub fn blit_luma_y_plane(&mut self, y_plane: &[u8], src_w: usize, src_h: usize, dst_h: usize) {
        let dst_w = self.width as usize;
        let clamped_h = dst_h.min(self.height as usize);
        if src_w == 0 || src_h == 0 || clamped_h == 0 || y_plane.len() < src_w * src_h {
            self.clear_rgb565(Rgb565::BLACK);
            return;
        }
        for dy in 0..clamped_h {
            let sy = (dy * src_h) / clamped_h;
            let src_row = &y_plane[sy * src_w..(sy + 1) * src_w];
            let dst_row = &mut self.pixels[dy * dst_w..(dy + 1) * dst_w];
            for (dx, out) in dst_row.iter_mut().enumerate() {
                let sx = (dx * src_w) / dst_w;
                *out = luma_to_rgb565(src_row[sx]);
            }
        }
    }

    #[cfg(test)]
    pub fn non_zero_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&px| px != 0).count()
    }

    /// Export the canvas as tightly packed 8-bit RGB (`width * height * 3` bytes) for tests/screenshots.
    #[cfg(test)]
    pub fn to_rgb888(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pixels.len() * 3);
        for &px in &self.pixels {
            let (r, g, b) = rgb565_to_rgb888(px);
            out.push(r);
            out.push(g);
            out.push(b);
        }
        out
    }

    /// Convert the canvas into a Linux framebuffer byte buffer (`16` bpp RGB565 LE or `32` bpp BGRA8888),
    /// respecting the framebuffer's actual `fb_width`, `fb_height`, `bpp`, and `stride` (`line_length`).
    #[cfg(any(all(feature = "device", target_os = "linux"), test))]
    pub fn write_to_fb_slice(
        &self,
        dst: &mut [u8],
        fb_width: u32,
        fb_height: u32,
        bpp: u32,
        stride: u32,
    ) {
        let copy_w = self.width.min(fb_width) as usize;
        let copy_h = self.height.min(fb_height) as usize;
        let stride_usize = stride as usize;
        let src_w = self.width as usize;

        match bpp {
            16 => {
                for y in 0..copy_h {
                    let row_start = y * stride_usize;
                    let row_end = row_start + copy_w * 2;
                    if row_end > dst.len() {
                        break;
                    }
                    let src_row = &self.pixels[y * src_w..y * src_w + copy_w];
                    let dst_row = &mut dst[row_start..row_end];
                    let (chunks, _) = dst_row.as_chunks_mut::<2>();
                    for (px, out) in src_row.iter().zip(chunks.iter_mut()) {
                        *out = px.to_le_bytes();
                    }
                }
            }
            32 => {
                for y in 0..copy_h {
                    let row_start = y * stride_usize;
                    let row_end = row_start + copy_w * 4;
                    if row_end > dst.len() {
                        break;
                    }
                    let src_row = &self.pixels[y * src_w..y * src_w + copy_w];
                    let dst_row = &mut dst[row_start..row_end];
                    let (chunks, _) = dst_row.as_chunks_mut::<4>();
                    for (&px, out) in src_row.iter().zip(chunks.iter_mut()) {
                        let (r, g, b) = rgb565_to_rgb888(px);
                        *out = [b, g, r, 0xFF];
                    }
                }
            }
            _ => {}
        }
    }

    /// Convert the canvas into an integer-scaled `0x00RRGGBB` buffer for desktop preview (`minifb`).
    #[cfg(any(feature = "sim", test))]
    pub fn write_argb8888_scaled(&self, dst: &mut [u32], scale: usize) {
        let scale = scale.max(1);
        let src_w = self.width as usize;
        let src_h = self.height as usize;
        let dst_w = src_w * scale;
        if dst.len() < dst_w * src_h * scale {
            return;
        }
        for y in 0..src_h {
            let src_row = &self.pixels[y * src_w..(y + 1) * src_w];
            for sy in 0..scale {
                let dst_row_start = (y * scale + sy) * dst_w;
                for (x, &px) in src_row.iter().enumerate() {
                    let argb = rgb565_to_xrgb8888(px);
                    let base = dst_row_start + x * scale;
                    for sx in 0..scale {
                        dst[base + sx] = argb;
                    }
                }
            }
        }
    }
}

impl Default for Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for Canvas {
    fn size(&self) -> Size {
        Size::new(self.width, self.height)
    }
}

impl DrawTarget for Canvas {
    type Color = Rgb565;
    type Error = core::convert::Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(point, color) in pixels {
            if point.x >= 0
                && point.y >= 0
                && (point.x as u32) < self.width
                && (point.y as u32) < self.height
            {
                let idx = (point.y as u32 * self.width + point.x as u32) as usize;
                self.pixels[idx] = RawU16::from(color).into_inner();
            }
        }
        Ok(())
    }
}

/// Fast integer grayscale (8-bit luma) to 16-bit RGB565 conversion.
#[inline]
#[cfg(any(all(feature = "device", target_os = "linux"), test))]
pub fn luma_to_rgb565(luma: u8) -> u16 {
    let v = u16::from(luma);
    ((v & 0xF8) << 8) | ((v & 0xFC) << 3) | (v >> 3)
}

/// Expand a 16-bit RGB565 pixel into 8-bit `(r, g, b)` channels.
#[inline]
pub fn rgb565_to_rgb888(raw: u16) -> (u8, u8, u8) {
    let r5 = ((raw >> 11) & 0x1F) as u8;
    let g6 = ((raw >> 5) & 0x3F) as u8;
    let b5 = (raw & 0x1F) as u8;
    let r = (r5 << 3) | (r5 >> 2);
    let g = (g6 << 2) | (g6 >> 4);
    let b = (b5 << 3) | (b5 >> 2);
    (r, g, b)
}

/// Expand a 16-bit RGB565 pixel into `0x00RRGGBB` for `minifb`.
#[inline]
#[cfg(any(feature = "sim", test))]
pub fn rgb565_to_xrgb8888(raw: u16) -> u32 {
    let (r, g, b) = rgb565_to_rgb888(raw);
    ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_rgb565_primaries_to_rgb888_and_xrgb8888() {
        let red = RawU16::from(Rgb565::RED).into_inner();
        let green = RawU16::from(Rgb565::GREEN).into_inner();
        let blue = RawU16::from(Rgb565::BLUE).into_inner();
        let white = RawU16::from(Rgb565::WHITE).into_inner();

        assert_eq!(rgb565_to_rgb888(red), (255, 0, 0));
        assert_eq!(rgb565_to_rgb888(green), (0, 255, 0));
        assert_eq!(rgb565_to_rgb888(blue), (0, 0, 255));
        assert_eq!(rgb565_to_xrgb8888(white), 0x00FF_FFFF);
    }

    #[test]
    fn writes_16bpp_and_32bpp_framebuffer_with_stride() {
        let mut canvas = Canvas::with_size(2, 2);
        Pixel(Point::new(0, 0), Rgb565::RED).draw(&mut canvas).ok();
        Pixel(Point::new(1, 1), Rgb565::BLUE).draw(&mut canvas).ok();

        // 16bpp with stride = 6 (2 bytes padding per row)
        let mut fb16 = vec![0u8; 12];
        canvas.write_to_fb_slice(&mut fb16, 2, 2, 16, 6);
        let red_le = RawU16::from(Rgb565::RED).into_inner().to_le_bytes();
        let blue_le = RawU16::from(Rgb565::BLUE).into_inner().to_le_bytes();
        assert_eq!(&fb16[0..2], &red_le);
        assert_eq!(&fb16[8..10], &blue_le);

        // 32bpp BGRA
        let mut fb32 = vec![0u8; 16];
        canvas.write_to_fb_slice(&mut fb32, 2, 2, 32, 8);
        assert_eq!(&fb32[0..4], &[0, 0, 255, 255]); // Red in BGRA
        assert_eq!(&fb32[12..16], &[255, 0, 0, 255]); // Blue in BGRA
    }

    #[test]
    fn scales_argb8888_cleanly() {
        let mut canvas = Canvas::with_size(2, 1);
        Pixel(Point::new(0, 0), Rgb565::WHITE)
            .draw(&mut canvas)
            .ok();
        let mut scaled = vec![0u32; 4 * 2];
        canvas.write_argb8888_scaled(&mut scaled, 2);
        assert_eq!(scaled[0], 0x00FF_FFFF);
        assert_eq!(scaled[1], 0x00FF_FFFF);
        assert_eq!(scaled[2], 0);
        assert_eq!(scaled[4], 0x00FF_FFFF);
    }

    #[test]
    fn blits_luma_y_plane_directly_to_rgb565_slice() {
        assert_eq!(luma_to_rgb565(0), 0x0000);
        assert_eq!(luma_to_rgb565(255), 0xFFFF);

        let mut canvas = Canvas::with_size(4, 2);
        // 8x4 luma image: left half black (0), right half white (255)
        let mut y_plane = vec![0u8; 8 * 4];
        for row in 0..4 {
            for col in 4..8 {
                y_plane[row * 8 + col] = 255;
            }
        }
        canvas.blit_luma_y_plane(&y_plane, 8, 4, 2);
        assert_eq!(canvas.pixels[0], 0x0000);
        assert_eq!(canvas.pixels[1], 0x0000);
        assert_eq!(canvas.pixels[2], 0xFFFF);
        assert_eq!(canvas.pixels[3], 0xFFFF);
        assert_eq!(canvas.pixels[6], 0xFFFF);
        assert_eq!(canvas.pixels[7], 0xFFFF);
    }
}
