//! Rasterize assets/logo.svg into PNGs + a Windows .ico (run from the workspace root).
fn main() {
    let svg = std::fs::read_to_string("assets/logo.svg").unwrap();
    let mut frames = vec![];
    for s in [16u32, 24, 32, 48, 64, 128, 256] {
        let img = kinora_render::scene::rasterize_svg(&svg, s).unwrap();
        let rgba = image::RgbaImage::from_raw(s, s, img.rgba.to_vec()).unwrap();
        if s == 256 || s == 64 || s == 32 {
            rgba.save(format!("assets/logo-{s}.png")).unwrap();
        }
        frames.push(rgba);
    }
    let big = kinora_render::scene::rasterize_svg(&svg, 1024).unwrap();
    image::RgbaImage::from_raw(1024, 1024, big.rgba.to_vec()).unwrap().save("assets/logo-1024.png").unwrap();
    let f = std::fs::File::create("assets/icon.ico").unwrap();
    let enc = image::codecs::ico::IcoEncoder::new(f);
    let imgs: Vec<_> = frames
        .iter()
        .map(|r| image::codecs::ico::IcoFrame::as_png(r.as_raw(), r.width(), r.height(), image::ExtendedColorType::Rgba8).unwrap())
        .collect();
    enc.encode_images(&imgs).unwrap();
    println!("ok");
}
