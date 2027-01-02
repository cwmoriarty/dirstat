//! Native macOS ImageIO decoder for HEIC, HEIF, AVIF, and camera RAW files
//! (DNG, CR2, CR3, NEF, ARW, ORF, RAF, RW2) using zero third-party crates.

#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr;

use image::{DynamicImage, RgbImage};

type CFTypeRef = *const c_void;
type CFDataRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFNumberRef = *const c_void;
type CFStringRef = *const c_void;
type CFBooleanRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFIndex = isize;

type CGImageSourceRef = *const c_void;
type CGImageRef = *const c_void;
type CGColorSpaceRef = *const c_void;
type CGContextRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

const K_CF_NUMBER_SINT32_TYPE: CFIndex = 3;
const K_CF_NUMBER_SINT64_TYPE: CFIndex = 4;
const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
const K_CG_BITMAP_BYTE_ORDER_32_BIG: u32 = 4 << 12;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFDataCreate(allocator: CFAllocatorRef, bytes: *const u8, length: CFIndex) -> CFDataRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: CFIndex,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFNumberGetValue(number: CFNumberRef, the_type: CFIndex, value_ptr: *mut c_void) -> u8;
    fn CFRelease(cf: CFTypeRef);
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    fn CGColorSpaceRelease(space: CGColorSpaceRef);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    fn CGContextDrawImage(ctx: CGContextRef, rect: CGRect, image: CGImageRef);
    fn CGContextRelease(ctx: CGContextRef);
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageRelease(image: CGImageRef);
}

#[link(name = "ImageIO", kind = "framework")]
unsafe extern "C" {
    static kCGImageSourceCreateThumbnailFromImageAlways: CFStringRef;
    static kCGImageSourceCreateThumbnailWithTransform: CFStringRef;
    static kCGImageSourceThumbnailMaxPixelSize: CFStringRef;
    static kCGImageSourceShouldCacheImmediately: CFStringRef;
    static kCGImagePropertyPixelWidth: CFStringRef;
    static kCGImagePropertyPixelHeight: CFStringRef;
    static kCGImagePropertyOrientation: CFStringRef;

    fn CGImageSourceCreateWithData(data: CFDataRef, options: CFDictionaryRef) -> CGImageSourceRef;
    fn CGImageSourceCopyPropertiesAtIndex(
        isrc: CGImageSourceRef,
        index: usize,
        options: CFDictionaryRef,
    ) -> CFDictionaryRef;
    fn CGImageSourceCreateThumbnailAtIndex(
        isrc: CGImageSourceRef,
        index: usize,
        options: CFDictionaryRef,
    ) -> CGImageRef;
}

struct CfGuard(CFTypeRef);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Guard owns a retained CoreFoundation object reference.
            unsafe { CFRelease(self.0) };
        }
    }
}

struct CgImageGuard(CGImageRef);
impl Drop for CgImageGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Guard owns a retained CGImageRef.
            unsafe { CGImageRelease(self.0) };
        }
    }
}

struct CgColorSpaceGuard(CGColorSpaceRef);
impl Drop for CgColorSpaceGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Guard owns a retained CGColorSpaceRef.
            unsafe { CGColorSpaceRelease(self.0) };
        }
    }
}

struct CgContextGuard(CGContextRef);
impl Drop for CgContextGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Guard owns a retained CGContextRef.
            unsafe { CGContextRelease(self.0) };
        }
    }
}

/// Decoded macOS ImageIO image with original (orientation-adjusted) dimensions.
pub struct ImageIoDecoded {
    pub image: DynamicImage,
    pub original_width: u32,
    pub original_height: u32,
}

fn dict_get_i64(dict: CFDictionaryRef, key: CFStringRef) -> Option<i64> {
    if dict.is_null() || key.is_null() {
        return None;
    }
    // SAFETY: `dict` and `key` are valid non-null CF references.
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() {
        return None;
    }
    let mut out = 0i64;
    // SAFETY: `val` is a CFNumber value from ImageIO properties dictionary.
    let ok = unsafe {
        CFNumberGetValue(
            val,
            K_CF_NUMBER_SINT64_TYPE,
            &mut out as *mut i64 as *mut c_void,
        )
    };
    (ok != 0).then_some(out)
}

