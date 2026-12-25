use super::{build_ico_from_group, decode_icon_blob, find_best_png_icon, find_ico_blob};
use image::{ImageBuffer, Rgba};
use std::collections::BTreeMap;

#[test]
fn finds_embedded_ico_blob() {
    let bytes = [
        1_u8, 2, 3, 4, 0, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0, 4, 0, 0, 0, 22, 0, 0, 0, 0xaa,
        0xbb, 0xcc, 0xdd,
    ];

    let found = find_ico_blob(&bytes);
    assert!(found.is_some());
}

#[test]
fn rejects_broken_entry_offsets() {
    let bytes = [
        0_u8, 0, 1, 0, 1, 0, 16, 16, 0, 0, 1, 0, 32, 0, 4, 0, 0, 0, 250, 0, 0, 0,
    ];
    assert!(find_ico_blob(&bytes).is_none());
}

#[test]
fn extracts_embedded_png_blob() {
    let image = ImageBuffer::from_pixel(2, 2, Rgba([255_u8, 0, 0, 255]));
    let mut png_bytes = Vec::new();
    let encoded = image::DynamicImage::ImageRgba8(image).write_to(
        &mut std::io::Cursor::new(&mut png_bytes),
        image::ImageFormat::Png,
    );
    assert!(encoded.is_ok());

    let mut payload = vec![1_u8, 2, 3, 4];
    payload.extend_from_slice(&png_bytes);
    payload.extend_from_slice(&[9_u8, 8, 7, 6]);

    let decoded = find_best_png_icon(&payload, 2);
    assert!(decoded.is_some());
    let decoded = decoded.unwrap_or_else(|| image::DynamicImage::new_rgba8(1, 1));
    assert_eq!(decoded.width(), 2);
    assert_eq!(decoded.height(), 2);
}

#[test]
fn the_closest_embedded_png_that_decodes_is_chosen() {
    let png = |side: u32| {
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
            side,
            side,
            Rgba([0_u8, 0, 255, 255]),
        ))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
        bytes
    };
    // A 3×3 whose pixel data is broken: closest to the target, but it cannot
    // be decoded, so the 4×4 is next in line and the 16×16 last.
    let mut broken = png(3);
    let idat = broken.windows(4).position(|w| w == b"IDAT").unwrap();
    broken[idat + 4] ^= 0xff;

    let mut payload = png(16);
    payload.extend_from_slice(&broken);
    payload.extend_from_slice(&png(4));

    let decoded = find_best_png_icon(&payload, 3).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (4, 4));
}

#[test]
fn rebuilds_single_entry_group_icon_from_twenty_byte_header() {
    let icon_payload = vec![1_u8, 2, 3, 4];
    let mut icons = BTreeMap::new();
    icons.insert(1_u16, icon_payload.clone());

    let mut group = Vec::new();
    group.extend_from_slice(&0_u16.to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.push(16);
    group.push(16);
    group.push(0);
    group.push(0);
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.extend_from_slice(&32_u16.to_le_bytes());
    group.extend_from_slice(&(u32::try_from(icon_payload.len()).unwrap_or(0)).to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());

    let icons = icons
        .iter()
        .map(|(id, payload)| (*id, payload.as_slice()))
        .collect();
    let rebuilt = build_ico_from_group(&group, &icons);
    assert!(rebuilt.is_some());
    let rebuilt = rebuilt.unwrap_or_default();

    assert_eq!(&rebuilt[0..2], &0_u16.to_le_bytes());
    assert_eq!(&rebuilt[2..4], &1_u16.to_le_bytes());
    assert_eq!(&rebuilt[4..6], &1_u16.to_le_bytes());
    assert_eq!(&rebuilt[22..26], &icon_payload);
}

#[test]
fn decodes_png_backed_single_entry_group_icon() {
    let image = ImageBuffer::from_pixel(2, 2, Rgba([255_u8, 0, 0, 255]));
    let mut png_bytes = Vec::new();
    let encoded = image::DynamicImage::ImageRgba8(image).write_to(
        &mut std::io::Cursor::new(&mut png_bytes),
        image::ImageFormat::Png,
    );
    assert!(encoded.is_ok());

    let mut icons = BTreeMap::new();
    icons.insert(1_u16, png_bytes.clone());

    let mut group = Vec::new();
    group.extend_from_slice(&0_u16.to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.push(2);
    group.push(2);
    group.push(0);
    group.push(0);
    group.extend_from_slice(&1_u16.to_le_bytes());
    group.extend_from_slice(&32_u16.to_le_bytes());
    group.extend_from_slice(&(u32::try_from(png_bytes.len()).unwrap_or(0)).to_le_bytes());
    group.extend_from_slice(&1_u16.to_le_bytes());

    let icons = icons
        .iter()
        .map(|(id, payload)| (*id, payload.as_slice()))
        .collect();
    let rebuilt = build_ico_from_group(&group, &icons);
    assert!(rebuilt.is_some());
    let decoded = decode_icon_blob(&rebuilt.unwrap_or_default());
    assert!(decoded.is_some());
}
