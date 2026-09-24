//! Static bitmap image documents.
//!
//! `ImageDocument` is the bitmap counterpart to symbol and vector graphic
//! documents. It stores decoded RGBA image variants with explicit density
//! metadata so the renderer can choose the right texture for the active display
//! scale.

use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::layout::Size;

static NEXT_IMAGE_ID: AtomicU64 = AtomicU64::new(1);

/// Texture sampling policy for image primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ImageSampling {
    /// Bilinear interpolation for normal UI images.
    #[default]
    Linear,
    /// Nearest-neighbor interpolation for pixel art or exact-pixel previews.
    Nearest,
}

/// How an image should fit inside its layout box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ImageFit {
    /// Preserve aspect ratio and fit fully inside the box.
    #[default]
    Contain,
    /// Preserve aspect ratio and cover the whole box, cropping overflow.
    Cover,
    /// Stretch to fill the box without preserving aspect ratio.
    Fill,
    /// Draw at intrinsic logical size from the top-left of the box.
    None,
}

/// One decoded bitmap density variant.
#[derive(Debug, Clone)]
pub struct ImageVariant {
    id: u64,
    width: u32,
    height: u32,
    scale_factor: f32,
    rgba8: Arc<[u8]>,
}

impl ImageVariant {
    /// Create a decoded RGBA image variant.
    pub fn from_bytes(
        width: u32,
        height: u32,
        scale_factor: f32,
        rgba8: impl Into<Vec<u8>>,
    ) -> Result<Self, ImageError> {
        validate_dimensions(width, height)?;
        validate_scale_factor(scale_factor)?;
        let rgba8 = rgba8.into();
        validate_rgba_len(width, height, rgba8.len())?;
        Ok(Self {
            id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            width,
            height,
            scale_factor,
            rgba8: Arc::from(rgba8.into_boxed_slice()),
        })
    }

    /// Stable in-process image variant id used for texture atlas caching.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Pixel width.
    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Pixel height.
    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Display density represented by this image.
    #[inline]
    pub const fn scale_factor(&self) -> f32 {
        self.scale_factor
    }

    /// Decoded RGBA8 pixels.
    #[inline]
    pub fn rgba8(&self) -> &[u8] {
        &self.rgba8
    }

    /// Logical point size for this variant.
    #[inline]
    pub fn logical_size(&self) -> Size {
        Size::new(
            self.width as f32 / self.scale_factor,
            self.height as f32 / self.scale_factor,
        )
    }
}

/// Decoded image document with one or more density variants.
#[derive(Debug, Clone)]
pub struct ImageDocument {
    id: u64,
    size: Size,
    variants: Vec<Arc<ImageVariant>>,
    accessibility_label: Option<String>,
}

impl ImageDocument {
    /// Build a document from decoded RGBA bytes.
    pub fn from_bytes(
        width: u32,
        height: u32,
        scale_factor: f32,
        rgba8: impl Into<Vec<u8>>,
    ) -> Result<Self, ImageError> {
        Self::from_variants(vec![ImageVariant::from_bytes(
            width,
            height,
            scale_factor,
            rgba8,
        )?])
    }

    /// Build a document from explicit density variants.
    pub fn from_variants(variants: Vec<ImageVariant>) -> Result<Self, ImageError> {
        let Some(first) = variants.first() else {
            return Err(ImageError::EmptyDocument);
        };
        let size = first.logical_size();
        let variants = variants.into_iter().map(Arc::new).collect();
        Ok(Self {
            id: NEXT_IMAGE_ID.fetch_add(1, Ordering::Relaxed),
            size,
            variants,
            accessibility_label: None,
        })
    }

    /// Stable in-process document id.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Intrinsic logical image size.
    #[inline]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Density variants.
    #[inline]
    pub fn variants(&self) -> &[Arc<ImageVariant>] {
        &self.variants
    }

    /// Pick the smallest variant at or above the requested display scale,
    /// falling back to the largest available variant.
    pub fn select_variant(&self, display_scale: f32) -> Arc<ImageVariant> {
        let display_scale = if display_scale.is_finite() && display_scale > 0.0 {
            display_scale
        } else {
            1.0
        };

        self.variants
            .iter()
            .filter(|variant| variant.scale_factor() >= display_scale)
            .min_by(|a, b| a.scale_factor().total_cmp(&b.scale_factor()))
            .cloned()
            .unwrap_or_else(|| {
                self.variants
                    .iter()
                    .max_by(|a, b| a.scale_factor().total_cmp(&b.scale_factor()))
                    .expect("image document must contain at least one variant")
                    .clone()
            })
    }

    /// Set an accessibility label.
    #[inline]
    pub fn with_accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Accessibility label, if provided.
    #[inline]
    pub fn accessibility_label(&self) -> Option<&str> {
        self.accessibility_label.as_deref()
    }
}

/// Image document construction errors.
#[derive(Debug, Clone, PartialEq)]
pub enum ImageError {
    /// No variants were supplied.
    EmptyDocument,
    /// Width or height is zero.
    EmptyDimensions,
    /// Scale factor is zero, negative, NaN, or infinite.
    InvalidScaleFactor,
    /// RGBA byte length did not match width * height * 4.
    InvalidRgbaLength {
        /// Expected byte length.
        expected: usize,
        /// Actual byte length.
        actual: usize,
    },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyDocument => f.write_str("image document has no variants"),
            Self::EmptyDimensions => f.write_str("image dimensions must be non-zero"),
            Self::InvalidScaleFactor => {
                f.write_str("image scale factor must be finite and greater than zero")
            }
            Self::InvalidRgbaLength { expected, actual } => write!(
                f,
                "invalid RGBA byte length: expected {expected} bytes, got {actual}"
            ),
        }
    }
}