/// Decodes an image buffer via macOS ImageIO (supporting HEIC, HEIF, AVIF, DNG/RAW, JPEG, PNG,
/// WebP, TIFF), applying EXIF orientation automatically and capping the decoded pixel buffer to
/// `max_pixel_dim` on the long edge while preserving the exact original pixel dimensions.
pub fn decode_with_imageio(bytes: &[u8], max_pixel_dim: u32) -> Result<ImageIoDecoded, String> {
    if bytes.is_empty() {
        return Err("empty image buffer".to_string());
    }
    let max_dim = max_pixel_dim.clamp(64, 4096) as i32;

    // SAFETY: `bytes` is a valid slice; all retained CF/CG objects are wrapped in RAII Drop guards.
    unsafe {
        let cf_data = CFDataCreate(kCFAllocatorDefault, bytes.as_ptr(), bytes.len() as CFIndex);
        if cf_data.is_null() {
            return Err("ImageIO: CFDataCreate failed".to_string());
        }
        let _data_guard = CfGuard(cf_data);

        let src = CGImageSourceCreateWithData(cf_data, ptr::null());
        if src.is_null() {
            return Err("ImageIO: CGImageSourceCreateWithData failed".to_string());
        }
        let _src_guard = CfGuard(src);

        let mut orig_w = 0u32;
        let mut orig_h = 0u32;
        let props = CGImageSourceCopyPropertiesAtIndex(src, 0, ptr::null());
        if !props.is_null() {
            let _props_guard = CfGuard(props);
            let raw_w = dict_get_i64(props, kCGImagePropertyPixelWidth)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let raw_h = dict_get_i64(props, kCGImagePropertyPixelHeight)
                .and_then(|v| u32::try_from(v).ok())
                .unwrap_or(0);
            let orient = dict_get_i64(props, kCGImagePropertyOrientation).unwrap_or(1);
            if matches!(orient, 5..=8) {
                orig_w = raw_h;
                orig_h = raw_w;
            } else {
                orig_w = raw_w;
                orig_h = raw_h;
            }
        }

        let max_num = CFNumberCreate(
            kCFAllocatorDefault,
            K_CF_NUMBER_SINT32_TYPE,
            &max_dim as *const i32 as *const c_void,
        );
        if max_num.is_null() {
            return Err("ImageIO: CFNumberCreate failed".to_string());
        }
        let _num_guard = CfGuard(max_num);

        let keys: [CFTypeRef; 4] = [
            kCGImageSourceCreateThumbnailFromImageAlways,
            kCGImageSourceCreateThumbnailWithTransform,
            kCGImageSourceThumbnailMaxPixelSize,
            kCGImageSourceShouldCacheImmediately,
        ];
        let vals: [CFTypeRef; 4] = [kCFBooleanTrue, kCFBooleanTrue, max_num, kCFBooleanTrue];
        let opts = CFDictionaryCreate(
            kCFAllocatorDefault,
            keys.as_ptr(),
            vals.as_ptr(),
            4,
            &kCFTypeDictionaryKeyCallBacks as *const c_void,
            &kCFTypeDictionaryValueCallBacks as *const c_void,
        );
        if opts.is_null() {
            return Err("ImageIO: CFDictionaryCreate failed".to_string());
        }
        let _opts_guard = CfGuard(opts);

        let cg_img = CGImageSourceCreateThumbnailAtIndex(src, 0, opts);
        if cg_img.is_null() {
            return Err("ImageIO: unable to decode image".to_string());
        }
        let _img_guard = CgImageGuard(cg_img);

        let w = CGImageGetWidth(cg_img);
        let h = CGImageGetHeight(cg_img);
        if w == 0 || h == 0 || w > 8192 || h > 8192 {
            return Err(format!("ImageIO: invalid decoded dimensions {w}x{h}"));
        }

        let rgba_len = w
            .checked_mul(h)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| "ImageIO: buffer size overflow".to_string())?;
        let mut rgba = vec![0u8; rgba_len];

        let color_space = CGColorSpaceCreateDeviceRGB();
        if color_space.is_null() {
            return Err("ImageIO: CGColorSpaceCreateDeviceRGB failed".to_string());
        }
        let _cs_guard = CgColorSpaceGuard(color_space);

        let ctx = CGBitmapContextCreate(
            rgba.as_mut_ptr() as *mut c_void,
            w,
            h,
            8,
            w * 4,
            color_space,
            K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST | K_CG_BITMAP_BYTE_ORDER_32_BIG,
        );
        if ctx.is_null() {
            return Err("ImageIO: CGBitmapContextCreate failed".to_string());
        }
        let _ctx_guard = CgContextGuard(ctx);

        let rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: w as f64,
                height: h as f64,
            },
        };
        CGContextDrawImage(ctx, rect, cg_img);

        let mut rgb = Vec::with_capacity(w * h * 3);
        for px in rgba.as_chunks::<4>().0 {
            rgb.push(px[0]);
            rgb.push(px[1]);
            rgb.push(px[2]);
        }
        let rgb_img = RgbImage::from_raw(w as u32, h as u32, rgb)
            .ok_or_else(|| "ImageIO: failed to construct RGB image".to_string())?;

        Ok(ImageIoDecoded {
            image: DynamicImage::ImageRgb8(rgb_img),
            original_width: if orig_w > 0 { orig_w } else { w as u32 },
            original_height: if orig_h > 0 { orig_h } else { h as u32 },
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use image::{ImageBuffer, Rgb};

    use super::*;

    #[test]
    fn imageio_decodes_png_and_preserves_original_dimensions() {
        let src = DynamicImage::ImageRgb8(ImageBuffer::from_fn(240, 120, |x, y| {
            Rgb([(x % 256) as u8, (y % 256) as u8, 128])
        }));
        let mut png_bytes = Vec::new();
        src.write_to(&mut Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();

        let decoded = decode_with_imageio(&png_bytes, 120).expect("ImageIO decode PNG");
        assert_eq!(decoded.original_width, 240);
        assert_eq!(decoded.original_height, 120);
        assert_eq!(decoded.image.width(), 120);
        assert_eq!(decoded.image.height(), 60);
    }
}
