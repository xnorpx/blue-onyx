use crate::api::Prediction;
use ab_glyph::{FontArc, PxScale};
use anyhow::bail;
use bytes::Bytes;
use image::{DynamicImage, ImageBuffer};
use jpeg_encoder::{ColorType, Encoder};
use std::{fmt, path::Path, time::Instant};
use tracing::{debug, info};
use zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions};
use zune_jpeg::JpegDecoder;

pub struct Image {
    pub name: Option<String>,
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Image {
    pub fn resize(&mut self, size: usize) {
        self.pixels.resize(size, 0);
    }
}

impl fmt::Display for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?}, Resolution: {}x{}",
            self.name, self.width, self.height
        )
    }
}

impl Default for Image {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            pixels: Vec::with_capacity(99_532_800),
            name: None,
        }
    }
}

pub fn decode_jpeg(name: Option<String>, jpeg: Bytes, image: &mut Image) -> anyhow::Result<()> {
    let options = DecoderOptions::default()
        .set_strict_mode(true)
        .set_use_unsafe(true)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let cursor = ZCursor::new(jpeg.to_vec());
    let mut decoder = JpegDecoder::new_with_options(cursor, options);
    // We need to decode the headers first to get the output buffer size
    decoder.decode_headers()?;
    let output_buffer_size = decoder
        .output_buffer_size()
        .ok_or_else(|| anyhow::anyhow!("Failed to get decoder output buffer size"))?;
    // Resize the output buffer to the required size
    image.resize(output_buffer_size);
    // Decode the image into the output buffer
    decoder.decode_into(&mut image.pixels)?;
    let (width, height) = decoder
        .dimensions()
        .ok_or_else(|| anyhow::anyhow!("Failed to get image dimensions"))?;
    image.width = width;
    image.height = height;
    image.name = name;
    Ok(())
}

pub fn load_image(jpeg_file: &Path) -> anyhow::Result<Bytes> {
    let path_str = jpeg_file
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("Failed to get image path"))?;
    if !is_jpeg(path_str) {
        bail!("Image is not a JPEG file")
    }
    Ok(Bytes::from(std::fs::read(jpeg_file)?))
}

pub fn encode_maybe_draw_boundary_boxes_and_save_jpeg(
    image: &Image,
    jpeg_file: &String,
    predictions: Option<&[Prediction]>,
    base_width: u32,
    base_height: u32,
) -> anyhow::Result<()> {
    let encode_image_start_time = Instant::now();

    let image =
        create_dynamic_image_maybe_with_boundary_box(predictions, image, base_width, base_height)?;

    let encoder = Encoder::new_file(jpeg_file, 98)?;
    encoder.encode(
        image
            .as_rgb8()
            .ok_or_else(|| anyhow::anyhow!("Failed to convert image to RGB8"))?,
        image.width() as u16,
        image.height() as u16,
        ColorType::Rgb,
    )?;
    let encode_image_time = Instant::now().duration_since(encode_image_start_time);
    debug!(?encode_image_time, "Encode image time");
    info!(?jpeg_file, "Image saved");
    Ok(())
}

pub fn is_jpeg(image_name: &str) -> bool {
    image_name.to_lowercase().ends_with(".jpg") || image_name.to_lowercase().ends_with(".jpeg")
}

pub fn create_random_jpeg_name() -> String {
    format!("image_{}.jpg", uuid::Uuid::new_v4())
}

pub fn create_od_image_name(image_name: &str, strip_path: bool) -> anyhow::Result<String> {
    if !is_jpeg(image_name) {
        bail!("Image is not a JPEG file");
    }

    let image_name = if strip_path {
        if let Some(file_name) = Path::new(image_name).file_name()
            && let Some(name_str) = file_name.to_str()
        {
            name_str.to_string()
        } else {
            return Err(anyhow::anyhow!(
                "Failed to strip path from image name or convert to string"
            ));
        }
    } else {
        image_name.to_string()
    };

    let (mut od_image_name, ext) = if let Some(pos) = image_name.rfind('.') {
        if pos + 1 >= image_name.len() {
            bail!("Failed to get image extension");
        }
        (
            image_name[..pos].to_string(),
            image_name[(pos + 1)..].to_string(),
        )
    } else {
        bail!("Failed to get image extension");
    };

    od_image_name.push_str("_od.");
    od_image_name.push_str(&ext);
    Ok(od_image_name)
}

