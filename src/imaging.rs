use crate::{catalog::stable_id, model::Photo};
use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageReader, Limits, RgbaImage};
use std::{
    fs,
    io::BufReader,
    path::{Path, PathBuf},
    sync::Arc,
};

pub const THUMB_EDGE: u32 = 384;
pub const PREVIEW_EDGE: u32 = 4096;
pub const DECODE_BUDGET: u64 = 256 * 1024 * 1024;

pub fn cache_key(photo: &Photo) -> String {
    stable_id(&format!(
        "v1:{}:{}:{}:{}",
        photo.id,
        photo.path.display(),
        photo.modified_ns,
        photo.file_size
    ))
}

#[derive(Clone)]
pub struct PreparedImage {
    pub image: Arc<gpui::RenderImage>,
    pub dimensions: (u32, u32),
    pub bytes: usize,
}

/// Prepare GPU channel order on the image worker, never on the UI thread.
pub fn prepare(mut pixels: RgbaImage) -> PreparedImage {
    let dimensions = pixels.dimensions();
    let bytes = pixels.as_raw().len();
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    PreparedImage {
        image: Arc::new(gpui::RenderImage::new(vec![image::Frame::new(pixels)])),
        dimensions,
        bytes,
    }
}

fn decode(path: &Path, edge: u32) -> Result<DynamicImage> {
    // JPEG's scaled IDCT avoids decoding a full camera image for a tiny tile.
    // Other codecs still use image-rs with explicit allocation limits.
    let is_jpeg = matches!(
        path.extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str(),
        "jpg" | "jpeg"
    );
    if is_jpeg {
        ensure!(
            fs::metadata(path)?.len() <= DECODE_BUDGET,
            "Compressed image exceeds the decode budget"
        );
        let bytes = fs::read(path)?;
        let mut decoder = turbojpeg::Decompressor::new()?;
        let header = decoder.read_header(&bytes)?;
        ensure!(
            header.width <= 32768 && header.height <= 32768,
            "Image dimensions exceed the decode limit"
        );
        let scaling = turbojpeg::Decompressor::supported_scaling_factors()
            .into_iter()
            .filter(|s| s.num() <= s.denom())
            .filter(|s| s.scale(header.width.max(header.height)) >= edge as usize)
            .min_by_key(|s| s.scale(header.width.max(header.height)))
            .unwrap_or(turbojpeg::ScalingFactor::ONE);
        let scaling = if header.is_lossless {
            turbojpeg::ScalingFactor::ONE
        } else {
            scaling
        };
        decoder.set_scaling_factor(scaling)?;
        decoder.set_fast_upsample(true)?;
        decoder.set_scan_limit(100)?;
        let scaled = header.scaled(scaling);
        let allocation = scaled
            .width
            .checked_mul(scaled.height)
            .and_then(|n| n.checked_mul(4))
            .context("Image dimensions overflow")?;
        ensure!(
            allocation <= DECODE_BUDGET as usize,
            "Decoded image exceeds the allocation budget"
        );
        let mut decoded = turbojpeg::Image {
            pixels: vec![0; allocation],
            width: scaled.width,
            height: scaled.height,
            pitch: scaled.width * 4,
            format: turbojpeg::PixelFormat::RGBA,
        };
        decoder.decompress(&bytes, decoded.as_deref_mut())?;
        let mut result = DynamicImage::ImageRgba8(
            RgbaImage::from_raw(scaled.width as u32, scaled.height as u32, decoded.pixels)
                .context("Invalid JPEG dimensions")?,
        );
        let orientation = image::codecs::jpeg::JpegDecoder::new(std::io::Cursor::new(&bytes))?
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        result.apply_orientation(orientation);
        return Ok(result);
    }
    let mut reader =
        ImageReader::new(BufReader::new(fs::File::open(path)?)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(DECODE_BUDGET);
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    reader.limits(limits);
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)
        .with_context(|| format!("Cannot decode {}", path.display()))?;
    image.apply_orientation(orientation);
    Ok(image)
}

fn legacy_thumbnail(photo: &Photo) -> Option<PathBuf> {
    let cache = directories::BaseDirs::new()?
        .cache_dir()
        .join("Luma/Luma/thumbnails")
        .join(format!("{}.jpg", photo.id));
    let modified = fs::metadata(&cache)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    (photo.modified_ns >= 0 && modified >= photo.modified_ns as u128).then_some(cache)
}

