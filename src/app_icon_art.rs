/// Pure-Rust renderer for the Dynamic Taskbar icon (shared between `build.rs` and `app_icon.rs`).
pub fn render_icon_rgba(size: u32) -> Vec<u8> {
    let w = size.max(1) as usize;
    let mut out = vec![0u8; w * w * 4];
    let inv = 1.0 / size.max(1) as f32;

    let blend = |dst: &mut [f32; 4], r: f32, g: f32, b: f32, a: f32| {
        let a = a.clamp(0.0, 1.0);
        if a <= 0.0005 {
            return;
        }
        let inv_a = 1.0 - a;
        dst[0] = r * a + dst[0] * inv_a;
        dst[1] = g * a + dst[1] * inv_a;
        dst[2] = b * a + dst[2] * inv_a;
        dst[3] = a + dst[3] * inv_a;
    };

    let sample_at = |nx: f32, ny: f32| -> [f32; 4] {
        // Squircle outer body centered at (0.5, 0.5)
        let sq_d = squircle_sdf(nx - 0.5, ny - 0.5, 0.45, 0.45, 0.145);
        let aa = 0.018 * (32.0 * inv).max(0.5);
        let body_cov = smooth_coverage(sq_d, aa);
        if body_cov <= 0.001 {
            return [0.0; 4];
        }

        // Rich Windows 11 midnight-navy to sapphire gradient (#0D1836 -> #1D4ED8)
        let diag = (nx * 0.42 + ny * 0.72).clamp(0.0, 1.0);
        let mut r = 13.0 + 18.0 * diag + (1.0 - ny) * 14.0;
        let mut g = 24.0 + 62.0 * diag + (1.0 - ny) * 20.0;
        let mut b = 56.0 + 158.0 * diag + (1.0 - ny) * 24.0;

        // Subtle radial cyan glow behind the center dock
        let glow_dx = nx - 0.50;
        let glow_dy = ny - 0.54;
        let glow_r = (glow_dx * glow_dx + glow_dy * glow_dy).sqrt();
        let glow = (1.0 - (glow_r / 0.44)).clamp(0.0, 1.0).powi(2) * 0.42;
        r += 56.0 * glow;
        g += 165.0 * glow;
        b += 248.0 * glow;

        // Crisp subtle top-edge glass rim inside squircle
        if sq_d > -0.028 {
            let rim = ((sq_d + 0.028) / 0.028).clamp(0.0, 1.0) * (1.0 - ny * 0.45) * 0.30;
            r = r * (1.0 - rim) + 225.0 * rim;
            g = g * (1.0 - rim) + 240.0 * rim;
            b = b * (1.0 - rim) + 255.0 * rim;
        }

        let mut px = [r / 255.0, g / 255.0, b / 255.0, 1.0];

        // Frosted light bottom taskbar strip
        let tb_d = rounded_box_sdf(nx - 0.5, ny - 0.76, 0.37, 0.095, 0.06);
        let tb_cov = smooth_coverage(tb_d, aa);
        if tb_cov > 0.0 {
            let t_grad = (nx * 0.35 + (ny - 0.66) * 1.4).clamp(0.0, 1.0);
            let tr = (218.0 + 26.0 * t_grad) / 255.0;
            let tg = (232.0 + 18.0 * t_grad) / 255.0;
            let tb = (250.0 + 5.0 * t_grad) / 255.0;
            blend(&mut px, tr, tg, tb, tb_cov * 0.90);
        }

        // Floating pill cove rising from the taskbar strip
        let pill_d = rounded_box_sdf(nx - 0.5, ny - 0.48, 0.285, 0.145, 0.105);
        let pill_cov = smooth_coverage(pill_d, aa);
        if pill_cov > 0.0 {
            blend(&mut px, 16.0 / 255.0, 22.0 / 255.0, 38.0 / 255.0, pill_cov * 0.96);
            if pill_d > -0.018 {
                let edge_cov = smooth_coverage(pill_d + 0.018, aa) * pill_cov;
                blend(&mut px, 148.0 / 255.0, 196.0 / 255.0, 1.0, (1.0 - edge_cov) * pill_cov * 0.32);
            }
        }

        // Glowing cyan live-activity dot on left of the floating pill
        let dot_d = ((nx - 0.335).powi(2) + (ny - 0.48).powi(2)).sqrt() - 0.056;
        let dot_cov = smooth_coverage(dot_d, aa);
        if dot_cov > 0.0 {
            blend(&mut px, 56.0 / 255.0, 189.0 / 255.0, 248.0 / 255.0, dot_cov);
        }

        // Three crisp white audio/activity bars inside right half of the pill
        for (bx, bh) in [(0.48, 0.044), (0.56, 0.072), (0.64, 0.052)] {
            let bar_d = rounded_box_sdf(nx - bx, ny - 0.48, 0.022, bh, 0.018);
            let bar_cov = smooth_coverage(bar_d, aa * 0.8);
            if bar_cov > 0.0 {
                blend(&mut px, 242.0 / 255.0, 247.0 / 255.0, 1.0, bar_cov * 0.96);
            }
        }

        [px[0], px[1], px[2], body_cov]
    };

    for py in 0..w {
        for px in 0..w {
            let mut acc = [0.0f32; 4];
            for sy in 0..2 {
                for sx in 0..2 {
                    let nx = (px as f32 + (sx as f32 + 0.5) * 0.5) * inv;
                    let ny = (py as f32 + (sy as f32 + 0.5) * 0.5) * inv;
                    let s = sample_at(nx, ny);
                    acc[0] += s[0] * s[3];
                    acc[1] += s[1] * s[3];
                    acc[2] += s[2] * s[3];
                    acc[3] += s[3];
                }
            }
            let a = (acc[3] * 0.25).clamp(0.0, 1.0);
            let idx = (py * w + px) * 4;
            if a > 0.001 {
                let unpre = 1.0 / acc[3].max(0.001);
                out[idx] = ((acc[0] * unpre).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[idx + 1] = ((acc[1] * unpre).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[idx + 2] = ((acc[2] * unpre).clamp(0.0, 1.0) * 255.0).round() as u8;
                out[idx + 3] = (a * 255.0).round() as u8;
            }
        }
    }

    out
}

fn rounded_box_sdf(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px.abs() - (hx - r)).max(0.0);
    let qy = (py.abs() - (hy - r)).max(0.0);
    (qx * qx + qy * qy).sqrt() - r
}

fn squircle_sdf(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    rounded_box_sdf(px, py, hx, hy, r)
}

fn smooth_coverage(dist: f32, aa: f32) -> f32 {
    ((aa - dist) / (2.0 * aa)).clamp(0.0, 1.0)
}

#[allow(dead_code)]
pub fn encode_ico_bytes(sizes: &[u32]) -> Vec<u8> {
    let count = sizes.len().min(u16::MAX as usize);
    let header_len = 6 + count * 16;
    let mut out = Vec::with_capacity(header_len + 65536);

    // ICONDIR header: reserved=0, type=1 (ICO), count
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(count as u16).to_le_bytes());

    let mut images: Vec<(u32, Vec<u8>)> = Vec::with_capacity(count);
    for &size in sizes.iter().take(count) {
        let rgba = render_icon_rgba(size);
        let w = size as usize;
        let and_stride = w.div_ceil(32) * 4;
        let xor_bytes = w * w * 4;
        let and_bytes = and_stride * w;
        let mut dib = Vec::with_capacity(40 + xor_bytes + and_bytes);

        // BITMAPINFOHEADER (40 bytes, height = 2 * size for XOR + AND masks)
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&(size as i32).to_le_bytes());
        dib.extend_from_slice(&((size * 2) as i32).to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes()); // planes
        dib.extend_from_slice(&32u16.to_le_bytes()); // bpp
        dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&((xor_bytes + and_bytes) as u32).to_le_bytes());
        dib.extend_from_slice(&[0u8; 16]);

        // Bottom-up BGRA pixels
        for y in (0..w).rev() {
            for x in 0..w {
                let s = (y * w + x) * 4;
                dib.push(rgba[s + 2]);
                dib.push(rgba[s + 1]);
                dib.push(rgba[s]);
                dib.push(rgba[s + 3]);
            }
        }
        // Bottom-up 1bpp AND mask
        for y in (0..w).rev() {
            let row_start = dib.len();
            dib.resize(row_start + and_stride, 0);
            for x in 0..w {
                let alpha = rgba[(y * w + x) * 4 + 3];
                if alpha == 0 {
                    dib[row_start + x / 8] |= 1 << (7 - (x % 8));
                }
            }
        }

        images.push((size, dib));
    }

    let mut offset = header_len as u32;
    for (size, dib) in &images {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        out.push(dim); // width
        out.push(dim); // height
        out.push(0); // color count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&32u16.to_le_bytes()); // bit count
        out.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset = offset.saturating_add(dib.len() as u32);
    }

    for (_, dib) in images {
        out.extend_from_slice(&dib);
    }

    out
}
