use std::process::Command;

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    let pixels: Vec<u8> = (0..width * height)
        .flat_map(|i| {
            [
                (i % 251) as u8,
                (i % 13 * 19) as u8,
                90,
                if i % 7 == 0 { 120 } else { 255 },
            ]
        })
        .collect();
    writer.write_image_data(&pixels).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn the_self_test_drives_a_separate_plugin_process_through_a_session() {
    let folder =
        std::env::temp_dir().join(format!("winc-annotator-session-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("sample.png");
    std::fs::write(&file, png(70, 45)).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_winc-image-annotator"))
        .arg("--selftest")
        .arg(&file)
        .env("LC_ALL", "en_US.UTF-8")
        .output()
        .unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("Both tile formats, edits, staged save and revert passed."));
}
