//! Shared blue usage mark for the tray and the Windows executable.
pub fn rgba(size: u32) -> Vec<u8> {
    let scale = size as f32 / 64.;
    let pixels = |v: f32| (v * scale).round() as i32;
    let side = size as i32;
    // Snap the three bars to whole pixels even for small taskbar icons.
    let width = pixels(9.5);
    let center = (side - width) / 2;
    let step = pixels(15.);
    let bars = [
        (center - step, pixels(34.)),
        (center, pixels(17.)),
        (center + step, pixels(25.)),
    ];
    let bottom = pixels(48.);
    let radius = 16. * scale;
    let corner_distance = |p: i32| ((p as f32 + 0.5 - 32. * scale).abs() - radius).max(0.);
    let mut rgba = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..side {
        for x in 0..side {
            let bar = y < bottom
                && bars
                    .iter()
                    .any(|&(left, top)| y >= top && (left..left + width).contains(&x));
            if bar {
                rgba.extend([255, 255, 255, 255]);
            } else {
                let distance = corner_distance(x).hypot(corner_distance(y));
                let alpha = (radius + 0.5 - distance).clamp(0., 1.);
                rgba.extend([39, 102, 218, (alpha * 255.).round() as u8]);
            }
        }
    }
    rgba
}

#[test]
fn the_mark_keeps_three_distinct_bars_at_small_sizes() {
    for size in [16, 20, 24, 32, 64] {
        let data = rgba(size);
        assert_eq!(data.len(), (size * size * 4) as usize);
        assert_eq!(data[3], 0);
        let row = data
            .chunks_exact(size as usize * 4)
            .nth((size * 5 / 8) as usize)
            .unwrap();
        let (pixels, _) = row.as_chunks::<4>();
        let bars = pixels
            .windows(2)
            .filter(|pair| pair[0][0] == 39 && pair[1][0] == 255)
            .count();
        assert_eq!(bars, 3, "{size}px");
    }
}
