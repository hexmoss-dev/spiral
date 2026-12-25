use super::*;

#[test]
fn the_image_starts_where_the_runtime_ends() {
    let mut elf64 = vec![0; 64];
    elf64[..6].copy_from_slice(b"\x7fELF\x02\x01");
    elf64[0x28..0x30].copy_from_slice(&190_000u64.to_le_bytes());
    elf64[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
    elf64[0x3c..0x3e].copy_from_slice(&30u16.to_le_bytes());
    assert_eq!(image_offset(&elf64), Some(190_000 + 64 * 30));

    assert_eq!(image_offset(b"\x89PNG\r\n\x1a\n"), None);
    assert_eq!(image_offset(&elf64[..0x30]), None);
}

#[test]
fn a_program_ends_where_its_section_headers_do() {
    let program = std::fs::read("/proc/self/exe").unwrap();
    assert_eq!(image_offset(&program), Some(program.len() as u64));
}

#[test]
fn huge_svg_viewbox_is_bounded_to_requested_thumbnail_size() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("icon.png");
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="1000000" height="500000"><rect width="1000000" height="500000" fill="red"/></svg>"#;
    render_icon_to_png(svg, &out, 64).unwrap();
    let (w, h) = image::image_dimensions(&out).unwrap();
    assert!(w <= 64 && h <= 64 && w >= 1 && h >= 1);
}
