// Те же четыре задачи, что в compare.flick (сравнение скорости, run.sh).
use std::hint::black_box;
use std::time::Instant;

fn escape(real: f32, imaginary: f32) -> u32 {
    let (mut x, mut y) = (0.0f32, 0.0f32);
    let mut count = 0u32;
    while count < 64 && x * x + y * y <= 4.0 {
        let next = x * x - y * y + real;
        y = 2.0 * x * y + imaginary;
        x = next;
        count += 1;
    }
    count
}

fn mandelbrot() -> u64 {
    let mut total = 0u64;
    for row in 0..384 {
        let imaginary = row as f32 / 192.0 - 1.0;
        for column in 0..384 {
            let real = column as f32 / 128.0 - 2.0;
            total += u64::from(escape(real, imaginary));
        }
    }
    total
}

#[derive(Clone, Copy)]
struct Vector3 {
    x: f32,
    y: f32,
    z: f32,
}

#[derive(Clone, Copy)]
struct Projectile {
    position: Vector3,
    velocity: Vector3,
    bounces: u32,
}

const PROJECTILE_COUNT: usize = 65536;

fn projectiles() -> f32 {
    let start = Projectile {
        position: Vector3 { x: 0.0, y: 1.0, z: 0.0 },
        velocity: Vector3 { x: 3.0, y: 9.0, z: 1.5 },
        bounces: 0,
    };
    let mut projectiles = vec![start; PROJECTILE_COUNT];
    let gravity = Vector3 { x: 0.0, y: -9.81, z: 0.0 };
    for _ in 0..32 {
        for p in projectiles.iter_mut() {
            let mut velocity = Vector3 {
                x: (p.velocity.x + gravity.x * 0.016) * 0.999,
                y: (p.velocity.y + gravity.y * 0.016) * 0.999,
                z: (p.velocity.z + gravity.z * 0.016) * 0.999,
            };
            let mut position = Vector3 {
                x: p.position.x + velocity.x * 0.016,
                y: p.position.y + velocity.y * 0.016,
                z: p.position.z + velocity.z * 0.016,
            };
            if position.y < 0.0 {
                position.y = 0.0 - position.y;
                velocity.y = 0.0 - velocity.y * 0.8;
                p.bounces += 1;
            }
            p.position = position;
            p.velocity = velocity;
        }
    }
    projectiles[PROJECTILE_COUNT - 1].position.x
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value >> 12;
        value ^= value << 25;
        value ^= value >> 27;
        self.0 = value;
        value.wrapping_mul(0x2545F4914F6CDD1D)
    }
}

fn sift_down(values: &mut [u32], start: usize, end: usize) {
    let placed = values[start];
    let mut hole = start;
    let last_with_two = (end - 1) / 2;
    while hole < last_with_two {
        let mut child = hole * 2 + 1;
        if values[child] < values[child + 1] {
            child += 1;
        }
        values[hole] = values[child];
        hole = child;
    }
    if end % 2 == 0 && hole == (end - 2) / 2 {
        values[hole] = values[end - 1];
        hole = end - 1;
    }
    while hole > start {
        let parent = (hole - 1) / 2;
        if values[parent] >= placed {
            break;
        }
        values[hole] = values[parent];
        hole = parent;
    }
    values[hole] = placed;
}

fn sort(values: &mut [u32]) {
    let count = values.len();
    if count < 2 {
        return;
    }
    for start in (0..count / 2).rev() {
        sift_down(values, start, count);
    }
    for end in (1..count).rev() {
        values.swap(0, end);
        sift_down(values, 0, end);
    }
}

fn sorting() -> u32 {
    let mut random = Random(12345);
    let mut numbers: Vec<u32> = (0..100_000).map(|_| (random.next() >> 32) as u32).collect();
    sort(&mut numbers);
    numbers[50_000]
}

fn checksums(table: &[u32; 256]) -> u32 {
    let mut random = Random(7);
    let data: Vec<u8> = (0..262_144)
        .map(|_| {
            let word = random.next() % 16;
            if word < 3 { 32 } else { (97 + word) as u8 }
        })
        .collect();
    let (mut low, mut high) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &byte in chunk {
            low += u32::from(byte);
            high += low;
        }
        low %= 65521;
        high %= 65521;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in &data {
        crc = table[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ crc >> 8;
    }
    (high << 16 | low).wrapping_add(crc ^ 0xFFFF_FFFF)
}

fn measure(name: &str, mut run: impl FnMut() -> u64) {
    let mut times = Vec::new();
    let began = Instant::now();
    let mut answer = 0;
    while times.len() < 1000 && (times.len() < 10 || began.elapsed().as_secs_f64() < 1.0) {
        let start = Instant::now();
        answer = black_box(run());
        times.push(start.elapsed().as_secs_f64() * 1e3);
    }
    times.sort_by(f64::total_cmp);
    println!("{name} {:.3} {:.3} {answer}", times[0], times[times.len() / 2]);
}

fn main() {
    let mut table = [0u32; 256];
    for (n, entry) in table.iter_mut().enumerate() {
        let mut c = n as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
        *entry = c;
    }
    measure("Mandelbrot", || mandelbrot());
    measure("Projectiles", || u64::from(projectiles().to_bits()));
    measure("Sorting", || u64::from(sorting()));
    measure("Checksums", || u64::from(checksums(&table)));
}