pub fn thumbnail(photo: &Photo, cache: &Path) -> Result<RgbaImage> {
    let destination = cache.join(format!("{}.jpg", cache_key(photo)));
    if destination.exists() {
        if let Ok(image) = decode(&destination, THUMB_EDGE) {
            return Ok(image.to_rgba8());
        }
        let _ = fs::remove_file(&destination);
    }
    let image = legacy_thumbnail(photo)
        .and_then(|cached| decode(&cached, THUMB_EDGE).ok())
        .map(Ok)
        .unwrap_or_else(|| decode(&photo.path, THUMB_EDGE))?;
    let rgba = resize_to_edge(image, THUMB_EDGE)?;
    let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
    for (src, dst) in rgba.pixels().zip(rgb.pixels_mut()) {
        let a = src[3] as u32;
        for c in 0..3 {
            dst[c] = ((src[c] as u32 * a + 245 * (255 - a) + 127) / 255) as u8;
        }
    }
    fs::create_dir_all(cache)?;
    let temporary = destination.with_extension("tmp.jpg");
    let jpeg = turbojpeg::compress(
        turbojpeg::Image {
            pixels: rgb.as_raw().as_slice(),
            width: rgb.width() as usize,
            height: rgb.height() as usize,
            pitch: rgb.width() as usize * 3,
            format: turbojpeg::PixelFormat::RGB,
        },
        85,
        turbojpeg::Subsamp::Sub2x2,
    )?;
    fs::write(&temporary, jpeg.as_ref())?;
    fs::rename(temporary, destination)?;
    Ok(DynamicImage::ImageRgb8(rgb).to_rgba8())
}

fn resize_to_edge(image: DynamicImage, edge: u32) -> Result<RgbaImage> {
    let source = image.into_rgba8();
    let longest = source.width().max(source.height());
    if longest <= edge {
        return Ok(source);
    }
    let dimension =
        |n: u32| ((n as u64 * edge as u64 + longest as u64 / 2) / longest as u64).max(1) as u32;
    let mut destination = RgbaImage::new(dimension(source.width()), dimension(source.height()));
    let options = fast_image_resize::ResizeOptions::new().resize_alg(
        fast_image_resize::ResizeAlg::Convolution(fast_image_resize::FilterType::Bilinear),
    );
    fast_image_resize::Resizer::new().resize(&source, &mut destination, &options)?;
    Ok(destination)
}

pub fn preview(path: &Path) -> Result<RgbaImage> {
    resize_to_edge(decode(path, PREVIEW_EDGE)?, PREVIEW_EDGE)
}

pub fn default_paths() -> Result<(PathBuf, PathBuf)> {
    let dirs = directories::ProjectDirs::from("app", "luma", "luma-rust")
        .context("Cannot locate application data directories")?;
    Ok((
        dirs.data_dir().to_owned(),
        dirs.cache_dir().join("thumbnails"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn thumbnail_is_small_cached_and_changes_when_source_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("image.png");
        image::RgbaImage::from_pixel(1200, 900, image::Rgba([255, 0, 0, 0]))
            .save(&path)
            .unwrap();
        let mut p = Photo {
            id: "one".into(),
            path,
            name: "one".into(),
            width: 1200,
            height: 900,
            file_size: 10,
            modified_ns: 1,
            favorite: false,
            missing: false,
            rating: 0,
        };
        let result = thumbnail(&p, &dir.path().join("cache")).unwrap();
        assert_eq!(result.dimensions(), (384, 288));
        assert!(result.get_pixel(0, 0)[1] > 240);
        let key = cache_key(&p);
        p.modified_ns = 2;
        assert_ne!(key, cache_key(&p));
    }

    #[test]
    fn preview_is_bounded_and_keeps_portrait_aspect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("portrait.jpg");
        image::RgbImage::from_pixel(120, 6000, image::Rgb([30, 100, 200]))
            .save(&path)
            .unwrap();
        let preview = preview(&path).unwrap();
        assert_eq!(preview.height(), PREVIEW_EDGE);
        assert!((preview.width() as f32 / preview.height() as f32 - 120. / 6000.).abs() < 0.001);
        let center = preview.get_pixel(preview.width() / 2, preview.height() / 2);
        assert!(
            center[2] > 190 && center[0] < 40,
            "resampling preserves colors"
        );
    }

    #[test]
    fn jpeg_preview_respects_exif_orientation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rotated.jpg");
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut bytes)
            .encode_image(&image::RgbImage::from_pixel(
                30,
                20,
                image::Rgb([200, 100, 50]),
            ))
            .unwrap();
        let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let mut oriented = vec![0xff, 0xd8, 0xff, 0xe1];
        oriented.extend_from_slice(&((exif.len() + 2) as u16).to_be_bytes());
        oriented.extend_from_slice(exif);
        oriented.extend_from_slice(&bytes[2..]);
        fs::write(&path, oriented).unwrap();
        assert_eq!(preview(&path).unwrap().dimensions(), (20, 30));
    }
}