impl Error for ImageError {}

fn validate_dimensions(width: u32, height: u32) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        Err(ImageError::EmptyDimensions)
    } else {
        Ok(())
    }
}

fn validate_scale_factor(scale_factor: f32) -> Result<(), ImageError> {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        Ok(())
    } else {
        Err(ImageError::InvalidScaleFactor)
    }
}

fn validate_rgba_len(width: u32, height: u32, actual: usize) -> Result<(), ImageError> {
    let expected = usize::try_from(width)
        .ok()
        .and_then(|width| {
            usize::try_from(height)
                .ok()
                .and_then(|height| width.checked_mul(height))
        })
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(ImageError::InvalidRgbaLength {
            expected: usize::MAX,
            actual,
        })?;

    if actual == expected {
        Ok(())
    } else {
        Err(ImageError::InvalidRgbaLength { expected, actual })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(width: u32, height: u32) -> Vec<u8> {
        vec![255; (width * height * 4) as usize]
    }

    #[test]
    fn image_document_validates_decoded_rgba_length() {
        let err = ImageDocument::from_bytes(2, 2, 1.0, vec![0; 4]).unwrap_err();

        assert_eq!(
            err,
            ImageError::InvalidRgbaLength {
                expected: 16,
                actual: 4
            }
        );
    }

    #[test]
    fn image_document_selects_density_variant_for_display_scale() {
        let one_x = ImageVariant::from_bytes(16, 16, 1.0, pixels(16, 16)).unwrap();
        let two_x = ImageVariant::from_bytes(32, 32, 2.0, pixels(32, 32)).unwrap();
        let document = ImageDocument::from_variants(vec![one_x, two_x]).unwrap();

        assert_eq!(document.select_variant(1.0).scale_factor(), 1.0);
        assert_eq!(document.select_variant(2.0).scale_factor(), 2.0);
        assert_eq!(document.select_variant(3.0).scale_factor(), 2.0);
    }

    #[test]
    fn image_variant_exposes_density_size_and_pixels() {
        let variant = ImageVariant::from_bytes(16, 8, 2.0, pixels(16, 8)).unwrap();

        assert_ne!(variant.id(), 0);
        assert_eq!(variant.width(), 16);
        assert_eq!(variant.height(), 8);
        assert_eq!(variant.scale_factor(), 2.0);
        assert_eq!(variant.logical_size(), Size::new(8.0, 4.0));
        assert_eq!(variant.rgba8().len(), 16 * 8 * 4);
    }

    #[test]
    fn image_document_exposes_id_variants_size_and_accessibility_label() {
        let variant = ImageVariant::from_bytes(16, 8, 1.0, pixels(16, 8)).unwrap();
        let document = ImageDocument::from_variants(vec![variant])
            .unwrap()
            .with_accessibility_label("Provider logo");

        assert_ne!(document.id(), 0);
        assert_eq!(document.size(), Size::new(16.0, 8.0));
        assert_eq!(document.variants().len(), 1);
        assert_eq!(document.accessibility_label(), Some("Provider logo"));
    }

    #[test]
    fn image_document_validates_empty_dimensions_scale_and_document() {
        assert_eq!(
            ImageVariant::from_bytes(0, 1, 1.0, Vec::new()).unwrap_err(),
            ImageError::EmptyDimensions
        );
        assert_eq!(
            ImageVariant::from_bytes(1, 1, f32::INFINITY, vec![0; 4]).unwrap_err(),
            ImageError::InvalidScaleFactor
        );
        assert_eq!(
            ImageDocument::from_variants(Vec::new()).unwrap_err(),
            ImageError::EmptyDocument
        );
    }

    #[test]
    fn image_document_defaults_invalid_requested_scale_to_one_x() {
        let one_x = ImageVariant::from_bytes(16, 16, 1.0, pixels(16, 16)).unwrap();
        let two_x = ImageVariant::from_bytes(32, 32, 2.0, pixels(32, 32)).unwrap();
        let document = ImageDocument::from_variants(vec![one_x, two_x]).unwrap();

        assert_eq!(document.select_variant(0.0).scale_factor(), 1.0);
        assert_eq!(document.select_variant(f32::NAN).scale_factor(), 1.0);
    }

    #[test]
    fn image_error_display_messages_are_specific() {
        assert_eq!(
            ImageError::EmptyDocument.to_string(),
            "image document has no variants"
        );
        assert_eq!(
            ImageError::EmptyDimensions.to_string(),
            "image dimensions must be non-zero"
        );
        assert_eq!(
            ImageError::InvalidScaleFactor.to_string(),
            "image scale factor must be finite and greater than zero"
        );
        assert_eq!(
            ImageError::InvalidRgbaLength {
                expected: 4,
                actual: 2
            }
            .to_string(),
            "invalid RGBA byte length: expected 4 bytes, got 2"
        );
    }

    #[test]
    fn image_variant_reports_overflowing_rgba_length() {
        let err = ImageVariant::from_bytes(u32::MAX, u32::MAX, 1.0, Vec::new()).unwrap_err();

        assert_eq!(
            err,
            ImageError::InvalidRgbaLength {
                expected: usize::MAX,
                actual: 0
            }
        );
    }
}