pub fn create_dynamic_image_maybe_with_boundary_box(
    predictions: Option<&[Prediction]>,
    decoded_image: &Image,
    base_width: u32,
    base_height: u32,
) -> anyhow::Result<DynamicImage> {
    let (thickness, legend_size) = boundary_box_config(
        decoded_image.width as u32,
        decoded_image.height as u32,
        base_width,
        base_height,
    );
    let mut img = ImageBuffer::from_vec(
        decoded_image.width as u32,
        decoded_image.height as u32,
        decoded_image.pixels.clone(),
    )
    .ok_or_else(|| anyhow::anyhow!("Failed to create image buffer"))?;
    let font = if legend_size > 0 {
        Some(FontArc::try_from_slice(include_bytes!(
            "./../assets/roboto-mono-stripped.ttf"
        ))?)
    } else {
        None
    };
    if let Some(predictions) = predictions {
        for prediction in predictions {
            let dx = prediction.x_max - prediction.x_min;
            let dy = prediction.y_max - prediction.y_min;

            if dx > 0 && dy > 0 {
                for t in 0..thickness {
                    let x_min = prediction.x_min + t;
                    let y_min = prediction.y_min + t;
                    let rect_width = dx - 2 * t;
                    let rect_height = dy - 2 * t;

                    imageproc::drawing::draw_hollow_rect_mut(
                        &mut img,
                        imageproc::rect::Rect::at(x_min as i32, y_min as i32)
                            .of_size(rect_width as u32, rect_height as u32),
                        image::Rgb([255, 0, 0]),
                    );
                }
            }
            if let Some(font) = font.as_ref() {
                imageproc::drawing::draw_filled_rect_mut(
                    &mut img,
                    imageproc::rect::Rect::at(prediction.x_min as i32, prediction.y_min as i32)
                        .of_size(dx as u32, legend_size as u32),
                    image::Rgb([170, 0, 0]),
                );
                let legend = format!(
                    "{}   {:.0}%",
                    prediction.label,
                    prediction.confidence * 100_f32
                );
                imageproc::drawing::draw_text_mut(
                    &mut img,
                    image::Rgb([255, 255, 255]),
                    prediction.x_min as i32,
                    prediction.y_min as i32,
                    PxScale::from(legend_size as f32 - 1.),
                    font,
                    &legend,
                )
            }
        }
    }
    Ok(DynamicImage::ImageRgb8(img))
}

fn boundary_box_config(width: u32, height: u32, base_width: u32, base_height: u32) -> (usize, u64) {
    // Use dynamic scaling based on the ratio between original image and model input size
    let scale_width = width as f32 / base_width as f32;
    let scale_height = height as f32 / base_height as f32;
    let scale = scale_width.max(scale_height).max(0.5); // Minimum scale of 0.5

    let base_thickness = 1.0;
    let base_fontsize = 16.0;

    let thickness = (base_thickness * scale).ceil() as usize;
    let fontsize = (base_fontsize * scale).ceil() as u64;

    (thickness.max(1), fontsize.max(12))
}

pub struct Resizer {
    resizer: fast_image_resize::Resizer,
    target_width: usize,
    target_height: usize,
    scratch_pixels: Vec<u8>,
}

#[derive(Debug)]
pub struct LetterboxTransform {
    pub scale: f32,
    pub pad_x: usize,
    pub pad_y: usize,
    pub image_width: usize,
    pub image_height: usize,
}

impl LetterboxTransform {
    /// Converts model-space `(x_min, y_min, x_max, y_max)` coordinates back to
    /// original image coordinates, clamped to `[0, image_width]` / `[0, image_height]`
    /// with `x_min <= x_max` and `y_min <= y_max`.
    pub fn unletterbox_xyxy(
        &self,
        x_min: f32,
        y_min: f32,
        x_max: f32,
        y_max: f32,
    ) -> (usize, usize, usize, usize) {
        let pad_x = self.pad_x as f32;
        let pad_y = self.pad_y as f32;

        let x_min =
            (((x_min - pad_x) / self.scale).round().max(0.0) as usize).min(self.image_width);
        let y_min =
            (((y_min - pad_y) / self.scale).round().max(0.0) as usize).min(self.image_height);
        let x_max = (((x_max - pad_x) / self.scale).round().max(0.0) as usize)
            .clamp(x_min, self.image_width);
        let y_max = (((y_max - pad_y) / self.scale).round().max(0.0) as usize)
            .clamp(y_min, self.image_height);

        (x_min, y_min, x_max, y_max)
    }
}

impl std::fmt::Display for LetterboxTransform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let LetterboxTransform {
            scale,
            pad_x,
            pad_y,
            image_width,
            image_height,
        } = self;
        write!(
            f,
            "LetterboxTransform {{ scale: {scale}, pad_x: {pad_x}, pad_y: {pad_y}, image_width: {image_width}, image_height: {image_height} }}"
        )
    }
}

impl Resizer {
    pub fn new(target_width: usize, target_height: usize) -> anyhow::Result<Self> {
        if target_width == 0 || target_height == 0 {
            bail!("Target dimensions must be non-zero: {target_width}x{target_height}");
        }
        let resizer = fast_image_resize::Resizer::new();
        Ok(Self {
            resizer,
            target_width,
            target_height,
            scratch_pixels: Vec::new(),
        })
    }

