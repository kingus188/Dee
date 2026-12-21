use crate::{Result, state::atomic};
use std::{env, path::Path};

// Fixed QR Model 2, version 10-L, byte mode, mask 0. No login URL goes to a renderer.
const N: usize = 57;
const SIDE: usize = N + 8;
type Matrix = [[bool; N]; N];

fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut out = 0;
    while b != 0 {
        if b & 1 != 0 {
            out ^= a;
        }
        a = (a << 1) ^ if a & 128 != 0 { 0x1d } else { 0 };
        b >>= 1;
    }
    out
}

fn parity(data: &[u8]) -> [u8; 18] {
    let mut polynomial = [0u8; 19];
    polynomial[0] = 1;
    let mut root = 1;
    for degree in 1..=18 {
        for i in (1..=degree).rev() {
            polynomial[i] ^= multiply(polynomial[i - 1], root);
        }
        root = multiply(root, 2);
    }
    let mut rem = [0u8; 18];
    for &byte in data {
        let lead = rem[0] ^ byte;
        rem.copy_within(1.., 0);
        rem[17] = 0;
        for (v, &p) in rem.iter_mut().zip(&polynomial[1..]) {
            *v ^= multiply(lead, p);
        }
    }
    rem
}

fn encode(s: &str) -> Result<Matrix> {
    if s.is_empty() || s.len() > 271 {
        return Err("unsupported QR payload length (1–271 bytes)");
    }
    let len = s.len();
    let mut data = vec![0x40 | (len >> 12) as u8, (len >> 4) as u8];
    let mut high = (len as u8) << 4;
    for &b in s.as_bytes() {
        data.push(high | (b >> 4));
        high = b << 4;
    }
    data.push(high);
    data.extend([0xec, 0x11].into_iter().cycle().take(274 - data.len()));
    let blocks = [&data[..68], &data[68..136], &data[136..205], &data[205..]];
    let ecc = blocks.map(parity);
    let mut bytes = Vec::with_capacity(346);
    for i in 0..69 {
        for block in blocks {
            if let Some(&v) = block.get(i) {
                bytes.push(v);
            }
        }
    }
    for i in 0..18 {
        for block in &ecc {
            bytes.push(block[i]);
        }
    }

    let mut cells = [[None; N]; N];
    cells[6] = std::array::from_fn(|i| Some(i % 2 == 0));
    for (i, row) in cells.iter_mut().enumerate() {
        row[6] = Some(i % 2 == 0);
    }
    for (x, y) in [(3usize, 3usize), (N - 4, 3), (3, N - 4)] {
        for (j, row) in cells.iter_mut().enumerate() {
            for (i, v) in row.iter_mut().enumerate() {
                let d = x.abs_diff(i).max(y.abs_diff(j));
                if d <= 4 {
                    *v = Some(d != 2 && d != 4);
                }
            }
        }
    }
    for (x, y) in [
        (28usize, 6usize),
        (6, 28),
        (28, 28),
        (50, 28),
        (28, 50),
        (50, 50),
    ] {
        for (j, row) in cells[y - 2..=y + 2].iter_mut().enumerate() {
            for (i, cell) in row[x - 2..=x + 2].iter_mut().enumerate() {
                *cell = Some(i.abs_diff(2).max(j.abs_diff(2)) != 1);
            }
        }
    }
    for i in 0..18 {
        let bit = Some(0x0a4d3 & (1 << i) != 0);
        let (x, y) = (N - 11 + i % 3, i / 3);
        cells[y][x] = bit;
        cells[x][y] = bit;
    }
    for i in 0..15 {
        let bit = Some(0x77c4 & (1 << i) != 0);
        match i {
            0..=5 => cells[i][8] = bit,
            6..=7 => cells[i + 1][8] = bit,
            8 => cells[8][7] = bit,
            _ => cells[8][14 - i] = bit,
        }
        if i < 8 {
            cells[8][N - 1 - i] = bit;
        } else {
            cells[N - 15 + i][8] = bit;
        }
    }
    cells[N - 8][8] = Some(true);
    let mut index = 0;
    let mut right = N - 1;
    let mut up = true;
    while right > 0 {
        if right == 6 {
            right -= 1;
        }
        for step in 0..N {
            let y = if up { N - 1 - step } else { step };
            for x in [right, right - 1] {
                if cells[y][x].is_none() {
                    let bit = bytes[index / 8] & (128 >> (index % 8)) != 0;
                    cells[y][x] = Some(bit ^ ((x + y) % 2 == 0));
                    index += 1;
                }
            }
        }
        up = !up;
        right = right.saturating_sub(2);
    }
    debug_assert_eq!(index, bytes.len() * 8);
    Ok(cells.map(|row| row.map(Option::unwrap)))
}

pub fn display(s: &str) -> Result<()> {
    let qr = encode(s)?;
    let black =
        |x: usize, y: usize| (4..4 + N).contains(&x) && (4..4 + N).contains(&y) && qr[y - 4][x - 4];
    if let Some(path) = env::var_os("WX_BOT_QR_PNG") {
        const WIDTH: usize = SIDE * 6;
        let pixels: Vec<_> = (0..WIDTH * WIDTH)
            .map(|i| {
                if black(i % WIDTH / 6, i / WIDTH / 6) {
                    0
                } else {
                    255
                }
            })
            .collect();
        let mut bytes = Vec::new();
        let encoder = png::Encoder::new(&mut bytes, WIDTH as u32, WIDTH as u32);
        let mut writer = encoder.write_header().map_err(|_| "cannot encode PNG")?;
        writer
            .write_image_data(&pixels)
            .map_err(|_| "cannot encode QR code")?;
        writer.finish().map_err(|_| "cannot finish PNG")?;
        atomic(Path::new(&path), &bytes)?;
    }
    println!("请使用微信扫码登录");
    for y in (0..SIDE).step_by(2) {
        let line: String = (0..SIDE)
            .map(|x| match (black(x, y), black(x, y + 1)) {
                (true, true) => ' ',
                (true, false) => '▄',
                (false, true) => '▀',
                (false, false) => '█',
            })
            .collect();
        println!("\x1b[97;40m{line}\x1b[0m");
    }
    Ok(())
}

#[test]
fn matches_reference_encoder() {
    use sha2::{Digest, Sha256};
    // Independent byte-mode fixtures from the workspace's @rc-component/qrcode.
    for (s, want) in [
        (
            "https://example.invalid/scan?id=123".to_owned(),
            "76608fdc6bea6d2d4307833ce370a007429da3d840785a2d9d5b43b2314d8af5",
        ),
        (
            "x".repeat(271),
            "7426a9e8f08e418dc6b0f94bcc96923503346ea16ff1708ecfcb2dd2a6bc6418",
        ),
    ] {
        let modules: Vec<_> = encode(&s)
            .unwrap()
            .into_iter()
            .flatten()
            .map(u8::from)
            .collect();
        assert_eq!(format!("{:x}", Sha256::digest(modules)), want);
    }
    assert!(encode(&"x".repeat(272)).is_err());
}
