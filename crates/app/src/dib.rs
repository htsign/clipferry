//! 届いた画像の展開と PNG への変換
//! DIB（BITMAPINFOHEADER 以降）との変換は Windows のクリップボードだけで使う

#[cfg(any(windows, test))]
use image::DynamicImage;
#[cfg(any(windows, test))]
use image::codecs::bmp::BmpDecoder;
use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ImageEncoder, ImageReader, ImageResult, Limits, RgbaImage};
use std::io::Cursor;

/// 届いた画像を開く。展開後の大きさに上限を設ける
pub fn decode(b: &[u8]) -> ImageResult<RgbaImage> {
    let mut r = ImageReader::new(Cursor::new(b)).with_guessed_format()?;
    let mut l = Limits::default();
    l.max_image_width = Some(20_000);
    l.max_image_height = Some(20_000);
    l.max_alloc = Some(1 << 30);
    r.limits(l);
    Ok(r.decode()?.into_rgba8())
}

pub fn encode_png(img: &RgbaImage) -> ImageResult<Vec<u8>> {
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgba8,
        )?;
    Ok(out)
}

/// CF_DIB の透明度は信用できない（0 で埋めるアプリが多い）ため、不透明として扱う
#[cfg(any(windows, test))]
pub fn to_png(dib: &[u8]) -> ImageResult<Vec<u8>> {
    let img = DynamicImage::from_decoder(BmpDecoder::new_without_file_header(Cursor::new(dib))?)?
        .into_rgb8();
    let mut out = Vec::new();
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Adaptive)
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )?;
    Ok(out)
}

/// 32 ビットの CF_DIB。透明な部分は白にする
#[cfg(any(windows, test))]
pub fn from_rgba(img: &RgbaImage) -> Vec<u8> {
    let (w, h) = img.dimensions();
    let mut out = Vec::with_capacity(40 + (w * h * 4) as usize);
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes()); // 正の値は下の行から並ぶことを表す
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(w * h * 4).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for row in img.rows().rev() {
        for p in row {
            let [r, g, b, a] = p.0;
            let on_white = |c: u8| {
                ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a)) + 127) / 255) as u8
            };
            out.extend_from_slice(&[on_white(b), on_white(g), on_white(r), 255]);
        }
    }
    out
}

/// PNG の後ろに付いた余りを落とす。GlobalSize は切り上げた大きさを返すことがある
pub fn trim_png(b: &[u8]) -> Option<&[u8]> {
    let mut at = 8;
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    loop {
        let len = u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize;
        let end = at.checked_add(12)?.checked_add(len)?;
        let kind = b.get(at + 4..at + 8)?;
        if end > b.len() {
            return None;
        }
        if kind == b"IEND" {
            return Some(&b[..end]);
        }
        at = end;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn sample() -> RgbaImage {
        RgbaImage::from_fn(5, 3, |x, y| Rgba([x as u8 * 50, y as u8 * 80, 200, 255]))
    }

    #[test]
    fn dib_と_png_を往復できる() {
        let img = sample();
        let png = to_png(&from_rgba(&img)).unwrap();
        assert_eq!(decode(&png).unwrap(), img);
    }

    #[test]
    fn 透明部分は白になる() {
        let img = RgbaImage::from_pixel(1, 1, Rgba([10, 20, 30, 0]));
        assert_eq!(&from_rgba(&img)[40..], &[255, 255, 255, 255]);
    }

    #[test]
    fn png_の余りを落とす() {
        let png = encode_png(&sample()).unwrap();
        let mut long = png.clone();
        long.extend_from_slice(&[0; 13]);
        assert_eq!(trim_png(&long), Some(&png[..]));
        assert_eq!(trim_png(&png[..png.len() - 1]), None);
        assert_eq!(trim_png(b"GIF89a"), None);
    }
}
