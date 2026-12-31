//! A Goodnotes texture covers a closed vector outline with a repeated image.
//! Rasterize only the clipped, transparent overlay, not the worksheet or ink.
use std::sync::Arc;

use tiny_skia::{
    ColorU8, FillRule, FilterQuality, Paint, Path, Pattern, Pixmap, SpreadMode, Transform,
};

use crate::doc::ImageEl;
use crate::render::png::decode_rgba_image;

pub(crate) fn rasterize(
    outline: Path,
    bytes: Option<&[u8]>,
    origin: [f32; 2],
    half_width: f32,
    rgba: [f32; 4],
    [dx, dy]: [f32; 2],
    attachment: String,
) -> Option<ImageEl> {
    let bounds = outline.bounds();
    let x0 = bounds.left().floor() - 1.0;
    let y0 = bounds.top().floor() - 1.0;
    let w = bounds.right().ceil() + 1.0 - x0;
    let h = bounds.bottom().ceil() + 1.0 - y0;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    // Up to ~396 dpi on a PDF-backed Goodnotes page. Bound both area and
    // side length so a synthetic or malformed outline can't inflate memory.
    let scale = 3.0f32
        .min((4_000_000.0 / w / h).sqrt())
        .min(4095.0 / w.max(h));
    let iw = (w * scale).ceil() as u32;
    let ih = (h * scale).ceil() as u32;
    let mut output = Pixmap::new(iw, ih)?;
    let mut paint = Paint::default();
    paint.set_color_rgba8(
        (rgba[0] * 255.0).round() as u8,
        (rgba[1] * 255.0).round() as u8,
        (rgba[2] * 255.0).round() as u8,
        (rgba[3] * 255.0).round() as u8,
    );
    // f4 is half the horizontal repeat. Preserve the embedded image's aspect
    // ratio (rather than stretching it to a square or to the stroke bounds).
    let tile = bytes
        .and_then(decode_rgba_image)
        .and_then(|(tw, th, data)| {
            let step = (half_width * 2.0) / tw as f32;
            if !step.is_finite() || step <= 0.0 {
                return None;
            }
            let mut tile = Pixmap::new(tw, th)?;
            for (pixel, src) in tile.pixels_mut().iter_mut().zip(data.as_chunks::<4>().0) {
                *pixel = ColorU8::from_rgba(src[0], src[1], src[2], src[3]).premultiply();
            }
            Some((tile, step))
        });
    if let Some((tile, step)) = &tile {
        paint.shader = Pattern::new(
            tile.as_ref(),
            SpreadMode::Repeat,
            FilterQuality::Bilinear,
            rgba[3],
            Transform::from_row(*step, 0.0, 0.0, *step, origin[0], origin[1]),
        );
    }
    output.fill_path(
        &outline,
        &paint,
        FillRule::Winding,
        Transform::from_row(scale, 0.0, 0.0, scale, -x0 * scale, -y0 * scale),
        None,
    );
    Some(ImageEl {
        attachment,
        x: x0 + dx,
        y: y0 + dy,
        w: iw as f32 / scale,
        h: ih as f32 / scale,
        rotation: 0.0,
        from_frame: false,
        bytes: Some(Arc::new(output.encode_png().ok()?)),
    })
}