    pub fn resize_image(
        &mut self,
        original_image: &mut Image,
        resized_image: &mut Image,
    ) -> anyhow::Result<LetterboxTransform> {
        if original_image.width == 0 || original_image.height == 0 {
            bail!(
                "Source image dimensions must be non-zero: {}x{}",
                original_image.width,
                original_image.height
            );
        }

        let src_w = original_image.width as f32;
        let src_h = original_image.height as f32;

        let dst_w = self.target_width as f32;
        let dst_h = self.target_height as f32;

        // CASE 1: no resize needed, just copy original image to output buffer
        if original_image.width == self.target_width && original_image.height == self.target_height
        {
            debug!("Image already matches target size, skipping resize and padding");

            resized_image.width = original_image.width;
            resized_image.height = original_image.height;

            resized_image.resize(original_image.pixels.len());
            resized_image.pixels.copy_from_slice(&original_image.pixels);

            return Ok(LetterboxTransform {
                scale: 1.0,
                pad_x: 0,
                pad_y: 0,
                image_width: original_image.width,
                image_height: original_image.height,
            });
        }

        let scale = (dst_w / src_w).min(dst_h / src_h);

        let resized_w = (src_w * scale).round().clamp(1.0, dst_w) as usize;
        let resized_h = (src_h * scale).round().clamp(1.0, dst_h) as usize;

        let pad_x = (self.target_width - resized_w) / 2;
        let pad_y = (self.target_height - resized_h) / 2;

        debug!(
            "Scaling image from {}x{} to {}x{}, padding x={}, y={}, scale={}",
            original_image.width, original_image.height, resized_w, resized_h, pad_x, pad_y, scale
        );

        let src_image = fast_image_resize::images::Image::from_slice_u8(
            original_image.width as u32,
            original_image.height as u32,
            &mut original_image.pixels,
            fast_image_resize::PixelType::U8x3,
        )?;

        resized_image.width = self.target_width;
        resized_image.height = self.target_height;
        resized_image.resize(self.target_width * self.target_height * 3);

        // CASE 2: no padding -> direct resize
        if pad_x == 0
            && pad_y == 0
            && resized_w == self.target_width
            && resized_h == self.target_height
        {
            debug!("No padding required, resizing directly into output buffer");

            let mut dst_image = fast_image_resize::images::Image::from_slice_u8(
                self.target_width as u32,
                self.target_height as u32,
                &mut resized_image.pixels,
                fast_image_resize::PixelType::U8x3,
            )?;

            self.resizer.resize(&src_image, &mut dst_image, None)?;

            return Ok(LetterboxTransform {
                scale,
                pad_x: 0,
                pad_y: 0,
                image_width: original_image.width,
                image_height: original_image.height,
            });
        }

        // CASE 3: with padding -> resize into reusable scratch buffer and blit into letterbox canvas
        resized_image.pixels.fill(0);
        let dst_stride = self.target_width * 3;
        let scratch_len = resized_w * resized_h * 3;
        self.scratch_pixels.resize(scratch_len, 0);

        let mut resized_small = fast_image_resize::images::Image::from_slice_u8(
            resized_w as u32,
            resized_h as u32,
            &mut self.scratch_pixels[..scratch_len],
            fast_image_resize::PixelType::U8x3,
        )?;

        self.resizer.resize(&src_image, &mut resized_small, None)?;

        let src_stride = resized_w * 3;

        for y in 0..resized_h {
            let src_offset = y * src_stride;
            let dst_offset = ((y + pad_y) * dst_stride) + (pad_x * 3);

            resized_image.pixels[dst_offset..dst_offset + src_stride]
                .copy_from_slice(&self.scratch_pixels[src_offset..src_offset + src_stride]);
        }

        Ok(LetterboxTransform {
            scale,
            pad_x,
            pad_y,
            image_width: original_image.width,
            image_height: original_image.height,
        })
    }
}

