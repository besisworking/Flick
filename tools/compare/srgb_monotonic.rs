// Проверка (разовая, ~10 с: rustc -O srgb_monotonic.rs && ./srgb_monotonic): байт записи sRGB
// (srgb::encode, затем как GpuTexture.Pack) не убывает с яркостью на всех float32 0…1 и не
// перескакивает ступеней — на этом стоят пороги srgb::encode_thresholds.
// Проверка: байт sRGB-записи (encode, затем pack) не убывает с яркостью — тогда 255 порогов
// дают тот же байт, что эталон, для любого числа.
const ROOT_STEPS: usize = 10;
const OFFSET: f32 = 0.055;
const SCALE: f32 = 1.055;
const LINEAR_SLOPE: f32 = 12.92;
const ENCODE_EDGE: f32 = 0.003_130_8;

fn encode(x: f32) -> f32 {
    let below_one = if x < 1.0 { x } else { 1.0 };
    let v = if x > 0.0 { below_one } else { 0.0 };
    let mut y = 1.0f32;
    for _ in 0..ROOT_STEPS {
        let square = y * y;
        y = (2.0 * y + v / square) / 3.0;
    }
    let square = y * y;
    let curve = SCALE * (v * square).sqrt().sqrt() - OFFSET;
    let linear = LINEAR_SLOPE * v;
    if v <= ENCODE_EDGE { linear } else { curve }
}

fn byte(x: f32) -> u32 {
    let scaled = encode(x) * 255.0;
    let limited = if scaled < 255.0 { scaled } else { 255.0 };
    let clamped = if scaled > 0.0 { limited } else { 0.0 };
    clamped.round_ties_even() as u32
}

fn main() {
    let mut previous = 0u32;
    let mut thresholds = vec![0u32; 256];
    let mut glitches = 0u64;
    let top = 1.0f32.to_bits();
    for bits in 0..=top {
        let x = f32::from_bits(bits);
        let b = byte(x);
        if b < previous {
            glitches += 1;
            if glitches < 10 {
                println!("decrease at {x:e} ({bits:#x}): {previous} -> {b}");
            }
        }
        if b > previous {
            for k in previous + 1..=b {
                thresholds[k as usize] = bits;
            }
            previous = b;
        }
    }
    println!("glitches: {glitches}, last byte {previous}");
    println!("byte(1.0) = {}, byte(2.0) = {}, byte(-1) = {}, byte(NaN) = {}", byte(1.0), byte(2.0), byte(-1.0), byte(f32::NAN));
    let jumps = (1..256).filter(|k| k + 1 < 256 && thresholds[*k] == thresholds[k + 1]).count();
    println!("bytes skipped (two at once): {jumps}");
    println!("t[1] = {:e}, t[128] = {:e}, t[255] = {:e}", f32::from_bits(thresholds[1]), f32::from_bits(thresholds[128]), f32::from_bits(thresholds[255]));
}
