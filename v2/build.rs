// Pack the supplied rotor once at build time. Share one decoded texture across both fans.
fn main() {
    println!("cargo:rerun-if-env-changed=VICTUS_LLD");
    if let Ok(path) = std::env::var("VICTUS_LLD") {
        println!("cargo:rustc-link-arg=-B{path}/");
    }
    let path = "../assets/rotors/home-fan.png";
    println!("cargo:rerun-if-changed={path}");
    let mut reader = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()))
        .read_info()
        .unwrap();
    let mut raw = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut raw).unwrap();
    assert_eq!(info.color_type, png::ColorType::Rgba);
    assert_eq!(info.bit_depth, png::BitDepth::Eight);
    let (w, h) = (info.width as usize, info.height as usize);
    let size = 418;
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0u64; 4];
            let mut count = 0;
            for row in y * h / size..(y + 1) * h / size {
                for col in x * w / size..(x + 1) * w / size {
                    let p = &raw[(row * w + col) * 4..];
                    let a = p[3] as u64;
                    for k in 0..3 {
                        sum[k] += a * p[k] as u64;
                    }
                    sum[3] += a * 255;
                    count += 255;
                }
            }
            out.extend(sum.map(|v| ((v + count / 2) / count) as u8));
        }
    }
    let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(dir.join("fan.rgba"), out).unwrap();
}