pub fn draw_boundary_boxes_on_encoded_image(
    data: Bytes,
    predictions: &[Prediction],
    base_width: u32,
    base_height: u32,
) -> anyhow::Result<Bytes> {
    let mut image = Image::default();
    decode_jpeg(None, data, &mut image)?;
    let dynamic_image_with_boundary_box = create_dynamic_image_maybe_with_boundary_box(
        Some(predictions),
        &image,
        base_width,
        base_height,
    )?;
    let mut encoded_image = Vec::new();
    let encoder = Encoder::new(&mut encoded_image, 100);
    encoder.encode(
        dynamic_image_with_boundary_box
            .as_rgb8()
            .ok_or_else(|| anyhow::anyhow!("Failed to convert image to RGB8"))?,
        dynamic_image_with_boundary_box.width() as u16,
        dynamic_image_with_boundary_box.height() as u16,
        ColorType::Rgb,
    )?;
    Ok(Bytes::from(encoded_image))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_solid_image(width: usize, height: usize, rgb: [u8; 3]) -> Image {
        let mut pixels = Vec::with_capacity(width * height * 3);
        for _ in 0..(width * height) {
            pixels.extend_from_slice(&rgb);
        }
        Image {
            name: None,
            width,
            height,
            pixels,
        }
    }

    #[test]
    fn resizer_exact_match_copies_without_padding() {
        let mut resizer = Resizer::new(8, 8).unwrap();
        let mut src = make_solid_image(8, 8, [10, 20, 30]);
        let mut dst = Image::default();

        let tf = resizer.resize_image(&mut src, &mut dst).unwrap();
        assert_eq!(tf.scale, 1.0);
        assert_eq!(tf.pad_x, 0);
        assert_eq!(tf.pad_y, 0);
        assert_eq!(tf.image_width, 8);
        assert_eq!(tf.image_height, 8);
        assert_eq!(dst.width, 8);
        assert_eq!(dst.height, 8);
        assert_eq!(dst.pixels, src.pixels);
    }

    #[test]
    fn resizer_same_aspect_ratio_scales_without_padding() {
        let mut resizer = Resizer::new(8, 8).unwrap();
        let mut src = make_solid_image(16, 16, [200, 100, 50]);
        let mut dst = Image::default();

        let tf = resizer.resize_image(&mut src, &mut dst).unwrap();
        assert!((tf.scale - 0.5).abs() < 1e-6);
        assert_eq!(tf.pad_x, 0);
        assert_eq!(tf.pad_y, 0);
        assert_eq!(dst.width, 8);
        assert_eq!(dst.height, 8);
        assert_eq!(&dst.pixels[0..3], &[200, 100, 50]);
    }

    #[test]
    fn resizer_landscape_adds_vertical_letterbox_padding() {
        let mut resizer = Resizer::new(8, 8).unwrap();
        let mut src = make_solid_image(16, 8, [120, 130, 140]);
        let mut dst = Image::default();

        let tf = resizer.resize_image(&mut src, &mut dst).unwrap();
        assert!((tf.scale - 0.5).abs() < 1e-6);
        assert_eq!(tf.pad_x, 0);
        assert_eq!(tf.pad_y, 2);

        // Top and bottom 2 rows are black padding
        for y in [0, 1, 6, 7] {
            for x in 0..8 {
                let offset = (y * 8 + x) * 3;
                assert_eq!(&dst.pixels[offset..offset + 3], &[0, 0, 0]);
            }
        }
        // Center rows contain image content
        for y in 2..6 {
            for x in 0..8 {
                let offset = (y * 8 + x) * 3;
                assert_eq!(&dst.pixels[offset..offset + 3], &[120, 130, 140]);
            }
        }
    }

    #[test]
    fn resizer_portrait_adds_horizontal_letterbox_padding() {
        let mut resizer = Resizer::new(8, 8).unwrap();
        let mut src = make_solid_image(8, 16, [70, 80, 90]);
        let mut dst = Image::default();

        let tf = resizer.resize_image(&mut src, &mut dst).unwrap();
        assert!((tf.scale - 0.5).abs() < 1e-6);
        assert_eq!(tf.pad_x, 2);
        assert_eq!(tf.pad_y, 0);

        for y in 0..8 {
            for x in [0, 1, 6, 7] {
                let offset = (y * 8 + x) * 3;
                assert_eq!(&dst.pixels[offset..offset + 3], &[0, 0, 0]);
            }
            for x in 2..6 {
                let offset = (y * 8 + x) * 3;
                assert_eq!(&dst.pixels[offset..offset + 3], &[70, 80, 90]);
            }
        }
    }

    #[test]
    fn unletterbox_xyxy_maps_and_clamps_safely() {
        let tf = LetterboxTransform {
            scale: 0.5,
            pad_x: 0,
            pad_y: 140,
            image_width: 1280,
            image_height: 720,
        };

        // Normal box in model space -> original space
        assert_eq!(
            tf.unletterbox_xyxy(100.0, 190.0, 300.0, 390.0),
            (200, 100, 600, 500)
        );

        // Box extending into top/bottom padding is clamped to image bounds
        assert_eq!(
            tf.unletterbox_xyxy(-20.0, 100.0, 700.0, 600.0),
            (0, 0, 1280, 720)
        );

        // Box completely inside bottom/right padding never produces x_min > x_max or y_min > y_max
        let (x_min, y_min, x_max, y_max) = tf.unletterbox_xyxy(700.0, 550.0, 720.0, 600.0);
        assert!(x_min <= x_max && x_max <= tf.image_width);
        assert!(y_min <= y_max && y_max <= tf.image_height);
    }
}
