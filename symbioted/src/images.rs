//! Static PNG limits shared by the terminal, gateway and provider.
use anyhow::{Result, bail, ensure};
use std::io::Cursor;

pub const MAX_IMAGE: usize = 2 * 1024 * 1024;
const MAX_PIXELS: u64 = 4_194_304;

fn open_png(bytes: &[u8], strip: bool) -> Result<(png::Reader<Cursor<&[u8]>>, bool)> {
    // Only single-frame, 8-bit RGB(A) PNG. The terminal may discard known
    // metadata locally. Neither receiving endpoint accepts ancillary chunks.
    ensure!(
        (45..=MAX_IMAGE).contains(&bytes.len()),
        "invalid image size"
    );
    let mut chunks = &bytes[8..];
    let mut count = 0;
    let mut metadata = false;
    loop {
        ensure!(chunks.len() >= 12 && count < 1024, "invalid PNG");
        let n = u32::from_be_bytes(chunks[..4].try_into()?) as usize;
        ensure!(n <= chunks.len() - 12, "short PNG");
        match &chunks[4..8] {
            b"IHDR" if count == 0 && n == 13 => (),
            b"IDAT" if count > 0 => (),
            b"tEXt" | b"iTXt" | b"zTXt" | b"eXIf" | b"tIME" | b"pHYs" | b"iCCP" | b"sRGB"
            | b"gAMA" | b"cHRM"
                if strip && count > 0 =>
            {
                metadata = true
            }
            b"IEND" if n == 0 && chunks.len() == 12 && count > 1 => break,
            _ => bail!("unsupported PNG chunk"),
        }
        chunks = &chunks[n + 12..];
        count += 1;
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_limits(png::Limits {
        bytes: 4 * 1024 * 1024,
    });
    let reader = decoder.read_info()?;
    let info = reader.info();
    ensure!(
        info.width <= 4096
            && info.height <= 4096
            && u64::from(info.width) * u64::from(info.height) <= MAX_PIXELS
            && matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
            && info.bit_depth == png::BitDepth::Eight
            && !info.interlaced,
        "unsupported image"
    );
    Ok((reader, metadata))
}

#[cfg(any(feature = "gateway", feature = "remote-provider", test))]
pub(crate) fn reader(bytes: &[u8]) -> Result<png::Reader<Cursor<&[u8]>>> {
    Ok(open_png(bytes, false)?.0)
}

/// Preserve every pixel on the initiating terminal. Strip metadata even
/// when this increases encoded size. No scaling or palette reduction.
#[cfg(feature = "image-client")]
pub fn compress(original: Vec<u8>) -> Result<Vec<u8>> {
    let (mut input, metadata) = open_png(&original, true)?;
    let mut pixels = vec![
        0;
        input
            .output_buffer_size()
            .ok_or_else(|| anyhow::anyhow!("invalid image"))?
    ];
    let frame = input.next_frame(&mut pixels)?;
    input.finish()?;
    let mut result = Vec::new();
    let mut encoder = png::Encoder::new(&mut result, frame.width, frame.height);
    encoder.set_color(frame.color_type);
    encoder.set_depth(frame.bit_depth);
    encoder.set_compression(png::Compression::Balanced);
    encoder.set_filter(png::Filter::NoFilter);
    encoder.write_header()?.write_image_data(&pixels)?;
    Ok(if metadata || result.len() < original.len() {
        ensure!(result.len() <= MAX_IMAGE, "encoded image too large");
        result
    } else {
        original
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(w: u32, h: u32) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut enc = png::Encoder::new(&mut bytes, w, h);
        enc.set_color(png::ColorType::Rgb);
        enc.set_compression(png::Compression::NoCompression);
        enc.write_header()?
            .write_image_data(&vec![19; w as usize * h as usize * 3])?;
        Ok(bytes)
    }

    #[test]
    fn rejects_excess_dimensions_file_size_metadata_and_truncation() -> Result<()> {
        assert!(reader(&fixture(4097, 1)?).is_err());
        assert!(reader(&vec![0; MAX_IMAGE + 1]).is_err());
        let mut png = fixture(40, 30)?;
        reader(&png)?;
        assert!(reader(&png[..png.len() - 1]).is_err());
        png.extend_from_slice(b"private");
        assert!(reader(&png).is_err());
        let mut extra = fixture(40, 30)?;
        extra[37..41].copy_from_slice(b"tEXt");
        assert!(reader(&extra).is_err());
        Ok(())
    }

    #[cfg(feature = "image-client")]
    #[test]
    fn lossless_and_bounded() -> Result<()> {
        let mut annotated = Vec::new();
        let mut encoder = png::Encoder::new(&mut annotated, 4, 4);
        encoder.set_color(png::ColorType::Rgb);
        encoder.add_text_chunk("Comment".into(), "private".into())?;
        encoder.write_header()?.write_image_data(&[42; 48])?;
        assert!(reader(&annotated).is_err());
        reader(&compress(annotated)?)?;
        let input = fixture(400, 300)?;
        let size = input.len();
        let packed = compress(input)?;
        assert!(packed.len() < size);
        let mut pixels = vec![0; 400 * 300 * 3];
        reader(&packed)?.next_frame(&mut pixels)?;
        assert!(pixels.iter().all(|v| *v == 19));
        assert!(compress(packed.clone())?.len() <= packed.len());
        Ok(())
    }
}
